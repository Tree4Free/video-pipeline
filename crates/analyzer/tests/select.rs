//! Manual encode selection (`vp.encode.select`) without NATS: temp `/data`, `MemoryEmit`,
//! `MockQueryClient`, a fake ffprobe (#338).

use std::fs;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use vp_analyzer::decide::{DecideConfig, DecideError, Decider};
use vp_analyzer::ingest::MemoryEmit;
use vp_analyzer::ingest::marker::{IngestMarker, SelectionOutcome};
use vp_analyzer::select::SelectOutcome;
use vp_common::generated::{
    CatalogVideoGetRequestV1, CatalogVideoGetResponseV1, EncodeSelectV1, Envelope,
};
use vp_common::nats::{EventContext, MockQueryClient, Source, build_envelope};
use vp_common::paths::StorageRoot;
use vp_common::probe::{ProbeError, ProbeRunner, Prober, RawProbeOutput};

const ID: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";
const SRC_SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const STORED_SHA: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const LIB_PATH: &str = "library/jkl/Lena Muster/Sommerlied.mp4";
const GIB: u64 = 1024 * 1024 * 1024;

/// Fake ffprobe: 1080p or 4320p h264 file of 2 GiB.
struct FakeProbe {
    height: u32,
}

impl ProbeRunner for FakeProbe {
    async fn run(&self, _path: &Path) -> Result<RawProbeOutput, ProbeError> {
        Ok(RawProbeOutput {
            success: true,
            exit_code: Some(0),
            stdout: json!({
                "streams": [{ "codec_type": "video", "codec_name": "h264", "width": self.height * 16 / 9,
                    "height": self.height, "avg_frame_rate": "25/1", "pix_fmt": "yuv420p" }],
                "format": { "format_name": "matroska,webm", "duration": "600", "size": (2 * GIB).to_string(),
                    "bit_rate": (u64::from(self.height) * 9600).to_string() }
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

struct Fixture {
    dir: tempfile::TempDir,
    emit: Arc<MemoryEmit>,
    queries: MockQueryClient,
    decider: Decider<Arc<MemoryEmit>, MockQueryClient, FakeProbe>,
}

/// A video in the library; `status` is the catalog's `encode_status`.
fn response(status: Option<&str>, event_id: Option<&str>) -> CatalogVideoGetResponseV1 {
    let mut v = json!({
        "video_id": ID, "status": "STORED", "original_name": "new.mkv", "origin": "manual",
        "sha256_original": SRC_SHA, "duration_s": 600.0, "source": { "audio_codecs": [] },
        "stored_path": LIB_PATH, "sha256_stored": STORED_SHA
    });
    if let Some(s) = status {
        v["encode_status"] = json!(s);
    }
    if let Some(e) = event_id {
        v["encode_status_event_id"] = json!(e);
    }
    serde_json::from_value(v).unwrap()
}

fn fixture_for(resp: CatalogVideoGetResponseV1, height: u32) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work").join(ID);
    fs::create_dir_all(&work).unwrap();
    let file = dir.path().join(LIB_PATH);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, b"video").unwrap();
    let marker: IngestMarker = serde_json::from_value(json!({
        "video_id": ID, "original_name": "new.mkv", "original_ext": "mkv",
        "inbox_relpath": "Konzerte/new.mkv", "origin": "manual", "origin_ref": null,
        "source_event_id": null, "source_path": "inbox/new.mkv", "stage": "sort_requested",
        "pending": null, "reject": null, "sha256": SRC_SHA, "probe": null, "size_bytes": 5,
        "duration_s": 600.0, "last_event_id": null
    }))
    .unwrap();
    marker.save(&work).unwrap();
    let queries = MockQueryClient::new().with_response::<CatalogVideoGetRequestV1>(resp);
    let emit = Arc::new(MemoryEmit::new());
    let decider = Decider::new(
        StorageRoot::new(dir.path()).unwrap(),
        emit.clone(),
        queries.clone(),
        Prober::new(FakeProbe { height }),
        source(),
    );
    Fixture {
        dir,
        emit,
        queries,
        decider,
    }
}

fn fixture(status: Option<&str>) -> Fixture {
    fixture_for(response(status, None), 1080)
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

fn cmd(action: &str, profile: Option<&str>) -> (Envelope, EncodeSelectV1) {
    let mut v = json!({ "video_id": ID, "action": action, "requested_by": "tester" });
    if let Some(p) = profile {
        v["profile"] = json!(p);
    }
    let cmd: EncodeSelectV1 = serde_json::from_value(v).unwrap();
    let env = build_envelope(&cmd, &source(), &EventContext::for_video(&cmd.video_id)).unwrap();
    (env, cmd)
}

async fn select(
    f: &Fixture,
    action: &str,
    profile: Option<&str>,
) -> (Envelope, Result<SelectOutcome, DecideError>) {
    let (env, c) = cmd(action, profile);
    let out = f.decider.on_encode_select(&env, &c, &cfg()).await;
    (env, out)
}

fn marker(f: &Fixture) -> IngestMarker {
    IngestMarker::load(&f.dir.path().join("work").join(ID)).unwrap()
}

fn edit_marker(f: &Fixture, edit: impl FnOnce(&mut IngestMarker)) {
    let dir = f.dir.path().join("work").join(ID);
    let mut m = IngestMarker::load(&dir).unwrap();
    edit(&mut m);
    m.save(&dir).unwrap();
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
        .unwrap_or_else(|| panic!("{subject} not sent"));
    Value::Object(env.data)
}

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

fn scheduled_pair(f: &Fixture, profile: &str, reason: &str) {
    assert_eq!(
        subjects(f),
        [
            "vp.encode.scheduled".to_owned(),
            format!("vp.encode.requested.{profile}")
        ]
    );
    let scheduled = data_of(f, "vp.encode.scheduled");
    assert_valid("events", "encode.scheduled", &scheduled);
    assert_eq!(scheduled["reason"], reason);
    assert_eq!(scheduled["path"], LIB_PATH);
    assert_eq!(scheduled["profile"], profile);
    let req = data_of(f, &format!("vp.encode.requested.{profile}"));
    assert_valid("commands", "encode.requested", &req);
    assert_eq!(req["path"], LIB_PATH);
    assert_eq!(req["source_sha256"], STORED_SHA);
    assert_eq!(req["original_name"], "new.mkv");
    assert_eq!(req["inbox_relpath"], "Konzerte/new.mkv");
}

// ---------------------------------------------------------------- queue

#[tokio::test]
async fn queue_without_profile_uses_profile_rules_on_library_probe() {
    // The marker has no probe and never probed the library file: the rules see the 4320p probe.
    let f = fixture_for(response(None, None), 4320);
    let (env, out) = select(&f, "queue", None).await;
    assert_eq!(
        out.unwrap(),
        SelectOutcome::Scheduled {
            video_id: ID.into(),
            profile: "uhd".into()
        }
    );
    scheduled_pair(&f, "uhd", "manual");
    assert_eq!(data_of(&f, "vp.encode.scheduled")["requested_by"], "tester");
    let sent = f.emit.sent();
    assert_eq!(sent[0].1.causation_id.as_ref(), Some(&env.id));
    assert_eq!(sent[1].1.causation_id.as_ref(), Some(&sent[0].1.id));
    let m = marker(&f);
    assert_eq!(
        m.last_event_id.as_deref(),
        Some(sent[1].1.id.to_string().as_str())
    );
    assert_eq!(
        m.last_scheduled_event_id.as_deref(),
        Some(sent[0].1.id.to_string().as_str())
    );
    assert_eq!(m.selections.len(), 1);
}

#[tokio::test]
async fn queue_with_profile() {
    let f = fixture(Some("NONE"));
    let (_, out) = select(&f, "queue", Some("archive")).await;
    assert!(
        matches!(out, Ok(SelectOutcome::Scheduled { ref profile, .. }) if profile == "archive")
    );
    scheduled_pair(&f, "archive", "manual");
}

#[tokio::test]
async fn queue_of_done_video_encodes_again() {
    let f = fixture(Some("DONE"));
    let (_, out) = select(&f, "queue", None).await;
    assert!(
        matches!(out, Ok(SelectOutcome::Scheduled { .. })),
        "{out:?}"
    );
    scheduled_pair(&f, "standard", "manual");
}

#[tokio::test]
async fn queue_of_skipped_and_failed_video_schedules() {
    for status in ["SKIPPED", "FAILED"] {
        let f = fixture(Some(status));
        let (_, out) = select(&f, "queue", None).await;
        assert!(
            matches!(out, Ok(SelectOutcome::Scheduled { .. })),
            "{status}: {out:?}"
        );
        scheduled_pair(&f, "standard", "manual");
    }
}

#[tokio::test]
async fn queue_lifts_exclusion() {
    let f = fixture(Some("EXCLUDED"));
    edit_marker(&f, |m| {
        m.encode_excluded = Some("01JD7W3K5Q8Z9X2M4N6P8R0X00".into())
    });
    let (_, out) = select(&f, "queue", None).await;
    assert!(
        matches!(out, Ok(SelectOutcome::Scheduled { .. })),
        "{out:?}"
    );
    scheduled_pair(&f, "standard", "manual");
    assert!(marker(&f).encode_excluded.is_none());
}

#[tokio::test]
async fn queue_of_active_job_sends_nothing() {
    for status in ["QUEUED", "ENCODING"] {
        let f = fixture(Some(status));
        let (_, out) = select(&f, "queue", None).await;
        assert!(
            matches!(out, Ok(SelectOutcome::NotApplicable { .. })),
            "{status}: {out:?}"
        );
        assert!(f.emit.sent().is_empty());
    }
}

#[tokio::test]
async fn queue_before_catalog_caught_up_sends_nothing() {
    // The first queue is sent; the catalog still reports NONE with an older event ID.
    let f = fixture_for(
        response(Some("NONE"), Some("01JD7W3K5Q8Z9X2M4N6P8R0A00")),
        1080,
    );
    let (_, first) = select(&f, "queue", None).await;
    assert!(matches!(first, Ok(SelectOutcome::Scheduled { .. })));
    assert_eq!(f.emit.sent().len(), 2);
    let (_, second) = select(&f, "queue", None).await;
    assert!(
        matches!(second, Ok(SelectOutcome::NotApplicable { .. })),
        "{second:?}"
    );
    assert_eq!(f.emit.sent().len(), 2);
}

#[tokio::test]
async fn queue_with_unknown_profile_sends_encode_failed() {
    let f = fixture(None);
    let (env, out) = select(&f, "queue", Some("nope")).await;
    assert!(matches!(out, Ok(SelectOutcome::Failed { .. })), "{out:?}");
    assert_eq!(subjects(&f), ["vp.encode.failed"]);
    let d = data_of(&f, "vp.encode.failed");
    assert_valid("events", "encode.failed", &d);
    assert_eq!(d["will_retry"], false);
    assert_eq!(d["error"], "SELECT_REJECTED");
    assert_eq!(d["profile"], "standard");
    assert!(d["detail"].as_str().unwrap().contains("nope"));
    assert_eq!(f.emit.sent()[0].1.causation_id.as_ref(), Some(&env.id));
    assert!(marker(&f).last_scheduled_event_id.is_none());
}

#[tokio::test]
async fn queue_with_missing_library_file_sends_encode_failed() {
    let f = fixture(None);
    fs::remove_file(f.dir.path().join(LIB_PATH)).unwrap();
    let (_, out) = select(&f, "queue", None).await;
    assert!(matches!(out, Ok(SelectOutcome::Failed { .. })), "{out:?}");
    assert_eq!(subjects(&f), ["vp.encode.failed"]);
    assert_valid("events", "encode.failed", &data_of(&f, "vp.encode.failed"));
}

#[tokio::test]
async fn queue_without_marker_sends_encode_failed() {
    let f = fixture(None);
    fs::remove_file(f.dir.path().join(format!("work/{ID}/ingest.json"))).unwrap();
    let (_, out) = select(&f, "queue", None).await;
    assert!(matches!(out, Ok(SelectOutcome::Failed { .. })), "{out:?}");
    assert_eq!(subjects(&f), ["vp.encode.failed"]);
}

// ---------------------------------------------------------------- exclude

#[tokio::test]
async fn exclude_queued_cancels_and_sets_last_event_id() {
    let f = fixture(Some("QUEUED"));
    let (env, out) = select(&f, "exclude", None).await;
    assert_eq!(
        out.unwrap(),
        SelectOutcome::Excluded {
            video_id: ID.into(),
            cancelled: true
        }
    );
    assert_eq!(subjects(&f), ["vp.job.cancel"]);
    let cancel = data_of(&f, "vp.job.cancel");
    assert_valid("commands", "job.cancel", &cancel);
    assert_eq!(cancel["stage"], "encode");
    assert_eq!(cancel["requested_by"], "tester");
    assert_eq!(f.emit.sent()[0].1.causation_id.as_ref(), Some(&env.id));
    let m = marker(&f);
    assert_eq!(m.encode_excluded.as_deref(), Some(env.id.as_str()));
    assert_eq!(m.last_event_id.as_deref(), Some(env.id.as_str()));
}

#[tokio::test]
async fn exclude_encoding_cancels() {
    let f = fixture(Some("ENCODING"));
    let (_, out) = select(&f, "exclude", None).await;
    assert!(matches!(
        out,
        Ok(SelectOutcome::Excluded {
            cancelled: true,
            ..
        })
    ));
    assert_eq!(subjects(&f), ["vp.job.cancel"]);
}

#[tokio::test]
async fn exclude_after_projection_still_cancels() {
    let (env, c) = cmd("exclude", None);
    let own = env.id.to_string();
    let f = fixture_for(response(Some("EXCLUDED"), Some(&own)), 1080);
    // The analyzer built a job before.
    edit_marker(&f, |m| {
        m.last_scheduled_event_id = Some("01JD7W3K5Q8Z9X2M4N6P8R0A00".into());
    });
    let out = f.decider.on_encode_select(&env, &c, &cfg()).await;
    assert!(
        matches!(
            out,
            Ok(SelectOutcome::Excluded {
                cancelled: true,
                ..
            })
        ),
        "{out:?}"
    );
    assert_eq!(subjects(&f), ["vp.job.cancel"]);
}

#[tokio::test]
async fn exclude_after_projection_without_job_sends_nothing() {
    let (env, c) = cmd("exclude", None);
    let own = env.id.to_string();
    let f = fixture_for(response(Some("EXCLUDED"), Some(&own)), 1080);
    let out = f.decider.on_encode_select(&env, &c, &cfg()).await;
    assert!(
        matches!(
            out,
            Ok(SelectOutcome::Excluded {
                cancelled: false,
                ..
            })
        ),
        "{out:?}"
    );
    assert!(f.emit.sent().is_empty());
}

#[tokio::test]
async fn exclude_not_started_sends_nothing() {
    for status in [None, Some("NONE"), Some("SKIPPED"), Some("DONE")] {
        let f = fixture(status);
        let (env, out) = select(&f, "exclude", None).await;
        assert_eq!(
            out.unwrap(),
            SelectOutcome::Excluded {
                video_id: ID.into(),
                cancelled: false
            }
        );
        assert!(f.emit.sent().is_empty());
        let m = marker(&f);
        assert_eq!(m.encode_excluded.as_deref(), Some(env.id.as_str()));
        assert_eq!(m.last_event_id.as_deref(), Some(env.id.as_str()));
    }
}

#[tokio::test]
async fn exclude_without_marker_only_cancels() {
    let f = fixture(Some("QUEUED"));
    fs::remove_file(f.dir.path().join(format!("work/{ID}/ingest.json"))).unwrap();
    let (_, out) = select(&f, "exclude", None).await;
    assert!(matches!(
        out,
        Ok(SelectOutcome::Excluded {
            cancelled: true,
            ..
        })
    ));
    assert_eq!(subjects(&f), ["vp.job.cancel"]);
}

// ---------------------------------------------------------------- include

fn include_cfg(policy: Value) -> DecideConfig {
    DecideConfig {
        encode_policy: serde_json::from_value(policy).unwrap(),
        ..cfg()
    }
}

/// An excluded video whose sort decision (not scheduled) already fell.
fn excluded_fixture() -> Fixture {
    let f = fixture(Some("EXCLUDED"));
    edit_marker(&f, |m| {
        m.encode_excluded = Some("01JD7W3K5Q8Z9X2M4N6P8R0X00".into());
        m.encode_decision = Some(vp_analyzer::ingest::marker::EncodeDecision {
            cause_event_id: "01JD7W3K5Q8Z9X2M4N6P8R0Y00".into(),
            verdict: vp_analyzer::ingest::marker::EncodeVerdict::NotScheduled {
                reason: "excluded by user".into(),
            },
        });
    });
    f
}

#[tokio::test]
async fn include_rule_met_schedules() {
    let f = excluded_fixture();
    let (env, c) = cmd("include", None);
    let out = f
        .decider
        .on_encode_select(&env, &c, &include_cfg(json!({ "min_size_mb": 1 })))
        .await;
    assert_eq!(
        out.unwrap(),
        SelectOutcome::Included {
            video_id: ID.into(),
            scheduled: Some("standard".into())
        }
    );
    scheduled_pair(&f, "standard", "rule");
    assert!(
        data_of(&f, "vp.encode.scheduled")
            .get("requested_by")
            .is_none()
    );
    let m = marker(&f);
    assert!(m.encode_excluded.is_none());
    assert!(m.last_scheduled_event_id.is_some());
}

#[tokio::test]
async fn include_rule_not_met_sends_nothing() {
    let f = excluded_fixture();
    let (env, c) = cmd("include", None);
    let out = f
        .decider
        .on_encode_select(&env, &c, &include_cfg(json!({ "mode": "off" })))
        .await;
    assert_eq!(
        out.unwrap(),
        SelectOutcome::Included {
            video_id: ID.into(),
            scheduled: None
        }
    );
    assert!(f.emit.sent().is_empty());
    assert!(marker(&f).encode_excluded.is_none());
}

#[tokio::test]
async fn include_of_encoded_video_does_not_check_rules() {
    let mut resp = serde_json::to_value(response(Some("NONE"), None)).unwrap();
    resp["encode_profile"] = json!("standard");
    let f = fixture_for(serde_json::from_value(resp).unwrap(), 1080);
    edit_marker(&f, |m| {
        m.encode_excluded = Some("01JD7W3K5Q8Z9X2M4N6P8R0X00".into());
        m.encode_decision = Some(vp_analyzer::ingest::marker::EncodeDecision {
            cause_event_id: "01JD7W3K5Q8Z9X2M4N6P8R0Y00".into(),
            verdict: vp_analyzer::ingest::marker::EncodeVerdict::NotScheduled {
                reason: "x".into(),
            },
        });
    });
    let (env, c) = cmd("include", None);
    let out = f
        .decider
        .on_encode_select(&env, &c, &include_cfg(json!({ "min_size_mb": 1 })))
        .await;
    assert!(
        matches!(
            out,
            Ok(SelectOutcome::Included {
                scheduled: None,
                ..
            })
        ),
        "{out:?}"
    );
    assert!(f.emit.sent().is_empty());
}

#[tokio::test]
async fn include_before_sort_decision_leaves_it_to_on_sorted() {
    let f = fixture(Some("EXCLUDED"));
    edit_marker(&f, |m| {
        m.encode_excluded = Some("01JD7W3K5Q8Z9X2M4N6P8R0X00".into());
    });
    let (env, c) = cmd("include", None);
    let out = f
        .decider
        .on_encode_select(&env, &c, &include_cfg(json!({ "min_size_mb": 1 })))
        .await;
    assert!(
        matches!(
            out,
            Ok(SelectOutcome::Included {
                scheduled: None,
                ..
            })
        ),
        "{out:?}"
    );
    assert!(f.emit.sent().is_empty());
    assert!(marker(&f).encode_excluded.is_none());
}

// ---------------------------------------------------------------- redelivery, other

#[tokio::test]
async fn redelivery_resends_same_event_ids() {
    // queue
    let f = fixture(None);
    let (env, c) = cmd("queue", None);
    f.decider.on_encode_select(&env, &c, &cfg()).await.unwrap();
    f.decider.on_encode_select(&env, &c, &cfg()).await.unwrap();
    let sent = f.emit.sent();
    assert_eq!(sent.len(), 4);
    assert_eq!(sent[0].1.id, sent[2].1.id);
    assert_eq!(sent[1].1.id, sent[3].1.id);
    assert_eq!(marker(&f).selections.len(), 1);
    assert_eq!(f.queries.calls("vp.catalog.video.get"), 1);

    // exclude (with cancel)
    let f = fixture(Some("QUEUED"));
    let (env, c) = cmd("exclude", None);
    f.decider.on_encode_select(&env, &c, &cfg()).await.unwrap();
    let out = f.decider.on_encode_select(&env, &c, &cfg()).await.unwrap();
    assert!(matches!(
        out,
        SelectOutcome::Excluded {
            cancelled: true,
            ..
        }
    ));
    let sent = f.emit.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].1.id, sent[1].1.id);

    // include (with schedule)
    let f = excluded_fixture();
    let (env, c) = cmd("include", None);
    let policy = include_cfg(json!({ "min_size_mb": 1 }));
    f.decider.on_encode_select(&env, &c, &policy).await.unwrap();
    f.decider.on_encode_select(&env, &c, &policy).await.unwrap();
    let sent = f.emit.sent();
    assert_eq!(sent.len(), 4);
    assert_eq!(sent[0].1.id, sent[2].1.id);

    // queue refused
    let f = fixture(None);
    let (env, c) = cmd("queue", Some("nope"));
    f.decider.on_encode_select(&env, &c, &cfg()).await.unwrap();
    f.decider.on_encode_select(&env, &c, &cfg()).await.unwrap();
    let sent = f.emit.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].1.id, sent[1].1.id);
}

#[tokio::test]
async fn redelivery_after_queue_does_not_start_a_second_job() {
    let f = fixture_for(
        response(Some("NONE"), Some("01JD7W3K5Q8Z9X2M4N6P8R0A00")),
        1080,
    );
    let (env, c) = cmd("queue", None);
    f.decider.on_encode_select(&env, &c, &cfg()).await.unwrap();
    // A different command meanwhile: the catalog has not caught up, nothing is built.
    let (env2, c2) = cmd("queue", None);
    f.decider
        .on_encode_select(&env2, &c2, &cfg())
        .await
        .unwrap();
    // Redelivery of the first still re-sends only its own envelopes.
    f.decider.on_encode_select(&env, &c, &cfg()).await.unwrap();
    let ids: std::collections::BTreeSet<_> = f
        .emit
        .sent()
        .iter()
        .map(|(_, e)| e.id.to_string())
        .collect();
    assert_eq!(ids.len(), 2);
    let m = marker(&f);
    assert_eq!(m.selections.len(), 2);
    assert!(matches!(
        m.selections[1].outcome,
        SelectionOutcome::Recorded { .. }
    ));
}

#[tokio::test]
async fn video_not_in_library_is_not_applicable() {
    for status in ["SORT_QUEUED", "REJECTED", "DUPLICATE", "TRASHED"] {
        let mut resp = serde_json::to_value(response(None, None)).unwrap();
        resp["status"] = json!(status);
        let f = fixture_for(serde_json::from_value(resp).unwrap(), 1080);
        for action in ["queue", "exclude", "include"] {
            let (_, out) = select(&f, action, None).await;
            assert!(
                matches!(out, Ok(SelectOutcome::NotApplicable { .. })),
                "{status} {action}: {out:?}"
            );
        }
        assert!(f.emit.sent().is_empty());
        assert!(marker(&f).selections.is_empty());
    }
}

#[tokio::test]
async fn unreachable_catalog_retries() {
    let f = fixture(None);
    let g = Decider::new(
        StorageRoot::new(f.dir.path()).unwrap(),
        f.emit.clone(),
        MockQueryClient::new(),
        Prober::new(FakeProbe { height: 1080 }),
        source(),
    );
    let (env, c) = cmd("queue", None);
    let err = g.on_encode_select(&env, &c, &cfg()).await.unwrap_err();
    assert!(matches!(err, DecideError::Retry(_)));
    assert!(f.emit.sent().is_empty());
}
