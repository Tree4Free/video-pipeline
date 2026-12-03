//! Duplikat-Entscheidung gegen einen echten `nats-server` (JetStream, Request/Reply) (#24).
//! Ohne `nats-server` übersprungen (mit `VP_REQUIRE_NATS_SERVER=1` ein Fehler).
#![cfg(unix)]

#[path = "../../common/tests/support/nats_server.rs"]
mod nats_server;

use std::fs;
use std::path::Path;
use std::time::Duration;

use futures::StreamExt;
use serde_json::{Value, json};
use vp_analyzer::decide::{DecideConfig, DecideOutcome, Decider, RetryOutcome};
use vp_analyzer::encode::{EncodeOutcome, Sorted};
use vp_analyzer::ingest::NatsEmit;
use vp_analyzer::ingest::marker::IngestMarker;
use vp_analyzer::select::SelectOutcome;
use vp_common::generated::{
    CatalogVideoGetResponseV1, DuplicateResolveV1, EncodePolicyConfig, EncodeSelectV1, JobRetryV1,
    MatchCompletedV1, SortCompletedV1,
};
use vp_common::nats::{
    DEFAULT_QUERY_TIMEOUT, EventContext, NatsQueryClient, Publisher, Source, StreamSetup,
    build_envelope, ensure_streams,
};
use vp_common::paths::StorageRoot;
use vp_common::probe::{FfprobeRunner, Prober};

const NEW_ID: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";
const OLD_ID: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T2W";
const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn prepare(root: &Path) {
    let work = root.join("work").join(NEW_ID);
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(root.join("duplicates")).unwrap();
    fs::write(work.join("original.mkv"), b"video").unwrap();
    let marker: IngestMarker = serde_json::from_value(json!({
        "video_id": NEW_ID, "original_name": "new.mkv", "original_ext": "mkv",
        "inbox_relpath": null, "origin": "manual", "origin_ref": null,
        "source_event_id": null, "source_path": "inbox/new.mkv", "stage": "done",
        "pending": null, "reject": null, "sha256": SHA, "size_bytes": 5, "duration_s": 60.0,
        "last_event_id": null,
        "probe": { "container": "matroska,webm", "video_codec": "h264", "width": 1920,
            "height": 1080, "fps": 25.0, "bit_depth": 8, "hdr": "sdr", "duration_s": 60.0,
            "size_bytes": 5, "audio_streams": [], "subtitle_streams": [] }
    }))
    .unwrap();
    marker.save(&work).unwrap();
}

async fn run(
    candidates: Value,
) -> Option<(Vec<(String, Value)>, tempfile::TempDir, DecideOutcome)> {
    let server = nats_server::NatsServer::start()?;
    let dir = tempfile::tempdir().unwrap();
    prepare(dir.path());
    let client = async_nats::connect(server.url()).await.unwrap();
    let js = async_nats::jetstream::new(client.clone());
    ensure_streams(&js, StreamSetup::CreateOrUpdate)
        .await
        .unwrap();

    // Catalog-Attrappe als Responder.
    let mut get = client.subscribe("vp.catalog.video.get").await.unwrap();
    let responder = client.clone();
    tokio::spawn(async move {
        while let Some(msg) = get.next().await {
            let resp: CatalogVideoGetResponseV1 = serde_json::from_value(json!({
                "video_id": OLD_ID, "status": "stored", "original_name": "old.mkv",
                "origin": "manual", "sha256_original": SHA, "duration_s": 60.0,
                "source": { "audio_codecs": [], "width": 1280, "height": 720, "fps": 25.0,
                            "bit_depth": 8, "video_codec": "h264", "bitrate": 2_000_000 }
            }))
            .unwrap();
            if let Some(reply) = msg.reply {
                responder
                    .publish(reply, serde_json::to_vec(&resp).unwrap().into())
                    .await
                    .unwrap();
            }
        }
    });
    let mut sub = client.subscribe("vp.>").await.unwrap();
    client.flush().await.unwrap();

    let source = Source::new("analyzer", "nats-test").unwrap();
    let publisher = Publisher::new(client.clone(), source.clone());
    let decider = Decider::new(
        StorageRoot::new(dir.path()).unwrap(),
        NatsEmit(publisher),
        NatsQueryClient::new(client.clone(), DEFAULT_QUERY_TIMEOUT),
        Prober::new(FfprobeRunner::new()),
        source.clone(),
    );
    let ev: MatchCompletedV1 = serde_json::from_value(json!({
        "video_id": NEW_ID, "sha256": SHA, "candidates": candidates,
        "thresholds": { "distance_tolerance": 31, "quality_tolerance": 50,
            "match_percent_duplicate": 90.0, "match_percent_partial": 90.0,
            "candidate_min_hits": 3 }
    }))
    .unwrap();
    let env = build_envelope(&ev, &source, &EventContext::for_video(&ev.video_id)).unwrap();
    let cfg = DecideConfig {
        default_profile: "standard".into(),
        ..Default::default()
    };
    let outcome = decider.on_match_completed(&env, &ev, &cfg).await.unwrap();
    // Zweites Mal: nichts Neues.
    decider.on_match_completed(&env, &ev, &cfg).await.unwrap();

    let mut seen = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(msg) = sub.next().await {
            if msg.subject.as_str().starts_with("vp.video.")
                || msg.subject.as_str().starts_with("vp.encode.")
                || msg.subject.as_str().starts_with("vp.sort.")
            {
                let v: Value = serde_json::from_slice(&msg.payload).unwrap();
                seen.push((msg.subject.to_string(), v));
            }
        }
    })
    .await;
    Some((seen, dir, outcome))
}

