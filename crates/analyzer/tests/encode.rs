//! Encode decision after the sort without NATS: temp `/data`, `MemoryEmit` (#327).

use std::fs;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use vp_analyzer::decide::{DecideConfig, DecideError, Decider};
use vp_analyzer::encode::{EncodeOutcome, Sorted};
use vp_analyzer::ingest::MemoryEmit;
use vp_analyzer::ingest::marker::{
    Decision, EncodeVerdict, IngestMarker, RetryPlan, SelectionOutcome, SelectionRecord, Stage,
};
use vp_common::generated::{Envelope, SortCompletedV1, SortUnorganizedV1, VideoUniqueV1};
use vp_common::nats::{EventContext, MockQueryClient, Source, build_envelope};
use vp_common::paths::StorageRoot;
use vp_common::probe::{ProbeError, ProbeRunner, Prober, RawProbeOutput};

const ID: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";
const SRC_SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const STORED_SHA: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const LIB_PATH: &str = "library/jkl/Lena Muster/Sommerlied.mp4";

/// The analyzer never probes in these tests (the marker holds a probe).
struct NoProbe;

impl ProbeRunner for NoProbe {
    async fn run(&self, _path: &Path) -> Result<RawProbeOutput, ProbeError> {
        Err(ProbeError::NoVideoStream)
    }
}

fn source() -> Source {
    Source::new("analyzer", "test").unwrap()
}

/// 16:9, 25 fps, 0.2 bits/pixel (10.368 Mbit/s at 1080p).
fn probe_json(height: u32, size_bytes: u64, codec: &str) -> Value {
    json!({
        "container": "matroska,webm", "video_codec": codec, "width": height * 16 / 9,
        "height": height, "fps": 25.0, "bit_depth": 8, "hdr": "sdr", "duration_s": 600.0,
        "size_bytes": size_bytes, "bitrate": u64::from(height) * 9600, "audio_streams": [],
        "subtitle_streams": []
    })
}

const GIB: u64 = 1024 * 1024 * 1024;

struct Fixture {
    dir: tempfile::TempDir,
    emit: Arc<MemoryEmit>,
    decider: Decider<Arc<MemoryEmit>, MockQueryClient, NoProbe>,
}

fn fixture_with(stage: Stage) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work").join(ID);
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(dir.path().join("library")).unwrap();
    let marker: IngestMarker = serde_json::from_value(json!({
        "video_id": ID, "original_name": "new.mkv", "original_ext": "mkv",
        "inbox_relpath": "Konzerte/new.mkv", "origin": "manual", "origin_ref": null,
        "source_event_id": null, "source_path": "inbox/new.mkv", "stage": stage,
        "pending": null, "reject": null, "sha256": SRC_SHA,
        "probe": probe_json(1080, 2 * GIB, "h264"), "size_bytes": 5, "duration_s": 600.0,
        "last_event_id": null
    }))
    .unwrap();
    marker.save(&work).unwrap();
    let emit = Arc::new(MemoryEmit::new());
    let decider = Decider::new(
        StorageRoot::new(dir.path()).unwrap(),
        emit.clone(),
        MockQueryClient::new(),
        Prober::new(NoProbe),
        source(),
    );
    Fixture { dir, emit, decider }
}

fn fixture() -> Fixture {
    fixture_with(Stage::SortRequested)
}

fn cfg() -> DecideConfig {
    DecideConfig {
        rules: serde_json::from_value(json!([
            { "when": { "min_height": 2161 }, "profile": "uhd" }
        ]))
        .unwrap(),
        default_profile: "standard".into(),
        profiles: vec!["standard".into(), "uhd".into()],
        max_auto_retries: 2,
        ..Default::default()
    }
}

fn cfg_with_policy(policy: Value) -> DecideConfig {
    DecideConfig {
        encode_policy: serde_json::from_value(policy).unwrap(),
        ..cfg()
    }
}

