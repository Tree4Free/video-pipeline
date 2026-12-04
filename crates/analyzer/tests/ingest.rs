//! Ingest-Ablauf ohne NATS: Temp-`/data`, `MemoryEmit`, Mock-`ProbeRunner` (#20).

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::Value;
use sha2::{Digest, Sha256};
use vp_analyzer::ingest::{
    Begun, IngestInput, IngestMarker, IngestOutcome, Ingestor, MemoryEmit, Stage,
};
use vp_analyzer::rejects::RejectRules;
use vp_analyzer::watcher::StableFile;
use vp_common::generated::{Envelope, FileAvailableV1};
use vp_common::nats::{EventContext, Source, build_envelope};
use vp_common::paths::StorageRoot;
use vp_common::probe::{ProbeError, ProbeRunner, Prober, RawProbeOutput};

#[derive(Clone)]
enum Mode {
    Duration(f64),
    NoVideo,
    Broken,
    Spawn,
}

/// Liefert die Modi der Reihe nach; der letzte gilt dauerhaft.
struct MockRunner(Mutex<VecDeque<Mode>>);

impl MockRunner {
    fn new(modes: impl IntoIterator<Item = Mode>) -> Self {
        Self(Mutex::new(modes.into_iter().collect()))
    }
}

impl ProbeRunner for MockRunner {
    async fn run(&self, _path: &Path) -> Result<RawProbeOutput, ProbeError> {
        let mode = {
            let mut q = self.0.lock().unwrap();
            if q.len() > 1 {
                q.pop_front().unwrap()
            } else {
                q.front().cloned().unwrap()
            }
        };
        let ok = |duration: f64, video: bool| {
            RawProbeOutput {
            success: true,
            exit_code: Some(0),
            stdout: serde_json::json!({
                "streams": if video {
                    vec![serde_json::json!({
                        "codec_type": "video", "codec_name": "h264", "width": 1920,
                        "height": 1080, "avg_frame_rate": "25/1", "pix_fmt": "yuv420p"
                    })]
                } else { vec![] },
                "format": { "format_name": "matroska,webm", "duration": duration.to_string(), "size": "11" }
            })
            .to_string()
            .into_bytes(),
            stderr: String::new(),
        }
        };
        match mode {
            Mode::Duration(d) => Ok(ok(d, true)),
            Mode::NoVideo => Ok(ok(60.0, false)),
            Mode::Broken => Ok(RawProbeOutput {
                success: false,
                exit_code: Some(1),
                stdout: vec![],
                stderr: "moov atom not found".into(),
            }),
            Mode::Spawn => Err(ProbeError::Spawn {
                binary: "ffprobe".into(),
                source: std::io::Error::other("fehlt"),
            }),
        }
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    root: StorageRoot,
    emit: Arc<MemoryEmit>,
    ingestor: Ingestor<Arc<MemoryEmit>, MockRunner>,
}

fn source() -> Source {
    Source::new("analyzer", "test").unwrap()
}

fn ingestor(
    root: &StorageRoot,
    emit: Arc<MemoryEmit>,
    modes: impl IntoIterator<Item = Mode>,
) -> Ingestor<Arc<MemoryEmit>, MockRunner> {
    Ingestor::new(
        root.clone(),
        emit,
        Prober::new(MockRunner::new(modes)),
        source(),
        RejectRules::default(),
    )
}

fn fixture(modes: impl IntoIterator<Item = Mode>) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    for d in ["inbox", "work", "rejected"] {
        fs::create_dir(dir.path().join(d)).unwrap();
    }
    let root = StorageRoot::new(dir.path()).unwrap();
    let emit = Arc::new(MemoryEmit::new());
    let ingestor = ingestor(&root, emit.clone(), modes);
    Fixture {
        dir,
        root,
        emit,
        ingestor,
    }
}

const CONTENT: &[u8] = b"hello video";

fn put_inbox(f: &Fixture, name: &str) -> StableFile {
    let path = f.dir.path().join("inbox").join(name);
    fs::write(&path, CONTENT).unwrap();
    StableFile {
        path,
        inbox_relpath: name.to_owned(),
    }
}

