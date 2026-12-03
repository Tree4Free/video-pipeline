use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};
use sha2::{Digest, Sha256 as Hasher};

use vp_common::generated::{
    CatalogVideoGetRequestV1, CatalogVideoGetResponseV1, EncodeRequestedV1,
};
use vp_common::nats::{MockQueryClient, QueryError};
use vp_common::probe::{ProbeError, ProbeRunner, RawProbeOutput, parse_probe_json};

use super::*;
use crate::plan::Step;
use crate::progress::StepProgress;
use crate::verify::DecodeOutput;

const H264_JSON: &str = include_str!("../../../common/tests/fixtures/probe/h264_mp4.json");
const VIDEO_ID: &str = "01HZX3K4M5N6P7Q8R9S0T1V2W3";
const PROFILE: &str = "hevc-x265";
const LIB_PATH: &str = "library/Konzerte/Sommerlied.mp4";
const SOURCE_SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

// ---------------------------------------------------------------- Attrappen

/// Was ein Schritt tut: schreibt die Ausgabedatei (`codec` im Kopf, auf `size` aufgefüllt).
#[derive(Clone)]
enum Act {
    Write { codec: &'static str, size: usize },
    Fail,
    Cancel,
}

struct FakeRunner {
    acts: Mutex<VecDeque<Act>>,
    calls: Mutex<u32>,
}

impl FakeRunner {
    fn new(acts: impl IntoIterator<Item = Act>) -> Self {
        Self {
            acts: Mutex::new(acts.into_iter().collect()),
            calls: Mutex::new(0),
        }
    }
    fn calls(&self) -> u32 {
        *self.calls.lock().unwrap()
    }
}

fn ok_hevc() -> Act {
    Act::Write {
        codec: "hevc",
        size: 100,
    }
}

impl ProcessRunner for FakeRunner {
    async fn run_step<'a>(
        &'a self,
        step: &'a Step,
        on_progress: &'a mut (dyn FnMut(StepProgress) + Send),
        cancel: &'a CancelToken,
    ) -> Result<(), RunError> {
        *self.calls.lock().unwrap() += 1;
        let act = self
            .acts
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(ok_hevc);
        match act {
            Act::Fail => Err(RunError::Failed {
                step: step.label.clone(),
                failures: vec![crate::runner::ProcessFailure {
                    tool: crate::plan::Tool::Ffmpeg,
                    exit_code: Some(1),
                    stderr_tail: "boom".into(),
                }],
            }),
            Act::Cancel => {
                cancel.cancel();
                Err(RunError::Cancelled)
            }
            Act::Write { codec, size } => {
                on_progress(StepProgress {
                    fraction: Some(0.5),
                    ..Default::default()
                });
                let out = step.pipeline.last().unwrap().args.last().unwrap();
                let mut data = codec.as_bytes().to_vec();
                data.resize(size.max(data.len()), b'x');
                std::fs::write(out, data)?;
                Ok(())
            }
        }
    }
}

/// `ffprobe`-Attrappe: der Codec steht am Anfang der Datei (siehe [`Act::Write`]).
#[derive(Clone)]
struct FakeProbe;

impl ProbeRunner for FakeProbe {
    async fn run(&self, path: &Path) -> Result<RawProbeOutput, ProbeError> {
        let head = std::fs::read(path).unwrap_or_default();
        let codec = if head.starts_with(b"hevc") {
            "hevc"
        } else {
            "h264"
        };
        Ok(RawProbeOutput {
            success: true,
            exit_code: Some(0),
            stdout: H264_JSON
                .replace(
                    "\"codec_name\": \"h264\"",
                    &format!("\"codec_name\": \"{codec}\""),
                )
                .into_bytes(),
            stderr: String::new(),
        })
    }
}

struct FakeDecode {
    fail: AtomicBool,
    timeouts: Mutex<Vec<Duration>>,
    delay: Mutex<Duration>,
}

impl DecodeRunner for &FakeDecode {
    async fn decode(&self, _path: &Path) -> Result<DecodeOutput, VerifyError> {
        let ok = !self.fail.load(Ordering::SeqCst);
        let delay = *self.delay.lock().unwrap();
        tokio::time::sleep(delay).await;
        Ok(DecodeOutput {
            exit_code: Some(i32::from(!ok)),
            success: ok,
            stderr: if ok { String::new() } else { "corrupt".into() },
        })
    }
    async fn vmaf(
        &self,
        _o: &Path,
        _r: &Path,
        _s: f64,
        _l: f64,
    ) -> Result<DecodeOutput, VerifyError> {
        Ok(DecodeOutput::default())
    }
}

#[derive(Default)]
struct Collect(Mutex<Vec<JobEvent>>);

impl JobEmitter for Collect {
    async fn emit(&self, ev: JobEvent) -> Result<(), EmitError> {
        self.0.lock().unwrap().push(ev);
        Ok(())
    }
}