fn sort_completed(result: Option<Value>, sha: Option<&str>) -> (Envelope, SortCompletedV1) {
    let mut v = json!({
        "video_id": ID, "artist": "Lena Muster", "title": "Sommerlied", "rule": "separator",
        "path": LIB_PATH, "remuxed": false
    });
    if let Some(r) = result {
        v["result"] = r;
    }
    if let Some(s) = sha {
        v["sha256"] = json!(s);
    }
    let ev: SortCompletedV1 = serde_json::from_value(v).unwrap();
    let env = build_envelope(&ev, &source(), &EventContext::for_video(&ev.video_id)).unwrap();
    (env, ev)
}

fn completed() -> (Envelope, SortCompletedV1) {
    sort_completed(Some(probe_json(1080, 2 * GIB, "h264")), Some(STORED_SHA))
}

fn marker(f: &Fixture) -> IngestMarker {
    IngestMarker::load(&f.dir.path().join("work").join(ID)).unwrap()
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

#[tokio::test]
async fn rules_met_schedule_and_request_encode_from_the_library_file() {
    let f = fixture();
    let (env, ev) = completed();
    let out = f
        .decider
        .on_sorted(&env, &Sorted::from(&ev), &cfg())
        .await
        .unwrap();
    assert_eq!(
        out,
        EncodeOutcome::Scheduled {
            video_id: ID.into(),
            profile: "standard".into()
        }
    );
    assert_eq!(
        subjects(&f),
        ["vp.encode.scheduled", "vp.encode.requested.standard"]
    );
    let scheduled = data_of(&f, "vp.encode.scheduled");
    assert_valid("events", "encode.scheduled", &scheduled);
    assert_eq!(scheduled["reason"], "rule");
    assert_eq!(scheduled["path"], LIB_PATH);
    assert!(scheduled.get("requested_by").is_none());
    let req = data_of(&f, "vp.encode.requested.standard");
    assert_valid("commands", "encode.requested", &req);
    assert_eq!(req["path"], LIB_PATH);
    assert_eq!(req["source_sha256"], STORED_SHA);
    assert_eq!(req["original_name"], "new.mkv");
    assert_eq!(req["inbox_relpath"], "Konzerte/new.mkv");
    assert_eq!(req["source_probe"]["height"], 1080);
    assert!(req.get("replaces_video_id").is_none());
    // Causation: sort.completed -> scheduled -> requested.
    let sent = f.emit.sent();
    assert_eq!(sent[0].1.causation_id.as_ref(), Some(&env.id));
    assert_eq!(sent[1].1.causation_id.as_ref(), Some(&sent[0].1.id));
    let m = marker(&f);
    assert_eq!(
        m.last_event_id.as_deref(),
        Some(sent[1].1.id.to_string().as_str())
    );
    assert!(matches!(
        m.encode_decision.unwrap().verdict,
        EncodeVerdict::Scheduled { .. }
    ));
    // The work folder and the marker stay.
    assert_eq!(m.stage, Stage::SortRequested);
}

#[tokio::test]
async fn sort_unorganized_is_handled_like_sort_completed() {
    let f = fixture();
    let ev: SortUnorganizedV1 = serde_json::from_value(json!({
        "video_id": ID, "title": "Sommerlied", "path": "library/_Unsortiert/Sommerlied.mp4",
        "sha256": STORED_SHA, "result": probe_json(1080, 2 * GIB, "h264")
    }))
    .unwrap();
    let env = build_envelope(&ev, &source(), &EventContext::for_video(&ev.video_id)).unwrap();
    let out = f
        .decider
        .on_sorted(&env, &Sorted::from(&ev), &cfg())
        .await
        .unwrap();
    assert!(matches!(out, EncodeOutcome::Scheduled { .. }), "{out:?}");
    assert_eq!(
        data_of(&f, "vp.encode.requested.standard")["path"],
        "library/_Unsortiert/Sommerlied.mp4"
    );
}

#[tokio::test]
async fn profile_rule_uses_the_probe_of_the_stored_file() {
    let f = fixture();
    let (env, ev) = sort_completed(Some(probe_json(4320, 2 * GIB, "h264")), Some(STORED_SHA));
    let out = f
        .decider
        .on_sorted(&env, &Sorted::from(&ev), &cfg())
        .await
        .unwrap();
    assert_eq!(
        out,
        EncodeOutcome::Scheduled {
            video_id: ID.into(),
            profile: "uhd".into()
        }
    );
    assert_eq!(subjects(&f)[1], "vp.encode.requested.uhd");
}

#[tokio::test]
async fn missing_result_falls_back_to_the_ingest_probe() {
    let f = fixture();
    let (env, ev) = sort_completed(None, Some(STORED_SHA));
    let out = f
        .decider
        .on_sorted(&env, &Sorted::from(&ev), &cfg())
        .await
        .unwrap();
    assert!(matches!(out, EncodeOutcome::Scheduled { .. }), "{out:?}");
    assert_eq!(
        data_of(&f, "vp.encode.requested.standard")["source_probe"]["height"],
        1080
    );
}

#[tokio::test]
async fn rules_not_met_send_nothing_and_remember_the_decision() {
    let cases = [
        (
            sort_completed(Some(probe_json(1080, GIB / 2, "h264")), Some(STORED_SHA)),
            cfg(),
        ),
        (
            sort_completed(Some(probe_json(1080, 2 * GIB, "av1")), Some(STORED_SHA)),
            cfg(),
        ),
        (completed(), cfg_with_policy(json!({ "mode": "off" }))),
        (
            completed(),
            cfg_with_policy(json!({ "min_bits_per_pixel": 0.5 })),
        ),
    ];
    for ((env, ev), cfg) in cases {
        let f = fixture();
        let out = f
            .decider
            .on_sorted(&env, &Sorted::from(&ev), &cfg)
            .await
            .unwrap();
        assert!(matches!(out, EncodeOutcome::NotScheduled { .. }), "{out:?}");
        assert!(f.emit.sent().is_empty());
        let m = marker(&f);
        assert!(matches!(
            m.encode_decision.unwrap().verdict,
            EncodeVerdict::NotScheduled { .. }
        ));
        assert!(m.last_event_id.is_none());
    }
}

#[tokio::test]
async fn sort_without_sha256_is_legacy_and_changes_nothing() {
    let f = fixture();
    let (env, ev) = sort_completed(None, None);
    let out = f
        .decider
        .on_sorted(&env, &Sorted::from(&ev), &cfg())
        .await
        .unwrap();
    assert_eq!(
        out,
        EncodeOutcome::Legacy {
            video_id: ID.into()
        }
    );
    assert!(f.emit.sent().is_empty());
    assert!(marker(&f).encode_decision.is_none());
}

#[tokio::test]
async fn marker_from_before_v07_is_legacy() {
    let f = fixture_with(Stage::EncodeRequested);
    let work = f.dir.path().join("work").join(ID);
    let mut m = marker(&f);
    let unique: Envelope = {
        let p = VideoUniqueV1 {
            video_id: serde_json::from_value(json!(ID)).unwrap(),
            encode_profile: None,
        };
        build_envelope(&p, &source(), &EventContext::for_video(&p.video_id)).unwrap()
    };
    m.decision = Some(Decision::Unique {
        profile: "standard".into(),
        unique: Box::new(unique.clone()),
        encode: Box::new(unique),
    });
    m.save(&work).unwrap();
    let (env, ev) = completed();
    let out = f
        .decider
        .on_sorted(&env, &Sorted::from(&ev), &cfg())
        .await
        .unwrap();
    assert_eq!(
        out,
        EncodeOutcome::Legacy {
            video_id: ID.into()
        }
    );
    assert!(f.emit.sent().is_empty());
}

#[tokio::test]
async fn redelivery_resends_the_same_event_ids() {
    let f = fixture();
    let (env, ev) = completed();
    f.decider
        .on_sorted(&env, &Sorted::from(&ev), &cfg())
        .await
        .unwrap();
    let first: Vec<_> = f.emit.sent().into_iter().map(|(_, e)| e.id).collect();
    let again = f
        .decider
        .on_sorted(&env, &Sorted::from(&ev), &cfg())
        .await
        .unwrap();
    assert!(matches!(again, EncodeOutcome::Scheduled { .. }));
    let all: Vec<_> = f.emit.sent().into_iter().map(|(_, e)| e.id).collect();
    assert_eq!(all.len(), 4);
    assert_eq!(all[2..], first[..]);
}

#[tokio::test]
async fn later_sort_event_does_not_create_a_second_job() {
    let f = fixture();
    let (env, ev) = completed();
    f.decider
        .on_sorted(&env, &Sorted::from(&ev), &cfg())
        .await
        .unwrap();
    // E.g. a manual assignment (`sort.assign`) completes the sort again.
    let (env2, ev2) = completed();
    assert_ne!(env.id, env2.id);
    let out = f
        .decider
        .on_sorted(&env2, &Sorted::from(&ev2), &cfg())
        .await
        .unwrap();
    assert_eq!(
        out,
        EncodeOutcome::AlreadyDecided {
            video_id: ID.into()
        }
    );
    assert_eq!(f.emit.sent().len(), 2);
}

#[tokio::test]
async fn later_sort_event_after_a_negative_decision_stays_negative() {
    let f = fixture();
    let (env, ev) = completed();
    let off = cfg_with_policy(json!({ "mode": "off" }));
    f.decider
        .on_sorted(&env, &Sorted::from(&ev), &off)
        .await
        .unwrap();
    let (env2, ev2) = completed();
    let out = f
        .decider
        .on_sorted(&env2, &Sorted::from(&ev2), &cfg())
        .await
        .unwrap();
    assert!(
        matches!(out, EncodeOutcome::AlreadyDecided { .. }),
        "{out:?}"
    );
    assert!(f.emit.sent().is_empty());
}

#[tokio::test]
async fn crash_after_saving_before_sending_resends_stored_envelopes() {
    let f = fixture();
    let (env, ev) = completed();
    f.emit.fail_next(1);
    let err = f
        .decider
        .on_sorted(&env, &Sorted::from(&ev), &cfg())
        .await
        .unwrap_err();
    assert!(matches!(err, DecideError::Retry(_)), "{err:?}");
    assert!(f.emit.sent().is_empty());
    let Some(EncodeVerdict::Scheduled {
        scheduled, request, ..
    }) = marker(&f).encode_decision.map(|d| d.verdict)
    else {
        panic!("decision not stored");
    };
    f.decider
        .on_sorted(&env, &Sorted::from(&ev), &cfg())
        .await
        .unwrap();
    let sent = f.emit.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].1.id, scheduled.id);
    assert_eq!(sent[1].1.id, request.id);
}