#[tokio::test]
async fn no_match_publishes_unique_and_sort_request() {
    let Some((seen, dir, outcome)) = run(json!([])).await else {
        return; // kein nats-server
    };
    assert!(matches!(outcome, DecideOutcome::Unique { .. }));
    let subjects: Vec<_> = seen.iter().map(|(s, _)| s.as_str()).collect();
    assert_eq!(subjects, ["vp.video.unique", "vp.sort.requested"]);
    assert_eq!(seen[1].1["type"], "sort.requested");
    assert_eq!(seen[1].1["data"]["sha256"], SHA);
    assert!(
        dir.path()
            .join(format!("work/{NEW_ID}/original.mkv"))
            .exists()
    );
}

#[tokio::test]
async fn match_publishes_duplicate_detected_and_moves_file() {
    let Some((seen, dir, outcome)) = run(json!([{
        "video_id": OLD_ID, "match_type": "exact", "query_match_pct": 100.0,
        "target_match_pct": 100.0
    }]))
    .await
    else {
        return;
    };
    assert!(matches!(outcome, DecideOutcome::Duplicate { .. }));
    let subjects: Vec<_> = seen.iter().map(|(s, _)| s.as_str()).collect();
    assert_eq!(subjects, ["vp.video.duplicate_detected"]);
    assert_eq!(seen[0].1["data"]["existing_video_id"], OLD_ID);
    assert!(
        dir.path()
            .join(format!("duplicates/{NEW_ID}/original.mkv"))
            .exists()
    );
}

