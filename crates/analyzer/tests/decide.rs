//! Duplikat-Entscheidung ohne NATS: Temp-`/data`, `MemoryEmit`, `MockQueryClient` (#24).

use std::fs;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use vp_analyzer::decide::{DecideConfig, DecideError, DecideOutcome, Decider};
use vp_analyzer::ingest::MemoryEmit;
use vp_analyzer::ingest::marker::{Decision, IngestMarker, Stage};
use vp_common::generated::{
    CatalogVideoGetRequestV1, CatalogVideoGetResponseV1, Envelope, MatchCompletedV1,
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
async fn no_match_emits_unique_and_encode_request() {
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
            profile: "standard".into()
        }
    );
    assert_eq!(
        subjects(&f),
        ["vp.video.unique", "vp.encode.requested.standard"]
    );
    assert_valid("events", "video.unique", &data_of(&f, "vp.video.unique"));
    let enc = data_of(&f, "vp.encode.requested.standard");
    assert_valid("commands", "encode.requested", &enc);
    assert_eq!(enc["path"], format!("work/{NEW_ID}/original.mkv"));
    assert_eq!(enc["inbox_relpath"], "Konzerte/new.mkv");
    assert_eq!(enc["source_probe"]["width"], 1920);
    // Datei bleibt, Catalog wurde nicht gefragt.
    assert!(
        f.dir
            .path()
            .join(format!("work/{NEW_ID}/original.mkv"))
            .exists()
    );
    assert_eq!(f.queries.calls("vp.catalog.video.get"), 0);
    assert_eq!(marker_in(&f, "work").stage, Stage::EncodeRequested);
    // Verursacher ist das match.completed.
    let (_, unique) = f.emit.sent().remove(0);
    assert_eq!(unique.causation_id.as_ref(), Some(&env.id));
}

#[tokio::test]
async fn profile_rule_above_2160p_selects_profile() {
    let f = fixture_with(Some(probe_json(7680, 4320)), true, MockQueryClient::new());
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
            profile: "uhd".into()
        }
    );
    assert_eq!(subjects(&f), ["vp.video.unique", "vp.encode.requested.uhd"]);
    assert_eq!(data_of(&f, "vp.video.unique")["encode_profile"], "uhd");
    assert_eq!(data_of(&f, "vp.encode.requested.uhd")["profile"], "uhd");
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
    assert_eq!(
        subjects(&f),
        ["vp.video.unique", "vp.encode.requested.standard"]
    );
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
        Decision::Unique { .. } => panic!("falsche Entscheidung"),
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
    let Some(Decision::Unique { unique, encode, .. }) = marker_in(&f, "work").decision else {
        panic!("keine Unique-Entscheidung gespeichert");
    };
    f.decider
        .on_match_completed(&env, &ev, &cfg())
        .await
        .unwrap();
    let sent = f.emit.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].1.id, unique.id);
    assert_eq!(sent[1].1.id, encode.id);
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
        data_of(&f, "vp.encode.requested.standard")["source_probe"]["height"],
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