#[tokio::test]
async fn missing_marker_is_permanent() {
    let f = fixture();
    fs::remove_dir_all(f.dir.path().join("work").join(ID)).unwrap();
    let (env, ev) = completed();
    let err = f
        .decider
        .on_sorted(&env, &Sorted::from(&ev), &cfg())
        .await
        .unwrap_err();
    assert!(matches!(err, DecideError::Permanent(_)), "{err:?}");
    assert!(f.emit.sent().is_empty());
}

// ---------------------------------------------------------------- selection (#338)

fn edit_marker(f: &Fixture, edit: impl FnOnce(&mut IngestMarker)) {
    let work = f.dir.path().join("work").join(ID);
    let mut m = IngestMarker::load(&work).unwrap();
    edit(&mut m);
    m.save(&work).unwrap();
}

#[tokio::test]
async fn excluded_video_is_not_scheduled_by_rules() {
    let f = fixture();
    edit_marker(&f, |m| {
        m.encode_excluded = Some("01JD7W3K5Q8Z9X2M4N6P8R0X00".into())
    });
    let (env, ev) = completed();
    let out = f
        .decider
        .on_sorted(&env, &Sorted::from(&ev), &cfg())
        .await
        .unwrap();
    assert!(
        matches!(out, EncodeOutcome::NotScheduled { ref reason, .. } if reason == "excluded by user"),
        "{out:?}"
    );
    assert!(f.emit.sent().is_empty());
    let m = marker(&f);
    assert!(matches!(
        m.encode_decision.unwrap().verdict,
        EncodeVerdict::NotScheduled { .. }
    ));
    assert!(m.last_scheduled_event_id.is_none());
}

