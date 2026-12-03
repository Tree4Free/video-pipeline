//! Duplikat-Entscheidung ohne NATS: Temp-`/data`, `MemoryEmit`, `MockQueryClient` (#24).

use std::fs;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use vp_analyzer::decide::{
    DecideConfig, DecideError, DecideOutcome, Decider, ResolveOutcome, RetryOutcome,
};
use vp_analyzer::ingest::MemoryEmit;
use vp_analyzer::ingest::marker::{Decision, IngestMarker, Stage};
use vp_common::generated::{
    CatalogVideoGetRequestV1, CatalogVideoGetResponseV1, DuplicateResolveV1, EncodeRequestedV1,
    Envelope, JobRetryV1, MatchCompletedV1, VideoUniqueV1,
};
use vp_common::message::Message;
use vp_common::nats::{EventContext, MockQueryClient, QueryError, Source, build_envelope};
use vp_common::paths::StorageRoot;
use vp_common::probe::{ProbeError, ProbeRunner, Prober, RawProbeOutput};

const NEW_ID: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";
const OLD_ID: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T2W";
const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// Antwortet mit einem festen ffprobe-Ergebnis (nur für Markeralt-Fälle).
struct MockRunner(bool);

impl ProbeRunner for MockRunner {
    async fn run(&self, _path: &Path) -> Result<RawProbeOutput, ProbeError> {
        if !self.0 {
            return Ok(RawProbeOutput {
                success: false,
                exit_code: Some(1),
                stdout: vec![],
                stderr: "kaputt".into(),
            });
        }
        Ok(RawProbeOutput {
            success: true,
            exit_code: Some(0),
            stdout: json!({
                "streams": [{ "codec_type": "video", "codec_name": "h264", "width": 1920,
                    "height": 1080, "avg_frame_rate": "25/1", "pix_fmt": "yuv420p" }],
                "format": { "format_name": "matroska,webm", "duration": "60", "size": "11" }
            })
            .to_string()
            .into_bytes(),
            stderr: String::new(),
        })
    }
}

fn source() -> Source {
    Source::new("analyzer", "test").unwrap()
}

fn probe_json(width: u32, height: u32) -> Value {
    json!({
        "container": "matroska,webm", "video_codec": "h264", "width": width, "height": height,
        "fps": 25.0, "bit_depth": 8, "hdr": "sdr", "duration_s": 60.0, "size_bytes": 11,
        "bitrate": 4_000_000, "audio_streams": [], "subtitle_streams": []
    })
}

struct Fixture {
    dir: tempfile::TempDir,
    emit: Arc<MemoryEmit>,
    queries: MockQueryClient,
    decider: Decider<Arc<MemoryEmit>, MockQueryClient, MockRunner>,
}

fn existing_response() -> CatalogVideoGetResponseV1 {
    serde_json::from_value(json!({
        "video_id": OLD_ID, "status": "stored", "original_name": "old.mkv", "origin": "manual",
        "sha256_original": SHA, "duration_s": 60.0,
        "source": { "audio_codecs": [], "width": 1280, "height": 720, "fps": 25.0,
                    "bit_depth": 8, "video_codec": "h264", "bitrate": 2_000_000 }
    }))
    .unwrap()
}

fn fixture_with(probe: Option<Value>, runner_ok: bool, queries: MockQueryClient) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    for d in ["work", "duplicates"] {
        fs::create_dir(dir.path().join(d)).unwrap();
    }
    let work = dir.path().join("work").join(NEW_ID);
    fs::create_dir(&work).unwrap();
    fs::write(work.join("original.mkv"), b"video").unwrap();
    let marker: IngestMarker = serde_json::from_value(json!({
        "video_id": NEW_ID, "original_name": "new.mkv", "original_ext": "mkv",
        "inbox_relpath": "Konzerte/new.mkv", "origin": "manual", "origin_ref": null,
        "source_event_id": null, "source_path": "inbox/new.mkv", "stage": "done",
        "pending": null, "reject": null, "sha256": SHA, "probe": probe, "size_bytes": 5,
        "duration_s": 60.0, "last_event_id": null
    }))
    .unwrap();
    marker.save(&work).unwrap();
    let emit = Arc::new(MemoryEmit::new());
    let decider = Decider::new(
        StorageRoot::new(dir.path()).unwrap(),
        emit.clone(),
        queries.clone(),
        Prober::new(MockRunner(runner_ok)),
        source(),
    );
    Fixture {
        dir,
        emit,
        queries,
        decider,
    }
}

fn fixture(queries: MockQueryClient) -> Fixture {
    fixture_with(Some(probe_json(1920, 1080)), true, queries)
}

fn thresholds() -> Value {
    json!({ "distance_tolerance": 31, "quality_tolerance": 50, "match_percent_duplicate": 90.0,
            "match_percent_partial": 90.0, "candidate_min_hits": 3 })
}

fn match_event(candidates: Value) -> (Envelope, MatchCompletedV1) {
    let ev: MatchCompletedV1 = serde_json::from_value(json!({
        "video_id": NEW_ID, "sha256": SHA, "thresholds": thresholds(), "candidates": candidates
    }))
    .unwrap();
    let env = build_envelope(&ev, &source(), &EventContext::for_video(&ev.video_id)).unwrap();
    (env, ev)
}

fn no_match() -> (Envelope, MatchCompletedV1) {
    match_event(json!([]))
}

fn hit() -> (Envelope, MatchCompletedV1) {
    match_event(json!([{ "video_id": OLD_ID, "match_type": "perceptual",
        "query_match_pct": 97.5, "target_match_pct": 96.0 }]))
}

fn cfg() -> DecideConfig {
    DecideConfig {
        rules: serde_json::from_value(json!([
            { "when": { "min_height": 2161 }, "profile": "uhd" }
        ]))
        .unwrap(),
        default_profile: "standard".into(),
        profiles: vec!["standard".into(), "uhd".into(), "archive".into()],
        max_auto_retries: 2,
        ..Default::default()
    }
}

fn queries_with_existing() -> MockQueryClient {
    MockQueryClient::new().with_response::<CatalogVideoGetRequestV1>(existing_response())
}

fn marker_in(f: &Fixture, area: &str) -> IngestMarker {
    IngestMarker::load(&f.dir.path().join(area).join(NEW_ID)).unwrap()
}

/// Validiert `data` gegen das Schema `schemas/<dir>/<name>.v1.schema.json`.
fn assert_valid(dir: &str, name: &str, data: &Value) {
    const BASE: &str = "https://schemas.video-pipeline.invalid/";
    let schemas = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schemas");
    let mut registry = jsonschema::Registry::new();
    for sub in ["defs", "events", "commands"] {
        for entry in fs::read_dir(schemas.join(sub)).unwrap() {
            let path = entry.unwrap().path();
            let file = path.file_name().unwrap().to_str().unwrap().to_owned();
            if !file.ends_with(".schema.json") {
                continue;
            }
            let schema: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
            registry = registry.add(format!("{BASE}{sub}/{file}"), schema).unwrap();
        }
    }
    let registry = registry.prepare().unwrap();
    let validator = jsonschema::options()
        .with_registry(&registry)
        .build(&json!({ "$ref": format!("{BASE}{dir}/{name}.v1.schema.json") }))
        .unwrap();
    let errors: Vec<String> = validator
        .iter_errors(data)
        .map(|e| format!("{e} at {}", e.instance_path()))
        .collect();
    assert!(errors.is_empty(), "{name}: {errors:#?}\n{data:#}");
}