/// `match.completed` mit Treffer → `duplicate.resolve replace` → `sort.requested` (#123, v0.7).
/// Das Command wird doppelt zugestellt: es darf nur eine Anforderung geben.
#[tokio::test]
async fn resolve_replace_requeues_file_and_publishes_sort_request() {
    let Some(server) = nats_server::NatsServer::start() else {
        return; // kein nats-server
    };
    let dir = tempfile::tempdir().unwrap();
    prepare(dir.path());
    let client = async_nats::connect(server.url()).await.unwrap();
    let js = async_nats::jetstream::new(client.clone());
    ensure_streams(&js, StreamSetup::CreateOrUpdate)
        .await
        .unwrap();

    let mut get = client.subscribe("vp.catalog.video.get").await.unwrap();
    let responder = client.clone();
    tokio::spawn(async move {
        while let Some(msg) = get.next().await {
            let resp: CatalogVideoGetResponseV1 = serde_json::from_value(json!({
                "video_id": OLD_ID, "status": "stored", "original_name": "old.mkv",
                "origin": "manual", "sha256_original": SHA, "duration_s": 60.0,
                "source": { "audio_codecs": [], "width": 1280, "height": 720, "fps": 25.0,
                            "bit_depth": 8, "video_codec": "h264", "bitrate": 2_000_000 }
            }))
            .unwrap();
            if let Some(reply) = msg.reply {
                responder
                    .publish(reply, serde_json::to_vec(&resp).unwrap().into())
                    .await
                    .unwrap();
            }
        }
    });
    let mut sub = client.subscribe("vp.>").await.unwrap();
    client.flush().await.unwrap();

    let source = Source::new("analyzer", "nats-test").unwrap();
    let decider = Decider::new(
        StorageRoot::new(dir.path()).unwrap(),
        NatsEmit(Publisher::new(client.clone(), source.clone())),
        NatsQueryClient::new(client.clone(), DEFAULT_QUERY_TIMEOUT),
        Prober::new(FfprobeRunner::new()),
        source.clone(),
    );
    let ev: MatchCompletedV1 = serde_json::from_value(json!({
        "video_id": NEW_ID, "sha256": SHA,
        "candidates": [{ "video_id": OLD_ID, "match_type": "exact",
            "query_match_pct": 100.0, "target_match_pct": 100.0 }],
        "thresholds": { "distance_tolerance": 31, "quality_tolerance": 50,
            "match_percent_duplicate": 90.0, "match_percent_partial": 90.0,
            "candidate_min_hits": 3 }
    }))
    .unwrap();
    let env = build_envelope(&ev, &source, &EventContext::for_video(&ev.video_id)).unwrap();
    let cfg = DecideConfig {
        default_profile: "standard".into(),
        ..Default::default()
    };
    decider.on_match_completed(&env, &ev, &cfg).await.unwrap();

    let cmd: DuplicateResolveV1 = serde_json::from_value(json!({
        "video_id": NEW_ID, "existing_video_id": OLD_ID, "action": "replace",
        "requested_by": "tester"
    }))
    .unwrap();
    let cmd_env = build_envelope(&cmd, &source, &EventContext::for_video(&cmd.video_id)).unwrap();
    decider
        .on_duplicate_resolve(&cmd_env, &cmd, &cfg)
        .await
        .unwrap();
    decider
        .on_duplicate_resolve(&cmd_env, &cmd, &cfg)
        .await
        .unwrap();

    let mut sort = Vec::new();
    let mut encode_requests = 0;
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(msg) = sub.next().await {
            if msg.subject.as_str() == "vp.sort.requested" {
                let v: Value = serde_json::from_slice(&msg.payload).unwrap();
                sort.push((msg.subject.to_string(), v));
            } else if msg.subject.as_str().starts_with("vp.encode.requested.") {
                encode_requests += 1;
            }
        }
    })
    .await;
    // Die Wiederholung trägt dieselbe Event-ID (JetStream-Dedupe), bleibt also im Stream einmalig.
    assert!(!sort.is_empty());
    assert!(sort.iter().all(|(_, v)| v["id"] == sort[0].1["id"]));
    assert_eq!(sort[0].1["data"]["replaces_video_id"], OLD_ID);
    assert_eq!(encode_requests, 0, "encoding is decided after the sort");
    assert!(
        dir.path()
            .join(format!("work/{NEW_ID}/original.mkv"))
            .exists()
    );
    assert!(!dir.path().join(format!("duplicates/{NEW_ID}")).exists());
}