#[tokio::test]
async fn manually_queued_video_is_not_scheduled_again_by_rules() {
    let f = fixture();
    edit_marker(&f, |m| {
        let cause = serde_json::from_value::<vp_common::generated::JobRetryV1>(json!({
            "video_id": ID, "stage": "encode", "requested_by": "x"
        }))
        .unwrap();
        let env =
            build_envelope(&cause, &source(), &EventContext::for_video(&cause.video_id)).unwrap();
        m.selections.push(SelectionRecord {
            command_id: "01JD7W3K5Q8Z9X2M4N6P8R0X00".into(),
            action: "queue".into(),
            outcome: SelectionOutcome::Scheduled {
                profile: "standard".into(),
                scheduled: Box::new(env.clone()),
                request: Box::new(env),
            },
        });
    });
    let (env, ev) = completed();
    let out = f
        .decider
        .on_sorted(&env, &Sorted::from(&ev), &cfg())
        .await
        .unwrap();
    assert!(
        matches!(out, EncodeOutcome::NotScheduled { ref reason, .. } if reason == "already queued manually"),
        "{out:?}"
    );
    assert!(f.emit.sent().is_empty());
}

#[tokio::test]
async fn redelivery_after_exclude_sends_nothing() {
    let f = fixture();
    let (env, ev) = completed();
    f.decider
        .on_sorted(&env, &Sorted::from(&ev), &cfg())
        .await
        .unwrap();
    assert_eq!(f.emit.sent().len(), 2);
    edit_marker(&f, |m| {
        m.encode_excluded = Some("01JD7W3K5Q8Z9X2M4N6P8R0X00".into())
    });
    let out = f
        .decider
        .on_sorted(&env, &Sorted::from(&ev), &cfg())
        .await
        .unwrap();
    assert_eq!(
        out,
        EncodeOutcome::Excluded {
            video_id: ID.into()
        }
    );
    assert_eq!(f.emit.sent().len(), 2);
}

