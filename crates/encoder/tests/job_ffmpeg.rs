//! Job-Durchlauf mit echtem ffmpeg/ffprobe (Design-Doc 6.1). Ohne ffmpeg übersprungen,
//! außer `VP_REQUIRE_FFMPEG` ist gesetzt.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use vp_common::generated::EncodeRequestedV1;
use vp_common::paths::StorageRoot;
use vp_common::probe::{FfprobeRunner, Prober};
use vp_encoder::capabilities::{TokioToolInvoker, detect};
use vp_encoder::config::{EncoderConfig, ToolPaths};
use vp_encoder::job::{
    EmitError, JobDeps, JobEmitter, JobEnv, JobEvent, JobInput, JobOutcome, ToolVersions, run_job,
};
use vp_encoder::runner::{CancelToken, TokioProcessRunner};
use vp_encoder::verify::FfmpegDecodeRunner;

const ID: &str = "01HZX3K4M5N6P7Q8R9S0T1V2W3";

fn have_tools() -> bool {
    let ok = ["ffmpeg", "ffprobe"].iter().all(|b| {
        Command::new(b)
            .arg("-version")
            .output()
            .is_ok_and(|o| o.status.success())
    });
    if !ok {
        assert!(
            std::env::var_os("VP_REQUIRE_FFMPEG").is_none(),
            "ffmpeg/ffprobe fehlen, VP_REQUIRE_FFMPEG ist gesetzt"
        );
        eprintln!("ffmpeg/ffprobe fehlen – Test übersprungen");
    }
    ok
}

#[derive(Default)]
struct Collect(Mutex<Vec<JobEvent>>);

impl JobEmitter for Collect {
    async fn emit(&self, ev: JobEvent) -> Result<(), EmitError> {
        self.0.lock().unwrap().push(ev);
        Ok(())
    }
}

fn validate(rel: &str, value: &Value) {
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
        let r = f
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        registry = registry.add(format!("{BASE}{r}"), doc).unwrap();
    }
    let registry = registry.prepare().unwrap();
    let v = jsonschema::options()
        .with_registry(&registry)
        .build(&json!({ "$ref": format!("{BASE}{rel}") }))
        .unwrap();
    let errors: Vec<String> = v.iter_errors(value).map(|e| e.to_string()).collect();
    assert!(errors.is_empty(), "{rel}: {errors:?}\n{value:#}");
}

#[tokio::test]
async fn happy_path_real_ffmpeg() {
    if !have_tools() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let original = data.join("library").join("clip.mp4");
    std::fs::create_dir_all(original.parent().unwrap()).unwrap();
    let st = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
        ])
        .arg("testsrc2=size=320x240:rate=25:duration=2")
        .args([
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=2",
        ])
        .args(["-c:v", "mpeg4", "-q:v", "3", "-c:a", "aac"])
        .arg(&original)
        .status()
        .unwrap();
    assert!(st.success());
    let orig_bytes = std::fs::read(&original).unwrap();

    let tools = ToolPaths::default();
    let caps = detect(&TokioToolInvoker, &tools).await;
    let vcodec = ["libsvtav1", "libx265", "libx264"]
        .into_iter()
        .find(|e| caps.ffmpeg_encoders.contains(*e))
        .expect("kein Software-Videoencoder in ffmpeg");
    let profile = match vcodec {
        "libsvtav1" => json!({"tool": "ffmpeg", "vcodec": "libsvtav1", "crf": 45, "preset": 12}),
        "libx265" => json!({"tool": "ffmpeg", "vcodec": "libx265", "crf": 35, "tag": "hvc1"}),
        _ => json!({"tool": "ffmpeg", "vcodec": "libx264", "crf": 35}),
    };
    let config: EncoderConfig = serde_json::from_value(json!({
        "profiles": { "test": profile },
        "default_profile": "test",
        "keep_original_if_larger": false,
        "verify": { "sample_vmaf": false },
    }))
    .unwrap();

    let env = JobEnv {
        config: Arc::new(config),
        tool_versions: ToolVersions::from_capabilities(&caps),
        storage: StorageRoot::new(&data).unwrap(),
        workdir_root: dir.path().join("ssd"),
        liveness_interval: std::time::Duration::from_secs(30),
        stage_hook: None,
    };
    let ffmpeg = tools.ffmpeg.clone();
    let deps = JobDeps {
        runner: TokioProcessRunner::new(tools.clone()),
        prober: Prober::new(FfprobeRunner::new().with_binary(tools.ffprobe.clone())),
        make_decoder: move |t: Duration| {
            FfmpegDecodeRunner::new(ffmpeg.clone()).with_timeout(Some(t))
        },
        query: vp_common::nats::MockQueryClient::new(),
    };
    let request: EncodeRequestedV1 = serde_json::from_value(json!({
        "video_id": ID,
        "path": "library/clip.mp4",
        "original_name": "clip.mp4",
        "profile": "test",
    }))
    .unwrap();
    let emitter = Collect::default();
    let out = run_job(
        JobInput {
            request,
            attempt: 1,
        },
        &env,
        &deps,
        &emitter,
        &CancelToken::new(),
    )
    .await
    .unwrap();

    let JobOutcome::Completed { staging_path } = out else {
        panic!("{out:?} / {:?}", emitter.0.lock().unwrap());
    };
    let staged = data.join(&*staging_path);
    assert!(staged.is_file());
    let names: Vec<_> = std::fs::read_dir(staged.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(names.iter().all(|n| !n.ends_with(".part")), "{names:?}");
    assert_eq!(std::fs::read(&original).unwrap(), orig_bytes);

    let events = emitter.0.lock().unwrap().clone();
    let kinds: Vec<&str> = events
        .iter()
        .map(|e| match e {
            JobEvent::Started(_) => "started",
            JobEvent::Progress(_) => "progress",
            JobEvent::EncodeCompleted(_) => "encode_completed",
            JobEvent::VerifyCompleted(_) => "verify_completed",
            other => panic!("unerwartet: {other:?}"),
        })
        .collect();
    assert_eq!(kinds.first(), Some(&"started"));
    assert_eq!(
        &kinds[kinds.len() - 2..],
        ["encode_completed", "verify_completed"]
    );
    assert!(kinds[1..kinds.len() - 2].iter().all(|k| *k == "progress"));
    for ev in &events {
        let (name, v) = match ev {
            JobEvent::Started(e) => ("encode.started", serde_json::to_value(e)),
            JobEvent::Progress(e) => ("encode.progress", serde_json::to_value(e)),
            JobEvent::EncodeCompleted(e) => ("encode.completed", serde_json::to_value(e)),
            JobEvent::VerifyCompleted(e) => ("verify.completed", serde_json::to_value(e)),
            _ => unreachable!(),
        };
        validate(&format!("events/{name}.v1.schema.json"), &v.unwrap());
    }
}