/// `job.retry(encode)` for an old video the catalog reports as `REJECTED` sorts the original again
/// (sort before encoding, #338).
#[tokio::test]
async fn job_retry_of_rejected_video_publishes_sort_request() {
    let Some(server) = nats_server::NatsServer::start() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    prepare(dir.path());
    let client = async_nats::connect(server.url()).await.unwrap();
    let js = async_nats::jetstream::new(client.clone());
    ensure_streams(&js, StreamSetup::CreateOrUpdate)
        .await
        .unwrap();
    let mut get = client.subscribe("vp.catalog.video.get").await.unwrap();
    let responder = client.clone();
    tokio::spawn(async move {
        while let Some(msg) = get.next().await {
            let resp: CatalogVideoGetResponseV1 = serde_json::from_value(json!({
                "video_id": NEW_ID, "status": "REJECTED", "original_name": "new.mkv",
                "origin": "manual", "sha256_original": SHA, "duration_s": 60.0,
                "source": { "audio_codecs": [], "width": 1920, "height": 1080 }
            }))
            .unwrap();
            if let Some(reply) = msg.reply {
                responder
                    .publish(reply, serde_json::to_vec(&resp).unwrap().into())
                    .await
                    .unwrap();
            }
        }
    });
    let mut sub = client.subscribe("vp.sort.>").await.unwrap();
    client.flush().await.unwrap();

    let source = Source::new("analyzer", "nats-test").unwrap();
    let decider = Decider::new(
        StorageRoot::new(dir.path()).unwrap(),
        NatsEmit(Publisher::new(client.clone(), source.clone())),
        NatsQueryClient::new(client.clone(), DEFAULT_QUERY_TIMEOUT),
        Prober::new(FfprobeRunner::new()),
        source.clone(),
    );
    let cmd: JobRetryV1 = serde_json::from_value(
        json!({ "video_id": NEW_ID, "stage": "encode", "requested_by": "tester" }),
    )
    .unwrap();
    let env = build_envelope(&cmd, &source, &EventContext::for_video(&cmd.video_id)).unwrap();
    let cfg = DecideConfig {
        default_profile: "standard".into(),
        profiles: vec!["standard".into()],
        ..Default::default()
    };
    let out = decider.on_job_retry(&env, &cmd, &cfg).await.unwrap();
    assert!(matches!(out, RetryOutcome::Resorted { .. }));
    let msg = tokio::time::timeout(Duration::from_secs(2), sub.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(msg.subject.as_str(), "vp.sort.requested");
}

/// `encode.select` (`queue`) for a library video publishes `encode.scheduled` and
/// `encode.requested.<profile>` on the server (#338).
#[tokio::test]
async fn encode_select_queue_publishes_scheduled_and_requested() {
    let Some(server) = nats_server::NatsServer::start() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    prepare(dir.path());
    let lib = dir.path().join("library/jkl/Lena Muster");
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::write(lib.join("Sommerlied.mp4"), b"video").unwrap();
    let client = async_nats::connect(server.url()).await.unwrap();
    let js = async_nats::jetstream::new(client.clone());
    ensure_streams(&js, StreamSetup::CreateOrUpdate)
        .await
        .unwrap();
    let mut get = client.subscribe("vp.catalog.video.get").await.unwrap();
    let responder = client.clone();
    tokio::spawn(async move {
        while let Some(msg) = get.next().await {
            let resp: CatalogVideoGetResponseV1 = serde_json::from_value(json!({
                "video_id": NEW_ID, "status": "STORED", "original_name": "new.mkv",
                "origin": "manual", "sha256_original": SHA, "duration_s": 60.0,
                "source": { "audio_codecs": [], "width": 1920, "height": 1080 },
                "stored_path": "library/jkl/Lena Muster/Sommerlied.mp4",
                "sha256_stored": SHA, "encode_status": "NONE"
            }))
            .unwrap();
            if let Some(reply) = msg.reply {
                responder
                    .publish(reply, serde_json::to_vec(&resp).unwrap().into())
                    .await
                    .unwrap();
            }
        }
    });
    let mut sub = client.subscribe("vp.encode.>").await.unwrap();
    client.flush().await.unwrap();

    // The library file is probed with a real ffprobe in production; a stub keeps the test
    // independent of ffmpeg.
    let source = Source::new("analyzer", "nats-test").unwrap();
    let decider = Decider::new(
        StorageRoot::new(dir.path()).unwrap(),
        NatsEmit(Publisher::new(client.clone(), source.clone())),
        NatsQueryClient::new(client.clone(), DEFAULT_QUERY_TIMEOUT),
        Prober::new(StubProbe),
        source.clone(),
    );
    let cmd: EncodeSelectV1 = serde_json::from_value(
        json!({ "video_id": NEW_ID, "action": "queue", "requested_by": "tester" }),
    )
    .unwrap();
    let env = build_envelope(&cmd, &source, &EventContext::for_video(&cmd.video_id)).unwrap();
    let cfg = DecideConfig {
        default_profile: "standard".into(),
        profiles: vec!["standard".into()],
        ..Default::default()
    };
    let out = decider.on_encode_select(&env, &cmd, &cfg).await.unwrap();
    assert!(matches!(out, SelectOutcome::Scheduled { .. }), "{out:?}");
    let mut subjects = Vec::new();
    for _ in 0..2 {
        let msg = tokio::time::timeout(Duration::from_secs(2), sub.next())
            .await
            .unwrap()
            .unwrap();
        subjects.push(msg.subject.to_string());
    }
    assert_eq!(
        subjects,
        ["vp.encode.scheduled", "vp.encode.requested.standard"]
    );
}

/// Fixed ffprobe answer for the library file.
struct StubProbe;

impl vp_common::probe::ProbeRunner for StubProbe {
    async fn run(
        &self,
        _path: &Path,
    ) -> Result<vp_common::probe::RawProbeOutput, vp_common::probe::ProbeError> {
        Ok(vp_common::probe::RawProbeOutput {
            success: true,
            exit_code: Some(0),
            stdout: json!({
                "streams": [{ "codec_type": "video", "codec_name": "h264", "width": 1920,
                    "height": 1080, "avg_frame_rate": "25/1", "pix_fmt": "yuv420p" }],
                "format": { "format_name": "matroska,webm", "duration": "60", "size": "5" }
            })
            .to_string()
            .into_bytes(),
            stderr: String::new(),
        })
    }
}

/// `job.retry(encode)` without the original in `work/` publishes `video.rejected` (#248).
#[tokio::test]
async fn job_retry_without_original_publishes_video_rejected() {
    let Some(server) = nats_server::NatsServer::start() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    prepare(dir.path());
    std::fs::remove_file(dir.path().join(format!("work/{NEW_ID}/original.mkv"))).unwrap();
    let client = async_nats::connect(server.url()).await.unwrap();
    let js = async_nats::jetstream::new(client.clone());
    ensure_streams(&js, StreamSetup::CreateOrUpdate)
        .await
        .unwrap();
    let mut get = client.subscribe("vp.catalog.video.get").await.unwrap();
    let responder = client.clone();
    tokio::spawn(async move {
        while let Some(msg) = get.next().await {
            let resp: CatalogVideoGetResponseV1 = serde_json::from_value(json!({
                "video_id": NEW_ID, "status": "REJECTED", "original_name": "new.mkv",
                "origin": "manual", "sha256_original": SHA, "duration_s": 60.0,
                "source": { "audio_codecs": [], "width": 1920, "height": 1080 }
            }))
            .unwrap();
            if let Some(reply) = msg.reply {
                responder
                    .publish(reply, serde_json::to_vec(&resp).unwrap().into())
                    .await
                    .unwrap();
            }
        }
    });
    let mut sub = client.subscribe("vp.video.rejected").await.unwrap();
    client.flush().await.unwrap();

    let source = Source::new("analyzer", "nats-test").unwrap();
    let decider = Decider::new(
        StorageRoot::new(dir.path()).unwrap(),
        NatsEmit(Publisher::new(client.clone(), source.clone())),
        NatsQueryClient::new(client.clone(), DEFAULT_QUERY_TIMEOUT),
        Prober::new(FfprobeRunner::new()),
        source.clone(),
    );
    let cmd: JobRetryV1 = serde_json::from_value(
        json!({ "video_id": NEW_ID, "stage": "encode", "requested_by": "tester" }),
    )
    .unwrap();
    let env = build_envelope(&cmd, &source, &EventContext::for_video(&cmd.video_id)).unwrap();
    let cfg = DecideConfig {
        default_profile: "standard".into(),
        profiles: vec!["standard".into()],
        ..Default::default()
    };
    let out = decider.on_job_retry(&env, &cmd, &cfg).await.unwrap();
    assert!(matches!(out, RetryOutcome::Rejected { .. }));
    let msg = tokio::time::timeout(Duration::from_secs(2), sub.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(msg.subject.as_str(), "vp.video.rejected");
    let sent: serde_json::Value = serde_json::from_slice(&msg.payload).unwrap();
    assert_eq!(sent["data"]["service"], "analyzer");
    assert_eq!(sent["data"]["reason"], "ENCODE_FAILED");
}

/// `sort.completed` → `encode.scheduled` + `encode.requested.<profil>`; zweite Zustellung und
/// spätere `sort.completed` erzeugen nichts Neues.
#[tokio::test]
async fn sort_completed_publishes_encode_scheduled_and_request_once() {
    let Some(server) = nats_server::NatsServer::start() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    prepare(dir.path());
    let client = async_nats::connect(server.url()).await.unwrap();
    let js = async_nats::jetstream::new(client.clone());
    ensure_streams(&js, StreamSetup::CreateOrUpdate)
        .await
        .unwrap();
    let mut sub = client.subscribe("vp.encode.>").await.unwrap();
    client.flush().await.unwrap();

    let source = Source::new("analyzer", "nats-test").unwrap();
    let decider = Decider::new(
        StorageRoot::new(dir.path()).unwrap(),
        NatsEmit(Publisher::new(client.clone(), source.clone())),
        NatsQueryClient::new(client.clone(), DEFAULT_QUERY_TIMEOUT),
        Prober::new(FfprobeRunner::new()),
        source.clone(),
    );
    let policy: EncodePolicyConfig =
        serde_json::from_value(json!({ "min_size_mb": 0, "min_bits_per_pixel": 0 })).unwrap();
    let cfg = DecideConfig {
        default_profile: "standard".into(),
        encode_policy: policy,
        ..Default::default()
    };
    let stored_sha = "b".repeat(64);
    let completed = || -> SortCompletedV1 {
        serde_json::from_value(json!({
            "video_id": NEW_ID, "artist": "Lena Muster", "title": "Sommerlied",
            "rule": "manual", "path": "library/jkl/Lena Muster/Sommerlied.mp4",
            "sha256": stored_sha, "remuxed": false
        }))
        .unwrap()
    };
    let ev = completed();
    let env = build_envelope(&ev, &source, &EventContext::for_video(&ev.video_id)).unwrap();
    let out = decider
        .on_sorted(&env, &Sorted::from(&ev), &cfg)
        .await
        .unwrap();
    assert!(matches!(out, EncodeOutcome::Scheduled { .. }), "{out:?}");
    // Redelivery and a later sort.completed (manual assignment).
    decider
        .on_sorted(&env, &Sorted::from(&ev), &cfg)
        .await
        .unwrap();
    let ev2 = completed();
    let env2 = build_envelope(&ev2, &source, &EventContext::for_video(&ev2.video_id)).unwrap();
    let out = decider
        .on_sorted(&env2, &Sorted::from(&ev2), &cfg)
        .await
        .unwrap();
    assert!(
        matches!(out, EncodeOutcome::AlreadyDecided { .. }),
        "{out:?}"
    );

    let mut seen = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(msg) = sub.next().await {
            let v: Value = serde_json::from_slice(&msg.payload).unwrap();
            seen.push((msg.subject.to_string(), v));
        }
    })
    .await;
    assert_eq!(seen[0].0, "vp.encode.scheduled");
    assert_eq!(seen[0].1["data"]["reason"], "rule");
    // Re-sent envelopes carry the same event IDs (JetStream dedupe).
    let requested: Vec<_> = seen
        .iter()
        .filter(|(s, _)| s == "vp.encode.requested.standard")
        .collect();
    assert!(!requested.is_empty());
    assert!(
        requested
            .iter()
            .all(|(_, v)| v["id"] == requested[0].1["id"])
    );
    assert_eq!(
        requested[0].1["data"]["path"],
        "library/jkl/Lena Muster/Sommerlied.mp4"
    );
    assert_eq!(requested[0].1["data"]["source_sha256"], stored_sha);
}