impl Collect {
    fn kinds(&self) -> Vec<&'static str> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|e| match e {
                JobEvent::Started(_) => "started",
                JobEvent::Progress(_) => "progress",
                JobEvent::EncodeCompleted(_) => "encode_completed",
                JobEvent::EncodeFailed(_) => "encode_failed",
                JobEvent::VerifyCompleted(_) => "verify_completed",
                JobEvent::VerifyFailed(_) => "verify_failed",
                JobEvent::Skipped(_) => "skipped",
            })
            .collect()
    }
    fn events(&self) -> Vec<JobEvent> {
        self.0.lock().unwrap().clone()
    }
}

// ----------------------------------------------------------------- Aufbau

struct Fixture {
    _dir: tempfile::TempDir,
    storage_dir: PathBuf,
    env: JobEnv,
    original: PathBuf,
    original_hash: String,
    decode: FakeDecode,
}

fn hash_file(p: &Path) -> String {
    format!(
        "{:x?}",
        Hasher::digest(std::fs::read(p).unwrap()).as_slice()
    )
}

fn fixture(config: EncoderConfig) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let storage_dir = dir.path().join("data");
    let original = storage_dir.join(LIB_PATH);
    std::fs::create_dir_all(original.parent().unwrap()).unwrap();
    std::fs::write(&original, vec![b'o'; 1000]).unwrap();
    let env = JobEnv {
        config: Arc::new(config),
        tool_versions: ToolVersions {
            ffmpeg: Some("7.1".into()),
            svtav1: None,
            xav: None,
        },
        storage: StorageRoot::new(&storage_dir).unwrap(),
        workdir_root: dir.path().join("ssd"),
        liveness_interval: Duration::from_secs(30),
        stage_hook: None,
    };
    Fixture {
        original_hash: hash_file(&original),
        _dir: dir,
        storage_dir,
        env,
        original,
        decode: FakeDecode {
            fail: AtomicBool::new(false),
            timeouts: Mutex::new(Vec::new()),
            delay: Mutex::new(Duration::ZERO),
        },
    }
}

fn request(profile: &str) -> EncodeRequestedV1 {
    let source = parse_probe_json(H264_JSON.as_bytes()).unwrap();
    serde_json::from_value(json!({
        "video_id": VIDEO_ID,
        "path": LIB_PATH,
        "source_sha256": SOURCE_SHA,
        "original_name": "Sommerlied.mp4",
        "inbox_relpath": "Konzerte/2024/Sommerlied.mp4",
        "profile": profile,
        "replaces_video_id": "01HZX3K4M5N6P7Q8R9S0T1V2W4",
        "source_probe": source,
    }))
    .unwrap()
}

async fn run(
    fx: &Fixture,
    profile: &str,
    attempt: u32,
    runner: &FakeRunner,
    emitter: &Collect,
    cancel: &CancelToken,
) -> Result<JobOutcome, JobError> {
    run_with(
        fx,
        profile,
        attempt,
        runner,
        emitter,
        cancel,
        MockQueryClient::new(),
        request(profile),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_with(
    fx: &Fixture,
    profile: &str,
    attempt: u32,
    runner: &FakeRunner,
    emitter: &Collect,
    cancel: &CancelToken,
    query: MockQueryClient,
    req: EncodeRequestedV1,
) -> Result<JobOutcome, JobError> {
    let _ = profile;
    // Die Attrappe leiht sich `fx.decode`; Runner wird per Referenz übergeben.
    struct ByRef<'a>(&'a FakeRunner);
    impl ProcessRunner for ByRef<'_> {
        fn run_step<'a>(
            &'a self,
            step: &'a Step,
            on_progress: &'a mut (dyn FnMut(StepProgress) + Send),
            cancel: &'a CancelToken,
        ) -> impl Future<Output = Result<(), RunError>> + Send + 'a {
            self.0.run_step(step, on_progress, cancel)
        }
    }
    let deps = JobDeps {
        runner: ByRef(runner),
        prober: Prober::new(FakeProbe),
        make_decoder: |t: Duration| {
            fx.decode.timeouts.lock().unwrap().push(t);
            &fx.decode
        },
        query,
    };
    run_job(
        JobInput {
            request: req,
            attempt,
        },
        &fx.env,
        &deps,
        emitter,
        cancel,
    )
    .await
}

fn config() -> EncoderConfig {
    EncoderConfig::default()
}

// ------------------------------------------------------------ Schemaprüfung