fn subjects(f: &Fixture) -> Vec<String> {
    f.emit.sent().into_iter().map(|(s, _)| s).collect()
}

fn data_of(f: &Fixture, subject: &str) -> Value {
    let (_, env) = f
        .emit
        .sent()
        .into_iter()
        .find(|(s, _)| s == subject)
        .unwrap_or_else(|| panic!("{subject} nicht gesendet"));
    Value::Object(env.data)
}

#[tokio::test]
async fn no_match_emits_unique_and_sort_request() {
    let f = fixture(MockQueryClient::new());
    let (env, ev) = no_match();
    let out = f
        .decider
        .on_match_completed(&env, &ev, &cfg())
        .await
        .unwrap();
    assert_eq!(
        out,
        DecideOutcome::Unique {
            video_id: NEW_ID.into(),
        }
    );
    // Sorting comes first; no encode request before the file is in the library (v0.7).
    assert_eq!(subjects(&f), ["vp.video.unique", "vp.sort.requested"]);
    let unique = data_of(&f, "vp.video.unique");
    assert_valid("events", "video.unique", &unique);
    assert!(unique.get("encode_profile").is_none());
    let sort = data_of(&f, "vp.sort.requested");
    assert_valid("commands", "sort.requested", &sort);
    assert_eq!(sort["path"], format!("work/{NEW_ID}/original.mkv"));
    assert_eq!(sort["original_name"], "new.mkv");
    assert_eq!(sort["inbox_relpath"], "Konzerte/new.mkv");
    assert_eq!(sort["source_probe"]["width"], 1920);
    assert_eq!(sort["sha256"], SHA);
    assert!(sort.get("replaces_video_id").is_none());
    // Datei bleibt, Catalog wurde nicht gefragt.
    assert!(
        f.dir
            .path()
            .join(format!("work/{NEW_ID}/original.mkv"))
            .exists()
    );
    assert_eq!(f.queries.calls("vp.catalog.video.get"), 0);
    let m = marker_in(&f, "work");
    assert_eq!(m.stage, Stage::SortRequested);
    let sent = f.emit.sent();
    assert_eq!(
        m.last_event_id.as_deref(),
        Some(sent[1].1.id.to_string().as_str())
    );
    // Verursacher ist das match.completed, danach unique -> sort.requested.
    assert_eq!(sent[0].1.causation_id.as_ref(), Some(&env.id));
    assert_eq!(sent[1].1.causation_id.as_ref(), Some(&sent[0].1.id));
}

#[tokio::test]
async fn unique_does_not_pick_a_profile_any_more() {
    let f = fixture_with(Some(probe_json(7680, 4320)), true, MockQueryClient::new());
    let (env, ev) = no_match();
    f.decider
        .on_match_completed(&env, &ev, &cfg())
        .await
        .unwrap();
    assert_eq!(subjects(&f), ["vp.video.unique", "vp.sort.requested"]);
    assert!(
        data_of(&f, "vp.video.unique")
            .get("encode_profile")
            .is_none()
    );
}

#[tokio::test]
async fn marker_from_before_v07_still_sends_encode_request() {
    let f = fixture(MockQueryClient::new());
    let (env, ev) = no_match();
    let work = f.dir.path().join("work").join(NEW_ID);
    let unique_payload: VideoUniqueV1 =
        serde_json::from_value(json!({ "video_id": NEW_ID, "encode_profile": "standard" }))
            .unwrap();
    let unique = build_envelope(
        &unique_payload,
        &source(),
        &EventContext::for_video(&unique_payload.video_id),
    )
    .unwrap();
    let encode_payload: EncodeRequestedV1 = serde_json::from_value(json!({
        "video_id": NEW_ID, "profile": "standard", "original_name": "new.mkv",
        "path": format!("work/{NEW_ID}/original.mkv")
    }))
    .unwrap();
    let encode = build_envelope(
        &encode_payload,
        &source(),
        &EventContext::for_video(&encode_payload.video_id),
    )
    .unwrap();
    let mut m = IngestMarker::load(&work).unwrap();
    m.stage = Stage::Deciding;
    m.decision = Some(Decision::Unique {
        profile: "standard".into(),
        unique: Box::new(unique.clone()),
        encode: Box::new(encode.clone()),
    });
    m.save(&work).unwrap();
    f.decider
        .on_match_completed(&env, &ev, &cfg())
        .await
        .unwrap();
    let sent = f.emit.sent();
    assert_eq!(
        sent.iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>(),
        ["vp.video.unique", "vp.encode.requested.standard"]
    );
    assert_eq!(sent[1].1.id, encode.id);
    assert_eq!(marker_in(&f, "work").stage, Stage::EncodeRequested);
}

#[tokio::test]
async fn match_moves_file_and_emits_duplicate_detected() {
    let f = fixture(queries_with_existing());
    let (env, ev) = hit();
    let out = f
        .decider
        .on_match_completed(&env, &ev, &cfg())
        .await
        .unwrap();
    assert_eq!(
        out,
        DecideOutcome::Duplicate {
            video_id: NEW_ID.into(),
            existing_video_id: OLD_ID.into()
        }
    );
    assert_eq!(subjects(&f), ["vp.video.duplicate_detected"]);
    let d = data_of(&f, "vp.video.duplicate_detected");
    assert_valid("events", "video.duplicate_detected", &d);
    assert_eq!(d["existing_video_id"], OLD_ID);
    assert_eq!(d["match_type"], "perceptual");
    assert_eq!(d["query_match_pct"], 97.5);
    assert_eq!(d["thresholds"], thresholds());
    assert_eq!(d["path"], format!("duplicates/{NEW_ID}/original.mkv"));
    // Neues Video hat 1080p gegen 720p: Auflösung entscheidet.
    assert_eq!(d["comparison"]["new_is_better"], true);
    assert_eq!(d["comparison"]["decisive_criterion"], "resolution");
    // Datei liegt nur noch unter duplicates/, nichts gelöscht.
    let dup = f.dir.path().join(format!("duplicates/{NEW_ID}"));
    assert_eq!(fs::read(dup.join("original.mkv")).unwrap(), b"video");
    assert!(!f.dir.path().join(format!("work/{NEW_ID}")).exists());
    assert_eq!(marker_in(&f, "duplicates").stage, Stage::DuplicateDetected);
    assert_eq!(f.queries.calls("vp.catalog.video.get"), 1);
}

#[tokio::test]
async fn existing_video_not_found_is_treated_as_no_match() {
    let q = MockQueryClient::new().with_error(
        "vp.catalog.video.get",
        QueryError::Service {
            subject: "vp.catalog.video.get".into(),
            code: 404,
            message: "nf".into(),
        },
    );
    let f = fixture(q);
    let (env, ev) = hit();
    let out = f
        .decider
        .on_match_completed(&env, &ev, &cfg())
        .await
        .unwrap();
    assert!(matches!(out, DecideOutcome::Unique { .. }));
    assert_eq!(subjects(&f), ["vp.video.unique", "vp.sort.requested"]);
    assert!(
        f.dir
            .path()
            .join(format!("work/{NEW_ID}/original.mkv"))
            .exists()
    );
}