fn types(f: &Fixture) -> Vec<String> {
    f.emit
        .sent()
        .iter()
        .map(|(_, e)| e.type_.to_string())
        .collect()
}

fn work_dirs(f: &Fixture) -> Vec<PathBuf> {
    let mut v: Vec<_> = fs::read_dir(f.dir.path().join("work"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    v.sort();
    v
}

fn sha_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn download_event(f: &Fixture, logical: &str) -> (Envelope, FileAvailableV1) {
    fs::write(f.dir.path().join(logical), CONTENT).unwrap();
    let payload: FileAvailableV1 = serde_json::from_value(serde_json::json!({
        "path": logical, "origin": "download", "origin_ref": "https://example.test/v"
    }))
    .unwrap();
    let env = build_envelope(&payload, &source(), &EventContext::origin()).unwrap();
    (env, payload)
}

fn validators() -> (
    jsonschema::Validator,
    impl Fn(&str) -> jsonschema::Validator,
) {
    const BASE: &str = "https://schemas.video-pipeline.invalid/";
    let schemas = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schemas");
    fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                if p.file_name()
                    .is_some_and(|n| n != "examples" && n != "tests")
                {
                    collect(&p, out);
                }
            } else if p.to_string_lossy().ends_with(".schema.json") {
                out.push(p);
            }
        }
    }
    let mk = move |rel: &str| {
        let mut files = Vec::new();
        collect(&schemas, &mut files);
        let mut registry = jsonschema::Registry::new();
        for file in files {
            let r = file
                .strip_prefix(&schemas)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let v: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
            registry = registry.add(format!("{BASE}{r}"), v).unwrap();
        }
        let registry = registry.prepare().unwrap();
        jsonschema::options()
            .with_registry(&registry)
            .build(&serde_json::json!({ "$ref": format!("{BASE}{rel}") }))
            .unwrap()
    };
    (mk("envelope.schema.json"), mk)
}

fn done(o: IngestOutcome) -> String {
    match o {
        IngestOutcome::Done { video_id } => video_id,
        other => panic!("Done erwartet, war {other:?}"),
    }
}

#[tokio::test]
async fn inbox_file_full_flow() {
    let f = fixture([Mode::Duration(60.0)]);
    let file = put_inbox(&f, "Konzerte/a.MKV".rsplit('/').next().unwrap());
    let id = done(f.ingestor.ingest(IngestInput::Inbox(file)).await.unwrap());

    assert_eq!(
        types(&f),
        ["video.ingested", "video.probed", "hash.requested"]
    );
    let sent = f.emit.sent();
    let [(_, ing), (_, probed), (_, hash)] = [&sent[0], &sent[1], &sent[2]];
    for e in [ing, probed, hash] {
        assert_eq!(e.correlation_id.as_ref().unwrap().as_str(), id);
    }
    assert!(ing.causation_id.is_none());
    assert_eq!(probed.causation_id.as_ref(), Some(&ing.id));
    assert_eq!(hash.causation_id.as_ref(), Some(&probed.id));

    let moved = f.dir.path().join(format!("work/{id}/original.mkv"));
    assert_eq!(fs::read(&moved).unwrap(), CONTENT);
    assert!(!f.dir.path().join("inbox/a.MKV").exists());
    assert_eq!(ing.data["sha256"], sha_hex(CONTENT));
    assert_eq!(ing.data["size_bytes"], CONTENT.len());
    assert_eq!(ing.data["origin"], "manual");
    assert_eq!(ing.data["original_name"], "a.MKV");
    assert_eq!(ing.data["inbox_relpath"], "a.MKV");
    assert_eq!(hash.data["sha256"], sha_hex(CONTENT));
    assert_eq!(hash.data["path"], format!("work/{id}/original.mkv"));
    assert_eq!(
        IngestMarker::load(&work_dirs(&f)[0]).unwrap().stage,
        Stage::Done
    );
}