fn validator(rel: &str) -> jsonschema::Validator {
    const BASE: &str = "https://schemas.video-pipeline.invalid/";
    fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap() {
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
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schemas");
    let mut files = Vec::new();
    collect(&root, &mut files);
    let mut registry = jsonschema::Registry::new();
    for f in files {
        let rel_path = f
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        registry = registry.add(format!("{BASE}{rel_path}"), doc).unwrap();
    }
    let registry = registry.prepare().unwrap();
    jsonschema::options()
        .with_registry(&registry)
        .build(&json!({ "$ref": format!("{BASE}{rel}") }))
        .unwrap()
}

pub(crate) fn assert_schema_valid(ev: &JobEvent) {
    let (name, value) = match ev {
        JobEvent::Started(e) => ("encode.started", serde_json::to_value(e)),
        JobEvent::Progress(e) => ("encode.progress", serde_json::to_value(e)),
        JobEvent::EncodeCompleted(e) => ("encode.completed", serde_json::to_value(e)),
        JobEvent::EncodeFailed(e) => ("encode.failed", serde_json::to_value(e)),
        JobEvent::VerifyCompleted(e) => ("verify.completed", serde_json::to_value(e)),
        JobEvent::VerifyFailed(e) => ("verify.failed", serde_json::to_value(e)),
        JobEvent::Skipped(e) => ("encode.skipped", serde_json::to_value(e)),
    };
    let value = value.unwrap();
    let v = validator(&format!("events/{name}.v1.schema.json"));
    let errors: Vec<String> = v
        .iter_errors(&value)
        .map(|e| format!("{e} at {}", e.instance_path()))
        .collect();
    assert!(errors.is_empty(), "{name}: {errors:#?}\n{value:#}");
}

fn staging_files(fx: &Fixture) -> Vec<String> {
    let dir = fx.storage_dir.join("staging").join(VIDEO_ID);
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn assert_original_untouched(fx: &Fixture) {
    assert_eq!(std::fs::metadata(&fx.original).unwrap().len(), 1000);
    assert_eq!(hash_file(&fx.original), fx.original_hash);
}

// ------------------------------------------------------------------- Tests

#[tokio::test]
async fn happy_path_stages_result_and_emits_events_in_order() {
    let fx = fixture(config());
    let runner = FakeRunner::new([ok_hevc()]);
    let emitter = Collect::default();
    let out = run(&fx, PROFILE, 1, &runner, &emitter, &CancelToken::new())
        .await
        .unwrap();

    assert_eq!(
        out,
        JobOutcome::Completed {
            staging_path: format!("staging/{VIDEO_ID}/out.mp4").parse().unwrap()
        }
    );
    assert_eq!(
        emitter.kinds(),
        [
            "started",
            "progress",
            "encode_completed",
            "verify_completed"
        ]
    );
    assert_eq!(staging_files(&fx), ["out.mp4"], "kein .part übrig");
    for ev in emitter.events() {
        assert_schema_valid(&ev);
    }
    let JobEvent::VerifyCompleted(done) = emitter.events().pop().unwrap() else {
        unreachable!()
    };
    let staged = fx
        .storage_dir
        .join("staging")
        .join(VIDEO_ID)
        .join("out.mp4");
    let digest: String = Hasher::digest(std::fs::read(&staged).unwrap())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(done.sha256.as_str(), digest);
    assert!(!done.remux_only);
    assert_eq!(done.settings.tool_version.as_str(), "7.1");
    assert!(!done.settings.args.is_empty());
    assert!(
        !fx.env.workdir_root.join(VIDEO_ID).exists(),
        "Arbeitsverzeichnis entfernt"
    );
    assert_original_untouched(&fx);
    // Zeitgrenze: Vielfaches der Dauer (2 s · 3 < 60 s) → Sockel.
    assert_eq!(
        *fx.decode.timeouts.lock().unwrap(),
        [Duration::from_secs(60)]
    );
}

#[tokio::test]
async fn metadata_is_passed_through_unchanged() {
    let fx = fixture(config());
    let emitter = Collect::default();
    run(
        &fx,
        PROFILE,
        1,
        &FakeRunner::new([ok_hevc()]),
        &emitter,
        &CancelToken::new(),
    )
    .await
    .unwrap();
    let JobEvent::VerifyCompleted(done) = emitter.events().pop().unwrap() else {
        panic!("kein VerifyCompleted")
    };
    assert_eq!(done.original_name.as_str(), "Sommerlied.mp4");
    assert_eq!(
        done.inbox_relpath.as_deref().map(String::as_str),
        Some("Konzerte/2024/Sommerlied.mp4")
    );
    assert_eq!(done.original_path.as_str(), LIB_PATH);
    assert_eq!(
        done.source_sha256.as_ref().map(|s| s.as_str()),
        Some(SOURCE_SHA)
    );
    assert!(!done.remux_only);
    assert_eq!(
        done.replaces_video_id.map(|v| v.to_string()).as_deref(),
        Some("01HZX3K4M5N6P7Q8R9S0T1V2W4")
    );
}

#[tokio::test]
async fn cancel_leaves_no_result_and_retry_discards_old_workdir() {
    let fx = fixture(config());
    let emitter = Collect::default();
    let cancel = CancelToken::new();
    // Abbruch nach halbem Ergebnis: Altlast im Arbeitsverzeichnis.
    let stale = fx.env.workdir_root.join(VIDEO_ID).join("out.mp4");
    let out = run(
        &fx,
        PROFILE,
        1,
        &FakeRunner::new([Act::Cancel]),
        &emitter,
        &cancel,
    )
    .await
    .unwrap();
    assert_eq!(out, JobOutcome::Cancelled);
    assert_eq!(emitter.kinds(), ["started"]);
    assert!(staging_files(&fx).is_empty());
    std::fs::write(&stale, b"stale").unwrap();

    let emitter = Collect::default();
    let out = run(
        &fx,
        PROFILE,
        2,
        &FakeRunner::new([ok_hevc()]),
        &emitter,
        &CancelToken::new(),
    )
    .await
    .unwrap();
    assert!(matches!(out, JobOutcome::Completed { .. }));
    assert_eq!(emitter.kinds().last(), Some(&"verify_completed"));
    assert_eq!(staging_files(&fx), ["out.mp4"]);
    assert_original_untouched(&fx);
}

#[tokio::test]
async fn unavailable_storage_emits_nothing() {
    let fx = fixture(config());
    std::fs::remove_dir_all(&fx.storage_dir).unwrap();
    let emitter = Collect::default();
    let runner = FakeRunner::new([]);
    let err = run(&fx, PROFILE, 1, &runner, &emitter, &CancelToken::new())
        .await
        .unwrap_err();
    assert!(matches!(err, JobError::StorageUnavailable(_)), "{err}");
    assert!(emitter.kinds().is_empty());
    assert_eq!(runner.calls(), 0);
}

#[tokio::test]
async fn config_replacement_during_job_does_not_change_settings() {
    let fx = fixture(config());
    let shared = Mutex::new(Arc::clone(&fx.env.config));

    struct Swap<'a> {
        inner: FakeRunner,
        shared: &'a Mutex<Arc<EncoderConfig>>,
    }
    impl ProcessRunner for Swap<'_> {
        async fn run_step<'a>(
            &'a self,
            step: &'a Step,
            on_progress: &'a mut (dyn FnMut(StepProgress) + Send),
            cancel: &'a CancelToken,
        ) -> Result<(), RunError> {
            // Während des Jobs wird die Konfiguration ausgetauscht.
            let mut new = EncoderConfig::default();
            new.profiles.clear();
            new.max_retries = 99;
            *self.shared.lock().unwrap() = Arc::new(new);
            self.inner.run_step(step, on_progress, cancel).await
        }
    }
    let deps = JobDeps {
        runner: Swap {
            inner: FakeRunner::new([ok_hevc()]),
            shared: &shared,
        },
        prober: Prober::new(FakeProbe),
        make_decoder: |_| &fx.decode,
        query: MockQueryClient::new(),
    };
    let emitter = Collect::default();
    let out = run_job(
        JobInput {
            request: request(PROFILE),
            attempt: 1,
        },
        &fx.env,
        &deps,
        &emitter,
        &CancelToken::new(),
    )
    .await
    .unwrap();
    assert!(matches!(out, JobOutcome::Completed { .. }));
    assert!(
        shared.lock().unwrap().profiles.is_empty(),
        "Austausch hat stattgefunden"
    );
    let JobEvent::EncodeCompleted(done) = emitter.events().remove(2) else {
        panic!("kein EncodeCompleted")
    };
    assert_eq!(done.settings.tool.to_string(), "ffmpeg");
    assert!(done.settings.params.contains_key("crf"));
}