#[tokio::test]
async fn catalog_unreachable_retries_and_moves_nothing() {
    let f = fixture(MockQueryClient::new()); // kein Responder
    let (env, ev) = hit();
    let err = f
        .decider
        .on_match_completed(&env, &ev, &cfg())
        .await
        .unwrap_err();
    assert!(matches!(err, DecideError::Retry(_)), "{err:?}");
    assert!(subjects(&f).is_empty());
    assert!(
        f.dir
            .path()
            .join(format!("work/{NEW_ID}/original.mkv"))
            .exists()
    );
    assert!(!f.dir.path().join(format!("duplicates/{NEW_ID}")).exists());
    assert_eq!(marker_in(&f, "work").stage, Stage::Done);
}

#[tokio::test]
async fn repeated_match_completed_is_idempotent_for_duplicate() {
    let f = fixture(queries_with_existing());
    let (env, ev) = hit();
    f.decider
        .on_match_completed(&env, &ev, &cfg())
        .await
        .unwrap();
    // Gleiche Event-ID und neue Event-ID für dasselbe Video.
    let again = f
        .decider
        .on_match_completed(&env, &ev, &cfg())
        .await
        .unwrap();
    assert_eq!(
        again,
        DecideOutcome::AlreadyDecided {
            video_id: NEW_ID.into()
        }
    );
    let (env2, ev2) = hit();
    assert_ne!(env.id, env2.id);
    f.decider
        .on_match_completed(&env2, &ev2, &cfg())
        .await
        .unwrap();
    assert_eq!(subjects(&f), ["vp.video.duplicate_detected"]);
    assert_eq!(f.queries.calls("vp.catalog.video.get"), 1);
    assert!(
        f.dir
            .path()
            .join(format!("duplicates/{NEW_ID}/original.mkv"))
            .exists()
    );
}

#[tokio::test]
async fn repeated_match_completed_is_idempotent_for_unique() {
    let f = fixture(MockQueryClient::new());
    let (env, ev) = no_match();
    f.decider
        .on_match_completed(&env, &ev, &cfg())
        .await
        .unwrap();
    let (env2, ev2) = no_match();
    let again = f
        .decider
        .on_match_completed(&env2, &ev2, &cfg())
        .await
        .unwrap();
    assert_eq!(
        again,
        DecideOutcome::AlreadyDecided {
            video_id: NEW_ID.into()
        }
    );
    assert_eq!(f.emit.sent().len(), 2);
}

#[tokio::test]
async fn crash_after_move_before_send_resends_once_with_stored_id() {
    let f = fixture(queries_with_existing());
    let (env, ev) = hit();
    f.emit.fail_next(1);
    let err = f
        .decider
        .on_match_completed(&env, &ev, &cfg())
        .await
        .unwrap_err();
    assert!(matches!(err, DecideError::Retry(_)), "{err:?}");
    // Verschoben, aber noch nicht gesendet.
    assert!(
        f.dir
            .path()
            .join(format!("duplicates/{NEW_ID}/original.mkv"))
            .exists()
    );
    assert!(subjects(&f).is_empty());
    let stored = match marker_in(&f, "duplicates").decision.unwrap() {
        Decision::Duplicate { detected } => detected.id.clone(),
        Decision::Unique { .. } | Decision::UniqueSort { .. } => {
            panic!("falsche Entscheidung")
        }
    };
    // Wiederholung (neue Event-ID, Katalog antwortet nicht mehr nötig).
    let (env2, ev2) = hit();
    f.decider
        .on_match_completed(&env2, &ev2, &cfg())
        .await
        .unwrap();
    let sent = f.emit.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1.id, stored);
    assert_eq!(f.queries.calls("vp.catalog.video.get"), 1);
}

#[tokio::test]
async fn crash_before_unique_send_resends_stored_envelopes() {
    let f = fixture(MockQueryClient::new());
    let (env, ev) = no_match();
    f.emit.fail_next(1);
    assert!(
        f.decider
            .on_match_completed(&env, &ev, &cfg())
            .await
            .is_err()
    );
    assert_eq!(marker_in(&f, "work").stage, Stage::Deciding);
    let Some(Decision::UniqueSort { unique, sort }) = marker_in(&f, "work").decision else {
        panic!("keine Unique-Entscheidung gespeichert");
    };
    f.decider
        .on_match_completed(&env, &ev, &cfg())
        .await
        .unwrap();
    let sent = f.emit.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].1.id, unique.id);
    assert_eq!(sent[1].1.id, sort.id);
}

#[tokio::test]
async fn unknown_video_is_permanent_and_unfinished_ingest_retries() {
    let f = fixture(MockQueryClient::new());
    let (mut env, mut ev) = no_match();
    ev.video_id = serde_json::from_value(json!(OLD_ID)).unwrap();
    env.correlation_id = None;
    let err = f
        .decider
        .on_match_completed(&env, &ev, &cfg())
        .await
        .unwrap_err();
    assert!(matches!(err, DecideError::Permanent(_)), "{err:?}");

    let work = f.dir.path().join("work").join(NEW_ID);
    let mut m = IngestMarker::load(&work).unwrap();
    m.stage = Stage::Moved;
    m.save(&work).unwrap();
    let (env, ev) = no_match();
    let err = f
        .decider
        .on_match_completed(&env, &ev, &cfg())
        .await
        .unwrap_err();
    assert!(matches!(err, DecideError::Retry(_)), "{err:?}");
}

#[tokio::test]
async fn marker_without_probe_probes_again() {
    let f = fixture_with(None, true, MockQueryClient::new());
    let (env, ev) = no_match();
    f.decider
        .on_match_completed(&env, &ev, &cfg())
        .await
        .unwrap();
    assert_eq!(
        data_of(&f, "vp.sort.requested")["source_probe"]["height"],
        1080
    );
    assert!(marker_in(&f, "work").probe.is_some());

    let f = fixture_with(None, false, MockQueryClient::new());
    let err = f
        .decider
        .on_match_completed(&env, &ev, &cfg())
        .await
        .unwrap_err();
    assert!(matches!(err, DecideError::Retry(_)), "{err:?}");
    assert!(subjects(&f).is_empty());
}

#[test]
fn match_event_payload_type_is_wired() {
    assert_eq!(MatchCompletedV1::SUBJECT, "vp.match.completed");
}

// ───────────── vp.duplicate.resolve (#123) ─────────────

fn resolve_cmd(action: &str, existing: &str) -> (Envelope, DuplicateResolveV1) {
    let cmd: DuplicateResolveV1 = serde_json::from_value(json!({
        "video_id": NEW_ID, "existing_video_id": existing, "action": action,
        "requested_by": "tester"
    }))
    .unwrap();
    let env = build_envelope(&cmd, &source(), &EventContext::for_video(&cmd.video_id)).unwrap();
    (env, cmd)
}

/// Fixture im Zustand „Duplikat erkannt“ (Datei unter `duplicates/<id>/`, ein Event gesendet).
async fn detected_fixture(probe: Value) -> Fixture {
    let f = fixture_with(Some(probe), true, queries_with_existing());
    let (env, ev) = hit();
    f.decider
        .on_match_completed(&env, &ev, &cfg())
        .await
        .unwrap();
    assert_eq!(subjects(&f), ["vp.video.duplicate_detected"]);
    f
}

async fn resolve(f: &Fixture, action: &str) -> (Envelope, Result<ResolveOutcome, DecideError>) {
    let (env, cmd) = resolve_cmd(action, OLD_ID);
    let out = f.decider.on_duplicate_resolve(&env, &cmd, &cfg()).await;
    (env, out)
}