#[tokio::test]
async fn paths_are_logical() {
    let f = fixture([Mode::Duration(60.0)]);
    let file = put_inbox(&f, "a.mp4");
    f.ingestor.ingest(IngestInput::Inbox(file)).await.unwrap();
    let root = f.root.root().to_string_lossy().to_string();
    for (_, e) in f.emit.sent() {
        let text = serde_json::to_string(&e.data).unwrap();
        assert!(!text.contains(&root), "{text}");
        if let Some(p) = e.data.get("path").and_then(Value::as_str) {
            assert!(!p.starts_with('/') && p.starts_with("work/"));
        }
    }
}

#[tokio::test]
async fn sha256_matches() {
    let f = fixture([Mode::Duration(60.0)]);
    let big: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
    let path = f.dir.path().join("inbox/big.mp4");
    fs::write(&path, &big).unwrap();
    let file = StableFile {
        path,
        inbox_relpath: "big.mp4".into(),
    };
    f.ingestor.ingest(IngestInput::Inbox(file)).await.unwrap();
    assert_eq!(f.emit.sent()[0].1.data["sha256"], sha_hex(&big));
}

#[tokio::test]
async fn download_file_flow_with_causation() {
    let f = fixture([Mode::Duration(60.0)]);
    let (env, payload) = download_event(&f, "inbox/dl.mp4");
    let id = done(
        f.ingestor
            .ingest(IngestInput::Available {
                envelope: Box::new(env.clone()),
                payload,
            })
            .await
            .unwrap(),
    );
    let sent = f.emit.sent();
    assert_eq!(sent[0].1.causation_id.as_ref(), Some(&env.id));
    assert_eq!(sent[0].1.data["origin"], "download");
    assert_eq!(sent[0].1.data["origin_ref"], "https://example.test/v");
    assert!(
        sent[0]
            .1
            .data
            .get("inbox_relpath")
            .is_none_or(Value::is_null)
    );
    assert_eq!(sent[0].1.correlation_id.as_ref().unwrap().as_str(), id);
    assert_eq!(sent[1].1.causation_id.as_ref(), Some(&sent[0].1.id));
    assert_eq!(sent[2].1.causation_id.as_ref(), Some(&sent[1].1.id));
}

#[tokio::test]
async fn unsupported_extension_rejected_without_ingested() {
    let f = fixture([Mode::Duration(60.0)]);
    let file = put_inbox(&f, "notes.txt");
    let out = f.ingestor.ingest(IngestInput::Inbox(file)).await.unwrap();
    let IngestOutcome::Rejected { video_id, reason } = out else {
        panic!("{out:?}")
    };
    assert_eq!(reason, "UNSUPPORTED_EXTENSION");
    assert_eq!(types(&f), ["video.rejected"]);
    let e = &f.emit.sent()[0].1;
    assert_eq!(e.data["reason"], "UNSUPPORTED_EXTENSION");
    assert_eq!(e.data["service"], "analyzer");
    assert_eq!(e.data["path"], format!("rejected/{video_id}/original.txt"));
    assert_eq!(
        fs::read(
            f.dir
                .path()
                .join(format!("rejected/{video_id}/original.txt"))
        )
        .unwrap(),
        CONTENT
    );
    assert!(!f.dir.path().join("inbox/notes.txt").exists());
}

async fn rejected_after_ingested(mode: Mode, code: &str) {
    let f = fixture([mode]);
    let file = put_inbox(&f, "a.mp4");
    let out = f.ingestor.ingest(IngestInput::Inbox(file)).await.unwrap();
    let IngestOutcome::Rejected { video_id, reason } = out else {
        panic!("{out:?}")
    };
    assert_eq!(reason, code);
    assert_eq!(types(&f), ["video.ingested", "video.rejected"]);
    let sent = f.emit.sent();
    assert_eq!(sent[1].1.data["reason"], code);
    assert_eq!(sent[1].1.causation_id.as_ref(), Some(&sent[0].1.id));
    assert!(
        f.dir
            .path()
            .join(format!("rejected/{video_id}/original.mp4"))
            .exists()
    );
    assert!(
        !f.dir
            .path()
            .join(format!("work/{video_id}/original.mp4"))
            .exists()
    );
}

#[tokio::test]
async fn too_short_rejected_after_ingested() {
    rejected_after_ingested(Mode::Duration(3.0), "TOO_SHORT").await;
}

#[tokio::test]
async fn no_video_stream_rejected() {
    rejected_after_ingested(Mode::NoVideo, "NO_VIDEO_STREAM").await;
}