#[tokio::test]
async fn rule_decision_records_the_scheduled_event_id() {
    let f = fixture();
    let (env, ev) = completed();
    f.decider
        .on_sorted(&env, &Sorted::from(&ev), &cfg())
        .await
        .unwrap();
    let sent = f.emit.sent();
    assert_eq!(
        marker(&f).last_scheduled_event_id.as_deref(),
        Some(sent[0].1.id.to_string().as_str())
    );
}

/// An old video re-queued by `job.retry` through the sort is decided like a new one.
#[tokio::test]
async fn resorted_legacy_video_gets_an_encode_decision() {
    let f = fixture_with(Stage::EncodeRequested);
    let (env, ev) = completed();
    edit_marker(&f, |m| {
        let unique: Envelope = {
            let p = VideoUniqueV1 {
                video_id: serde_json::from_value(json!(ID)).unwrap(),
                encode_profile: None,
            };
            build_envelope(&p, &source(), &EventContext::for_video(&p.video_id)).unwrap()
        };
        m.decision = Some(Decision::Unique {
            profile: "standard".into(),
            unique: Box::new(unique.clone()),
            encode: Box::new(unique.clone()),
        });
        m.retries.push(RetryPlan {
            command_id: "01JD7W3K5Q8Z9X2M4N6P8R0X00".into(),
            profile: None,
            request: Box::new(unique),
            scheduled: None,
            automatic: false,
        });
    });
    let out = f
        .decider
        .on_sorted(&env, &Sorted::from(&ev), &cfg())
        .await
        .unwrap();
    assert!(matches!(out, EncodeOutcome::Scheduled { .. }), "{out:?}");
    assert_eq!(
        subjects(&f),
        ["vp.encode.scheduled", "vp.encode.requested.standard"]
    );
}