fn in_work(f: &Fixture) -> bool {
    f.dir
        .path()
        .join(format!("work/{NEW_ID}/original.mkv"))
        .exists()
}

fn in_duplicates(f: &Fixture) -> bool {
    f.dir
        .path()
        .join(format!("duplicates/{NEW_ID}/original.mkv"))
        .exists()
}

#[tokio::test]
async fn replace_moves_back_and_requests_sort_with_replaces() {
    let f = detected_fixture(probe_json(1920, 1080)).await;
    let (cmd_env, out) = resolve(&f, "replace").await;
    assert_eq!(
        out.unwrap(),
        ResolveOutcome::Requeued {
            video_id: NEW_ID.into(),
            replaces: Some(OLD_ID.into())
        }
    );
    assert!(in_work(&f) && !in_duplicates(&f));
    assert_eq!(
        fs::read(f.dir.path().join(format!("work/{NEW_ID}/original.mkv"))).unwrap(),
        b"video"
    );
    assert_eq!(
        subjects(&f),
        ["vp.video.duplicate_detected", "vp.sort.requested"]
    );
    let sort = data_of(&f, "vp.sort.requested");
    assert_valid("commands", "sort.requested", &sort);
    assert_eq!(sort["replaces_video_id"], OLD_ID);
    assert_eq!(sort["path"], format!("work/{NEW_ID}/original.mkv"));
    assert_eq!(sort["inbox_relpath"], "Konzerte/new.mkv");
    assert_eq!(sort["original_name"], "new.mkv");
    assert_eq!(sort["sha256"], SHA);
    assert_eq!(sort["source_probe"]["width"], 1920);
    let (_, sent) = f.emit.sent().remove(1);
    assert_eq!(sent.causation_id.as_ref(), Some(&cmd_env.id));
    assert_eq!(marker_in(&f, "work").stage, Stage::Resolved);
}

#[tokio::test]
async fn not_duplicate_moves_back_without_replaces() {
    let f = detected_fixture(probe_json(1920, 1080)).await;
    let (_, out) = resolve(&f, "not_duplicate").await;
    assert_eq!(
        out.unwrap(),
        ResolveOutcome::Requeued {
            video_id: NEW_ID.into(),
            replaces: None
        }
    );
    assert!(in_work(&f) && !in_duplicates(&f));
    let sort = data_of(&f, "vp.sort.requested");
    assert_valid("commands", "sort.requested", &sort);
    assert!(sort.get("replaces_video_id").is_none());
}

#[tokio::test]
async fn discard_and_defer_change_nothing() {
    for action in ["discard", "defer"] {
        let f = detected_fixture(probe_json(1920, 1080)).await;
        let (_, out) = resolve(&f, action).await;
        assert_eq!(out.unwrap(), ResolveOutcome::NoAction, "{action}");
        assert!(in_duplicates(&f) && !in_work(&f), "{action}");
        assert_eq!(subjects(&f), ["vp.video.duplicate_detected"], "{action}");
        assert_eq!(marker_in(&f, "duplicates").stage, Stage::DuplicateDetected);
    }
}

#[tokio::test]
async fn duplicate_command_does_not_move_or_send_twice() {
    let f = detected_fixture(probe_json(1920, 1080)).await;
    let (env, cmd) = resolve_cmd("replace", OLD_ID);
    f.decider
        .on_duplicate_resolve(&env, &cmd, &cfg())
        .await
        .unwrap();
    let first = f.emit.sent().remove(1).1.id;
    // Zustellung „mindestens einmal“: dasselbe Command erneut.
    let again = f
        .decider
        .on_duplicate_resolve(&env, &cmd, &cfg())
        .await
        .unwrap();
    assert!(matches!(again, ResolveOutcome::Requeued { .. }));
    assert!(in_work(&f) && !in_duplicates(&f));
    let sent = f.emit.sent();
    assert!(
        sent[1..]
            .iter()
            .all(|(s, e)| s == "vp.sort.requested" && e.id == first)
    );
    // Ein zweites Command mit anderer ID wird ignoriert, nichts Neues gesendet.
    let before = f.emit.sent().len();
    let (_, other) = resolve(&f, "not_duplicate").await;
    assert_eq!(other.unwrap(), ResolveOutcome::AlreadyResolved);
    assert_eq!(f.emit.sent().len(), before);
}

#[tokio::test]
async fn crash_after_move_before_send_resends_stored_envelope() {
    let f = detected_fixture(probe_json(1920, 1080)).await;
    let (env, cmd) = resolve_cmd("replace", OLD_ID);
    f.emit.fail_next(1);
    let err = f
        .decider
        .on_duplicate_resolve(&env, &cmd, &cfg())
        .await
        .unwrap_err();
    assert!(matches!(err, DecideError::Retry(_)), "{err:?}");
    assert!(in_work(&f));
    assert_eq!(marker_in(&f, "work").stage, Stage::Resolving);
    let stored = marker_in(&f, "work")
        .resolution
        .unwrap()
        .sort
        .unwrap()
        .id
        .clone();
    f.decider
        .on_duplicate_resolve(&env, &cmd, &cfg())
        .await
        .unwrap();
    let sent = f.emit.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1].1.id, stored);
    assert_eq!(marker_in(&f, "work").stage, Stage::Resolved);
}

#[tokio::test]
async fn crash_before_move_completes_on_retry() {
    let f = detected_fixture(probe_json(1920, 1080)).await;
    let (env, cmd) = resolve_cmd("replace", OLD_ID);
    f.emit.fail_next(1);
    f.decider
        .on_duplicate_resolve(&env, &cmd, &cfg())
        .await
        .unwrap_err();
    // Absturz vor dem rename nachstellen: Ordner mit Marker (Resolving) wieder nach duplicates/.
    fs::rename(
        f.dir.path().join(format!("work/{NEW_ID}")),
        f.dir.path().join(format!("duplicates/{NEW_ID}")),
    )
    .unwrap();
    assert_eq!(marker_in(&f, "duplicates").stage, Stage::Resolving);
    f.decider
        .on_duplicate_resolve(&env, &cmd, &cfg())
        .await
        .unwrap();
    assert!(in_work(&f) && !in_duplicates(&f));
    assert_eq!(f.emit.sent().len(), 2);
    assert_eq!(marker_in(&f, "work").stage, Stage::Resolved);
}

#[tokio::test]
async fn video_without_duplicate_stage_is_permanent() {
    let f = fixture(queries_with_existing());
    let (_, out) = resolve(&f, "replace").await;
    assert!(matches!(out, Err(DecideError::Permanent(_))), "{out:?}");
    assert!(subjects(&f).is_empty());
    assert!(in_work(&f));
    // Unbekanntes Video.
    fs::remove_dir_all(f.dir.path().join(format!("work/{NEW_ID}"))).unwrap();
    let (_, out) = resolve(&f, "replace").await;
    assert!(matches!(out, Err(DecideError::Permanent(_))), "{out:?}");
}

#[tokio::test]
async fn wrong_existing_video_is_permanent() {
    let f = detected_fixture(probe_json(1920, 1080)).await;
    let (env, cmd) = resolve_cmd("replace", "01JD7W3K5Q8Z9X2M4N6P8R0T3X");
    let out = f.decider.on_duplicate_resolve(&env, &cmd, &cfg()).await;
    assert!(matches!(out, Err(DecideError::Permanent(_))), "{out:?}");
    assert!(in_duplicates(&f) && !in_work(&f));
    assert_eq!(f.emit.sent().len(), 1);
}