#[tokio::test]
async fn probe_failed_rejected() {
    rejected_after_ingested(Mode::Broken, "PROBE_FAILED").await;
}

#[tokio::test]
async fn defer_then_success() {
    let f = fixture([Mode::Spawn, Mode::Duration(60.0)]);
    let file = put_inbox(&f, "a.mp4");
    let out = f.ingestor.ingest(IngestInput::Inbox(file)).await.unwrap();
    let IngestOutcome::Deferred { video_id, .. } = out else {
        panic!("{out:?}")
    };
    assert_eq!(types(&f), ["video.ingested"]);
    assert!(
        f.dir
            .path()
            .join(format!("work/{video_id}/original.mp4"))
            .exists()
    );
    assert_eq!(
        done(f.ingestor.resume_one(&video_id).await.unwrap()),
        video_id
    );
    assert_eq!(
        types(&f),
        ["video.ingested", "video.probed", "hash.requested"]
    );
}

#[tokio::test]
async fn crash_after_move_resumes_once() {
    let f = fixture([Mode::Duration(60.0)]);
    // Absturz nach dem Rename: Marker `Created`, Datei liegt schon in work/.
    let id = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";
    let dir = f.dir.path().join(format!("work/{id}"));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("original.mp4"), CONTENT).unwrap();
    let marker = serde_json::json!({
        "video_id": id, "original_name": "a.mp4", "original_ext": "mp4",
        "inbox_relpath": "a.mp4", "origin": "manual", "origin_ref": null,
        "source_event_id": null, "source_path": "inbox/a.mp4", "stage": "created",
        "pending": null, "reject": null, "sha256": null, "size_bytes": null,
        "duration_s": null, "last_event_id": null
    });
    fs::write(dir.join("ingest.json"), marker.to_string()).unwrap();

    let out = f.ingestor.resume_all().await.unwrap();
    assert_eq!(
        out,
        [IngestOutcome::Done {
            video_id: id.into()
        }]
    );
    assert_eq!(
        types(&f),
        ["video.ingested", "video.probed", "hash.requested"]
    );
    assert_eq!(work_dirs(&f).len(), 1);
    // Zweiter Wiederanlauf ändert nichts.
    assert!(f.ingestor.resume_all().await.unwrap().is_empty());
    assert_eq!(f.emit.sent().len(), 3);
}

#[tokio::test]
async fn crash_with_pending_republishes_same_id() {
    let f = fixture([Mode::Duration(60.0)]);
    let file = put_inbox(&f, "a.mp4");
    f.emit.fail_next(1); // Senden scheitert, `pending` ist bereits gespeichert
    assert!(f.ingestor.ingest(IngestInput::Inbox(file)).await.is_err());
    assert!(f.emit.sent().is_empty());

    let dirs = work_dirs(&f);
    assert_eq!(dirs.len(), 1);
    let marker = IngestMarker::load(&dirs[0]).unwrap();
    let pending_id = marker.pending.as_ref().unwrap().envelope.id.clone();
    assert_eq!(marker.stage, Stage::Moved);

    // „Neustart“: neuer Ingestor über demselben Verzeichnis.
    let again = ingestor(&f.root, f.emit.clone(), [Mode::Duration(60.0)]);
    again.resume_all().await.unwrap();
    let sent = f.emit.sent();
    assert_eq!(sent[0].1.id, pending_id);
    assert_eq!(
        types(&f),
        ["video.ingested", "video.probed", "hash.requested"]
    );
    assert_eq!(work_dirs(&f).len(), 1);
}

#[tokio::test]
async fn duplicate_file_available_single_video() {
    let f = fixture([Mode::Duration(60.0)]);
    let (env, payload) = download_event(&f, "inbox/dl.mp4");
    let input = || IngestInput::Available {
        envelope: Box::new(env.clone()),
        payload: payload.clone(),
    };
    f.ingestor.ingest(input()).await.unwrap();
    f.ingestor.ingest(input()).await.unwrap();
    assert_eq!(work_dirs(&f).len(), 1);
    assert_eq!(f.emit.sent().len(), 3);
}