#[tokio::test]
async fn encode_failure_retries_then_gives_up_without_reject() {
    let mut cfg = config();
    cfg.max_retries = 2;
    let fx = fixture(cfg);

    for (attempt, retry) in [(1, true), (2, true)] {
        let emitter = Collect::default();
        let out = run(
            &fx,
            PROFILE,
            attempt,
            &FakeRunner::new([Act::Fail]),
            &emitter,
            &CancelToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(out, JobOutcome::Failed { will_retry: retry });
        assert_eq!(emitter.kinds(), ["started", "encode_failed"]);
        let JobEvent::EncodeFailed(f) = emitter.events().remove(1) else {
            unreachable!()
        };
        assert!(f.will_retry);
        assert!(f.detail.unwrap().contains("boom"));
    }

    let emitter = Collect::default();
    let out = run(
        &fx,
        PROFILE,
        3,
        &FakeRunner::new([Act::Fail]),
        &emitter,
        &CancelToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(out, JobOutcome::Failed { will_retry: false });
    assert_eq!(emitter.kinds(), ["started", "encode_failed"]);
    for ev in emitter.events() {
        assert_schema_valid(&ev);
    }
    let JobEvent::EncodeFailed(f) = emitter.events().pop().unwrap() else {
        unreachable!()
    };
    assert!(!f.will_retry);
    assert!(staging_files(&fx).is_empty());
    assert_original_untouched(&fx);
}

#[tokio::test]
async fn verify_failure_retries_then_gives_up_without_reject() {
    let mut cfg = config();
    cfg.max_retries = 1;
    let fx = fixture(cfg);
    fx.decode.fail.store(true, Ordering::SeqCst);

    let emitter = Collect::default();
    let out = run(
        &fx,
        PROFILE,
        1,
        &FakeRunner::new([ok_hevc()]),
        &emitter,
        &CancelToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(out, JobOutcome::Failed { will_retry: true });
    assert_eq!(
        emitter.kinds(),
        ["started", "progress", "encode_completed", "verify_failed"]
    );

    let emitter = Collect::default();
    let out = run(
        &fx,
        PROFILE,
        2,
        &FakeRunner::new([ok_hevc()]),
        &emitter,
        &CancelToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(out, JobOutcome::Failed { will_retry: false });
    assert_eq!(
        emitter.kinds(),
        ["started", "progress", "encode_completed", "verify_failed"]
    );
    for ev in emitter.events() {
        assert_schema_valid(&ev);
    }
    let JobEvent::VerifyFailed(f) = emitter.events().pop().unwrap() else {
        unreachable!()
    };
    assert!(!f.will_retry);
    assert!(
        staging_files(&fx).is_empty(),
        "fehlgeschlagenes Ergebnis nicht im Staging"
    );
    assert_original_untouched(&fx);
}

#[tokio::test]
async fn unknown_profile_fails_permanently() {
    let fx = fixture(config());
    let emitter = Collect::default();
    let runner = FakeRunner::new([]);
    let out = run(
        &fx,
        "gibt-es-nicht",
        1,
        &runner,
        &emitter,
        &CancelToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(out, JobOutcome::Failed { will_retry: false });
    assert_eq!(emitter.kinds(), ["encode_failed"]);
    let JobEvent::EncodeFailed(f) = emitter.events().remove(0) else {
        unreachable!()
    };
    assert!(!f.will_retry);
    assert_eq!(runner.calls(), 0);
    for ev in emitter.events() {
        assert_schema_valid(&ev);
    }
}

#[tokio::test]
async fn larger_result_is_skipped_and_library_file_stays() {
    let fx = fixture(config());
    // Result larger than the library file (1000 bytes).
    let runner = FakeRunner::new([Act::Write {
        codec: "hevc",
        size: 5000,
    }]);
    let emitter = Collect::default();
    let out = run(&fx, PROFILE, 1, &runner, &emitter, &CancelToken::new())
        .await
        .unwrap();
    assert_eq!(out, JobOutcome::Skipped);
    assert_eq!(runner.calls(), 1, "no remux re-run");
    assert_eq!(
        emitter.kinds(),
        ["started", "progress", "encode_completed", "skipped"]
    );
    let JobEvent::Skipped(sk) = emitter.events().pop().unwrap() else {
        unreachable!()
    };
    assert_eq!(sk.reason.to_string(), "NOT_SMALLER");
    assert_eq!(sk.source_size_bytes, 1000);
    assert_eq!(sk.result_size_bytes, 5000);
    assert_eq!(sk.min_saving_percent, config().min_saving_percent);
    assert_eq!(sk.source_path.as_ref().map(|p| p.as_str()), Some(LIB_PATH));
    for ev in emitter.events() {
        assert_schema_valid(&ev);
    }
    assert!(staging_files(&fx).is_empty(), "nothing staged");
    assert!(!fx.env.workdir_root.join(VIDEO_ID).exists());
    assert_original_untouched(&fx);
}

#[tokio::test]
async fn result_below_min_saving_is_skipped() {
    let mut cfg = config();
    cfg.min_saving_percent = 20.0;
    let fx = fixture(cfg);
    // 900 B vs. 1000 B is only 10 % smaller.
    let emitter = Collect::default();
    let out = run(
        &fx,
        PROFILE,
        1,
        &FakeRunner::new([Act::Write {
            codec: "hevc",
            size: 900,
        }]),
        &emitter,
        &CancelToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(out, JobOutcome::Skipped);
    assert_eq!(emitter.kinds().last(), Some(&"skipped"));
}

#[tokio::test]
async fn larger_result_is_staged_when_rule_is_off() {
    let mut cfg = config();
    cfg.keep_original_if_larger = false;
    let fx = fixture(cfg);
    let emitter = Collect::default();
    let out = run(
        &fx,
        PROFILE,
        1,
        &FakeRunner::new([Act::Write {
            codec: "hevc",
            size: 5000,
        }]),
        &emitter,
        &CancelToken::new(),
    )
    .await
    .unwrap();
    assert!(matches!(out, JobOutcome::Completed { .. }));
    assert_eq!(staging_files(&fx), ["out.mp4"]);
}

fn moved_response(stored: Option<&str>) -> CatalogVideoGetResponseV1 {
    serde_json::from_value(json!({
        "video_id": VIDEO_ID, "status": "stored", "original_name": "Sommerlied.mp4",
        "origin": "manual", "sha256_original": SOURCE_SHA, "stored_path": stored,
        "source": { "audio_codecs": [] }
    }))
    .unwrap()
}

#[tokio::test]
async fn moved_library_file_is_found_via_catalog() {
    let fx = fixture(config());
    let moved = "library/Neu/Sommerlied.mp4";
    let target = fx.storage_dir.join(moved);
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::rename(&fx.original, &target).unwrap();
    let query = MockQueryClient::new()
        .with_response::<CatalogVideoGetRequestV1>(moved_response(Some(moved)));
    let emitter = Collect::default();
    let out = run_with(
        &fx,
        PROFILE,
        1,
        &FakeRunner::new([ok_hevc()]),
        &emitter,
        &CancelToken::new(),
        query.clone(),
        request(PROFILE),
    )
    .await
    .unwrap();
    assert!(matches!(out, JobOutcome::Completed { .. }), "{out:?}");
    assert_eq!(query.calls("vp.catalog.video.get"), 1);
    let events = emitter.events();
    let JobEvent::Started(st) = &events[0] else {
        panic!("no Started")
    };
    assert_eq!(st.path.as_ref().map(|p| p.as_str()), Some(moved));
    let JobEvent::VerifyCompleted(done) = events.last().unwrap() else {
        panic!("no VerifyCompleted")
    };
    assert_eq!(done.original_path.as_str(), moved);
}

#[tokio::test]
async fn library_file_gone_everywhere_fails_permanently() {
    let fx = fixture(config());
    std::fs::remove_file(&fx.original).unwrap();
    for stored in [None, Some("library/Neu/Sommerlied.mp4")] {
        let query = MockQueryClient::new()
            .with_response::<CatalogVideoGetRequestV1>(moved_response(stored));
        let emitter = Collect::default();
        let runner = FakeRunner::new([]);
        let out = run_with(
            &fx,
            PROFILE,
            1,
            &runner,
            &emitter,
            &CancelToken::new(),
            query,
            request(PROFILE),
        )
        .await
        .unwrap();
        assert_eq!(out, JobOutcome::Failed { will_retry: false });
        assert_eq!(emitter.kinds(), ["encode_failed"]);
        let JobEvent::EncodeFailed(f) = emitter.events().remove(0) else {
            unreachable!()
        };
        assert_eq!(f.error.as_str(), "original_unavailable");
        assert!(!f.will_retry);
        assert!(f.detail.unwrap().contains(LIB_PATH));
        assert_eq!(runner.calls(), 0);
    }
}

#[tokio::test]
async fn unreachable_catalog_emits_nothing_and_is_redelivered() {
    let fx = fixture(config());
    std::fs::remove_file(&fx.original).unwrap();
    let query = MockQueryClient::new().with_error(
        "vp.catalog.video.get",
        QueryError::Timeout {
            subject: "vp.catalog.video.get".into(),
        },
    );
    let emitter = Collect::default();
    let err = run_with(
        &fx,
        PROFILE,
        1,
        &FakeRunner::new([]),
        &emitter,
        &CancelToken::new(),
        query,
        request(PROFILE),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, JobError::StorageUnavailable(_)), "{err}");
    assert!(emitter.kinds().is_empty());
}

// ------------------------------------------------------- liveness (#274)

fn progress_between(events: &[JobEvent], from: &str, to: &str) -> Vec<f64> {
    let kind = |e: &JobEvent| match e {
        JobEvent::EncodeCompleted(_) => "encode_completed",
        JobEvent::VerifyCompleted(_) => "verify_completed",
        _ => "",
    };
    let a = events.iter().position(|e| kind(e) == from).unwrap();
    let b = events.iter().position(|e| kind(e) == to).unwrap();
    events[a..b]
        .iter()
        .filter_map(|e| match e {
            JobEvent::Progress(p) => Some(p.percent.0),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn liveness_ticks_during_verify() {
    let mut fx = fixture(config());
    fx.env.liveness_interval = Duration::from_millis(100);
    *fx.decode.delay.lock().unwrap() = Duration::from_millis(600);
    let emitter = Collect::default();
    let out = run(
        &fx,
        PROFILE,
        1,
        &FakeRunner::new([ok_hevc()]),
        &emitter,
        &CancelToken::new(),
    )
    .await
    .unwrap();
    assert!(matches!(out, JobOutcome::Completed { .. }));
    let ticks = progress_between(&emitter.events(), "encode_completed", "verify_completed");
    assert!(ticks.len() >= 4, "{ticks:?}");
    assert!(ticks.iter().all(|p| *p == 100.0), "{ticks:?}");
}

#[tokio::test]
async fn liveness_ticks_during_staging() {
    let mut fx = fixture(config());
    fx.env.liveness_interval = Duration::from_millis(100);
    fx.env.stage_hook = Some(StageHook(Arc::new(|| {
        std::thread::sleep(Duration::from_millis(600));
    })));
    let emitter = Collect::default();
    run(
        &fx,
        PROFILE,
        1,
        &FakeRunner::new([ok_hevc()]),
        &emitter,
        &CancelToken::new(),
    )
    .await
    .unwrap();
    let ticks = progress_between(&emitter.events(), "encode_completed", "verify_completed");
    assert!(ticks.len() >= 4, "{ticks:?}");
    assert!(ticks.iter().all(|p| *p == 100.0), "{ticks:?}");
}

#[tokio::test]
async fn with_liveness_quiet_when_progress_flows() {
    let fx = fixture(config());
    let emitter = Collect::default();
    let input = JobInput {
        request: request(PROFILE),
        attempt: 1,
    };
    let job = Job {
        input: &input,
        config: Arc::clone(&fx.env.config),
        emitter: &emitter,
        liveness_interval: Duration::from_millis(200),
        last_signal: Mutex::new(Instant::now()),
        last_pct: Mutex::new(0.0),
    };
    // A signal every 50 ms (< interval / 2) keeps the ticker silent.
    job.with_liveness(async {
        for _ in 0..8 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            *job.last_signal.lock().unwrap() = Instant::now();
        }
    })
    .await;
    assert!(emitter.events().is_empty(), "{:?}", emitter.events());
}

#[tokio::test]
async fn cancel_during_verify_returns_cancelled() {
    let fx = fixture(config());
    *fx.decode.delay.lock().unwrap() = Duration::from_secs(60);
    let emitter = Collect::default();
    let cancel = CancelToken::new();
    let c2 = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        c2.cancel();
    });
    let out = run(
        &fx,
        PROFILE,
        1,
        &FakeRunner::new([ok_hevc()]),
        &emitter,
        &cancel,
    )
    .await
    .unwrap();
    assert_eq!(out, JobOutcome::Cancelled);
    assert!(!emitter.kinds().contains(&"verify_completed"));
    assert!(staging_files(&fx).is_empty());
}

#[tokio::test]
async fn cancel_during_staging_returns_cancelled() {
    let mut fx = fixture(config());
    let cancel = CancelToken::new();
    let c2 = cancel.clone();
    fx.env.stage_hook = Some(StageHook(Arc::new(move || c2.cancel())));
    let emitter = Collect::default();
    let out = run(
        &fx,
        PROFILE,
        1,
        &FakeRunner::new([ok_hevc()]),
        &emitter,
        &cancel,
    )
    .await
    .unwrap();
    assert_eq!(out, JobOutcome::Cancelled);
    assert!(!emitter.kinds().contains(&"verify_completed"));
    assert!(staging_files(&fx).is_empty());
}

#[test]
fn stage_file_with_cancel_removes_part() {
    use std::cell::Cell;
    use std::io::ErrorKind;
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src.bin");
    std::fs::write(&src, vec![7u8; COPY_BUF * 3 + 5]).unwrap();
    let dir = tmp.path().join("staging");
    let ls = || -> Vec<_> {
        std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect()
    };
    // Calls: one per copy chunk (4), then one per read-back chunk (4), then before rename.
    for cancel_at in [1usize, 5] {
        let calls = Cell::new(0usize);
        let err = stage_file_with(
            &src,
            &dir,
            "out.bin".as_ref(),
            &OsSync,
            &AtomicBool::new(false),
            &|| {
                calls.set(calls.get() + 1);
                calls.get() >= cancel_at
            },
        )
        .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Interrupted);
        assert!(ls().is_empty(), "cancel_at {cancel_at}: {:?}", ls());
    }
}

// ------------------------------------------------------- publish_to_staging

#[test]
fn publish_replaces_existing_target() {
    let fx = fixture(config());
    let id: VideoId = VIDEO_ID.parse().unwrap();
    let dir = fx.storage_dir.join("staging").join(VIDEO_ID);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("out.mp4"), b"alt").unwrap();
    let src = fx._dir.path().join("out.mp4");
    std::fs::write(&src, b"neu").unwrap();

    let (logical, sha) =
        publish_to_staging(&src, &fx.env.storage, &id, &CancelToken::new()).unwrap();
    assert_eq!(logical.as_str(), format!("staging/{VIDEO_ID}/out.mp4"));
    assert_eq!(std::fs::read(dir.join("out.mp4")).unwrap(), b"neu");
    assert_eq!(sha.as_str().len(), 64);
    assert_eq!(staging_files(&fx), ["out.mp4"]);
}

#[test]
fn publish_failure_leaves_no_part_and_no_target() {
    let fx = fixture(config());
    let id: VideoId = VIDEO_ID.parse().unwrap();
    let missing = fx._dir.path().join("gibt-es-nicht.mp4");
    let err = publish_to_staging(&missing, &fx.env.storage, &id, &CancelToken::new()).unwrap_err();
    assert!(matches!(err, JobError::Io(_)), "{err}");
    assert!(staging_files(&fx).is_empty());
}

// ------------------------------------------- stage_file_with (fsync tolerance, #262)

#[cfg(unix)]
mod sync_tolerance {
    use std::fs::File;
    use std::io;
    use std::sync::atomic::{AtomicBool, Ordering};

    use rustix::io::Errno as E;

    use super::super::stage_file_with;
    use crate::durable::SyncOps;

    struct FailingSync {
        file: Option<i32>,
        dir: Option<i32>,
        tamper: Option<std::path::PathBuf>,
    }

    impl SyncOps for FailingSync {
        fn sync_file(&self, _f: &File) -> io::Result<()> {
            if let Some(p) = &self.tamper {
                std::fs::write(p, b"corrupted").unwrap();
            }
            self.file
                .map_or(Ok(()), |c| Err(io::Error::from_raw_os_error(c)))
        }
        fn sync_dir(&self, _d: &std::path::Path) -> io::Result<()> {
            self.dir
                .map_or(Ok(()), |c| Err(io::Error::from_raw_os_error(c)))
        }
    }

    fn run(
        sync: &FailingSync,
        warned: &AtomicBool,
    ) -> (io::Result<String>, tempfile::TempDir, std::path::PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src.bin");
        std::fs::write(&src, b"payload").unwrap();
        let dir = tmp.path().join("staging");
        let r = stage_file_with(&src, &dir, "out.bin".as_ref(), sync, warned, &|| false);
        (r, tmp, dir)
    }

    fn names(dir: &std::path::Path) -> Vec<String> {
        let mut v: Vec<_> = std::fs::read_dir(dir)
            .map(|d| {
                d.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }

    #[test]
    fn unsupported_sync_is_tolerated() {
        let expected = {
            use sha2::Digest;
            super::super::hex(&sha2::Sha256::digest(b"payload"))
        };
        for (f, d) in [
            (
                Some(E::NOTSUP.raw_os_error()),
                Some(E::NOTSUP.raw_os_error()),
            ),
            (Some(E::OPNOTSUPP.raw_os_error()), None),
            (None, Some(E::INVAL.raw_os_error())),
            (
                Some(E::INVAL.raw_os_error()),
                Some(E::OPNOTSUPP.raw_os_error()),
            ),
        ] {
            let warned = AtomicBool::new(false);
            let (r, _tmp, dir) = run(
                &FailingSync {
                    file: f,
                    dir: d,
                    tamper: None,
                },
                &warned,
            );
            assert_eq!(r.unwrap(), expected);
            assert_eq!(names(&dir), ["out.bin"]);
            assert_eq!(std::fs::read(dir.join("out.bin")).unwrap(), b"payload");
            assert!(warned.load(Ordering::Relaxed));
        }
    }

    #[test]
    fn real_sync_errors_fail_without_leftovers() {
        for c in [E::IO.raw_os_error(), E::NOSPC.raw_os_error()] {
            let (r, _tmp, dir) = run(
                &FailingSync {
                    file: Some(c),
                    dir: None,
                    tamper: None,
                },
                &AtomicBool::new(false),
            );
            assert_eq!(r.unwrap_err().raw_os_error(), Some(c));
            assert!(names(&dir).is_empty());
        }
        // Directory sync fails after the rename: error is propagated.
        let (r, _tmp, _dir) = run(
            &FailingSync {
                file: None,
                dir: Some(E::IO.raw_os_error()),
                tamper: None,
            },
            &AtomicBool::new(false),
        );
        assert_eq!(r.unwrap_err().raw_os_error(), Some(E::IO.raw_os_error()));
    }

    #[test]
    fn read_back_mismatch_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src.bin");
        std::fs::write(&src, b"payload").unwrap();
        let dir = tmp.path().join("staging");
        let sync = FailingSync {
            file: None,
            dir: None,
            tamper: Some(dir.join("out.bin.part")),
        };
        let err = stage_file_with(
            &src,
            &dir,
            "out.bin".as_ref(),
            &sync,
            &AtomicBool::new(false),
            &|| false,
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(names(&dir).is_empty());
    }
}