#[tokio::test]
async fn marker_without_probe_probes_duplicates_file() {
    let f = fixture_with(None, true, queries_with_existing());
    let (env, ev) = hit();
    f.decider
        .on_match_completed(&env, &ev, &cfg())
        .await
        .unwrap();
    // Probe nachträglich aus dem Marker entfernen (Marker aus der Zeit vor dem Feature).
    let dir = f.dir.path().join(format!("duplicates/{NEW_ID}"));
    let mut m = IngestMarker::load(&dir).unwrap();
    m.probe = None;
    m.save(&dir).unwrap();
    let (_, out) = resolve(&f, "not_duplicate").await;
    assert!(
        matches!(out, Ok(ResolveOutcome::Requeued { .. })),
        "{out:?}"
    );
}

// ---------------------------------------------------------------- job.retry (#127)

fn rejected_response(status: &str) -> CatalogVideoGetResponseV1 {
    let mut v = serde_json::to_value(existing_response()).unwrap();
    v["video_id"] = json!(NEW_ID);
    v["status"] = json!(status);
    serde_json::from_value(v).unwrap()
}

fn queued_response(status: &str, event_id: Option<&str>) -> CatalogVideoGetResponseV1 {
    let mut v = serde_json::to_value(rejected_response(status)).unwrap();
    if let Some(e) = event_id {
        v["status_event_id"] = json!(e);
    }
    serde_json::from_value(v).unwrap()
}

fn fixture_for_response(resp: CatalogVideoGetResponseV1) -> Fixture {
    fixture(MockQueryClient::new().with_response::<CatalogVideoGetRequestV1>(resp))
}

fn retry_cmd(stage: &str, profile: Option<&str>) -> (Envelope, JobRetryV1) {
    let mut v = json!({ "video_id": NEW_ID, "stage": stage, "requested_by": "tester" });
    if let Some(p) = profile {
        v["profile"] = json!(p);
    }
    let cmd: JobRetryV1 = serde_json::from_value(v).unwrap();
    let env = build_envelope(&cmd, &source(), &EventContext::for_video(&cmd.video_id)).unwrap();
    (env, cmd)
}

fn rejected_fixture(status: &str) -> Fixture {
    let q =
        MockQueryClient::new().with_response::<CatalogVideoGetRequestV1>(rejected_response(status));
    fixture(q)
}

#[tokio::test]
async fn retry_of_rejected_video_sorts_the_original_again() {
    let f = rejected_fixture("REJECTED");
    let (env, cmd) = retry_cmd("encode", None);
    let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    assert_eq!(
        out,
        RetryOutcome::Resorted {
            video_id: NEW_ID.into()
        }
    );
    assert_eq!(subjects(&f), ["vp.sort.requested"]);
    let sort = data_of(&f, "vp.sort.requested");
    assert_valid("commands", "sort.requested", &sort);
    assert_eq!(sort["path"], format!("work/{NEW_ID}/original.mkv"));
    assert_eq!(sort["inbox_relpath"], "Konzerte/new.mkv");
    assert_eq!(sort["sha256"], SHA);
    assert!(sort.get("replaces_video_id").is_none());
    let (_, sent) = f.emit.sent().remove(0);
    assert_eq!(sent.causation_id.as_ref(), Some(&env.id));
    let m = marker_in(&f, "work");
    assert_eq!(m.retries.len(), 1);
    assert!(m.retries[0].profile.is_none() && m.retries[0].scheduled.is_none());
    assert_eq!(
        m.last_event_id.as_deref(),
        Some(sent.id.to_string().as_str())
    );
}

#[tokio::test]
async fn retry_of_rejected_video_ignores_the_profile() {
    let f = rejected_fixture("REJECTED");
    let (env, cmd) = retry_cmd("encode", Some("nope"));
    let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    assert!(matches!(out, RetryOutcome::Resorted { .. }), "{out:?}");
    assert_eq!(subjects(&f), ["vp.sort.requested"]);
}

#[tokio::test]
async fn retry_of_non_rejected_video_is_not_applicable() {
    let foreign = "01JZ0000000000000000000000";
    for (status, event_id) in [
        ("ENCODING", None),
        ("ENCODING", Some(foreign)),
        ("ENCODE_QUEUED", None),
        ("ENCODE_QUEUED", Some(foreign)),
        ("STORED", None),
    ] {
        let f = fixture_for_response(queued_response(status, event_id));
        let (env, cmd) = retry_cmd("encode", None);
        let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
        assert_eq!(
            out,
            RetryOutcome::NotApplicable {
                video_id: NEW_ID.into()
            }
        );
        assert!(f.emit.sent().is_empty(), "{status} {event_id:?}");
    }
}

#[tokio::test]
async fn retry_of_encoding_video_with_own_event_id_is_not_applicable() {
    let (env, cmd) = retry_cmd("encode", None);
    let own = env.id.to_string();
    let f = fixture_for_response(queued_response("ENCODING", Some(&own)));
    let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    assert!(matches!(out, RetryOutcome::NotApplicable { .. }), "{out:?}");
    assert!(f.emit.sent().is_empty());
}

#[tokio::test]
async fn retry_after_catalog_projection_requests_encoding() {
    let (env, cmd) = retry_cmd("encode", None);
    let own = env.id.to_string();
    let f = fixture_for_response(queued_response("ENCODE_QUEUED", Some(&own)));
    let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    assert!(matches!(out, RetryOutcome::Resorted { .. }), "{out:?}");
    assert_eq!(subjects(&f), ["vp.sort.requested"]);
}

#[tokio::test]
async fn retry_after_projection_without_original_sends_video_rejected() {
    let (env, cmd) = retry_cmd("encode", None);
    let own = env.id.to_string();
    let f = fixture_for_response(queued_response("ENCODE_QUEUED", Some(&own)));
    fs::remove_file(f.dir.path().join(format!("work/{NEW_ID}/original.mkv"))).unwrap();
    let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    assert!(matches!(out, RetryOutcome::Rejected { .. }), "{out:?}");
    assert_eq!(subjects(&f), vec!["vp.video.rejected"]);
}

#[tokio::test]
async fn retry_of_other_stage_is_not_mine() {
    let f = rejected_fixture("REJECTED");
    let (env, cmd) = retry_cmd("hash", None);
    let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    assert_eq!(out, RetryOutcome::NotMine);
    assert!(f.emit.sent().is_empty());
    assert_eq!(f.queries.calls("vp.catalog.video.get"), 0);
}

#[tokio::test]
async fn retry_with_unreachable_catalog_retries() {
    let f = fixture(MockQueryClient::new()); // no responder
    let (env, cmd) = retry_cmd("encode", None);
    let err = f
        .decider
        .on_job_retry(&env, &cmd, &cfg())
        .await
        .unwrap_err();
    assert!(matches!(err, DecideError::Retry(_)));
    assert!(f.emit.sent().is_empty());
}

#[tokio::test]
async fn retry_without_original_sends_video_rejected() {
    let f = rejected_fixture("REJECTED");
    fs::remove_file(f.dir.path().join(format!("work/{NEW_ID}/original.mkv"))).unwrap();
    let (env, cmd) = retry_cmd("encode", None);
    let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    assert!(matches!(out, RetryOutcome::Rejected { .. }));
    assert_eq!(subjects(&f), vec!["vp.video.rejected"]);
    assert_eq!(data_of(&f, "vp.video.rejected")["original_name"], "new.mkv");
}