#[tokio::test]
async fn missing_source_is_ignored() {
    let f = fixture([Mode::Duration(60.0)]);
    let file = StableFile {
        path: f.dir.path().join("inbox/gone.mp4"),
        inbox_relpath: "gone.mp4".into(),
    };
    assert_eq!(
        f.ingestor.ingest(IngestInput::Inbox(file)).await.unwrap(),
        IngestOutcome::Ignored
    );
    assert!(f.emit.sent().is_empty() && work_dirs(&f).is_empty());
}

#[tokio::test]
async fn events_validate_against_schemas() {
    let (envelope_v, mk) = validators();
    for (mode, ext) in [
        (Mode::Duration(60.0), "a.mp4"),
        (Mode::Broken, "b.mp4"),
        (Mode::Duration(60.0), "c.txt"),
    ] {
        let f = fixture([mode]);
        let file = put_inbox(&f, ext);
        f.ingestor.ingest(IngestInput::Inbox(file)).await.unwrap();
        for (_, e) in f.emit.sent() {
            let value = serde_json::to_value(&e).unwrap();
            let errs: Vec<_> = envelope_v
                .iter_errors(&value)
                .map(|x| x.to_string())
                .collect();
            assert!(errs.is_empty(), "{errs:?}");
            let dir = if &**e.type_ == "hash.requested" {
                "commands"
            } else {
                "events"
            };
            let payload_v = mk(&format!("{dir}/{}.v1.schema.json", &**e.type_));
            let errs: Vec<_> = payload_v
                .iter_errors(&value["data"])
                .map(|x| x.to_string())
                .collect();
            assert!(errs.is_empty(), "{}: {errs:?}", &**e.type_);
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn exdev_is_error_not_copy() {
    use std::os::unix::fs::MetadataExt;
    let shm = Path::new("/dev/shm");
    let f = fixture([Mode::Duration(60.0)]);
    if !shm.is_dir()
        || fs::metadata(shm).unwrap().dev() == fs::metadata(f.dir.path()).unwrap().dev()
    {
        eprintln!("kein zweites Dateisystem – übersprungen");
        return;
    }
    let other = tempfile::tempdir_in(shm).unwrap();
    fs::remove_dir(f.dir.path().join("inbox")).unwrap();
    std::os::unix::fs::symlink(other.path(), f.dir.path().join("inbox")).unwrap();
    let src = other.path().join("a.mp4");
    fs::write(&src, CONTENT).unwrap();
    let file = StableFile {
        path: f.dir.path().join("inbox/a.mp4"),
        inbox_relpath: "a.mp4".into(),
    };
    let err = f
        .ingestor
        .ingest(IngestInput::Inbox(file))
        .await
        .unwrap_err();
    assert!(
        matches!(err, vp_analyzer::ingest::IngestError::CrossDevice { .. }),
        "{err}"
    );
    assert_eq!(
        fs::read(&src).unwrap(),
        CONTENT,
        "Quelle bleibt unangetastet"
    );
    assert!(f.emit.sent().is_empty());
}

#[tokio::test]
async fn resume_all_skips_broken_marker() {
    let f = fixture([Mode::Duration(60.0)]);
    let bad = f.dir.path().join("work/01JD7W3K5Q8Z9X2M4N6P8R0T1W");
    fs::create_dir_all(&bad).unwrap();
    // Stufe `moved`, aber die Datei fehlt: Hashing schlägt mit E/A-Fehler fehl.
    let marker = serde_json::json!({
        "video_id": "01JD7W3K5Q8Z9X2M4N6P8R0T1W", "original_name": "x.mp4", "original_ext": "mp4",
        "inbox_relpath": null, "origin": "manual", "origin_ref": null, "source_event_id": null,
        "source_path": "inbox/x.mp4", "stage": "moved", "pending": null, "reject": null,
        "sha256": null, "size_bytes": null, "duration_s": null, "last_event_id": null
    });
    fs::write(bad.join("ingest.json"), marker.to_string()).unwrap();
    let file = put_inbox(&f, "ok.mp4");
    let good = f.ingestor.ingest(IngestInput::Inbox(file)).await.unwrap();
    assert!(matches!(good, IngestOutcome::Done { .. }));
    let again = ingestor(&f.root, f.emit.clone(), [Mode::Duration(60.0)]);
    let out = again.resume_all().await.unwrap();
    assert!(out.is_empty());
}

const NFD_DIR: &str = "Ku\u{308}nstler";
const NFC_DIR: &str = "K\u{fc}nstler";
const NFD_FILE: &str = "Lena Mu\u{308}ller - Lied.mp4";
const NFC_FILE: &str = "Lena M\u{fc}ller - Lied.mp4";

fn put_inbox_nfd(f: &Fixture, dir: &str, name: &str) -> StableFile {
    assert_ne!(vp_common::paths::nfc(name), name, "test name must be NFD");
    assert_ne!(vp_common::paths::nfc(dir), dir, "test dir must be NFD");
    let folder = f.dir.path().join("inbox").join(dir);
    fs::create_dir_all(&folder).unwrap();
    let path = folder.join(name);
    fs::write(&path, CONTENT).unwrap();
    StableFile {
        path,
        inbox_relpath: format!("{dir}/{name}"),
    }
}

/// macOS sends NFD names over SMB; they must be ingested instead of failing with `NotNfc` (#362).
#[cfg(target_os = "linux")]
#[tokio::test]
async fn inbox_file_with_nfd_name_is_ingested() {
    let f = fixture([Mode::Duration(60.0)]);
    let file = put_inbox_nfd(&f, NFD_DIR, NFD_FILE);
    let src = file.path.clone();
    let id = done(f.ingestor.ingest(IngestInput::Inbox(file)).await.unwrap());

    assert_eq!(
        fs::read(f.dir.path().join(format!("work/{id}/original.mp4"))).unwrap(),
        CONTENT
    );
    assert!(!src.exists());
    let sent = f.emit.sent();
    let ing = &sent[0].1;
    assert_eq!(&**ing.type_, "video.ingested");
    assert_eq!(ing.data["original_name"], NFC_FILE);
    assert_eq!(ing.data["inbox_relpath"], format!("{NFC_DIR}/{NFC_FILE}"));

    let (envelope_v, mk) = validators();
    for (_, e) in &sent {
        let value = serde_json::to_value(e).unwrap();
        assert!(envelope_v.is_valid(&value));
    }
    let payload_v = mk("events/video.ingested.v1.schema.json");
    let value = serde_json::to_value(ing).unwrap();
    let errs: Vec<_> = payload_v
        .iter_errors(&value["data"])
        .map(|x| x.to_string())
        .collect();
    assert!(errs.is_empty(), "{errs:?}");
    let marker = IngestMarker::load(&work_dirs(&f)[0]).unwrap();
    assert_eq!(marker.source_path, format!("inbox/{NFC_DIR}/{NFC_FILE}"));
    assert_eq!(
        marker.source_fs_relpath.as_deref(),
        Some(format!("inbox/{NFD_DIR}/{NFD_FILE}").as_str())
    );
}

/// NFD name with a wrong extension: rejected, with the NFC name.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn nfd_file_with_wrong_extension_is_rejected_with_nfc_name() {
    let f = fixture([Mode::Duration(60.0)]);
    let file = put_inbox_nfd(&f, NFD_DIR, "Mu\u{308}ller.txt");
    let out = f.ingestor.ingest(IngestInput::Inbox(file)).await.unwrap();
    assert!(matches!(out, IngestOutcome::Rejected { .. }), "{out:?}");
    let sent = f.emit.sent();
    let rej = &sent.last().unwrap().1;
    assert_eq!(&**rej.type_, "video.rejected");
    assert_eq!(rej.data["original_name"], "M\u{fc}ller.txt");
}

/// A marker written before `source_fs_relpath` existed still resumes (source in the inbox).
#[tokio::test]
async fn old_marker_without_fs_relpath_resumes() {
    let f = fixture([Mode::Duration(60.0)]);
    put_inbox(&f, "a.mp4");
    let id = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";
    let dir = f.dir.path().join(format!("work/{id}"));
    fs::create_dir_all(&dir).unwrap();
    let marker = serde_json::json!({
        "video_id": id, "original_name": "a.mp4", "original_ext": "mp4",
        "inbox_relpath": "a.mp4", "origin": "manual", "origin_ref": null,
        "source_event_id": null, "source_path": "inbox/a.mp4", "stage": "created",
        "pending": null, "reject": null, "sha256": null, "size_bytes": null,
        "duration_s": null, "last_event_id": null
    });
    fs::write(dir.join("ingest.json"), marker.to_string()).unwrap();

    let out = f.ingestor.resume_all().await.unwrap();
    assert_eq!(
        out,
        [IngestOutcome::Done {
            video_id: id.into()
        }]
    );
    assert!(!f.dir.path().join("inbox/a.mp4").exists());
    assert!(dir.join("original.mp4").exists());
}

#[tokio::test]
async fn begin_reuses_created_marker_after_restart() {
    let f = fixture([Mode::Duration(60.0)]);
    let file = put_inbox(&f, "a.mp4");
    let Begun::Started { video_id: id1 } = f
        .ingestor
        .begin(IngestInput::Inbox(file.clone()))
        .await
        .unwrap()
    else {
        panic!("expected a started marker");
    };
    // Restart: a new `Ingestor` on the same root, the file is reported again.
    let again = ingestor(&f.root, f.emit.clone(), [Mode::Duration(60.0)]);
    let Begun::Started { video_id: id2 } = again.begin(IngestInput::Inbox(file)).await.unwrap()
    else {
        panic!("expected a started marker");
    };
    assert_eq!(id1, id2);
    assert_eq!(work_dirs(&f).len(), 1);
}

#[tokio::test]
async fn begin_after_move_creates_new_marker() {
    let f = fixture([Mode::Duration(60.0)]);
    let file = put_inbox(&f, "a.mp4");
    let first = done(
        f.ingestor
            .ingest(IngestInput::Inbox(file.clone()))
            .await
            .unwrap(),
    );
    let file = put_inbox(&f, "a.mp4");
    let second = done(f.ingestor.ingest(IngestInput::Inbox(file)).await.unwrap());
    assert_ne!(first, second);
    assert_eq!(work_dirs(&f).len(), 2);
}

/// `rename` fails with `EPERM`: diagnosed, marker stays `Created`, file stays in the inbox,
/// and the retry afterwards does not create a second marker (#418).
#[tokio::test]
async fn rename_eperm_keeps_marker_created_and_file_in_inbox() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use vp_analyzer::ingest::{FsOps, StdFs};

    struct Flaky(AtomicBool);
    impl FsOps for Flaky {
        fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
            if self.0.load(Ordering::SeqCst) {
                return Err(std::io::Error::from_raw_os_error(1));
            }
            StdFs.rename(from, to)
        }
        fn create_dir_all(&self, p: &Path) -> std::io::Result<()> {
            StdFs.create_dir_all(p)
        }
    }

    let f = fixture([Mode::Duration(60.0)]);
    let flaky = Arc::new(Flaky(AtomicBool::new(true)));
    let ing = ingestor(&f.root, f.emit.clone(), [Mode::Duration(60.0)]).with_fs(flaky.clone());
    let file = put_inbox(&f, "a.mp4");
    let Begun::Started { video_id } = ing.begin(IngestInput::Inbox(file.clone())).await.unwrap()
    else {
        panic!("expected a marker");
    };
    let err = ing.resume_one(&video_id).await.unwrap_err();
    let p = err.permission().expect("permission error");
    assert_eq!(err.kind(), "permission");
    assert!(!err.is_permanent());
    assert_eq!(p.errno, Some(1));
    assert!(p.to.is_some() && p.parent.is_some());
    assert!(file.path.exists(), "file stays in the inbox");
    assert_eq!(work_dirs(&f).len(), 1);

    flaky.0.store(false, Ordering::SeqCst);
    let again = ing.begin(IngestInput::Inbox(file.clone())).await.unwrap();
    assert_eq!(
        again,
        Begun::Started {
            video_id: video_id.clone()
        }
    );
    assert_eq!(done(ing.resume_one(&video_id).await.unwrap()), video_id);
    assert_eq!(work_dirs(&f).len(), 1, "no second marker");
    assert!(!file.path.exists());
}