#[tokio::test]
async fn retry_without_marker_sends_video_rejected() {
    let f = rejected_fixture("REJECTED");
    fs::remove_file(f.dir.path().join(format!("work/{NEW_ID}/ingest.json"))).unwrap();
    let (env, cmd) = retry_cmd("encode", None);
    let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    assert!(matches!(out, RetryOutcome::Rejected { .. }));
    let d = data_of(&f, "vp.video.rejected");
    assert_eq!(d["path"], format!("work/{NEW_ID}"));
    assert!(!d["original_name"].as_str().unwrap().is_empty());
}

#[tokio::test]
async fn retry_rejection_redelivery_sends_same_event_id() {
    let f = rejected_fixture("REJECTED");
    fs::remove_file(f.dir.path().join(format!("work/{NEW_ID}/original.mkv"))).unwrap();
    let (env, cmd) = retry_cmd("encode", None);
    f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    assert!(matches!(out, RetryOutcome::Rejected { .. }));
    let sent = f.emit.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].1.id, sent[1].1.id);
    assert_eq!(marker_in(&f, "work").retry_rejections.len(), 1);
    assert_eq!(f.queries.calls("vp.catalog.video.get"), 1);
}

#[tokio::test]
async fn retry_twice_with_same_command_sends_same_event_id() {
    let f = rejected_fixture("REJECTED");
    let (env, cmd) = retry_cmd("encode", None);
    f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    // Redelivery: the stored plan is re-sent without asking the catalog again.
    let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    assert!(matches!(out, RetryOutcome::Resorted { .. }));
    let sent = f.emit.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].1.id, sent[1].1.id);
    assert_eq!(marker_in(&f, "work").retries.len(), 1);
    assert_eq!(f.queries.calls("vp.catalog.video.get"), 1);
}

// ---------------------------------------------------------------- orphaned encodes (#269)

fn orphaned_cmd(requested_by: &str) -> (Envelope, JobRetryV1) {
    let cmd: JobRetryV1 = serde_json::from_value(json!({
        "video_id": NEW_ID, "stage": "encode", "requested_by": requested_by, "orphaned": true
    }))
    .unwrap();
    let env = build_envelope(&cmd, &source(), &EventContext::for_video(&cmd.video_id)).unwrap();
    (env, cmd)
}

#[tokio::test]
async fn orphaned_retry_of_old_encoding_video_sorts_again() {
    let f = fixture_for_response(queued_response("ENCODING", None));
    let (env, cmd) = orphaned_cmd("watchdog");
    let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    assert!(matches!(out, RetryOutcome::Resorted { .. }), "{out:?}");
    assert_eq!(subjects(&f), ["vp.sort.requested"]);
    let m = marker_in(&f, "work");
    assert_eq!(m.retries.len(), 1);
    assert!(m.retries[0].automatic);
    // The marker names the new request, so an older queued message is recognised as stale.
    assert_eq!(
        m.last_event_id.as_deref(),
        Some(f.emit.sent()[0].1.id.to_string().as_str())
    );
}

#[tokio::test]
async fn orphaned_retry_redelivery_resends_identical_envelope() {
    let f = fixture_for_response(queued_response("ENCODING", None));
    let (env, cmd) = orphaned_cmd("watchdog");
    f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    assert!(matches!(out, RetryOutcome::Resorted { .. }));
    let sent = f.emit.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].1.id, sent[1].1.id);
    assert_eq!(marker_in(&f, "work").retries.len(), 1);
}

#[tokio::test]
async fn automatic_retries_are_limited_then_video_rejected() {
    let f = fixture_for_response(queued_response("ENCODING", None));
    for _ in 0..2 {
        let (env, cmd) = orphaned_cmd("watchdog");
        let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
        assert!(matches!(out, RetryOutcome::Resorted { .. }), "{out:?}");
    }
    let (env, cmd) = orphaned_cmd("watchdog");
    let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    assert!(matches!(out, RetryOutcome::Rejected { .. }), "{out:?}");
    let d = data_of(&f, "vp.video.rejected");
    assert_eq!(d["reason"], "ENCODE_FAILED");
    assert_eq!(d["service"], "analyzer");
    assert!(d["detail"].as_str().unwrap().contains("verwaist"));
    assert_eq!(marker_in(&f, "work").retries.len(), 2);
    // Redelivery of the give-up re-sends the same reject.
    f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    let rejects: Vec<_> = f
        .emit
        .sent()
        .into_iter()
        .filter(|(s, _)| s == "vp.video.rejected")
        .collect();
    assert_eq!(rejects.len(), 2);
    assert_eq!(rejects[0].1.id, rejects[1].1.id);
}

#[tokio::test]
async fn manual_retry_after_give_up_resets_the_budget() {
    let f = fixture_for_response(queued_response("ENCODING", None));
    for _ in 0..3 {
        let (env, cmd) = orphaned_cmd("watchdog");
        f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    }
    // The user retries the rejected video by hand (here still reported as orphaned).
    let (env, cmd) = orphaned_cmd("tester");
    let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    assert!(matches!(out, RetryOutcome::Resorted { .. }), "{out:?}");
    assert!(!marker_in(&f, "work").retries.last().unwrap().automatic);
    // ...and the watchdog gets a fresh budget.
    for _ in 0..2 {
        let (env, cmd) = orphaned_cmd("watchdog");
        let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
        assert!(matches!(out, RetryOutcome::Resorted { .. }), "{out:?}");
    }
    let (env, cmd) = orphaned_cmd("watchdog");
    let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    assert!(matches!(out, RetryOutcome::Rejected { .. }), "{out:?}");
}

#[tokio::test]
async fn old_marker_without_automatic_flag_still_loads() {
    let f = fixture_for_response(queued_response("ENCODING", None));
    let (env, cmd) = orphaned_cmd("watchdog");
    f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    let dir = f.dir.path().join(format!("work/{NEW_ID}"));
    let mut v: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("ingest.json")).unwrap()).unwrap();
    v["retries"][0].as_object_mut().unwrap().remove("automatic");
    fs::write(dir.join("ingest.json"), serde_json::to_vec(&v).unwrap()).unwrap();
    let m = IngestMarker::load(&dir).unwrap();
    assert_eq!(m.retries.len(), 1);
    assert!(!m.retries[0].automatic);
}

// ---------------------------------------------------------------- permanent rejects (#248)

async fn detected_with_status(status: &str) -> Fixture {
    let q =
        MockQueryClient::new().with_response::<CatalogVideoGetRequestV1>(rejected_response(status));
    let f = fixture_with(Some(probe_json(1920, 1080)), true, q);
    let (env, ev) = hit();
    f.decider
        .on_match_completed(&env, &ev, &cfg())
        .await
        .unwrap();
    f
}

#[tokio::test]
async fn resolve_with_mismatched_existing_sends_video_rejected() {
    for status in ["DUPLICATE", "SORT_QUEUED", "ENCODE_QUEUED"] {
        let f = detected_with_status(status).await;
        let (env, cmd) = resolve_cmd("replace", "01JD7W3K5Q8Z9X2M4N6P8R0T3X");
        let out = f
            .decider
            .on_duplicate_resolve(&env, &cmd, &cfg())
            .await
            .unwrap();
        assert!(matches!(out, ResolveOutcome::Rejected { .. }), "{status}");
        assert_eq!(
            subjects(&f),
            ["vp.video.duplicate_detected", "vp.video.rejected"]
        );
        let d = data_of(&f, "vp.video.rejected");
        assert_eq!(d["reason"], "ENCODE_FAILED");
        assert_eq!(d["service"], "analyzer");
        assert_eq!(d["path"], format!("duplicates/{NEW_ID}/original.mkv"));
        assert_eq!(f.emit.sent()[1].1.causation_id.as_ref().unwrap(), &env.id);
        assert!(in_duplicates(&f) && !in_work(&f));
        // Redelivery re-sends the same envelope.
        f.decider
            .on_duplicate_resolve(&env, &cmd, &cfg())
            .await
            .unwrap();
        let sent = f.emit.sent();
        assert_eq!(sent.len(), 3);
        assert_eq!(sent[1].1.id, sent[2].1.id);
    }
}

#[tokio::test]
async fn resolve_rejection_skipped_when_catalog_not_queued() {
    let f = detected_with_status("STORED").await;
    let (env, cmd) = resolve_cmd("not_duplicate", "01JD7W3K5Q8Z9X2M4N6P8R0T3X");
    let out = f.decider.on_duplicate_resolve(&env, &cmd, &cfg()).await;
    assert!(matches!(out, Err(DecideError::Permanent(_))), "{out:?}");
    assert_eq!(subjects(&f), ["vp.video.duplicate_detected"]);
}

#[tokio::test]
async fn resolve_unknown_video_sends_video_rejected() {
    let q = MockQueryClient::new()
        .with_response::<CatalogVideoGetRequestV1>(rejected_response("ENCODE_QUEUED"));
    let f = fixture_with(Some(probe_json(1920, 1080)), true, q);
    // No marker: the video is unknown to the analyzer.
    fs::remove_dir_all(f.dir.path().join(format!("work/{NEW_ID}"))).unwrap();
    let (env, cmd) = resolve_cmd("replace", OLD_ID);
    let out = f
        .decider
        .on_duplicate_resolve(&env, &cmd, &cfg())
        .await
        .unwrap();
    assert!(matches!(out, ResolveOutcome::Rejected { .. }));
    assert_eq!(
        data_of(&f, "vp.video.rejected")["path"],
        format!("work/{NEW_ID}")
    );
}

#[tokio::test]
async fn already_resolved_sends_nothing() {
    let f = detected_with_status("ENCODE_QUEUED").await;
    let (_, first) = resolve(&f, "replace").await;
    first.unwrap();
    let before = f.emit.sent().len();
    let (_, other) = resolve(&f, "not_duplicate").await;
    assert_eq!(other.unwrap(), ResolveOutcome::AlreadyResolved);
    assert_eq!(f.emit.sent().len(), before);
    assert!(!subjects(&f).contains(&"vp.video.rejected".to_owned()));
}

#[tokio::test]
async fn discard_failure_sends_nothing() {
    let f = detected_with_status("DUPLICATE").await;
    let (env, cmd) = resolve_cmd("discard", "01JD7W3K5Q8Z9X2M4N6P8R0T3X");
    let out = f.decider.on_duplicate_resolve(&env, &cmd, &cfg()).await;
    assert!(matches!(out, Err(DecideError::Permanent(_))), "{out:?}");
    assert_eq!(subjects(&f), ["vp.video.duplicate_detected"]);
}

// ---------------------------------------------------------------- library retries (#338)

const LIB_PATH: &str = "library/jkl/Lena Muster/Sommerlied.mp4";
const STORED_SHA: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// A video in the library with the given `encode_status` (and projection event ID).
fn library_response(
    encode_status: Option<&str>,
    event_id: Option<&str>,
) -> CatalogVideoGetResponseV1 {
    let mut v = serde_json::to_value(rejected_response("STORED")).unwrap();
    v["stored_path"] = json!(LIB_PATH);
    v["sha256_stored"] = json!(STORED_SHA);
    if let Some(s) = encode_status {
        v["encode_status"] = json!(s);
    }
    if let Some(e) = event_id {
        v["encode_status_event_id"] = json!(e);
    }
    serde_json::from_value(v).unwrap()
}

fn library_fixture(encode_status: Option<&str>, event_id: Option<&str>) -> Fixture {
    let f = fixture_for_response(library_response(encode_status, event_id));
    let file = f.dir.path().join(LIB_PATH);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, b"video").unwrap();
    f
}

#[tokio::test]
async fn retry_of_failed_library_video_schedules_from_library() {
    let f = library_fixture(Some("FAILED"), None);
    let (env, cmd) = retry_cmd("encode", None);
    let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    assert_eq!(
        out,
        RetryOutcome::Requeued {
            video_id: NEW_ID.into(),
            profile: "standard".into()
        }
    );
    assert_eq!(
        subjects(&f),
        ["vp.encode.scheduled", "vp.encode.requested.standard"]
    );
    let scheduled = data_of(&f, "vp.encode.scheduled");
    assert_valid("events", "encode.scheduled", &scheduled);
    assert_eq!(scheduled["reason"], "retry");
    assert_eq!(scheduled["requested_by"], "tester");
    assert_eq!(scheduled["path"], LIB_PATH);
    let req = data_of(&f, "vp.encode.requested.standard");
    assert_valid("commands", "encode.requested", &req);
    assert_eq!(req["path"], LIB_PATH);
    assert_eq!(req["source_sha256"], STORED_SHA);
    assert_eq!(req["original_name"], "new.mkv");
    assert_eq!(req["source_probe"]["height"], 1080);
    let sent = f.emit.sent();
    assert_eq!(sent[0].1.causation_id.as_ref(), Some(&env.id));
    assert_eq!(sent[1].1.causation_id.as_ref(), Some(&sent[0].1.id));
    let m = marker_in(&f, "work");
    assert_eq!(m.retries.len(), 1);
    assert_eq!(
        m.last_event_id.as_deref(),
        Some(sent[1].1.id.to_string().as_str())
    );
    assert_eq!(
        m.last_scheduled_event_id.as_deref(),
        Some(sent[0].1.id.to_string().as_str())
    );
}

#[tokio::test]
async fn retry_with_profile_for_library_video() {
    let f = library_fixture(Some("FAILED"), None);
    let (env, cmd) = retry_cmd("encode", Some("archive"));
    let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    assert!(matches!(out, RetryOutcome::Requeued { ref profile, .. } if profile == "archive"));
    assert_eq!(
        subjects(&f),
        ["vp.encode.scheduled", "vp.encode.requested.archive"]
    );
    assert_eq!(data_of(&f, "vp.encode.scheduled")["profile"], "archive");
}

#[tokio::test]
async fn retry_with_unknown_profile_for_library_video_sends_encode_failed() {
    let f = library_fixture(Some("FAILED"), None);
    let (env, cmd) = retry_cmd("encode", Some("nope"));
    let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    assert!(matches!(out, RetryOutcome::Failed { .. }), "{out:?}");
    assert_eq!(subjects(&f), ["vp.encode.failed"]);
    let d = data_of(&f, "vp.encode.failed");
    assert_valid("events", "encode.failed", &d);
    assert_eq!(d["will_retry"], false);
    assert_eq!(d["error"], "RETRY_REJECTED");
    assert_eq!(d["profile"], "standard");
    assert!(d["detail"].as_str().unwrap().contains("nope"));
}

#[tokio::test]
async fn retry_queued_with_own_command_id() {
    let (env, cmd) = retry_cmd("encode", None);
    let own = env.id.to_string();
    let f = library_fixture(Some("QUEUED"), Some(&own));
    let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    assert!(matches!(out, RetryOutcome::Requeued { .. }), "{out:?}");
    assert_eq!(
        subjects(&f),
        ["vp.encode.scheduled", "vp.encode.requested.standard"]
    );
}

#[tokio::test]
async fn orphaned_retry_of_encoding_library_video() {
    for status in ["ENCODING", "QUEUED"] {
        let f = library_fixture(Some(status), None);
        let (env, cmd) = orphaned_cmd("watchdog");
        let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
        assert!(
            matches!(out, RetryOutcome::Requeued { .. }),
            "{status}: {out:?}"
        );
        assert_eq!(
            subjects(&f),
            ["vp.encode.scheduled", "vp.encode.requested.standard"]
        );
        assert!(marker_in(&f, "work").retries[0].automatic);
    }
}

#[tokio::test]
async fn library_video_without_retryable_state_is_not_applicable() {
    let foreign = "01JZ0000000000000000000000";
    for (status, event_id) in [
        (None, None),
        (Some("NONE"), None),
        (Some("ENCODING"), None),
        (Some("ENCODING"), Some(foreign)),
        (Some("QUEUED"), Some(foreign)),
        (Some("QUEUED"), None),
        (Some("DONE"), None),
        (Some("EXCLUDED"), None),
        (Some("SKIPPED"), None),
    ] {
        let f = library_fixture(status, event_id);
        let (env, cmd) = retry_cmd("encode", None);
        let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
        assert_eq!(
            out,
            RetryOutcome::NotApplicable {
                video_id: NEW_ID.into()
            },
            "{status:?} {event_id:?}"
        );
        assert!(f.emit.sent().is_empty());
    }
}

#[tokio::test]
async fn automatic_retries_exhausted_send_encode_failed_not_video_rejected() {
    let f = library_fixture(Some("ENCODING"), None);
    for _ in 0..2 {
        let (env, cmd) = orphaned_cmd("watchdog");
        let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
        assert!(matches!(out, RetryOutcome::Requeued { .. }), "{out:?}");
    }
    let (env, cmd) = orphaned_cmd("watchdog");
    let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    assert!(matches!(out, RetryOutcome::Failed { .. }), "{out:?}");
    let d = data_of(&f, "vp.encode.failed");
    assert_valid("events", "encode.failed", &d);
    assert_eq!(d["will_retry"], false);
    assert_eq!(d["error"], "AUTO_RETRIES_EXHAUSTED");
    assert_eq!(d["attempt"], 3);
    assert!(d["detail"].as_str().unwrap().contains("verwaist"));
    assert!(!subjects(&f).contains(&"vp.video.rejected".to_owned()));
    assert_eq!(marker_in(&f, "work").retries.len(), 2);
    // Redelivery of the give-up re-sends the same envelope.
    f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    let failed: Vec<_> = f
        .emit
        .sent()
        .into_iter()
        .filter(|(s, _)| s == "vp.encode.failed")
        .collect();
    assert_eq!(failed.len(), 2);
    assert_eq!(failed[0].1.id, failed[1].1.id);
    assert_eq!(marker_in(&f, "work").retry_rejections.len(), 1);
    assert_eq!(f.queries.calls("vp.catalog.video.get"), 3);
}

#[tokio::test]
async fn manual_retry_resets_budget_for_library_video() {
    let f = library_fixture(Some("ENCODING"), None);
    for _ in 0..3 {
        let (env, cmd) = orphaned_cmd("watchdog");
        f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    }
    let (env, cmd) = orphaned_cmd("tester");
    let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    assert!(matches!(out, RetryOutcome::Requeued { .. }), "{out:?}");
    assert!(!marker_in(&f, "work").retries.last().unwrap().automatic);
    for _ in 0..2 {
        let (env, cmd) = orphaned_cmd("watchdog");
        let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
        assert!(matches!(out, RetryOutcome::Requeued { .. }), "{out:?}");
    }
    let (env, cmd) = orphaned_cmd("watchdog");
    let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    assert!(matches!(out, RetryOutcome::Failed { .. }), "{out:?}");
}

#[tokio::test]
async fn library_retry_with_missing_file_sends_encode_failed() {
    let f = library_fixture(Some("FAILED"), None);
    fs::remove_file(f.dir.path().join(LIB_PATH)).unwrap();
    let (env, cmd) = retry_cmd("encode", None);
    let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    assert!(matches!(out, RetryOutcome::Failed { .. }), "{out:?}");
    assert_eq!(subjects(&f), ["vp.encode.failed"]);
    assert_eq!(data_of(&f, "vp.encode.failed")["error"], "RETRY_REJECTED");
}

#[tokio::test]
async fn library_retry_without_marker_or_path_sends_encode_failed() {
    let f = library_fixture(Some("FAILED"), None);
    fs::remove_file(f.dir.path().join(format!("work/{NEW_ID}/ingest.json"))).unwrap();
    let (env, cmd) = retry_cmd("encode", None);
    let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    assert!(matches!(out, RetryOutcome::Failed { .. }), "{out:?}");
    assert_eq!(subjects(&f), ["vp.encode.failed"]);

    let mut resp = serde_json::to_value(library_response(Some("FAILED"), None)).unwrap();
    resp.as_object_mut().unwrap().remove("stored_path");
    let f = fixture_for_response(serde_json::from_value(resp).unwrap());
    let (env, cmd) = retry_cmd("encode", None);
    let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    assert!(matches!(out, RetryOutcome::Failed { .. }), "{out:?}");
    assert_eq!(subjects(&f), ["vp.encode.failed"]);
}

#[tokio::test]
async fn library_retry_redelivery_resends_same_event_ids() {
    let f = library_fixture(Some("FAILED"), None);
    let (env, cmd) = retry_cmd("encode", None);
    f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    assert!(matches!(out, RetryOutcome::Requeued { .. }));
    let sent = f.emit.sent();
    assert_eq!(sent.len(), 4);
    assert_eq!(sent[0].1.id, sent[2].1.id);
    assert_eq!(sent[1].1.id, sent[3].1.id);
    assert_eq!(marker_in(&f, "work").retries.len(), 1);
    assert_eq!(f.queries.calls("vp.catalog.video.get"), 1);
}

#[tokio::test]
async fn library_retry_failure_redelivery_sends_same_event_id() {
    let f = library_fixture(Some("FAILED"), None);
    fs::remove_file(f.dir.path().join(LIB_PATH)).unwrap();
    let (env, cmd) = retry_cmd("encode", None);
    f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    let sent = f.emit.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].1.id, sent[1].1.id);
    assert_eq!(f.queries.calls("vp.catalog.video.get"), 1);
}

#[tokio::test]
async fn rejected_video_without_original_still_sends_video_rejected() {
    // The old path: no library file, no original in work/.
    let f = rejected_fixture("REJECTED");
    fs::remove_file(f.dir.path().join(format!("work/{NEW_ID}/original.mkv"))).unwrap();
    let (env, cmd) = retry_cmd("encode", None);
    let out = f.decider.on_job_retry(&env, &cmd, &cfg()).await.unwrap();
    assert!(matches!(out, RetryOutcome::Rejected { .. }), "{out:?}");
    assert_eq!(subjects(&f), ["vp.video.rejected"]);
}
