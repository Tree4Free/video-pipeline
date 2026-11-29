//! `vp-encoder bench`: misst Profile, Speed-Stufen und `parallel_jobs` an einem
//! Videoset (Design-Doc 6.3, 6.7, 14 M4).
//!
//! Ablauf je Variante × `parallel_jobs`: alle Videos mit höchstens `parallel_jobs`
//! gleichzeitigen Encodes kodieren und die Wandzeit messen. VMAF (nur wenn ffmpeg
//! `libvmaf` hat) läuft **nach** der Zeitmessung, einmal je Variante. Es werden
//! dieselben Bausteine wie im Dienst genutzt ([`plan()`], [`execute_plan`],
//! [`DecodeRunner`]); weder NATS noch `/data` sind beteiligt.
//!
//! - [`Matrix`] – Parsen und Auflösen der Matrix-Datei (TOML)
//! - [`run_bench`] – Ausführung, werkzeugunabhängig über Traits
//! - [`BenchReport`] – Ergebnis, [`BenchReport::to_markdown`] und JSON
//! - [`measure_storage`] – SMB-Durchsatz (Kopieren Quelle → Ablage → zurück)

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Semaphore;

use vp_common::probe::{FfprobeRunner, ProbeInfo, ProbeRunner, Prober};

use crate::capabilities::{Capabilities, TokioToolInvoker, detect};
use crate::config::{Backend, BackendError, EncoderConfig, ToolPaths};
use crate::plan::{PlanIo, plan};
use crate::probe_ext::estimated_frames;
use crate::runner::{CancelToken, ProcessRunner, TokioProcessRunner, execute_plan};
use crate::verify::{
    DecodeRunner, FfmpegDecodeRunner, VMAF_SAMPLE_LEN_S, VMAF_SAMPLE_POSITIONS, parse_vmaf_score,
};

/// Dateiendungen, die als Video gelten.
const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "mov", "avi", "wmv", "flv", "webm", "m4v", "mpg", "mpeg", "ts", "m2ts",
];
const DEFAULT_LIBRARY_VIDEOS: u64 = 10_000;
const DEFAULT_LIBRARY_AVG_DURATION_S: f64 = 900.0;
const DEFAULT_PARALLEL_JOBS: &[u32] = &[1, 2, 3, 4];

/// Fehler im Benchmark-Werkzeug.
#[derive(Debug, thiserror::Error)]
pub enum BenchError {
    #[error("Matrix ungültig: {0}")]
    MatrixSyntax(String),
    #[error("Variante `{variant}`: Profil `{profile}` gibt es nicht (vorhanden: {available})")]
    UnknownProfile {
        variant: String,
        profile: String,
        available: String,
    },
    #[error("Variante `{variant}`: Feld `{key}` gibt es bei `{tool}` nicht (erlaubt: {allowed})")]
    UnknownOverride {
        variant: String,
        key: String,
        tool: String,
        allowed: String,
    },
    #[error("Variante `{variant}`: {source}")]
    InvalidProfile {
        variant: String,
        #[source]
        source: BackendError,
    },
    #[error("Variante `{0}` kommt mehrfach vor")]
    DuplicateVariant(String),
    #[error("Matrix enthält keine Variante")]
    NoVariants,
    #[error("`parallel_jobs` muss mindestens 1 sein (Variante `{0}`)")]
    ZeroParallelJobs(String),
    #[error("Keine Videos in {0}")]
    NoVideos(String),
    #[error("{what}: {source}")]
    Io {
        what: String,
        #[source]
        source: std::io::Error,
    },
    #[error("Probe von {path} fehlgeschlagen: {message}")]
    Probe { path: String, message: String },
}

fn io_err(what: impl Into<String>) -> impl FnOnce(std::io::Error) -> BenchError {
    let what = what.into();
    move |source| BenchError::Io { what, source }
}

// ---------------------------------------------------------------------------
// Matrix
// ---------------------------------------------------------------------------

/// Angenommener Bestand für die Hochrechnung (Design-Doc 6.7).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Library {
    pub videos: u64,
    pub avg_duration_s: f64,
}

impl Default for Library {
    fn default() -> Self {
        Self {
            videos: DEFAULT_LIBRARY_VIDEOS,
            avg_duration_s: DEFAULT_LIBRARY_AVG_DURATION_S,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMatrix {
    parallel_jobs: Option<Vec<u32>>,
    library: Option<Library>,
    #[serde(default)]
    variant: Vec<RawVariant>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawVariant {
    name: String,
    profile: String,
    parallel_jobs: Option<Vec<u32>>,
    /// Felder des Profils, die für diese Variante überschrieben werden.
    set: Option<toml::Table>,
}

/// Eine aufgelöste Variante: Profil der Encoder-Konfiguration plus Überschreibungen.
#[derive(Debug, Clone)]
pub struct Variant {
    pub name: String,
    pub profile: String,
    pub backend: Backend,
    pub parallel_jobs: Vec<u32>,
}

/// Aufgelöste Matrix-Datei.
#[derive(Debug, Clone)]
pub struct Matrix {
    pub variants: Vec<Variant>,
    pub library: Library,
}

impl Matrix {
    /// Liest die Matrix und löst jede Variante gegen die Profile aus `config` auf.
    /// Fehler nennen die Variante und, wo möglich, die gültigen Werte.
    pub fn parse(text: &str, config: &EncoderConfig) -> Result<Self, BenchError> {
        let raw: RawMatrix =
            toml::from_str(text).map_err(|e| BenchError::MatrixSyntax(e.to_string()))?;
        if raw.variant.is_empty() {
            return Err(BenchError::NoVariants);
        }
        let default_jobs = raw
            .parallel_jobs
            .unwrap_or_else(|| DEFAULT_PARALLEL_JOBS.to_vec());
        let mut seen = BTreeSet::new();
        let mut variants = Vec::new();
        for v in raw.variant {
            if !seen.insert(v.name.clone()) {
                return Err(BenchError::DuplicateVariant(v.name));
            }
            let mut jobs = v.parallel_jobs.unwrap_or_else(|| default_jobs.clone());
            if jobs.is_empty() || jobs.contains(&0) {
                return Err(BenchError::ZeroParallelJobs(v.name));
            }
            jobs.sort_unstable();
            jobs.dedup();
            let backend = resolve_variant(&v.name, &v.profile, v.set.as_ref(), config)?;
            variants.push(Variant {
                name: v.name,
                profile: v.profile,
                backend,
                parallel_jobs: jobs,
            });
        }
        Ok(Self {
            variants,
            library: raw.library.unwrap_or_default(),
        })
    }
}

fn resolve_variant(
    name: &str,
    profile: &str,
    set: Option<&toml::Table>,
    config: &EncoderConfig,
) -> Result<Backend, BenchError> {
    let Some((_, base)) = config.profiles.iter().find(|(n, _)| n.as_str() == profile) else {
        return Err(BenchError::UnknownProfile {
            variant: name.into(),
            profile: profile.into(),
            available: config
                .profiles
                .keys()
                .map(|k| k.to_string())
                .collect::<Vec<_>>()
                .join(", "),
        });
    };
    let invalid = |source| BenchError::InvalidProfile {
        variant: name.into(),
        source,
    };
    let mut value = serde_json::to_value(base).map_err(|e| {
        invalid(BackendError::Invalid {
            tool: "unbekannt",
            message: e.to_string(),
        })
    })?;
    if let (Some(set), Some(obj)) = (set, value.as_object_mut()) {
        let tool = obj
            .get("tool")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let allowed = Backend::profile_keys(&tool).unwrap_or_default();
        for (key, val) in set {
            if !allowed.contains(&key.as_str()) || key == "tool" {
                return Err(BenchError::UnknownOverride {
                    variant: name.into(),
                    key: key.clone(),
                    tool,
                    allowed: allowed
                        .iter()
                        .filter(|k| **k != "tool")
                        .copied()
                        .collect::<Vec<_>>()
                        .join(", "),
                });
            }
            let json = serde_json::to_value(val).map_err(|e| {
                invalid(BackendError::Invalid {
                    tool: "unbekannt",
                    message: e.to_string(),
                })
            })?;
            obj.insert(key.clone(), json);
        }
    }
    Backend::from_json(value).map_err(invalid)
}

// ---------------------------------------------------------------------------
// Ergebnisse und Aggregation
// ---------------------------------------------------------------------------

/// Ergebnis eines Videos in einem Lauf.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VideoResult {
    pub name: String,
    pub duration_s: f64,
    pub frames: Option<u64>,
    pub source_bytes: u64,
    pub output_bytes: Option<u64>,
    /// Laufzeit dieses einen Jobs (unter Last der parallelen Jobs).
    pub encode_s: Option<f64>,
    pub vmaf_min: Option<f64>,
    pub vmaf_mean: Option<f64>,
    pub error: Option<String>,
}

impl VideoResult {
    fn ok(&self) -> bool {
        self.error.is_none() && self.output_bytes.is_some()
    }
}

/// Ein Lauf: eine Variante mit einem `parallel_jobs`-Wert über alle Videos.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunResult {
    pub variant: String,
    pub profile: String,
    pub tool: String,
    pub parallel_jobs: u32,
    pub wall_s: f64,
    pub videos: Vec<VideoResult>,
}

impl RunResult {
    fn successes(&self) -> impl Iterator<Item = &VideoResult> {
        self.videos.iter().filter(|v| v.ok())
    }

    pub fn failures(&self) -> usize {
        self.videos.iter().filter(|v| !v.ok()).count()
    }

    /// Frames aller erfolgreichen Videos.
    pub fn frames(&self) -> u64 {
        self.successes().filter_map(|v| v.frames).sum()
    }

    /// Gesamt-fps: Summe der Frames / Wandzeit (alle parallelen Jobs zusammen).
    pub fn fps(&self) -> Option<f64> {
        (self.wall_s > 0.0 && self.frames() > 0).then(|| self.frames() as f64 / self.wall_s)
    }

    /// Videomaterial (Sekunden) der erfolgreichen Videos.
    pub fn media_s(&self) -> f64 {
        self.successes().map(|v| v.duration_s).sum()
    }

    /// Vielfaches der Echtzeit über alle Jobs.
    pub fn realtime_factor(&self) -> Option<f64> {
        (self.wall_s > 0.0 && self.media_s() > 0.0).then(|| self.media_s() / self.wall_s)
    }

    pub fn source_bytes(&self) -> u64 {
        self.successes().map(|v| v.source_bytes).sum()
    }

    pub fn output_bytes(&self) -> u64 {
        self.successes().filter_map(|v| v.output_bytes).sum()
    }

    /// Ergebnisgröße / Quellgröße.
    pub fn size_ratio(&self) -> Option<f64> {
        (self.source_bytes() > 0).then(|| self.output_bytes() as f64 / self.source_bytes() as f64)
    }

    /// Kleinster VMAF-Wert über alle Videos; `None`, wenn keiner vorliegt.
    pub fn vmaf_min(&self) -> Option<f64> {
        self.videos
            .iter()
            .filter_map(|v| v.vmaf_min)
            .min_by(f64::total_cmp)
    }

    /// Mittelwert der Video-Mittelwerte.
    pub fn vmaf_mean(&self) -> Option<f64> {
        let vals: Vec<f64> = self.videos.iter().filter_map(|v| v.vmaf_mean).collect();
        (!vals.is_empty()).then(|| vals.iter().sum::<f64>() / vals.len() as f64)
    }

    /// Hochrechnung in Tagen für `library` bei Dauerbetrieb (Design-Doc 6.7).
    pub fn library_days(&self, library: &Library) -> Option<f64> {
        let factor = self.realtime_factor()?;
        Some(library.videos as f64 * library.avg_duration_s / factor / 86_400.0)
    }
}

/// Ergebnis der SMB-Messung.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StorageResult {
    pub path: String,
    pub bytes: u64,
    pub write_mb_s: Option<f64>,
    pub read_mb_s: Option<f64>,
}

/// Angaben zum Rechner (für den Bericht).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct HostInfo {
    pub hostname: String,
    pub cpu: String,
    pub cores: usize,
}

impl HostInfo {
    /// Best effort; fehlende Angaben bleiben `unbekannt`.
    pub fn detect() -> Self {
        fn cmd(program: &str, args: &[&str]) -> Option<String> {
            let out = std::process::Command::new(program)
                .args(args)
                .output()
                .ok()?;
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            (out.status.success() && !text.is_empty()).then_some(text)
        }
        let cpu = cmd("sysctl", &["-n", "machdep.cpu.brand_string"])
            .or_else(|| {
                let info = std::fs::read_to_string("/proc/cpuinfo").ok()?;
                info.lines()
                    .find(|l| l.starts_with("model name"))
                    .and_then(|l| l.split(':').nth(1))
                    .map(|s| s.trim().to_string())
            })
            .unwrap_or_else(|| "unbekannt".into());
        Self {
            hostname: cmd("hostname", &[]).unwrap_or_else(|| "unbekannt".into()),
            cpu,
            cores: std::thread::available_parallelism().map_or(0, usize::from),
        }
    }
}

/// Gesamtbericht.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BenchReport {
    pub date: String,
    pub host: HostInfo,
    pub ffmpeg: Option<String>,
    pub svtav1: Option<String>,
    pub xav: Option<String>,
    pub library: Library,
    pub video_count: usize,
    pub vmaf_available: bool,
    pub runs: Vec<RunResult>,
    pub storage: Option<StorageResult>,
}

fn fmt_opt(v: Option<f64>, decimals: usize) -> String {
    v.map_or_else(|| "n/a".to_string(), |v| format!("{v:.decimals$}"))
}

fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

impl BenchReport {
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    /// Markdown-Bericht (Einfügen in `docs/measurements/encoder.md`).
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        let na = |o: &Option<String>| o.clone().unwrap_or_else(|| "nicht gefunden".into());
        let _ = writeln!(out, "# Encoder-Benchmark");
        let _ = writeln!(out);
        let _ = writeln!(out, "- Datum: {}", self.date);
        let _ = writeln!(
            out,
            "- Rechner: {} ({}, {} Kerne)",
            self.host.hostname, self.host.cpu, self.host.cores
        );
        let _ = writeln!(out, "- ffmpeg: {}", na(&self.ffmpeg));
        let _ = writeln!(out, "- SvtAv1EncApp: {}", na(&self.svtav1));
        let _ = writeln!(out, "- xav: {}", na(&self.xav));
        let _ = writeln!(out, "- Videos: {}", self.video_count);
        let _ = writeln!(out);
        if !self.vmaf_available {
            let _ = writeln!(
                out,
                "> VMAF: n/a – dieses ffmpeg liefert keinen VMAF-Wert (ohne `libvmaf` gebaut?)."
            );
            let _ = writeln!(out);
        }

        let _ = writeln!(out, "## Ergebnisse");
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "| Variante | Profil | Jobs | Wandzeit [s] | fps gesamt | × Echtzeit | Größe [MiB] | Größe / Quelle | VMAF min | VMAF Ø | Fehler | Erstbestand [Tage] |"
        );
        let _ = writeln!(
            out,
            "|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|"
        );
        for r in &self.runs {
            let _ = writeln!(
                out,
                "| {} | {} | {} | {:.1} | {} | {} | {:.1} | {} | {} | {} | {} | {} |",
                r.variant,
                r.profile,
                r.parallel_jobs,
                r.wall_s,
                fmt_opt(r.fps(), 1),
                fmt_opt(r.realtime_factor(), 2),
                mib(r.output_bytes()),
                fmt_opt(r.size_ratio(), 3),
                fmt_opt(r.vmaf_min(), 2),
                fmt_opt(r.vmaf_mean(), 2),
                r.failures(),
                fmt_opt(r.library_days(&self.library), 1),
            );
        }
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "Erstbestand: {} Videos à Ø {:.0} s bei Dauerbetrieb mit dem jeweiligen Durchsatz.",
            self.library.videos, self.library.avg_duration_s
        );

        if let Some(s) = &self.storage {
            let _ = writeln!(out);
            let _ = writeln!(out, "## SMB-Durchsatz");
            let _ = writeln!(out);
            let _ = writeln!(out, "- Ablage: `{}`", s.path);
            let _ = writeln!(out, "- Datenmenge: {:.1} MiB", mib(s.bytes));
            let _ = writeln!(out, "- Schreiben: {} MiB/s", fmt_opt(s.write_mb_s, 1));
            let _ = writeln!(out, "- Lesen: {} MiB/s", fmt_opt(s.read_mb_s, 1));
        }

        let failed: Vec<(&RunResult, &VideoResult)> = self
            .runs
            .iter()
            .flat_map(|r| r.videos.iter().filter(|v| !v.ok()).map(move |v| (r, v)))
            .collect();
        if !failed.is_empty() {
            let _ = writeln!(out);
            let _ = writeln!(out, "## Fehler");
            let _ = writeln!(out);
            for (r, v) in failed {
                let _ = writeln!(
                    out,
                    "- {} (Jobs {}), {}: {}",
                    r.variant,
                    r.parallel_jobs,
                    v.name,
                    v.error.as_deref().unwrap_or("kein Ergebnis")
                );
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Ausführung
// ---------------------------------------------------------------------------

/// Ein vorbereitetes Quellvideo.
#[derive(Debug, Clone)]
pub struct Source {
    pub path: PathBuf,
    pub name: String,
    pub probe: ProbeInfo,
    pub bytes: u64,
}

/// Alle Videodateien direkt in `dir`, sortiert nach Name.
pub fn list_videos(dir: &Path) -> Result<Vec<PathBuf>, BenchError> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(io_err(format!("{} lesen", dir.display())))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| VIDEO_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
        })
        .collect();
    found.sort();
    if found.is_empty() {
        return Err(BenchError::NoVideos(dir.display().to_string()));
    }
    Ok(found)
}

/// Probt alle Videos einmal.
pub async fn load_sources<P: ProbeRunner>(
    paths: &[PathBuf],
    prober: &Prober<P>,
) -> Result<Vec<Source>, BenchError> {
    let mut out = Vec::new();
    for path in paths {
        let probe = prober.probe(path).await.map_err(|e| BenchError::Probe {
            path: path.display().to_string(),
            message: e.to_string(),
        })?;
        let bytes = std::fs::metadata(path)
            .map_err(io_err(format!("{} lesen", path.display())))?
            .len();
        let name = path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        out.push(Source {
            path: path.clone(),
            name,
            probe,
            bytes,
        });
    }
    Ok(out)
}

/// Kodiert ein Video. Gibt Ausgabegröße und Laufzeit zurück.
async fn encode_one<R: ProcessRunner>(
    runner: &R,
    backend: &Backend,
    config: &EncoderConfig,
    src: &Source,
    dir: &Path,
) -> Result<(PathBuf, u64, f64), String> {
    // Nur das Arbeitsverzeichnis des Benchmarks, nie die Quelle.
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let io = PlanIo {
        input: src.path.clone(),
        workdir: dir.to_path_buf(),
    };
    let encode_plan = plan(backend, &src.probe, config, &io).map_err(|e| e.to_string())?;
    let started = Instant::now();
    let mut ignore = |_| {};
    execute_plan(runner, &encode_plan, &mut ignore, &CancelToken::new())
        .await
        .map_err(|e| e.detail())?;
    let seconds = started.elapsed().as_secs_f64();
    let bytes = std::fs::metadata(&encode_plan.output)
        .map_err(|e| format!("{}: {e}", encode_plan.output.display()))?
        .len();
    Ok((encode_plan.output, bytes, seconds))
}

/// VMAF-Stichprobe (drei Ausschnitte wie in der Verifikation): (min, Mittel).
/// `None`, sobald ein Ausschnitt keinen Wert liefert.
async fn vmaf_samples<D: DecodeRunner>(
    decode: &D,
    original: &Path,
    result: &Path,
    duration_s: f64,
) -> Option<(f64, f64)> {
    let len = VMAF_SAMPLE_LEN_S.min(duration_s);
    if len <= 0.0 {
        return None;
    }
    let mut scores = Vec::new();
    for pos in VMAF_SAMPLE_POSITIONS {
        let start = (duration_s * pos).min(duration_s - len).max(0.0);
        let out = decode.vmaf(original, result, start, len).await.ok()?;
        if !out.success {
            return None;
        }
        scores.push(parse_vmaf_score(&out.stderr)?);
    }
    let min = scores.iter().copied().min_by(f64::total_cmp)?;
    Some((min, scores.iter().sum::<f64>() / scores.len() as f64))
}

/// Eingaben von [`run_bench`].
pub struct BenchInput<'a> {
    pub matrix: &'a Matrix,
    pub sources: &'a [Source],
    /// Konfiguration; `skip_if_already_efficient` wird für den Benchmark ausgeschaltet.
    pub config: &'a EncoderConfig,
    /// Lokales Arbeitsverzeichnis (SSD). Unterverzeichnisse werden angelegt und ersetzt.
    pub workdir: &'a Path,
    /// VMAF berechnen (einmal je Variante)?
    pub vmaf: bool,
}

/// Führt die Matrix aus. `on_run` wird vor jedem Lauf mit einer Beschreibung gerufen.
pub async fn run_bench<R, D>(
    input: &BenchInput<'_>,
    runner: &R,
    decode: &D,
    on_run: &(dyn Fn(&str) + Sync),
) -> Vec<RunResult>
where
    R: ProcessRunner,
    D: DecodeRunner,
{
    let mut config = input.config.clone();
    config.skip_if_already_efficient = false;

    let mut results = Vec::new();
    for variant in &input.matrix.variants {
        let mut vmaf: Option<Vec<Option<(f64, f64)>>> = None;
        for &jobs in &variant.parallel_jobs {
            on_run(&format!("{} mit {jobs} parallelen Jobs", variant.name));
            let base = input
                .workdir
                .join(format!("{}-j{jobs}", sanitize(&variant.name)));
            let sem = Arc::new(Semaphore::new(jobs as usize));
            let started = Instant::now();
            let encodes =
                futures::future::join_all(input.sources.iter().enumerate().map(|(i, src)| {
                    let sem = Arc::clone(&sem);
                    let dir = base.join(i.to_string());
                    let (backend, config) = (&variant.backend, &config);
                    async move {
                        let _permit = sem.acquire().await.expect("semaphore is never closed");
                        encode_one(runner, backend, config, src, &dir).await
                    }
                }))
                .await;
            let wall_s = started.elapsed().as_secs_f64();

            // VMAF nach der Zeitmessung und nur im ersten Lauf der Variante.
            if input.vmaf && vmaf.is_none() {
                let mut scores = Vec::new();
                for (src, enc) in input.sources.iter().zip(&encodes) {
                    scores.push(match enc {
                        Ok((out, _, _)) => {
                            vmaf_samples(decode, &src.path, out, src.probe.duration_s).await
                        }
                        Err(_) => None,
                    });
                }
                vmaf = Some(scores);
            }

            let videos = input
                .sources
                .iter()
                .zip(encodes)
                .enumerate()
                .map(|(i, (src, enc))| {
                    let score = vmaf.as_ref().and_then(|v| v[i]);
                    let (output_bytes, encode_s, error) = match enc {
                        Ok((_, bytes, secs)) => (Some(bytes), Some(secs), None),
                        Err(e) => (None, None, Some(e)),
                    };
                    VideoResult {
                        name: src.name.clone(),
                        duration_s: src.probe.duration_s,
                        frames: estimated_frames(&src.probe),
                        source_bytes: src.bytes,
                        output_bytes,
                        encode_s,
                        vmaf_min: score.map(|s| s.0),
                        vmaf_mean: score.map(|s| s.1),
                        error,
                    }
                })
                .collect();
            // Ergebnisdateien wieder entfernen (nur eigenes Arbeitsverzeichnis).
            let _ = std::fs::remove_dir_all(&base);
            results.push(RunResult {
                variant: variant.name.clone(),
                profile: variant.profile.clone(),
                tool: variant.backend.tool_name().to_string(),
                parallel_jobs: jobs,
                wall_s,
                videos,
            });
        }
    }
    results
}

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Misst den Durchsatz zur Ablage `storage`: jede Quelle dorthin kopieren (Schreiben),
/// dann zurück ins `scratch`-Verzeichnis (Lesen). Alles in eigenen Temp-Verzeichnissen,
/// die danach verschwinden.
pub async fn measure_storage(
    sources: &[Source],
    storage: &Path,
    scratch: &Path,
) -> Result<StorageResult, BenchError> {
    let paths: Vec<PathBuf> = sources.iter().map(|s| s.path.clone()).collect();
    let (storage, scratch) = (storage.to_path_buf(), scratch.to_path_buf());
    tokio::task::spawn_blocking(move || {
        let remote = tempfile::Builder::new()
            .prefix("vp-bench-")
            .tempdir_in(&storage)
            .map_err(io_err(format!("{} beschreiben", storage.display())))?;
        std::fs::create_dir_all(&scratch)
            .map_err(io_err(format!("{} anlegen", scratch.display())))?;
        let local = tempfile::Builder::new()
            .prefix("vp-bench-")
            .tempdir_in(&scratch)
            .map_err(io_err(format!("{} beschreiben", scratch.display())))?;
        let mut bytes = 0u64;
        let (mut write_s, mut read_s) = (0.0, 0.0);
        for src in &paths {
            let name = src.file_name().unwrap_or_default();
            let remote_file = remote.path().join(name);
            let t = Instant::now();
            bytes += std::fs::copy(src, &remote_file)
                .map_err(io_err(format!("{} kopieren", src.display())))?;
            write_s += t.elapsed().as_secs_f64();
            let t = Instant::now();
            std::fs::copy(&remote_file, local.path().join(name))
                .map_err(io_err(format!("{} zurückkopieren", remote_file.display())))?;
            read_s += t.elapsed().as_secs_f64();
        }
        let rate = |secs: f64| (secs > 0.0).then(|| mib(bytes) / secs);
        Ok(StorageResult {
            path: storage.display().to_string(),
            bytes,
            write_mb_s: rate(write_s),
            read_mb_s: rate(read_s),
        })
    })
    .await
    .map_err(|e| BenchError::Io {
        what: "Speichermessung".into(),
        source: std::io::Error::other(e.to_string()),
    })?
}

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

/// Argumente von `vp-encoder bench`.
#[derive(Debug, Clone, clap::Args)]
pub struct BenchArgs {
    /// Verzeichnis mit den Testvideos (alle Videodateien darin).
    #[arg(long)]
    pub videos: PathBuf,
    /// Matrix-Datei (TOML), Vorlage: tools/bench-encoder/matrix.example.toml.
    #[arg(long)]
    pub matrix: PathBuf,
    /// Encoder-Konfiguration (JSON, Teilmenge erlaubt); ohne Angabe die Schema-Defaults.
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Markdown-Bericht.
    #[arg(long)]
    pub out: PathBuf,
    /// Zusätzlich Rohergebnisse als JSON.
    #[arg(long)]
    pub json: Option<PathBuf>,
    /// Lokales Arbeitsverzeichnis (SSD). Standard: Temp-Verzeichnis.
    #[arg(long)]
    pub workdir: Option<PathBuf>,
    /// Eingehängte SMB-Freigabe für die Durchsatzmessung (optional).
    #[arg(long)]
    pub storage: Option<PathBuf>,
}

/// Führt `vp-encoder bench` aus.
pub async fn run_cli(args: BenchArgs, tools: ToolPaths) -> anyhow::Result<()> {
    use anyhow::Context;

    let config: EncoderConfig = match &args.config {
        Some(p) => {
            let bytes = std::fs::read(p).with_context(|| format!("{} lesen", p.display()))?;
            vp_common::config::effective_config(Some(&bytes))
                .with_context(|| format!("{} ungültig", p.display()))?
        }
        None => vp_common::config::effective_config(None).context("Schema-Defaults")?,
    };
    let matrix_text = std::fs::read_to_string(&args.matrix)
        .with_context(|| format!("{} lesen", args.matrix.display()))?;
    let matrix = Matrix::parse(&matrix_text, &config)?;

    let caps: Capabilities = detect(&TokioToolInvoker, &tools).await;
    anyhow::ensure!(
        caps.ffmpeg_version.is_some(),
        "ffmpeg nicht gefunden ({})",
        tools.ffmpeg.display()
    );

    let prober = Prober::new(FfprobeRunner::new().with_binary(tools.ffprobe.clone()));
    let paths = list_videos(&args.videos)?;
    let sources = load_sources(&paths, &prober).await?;

    let tempdir;
    let workdir = match &args.workdir {
        Some(p) => p.clone(),
        None => {
            tempdir = tempfile::tempdir().context("Temp-Verzeichnis")?;
            tempdir.path().to_path_buf()
        }
    };

    let decode = FfmpegDecodeRunner::new(tools.ffmpeg.clone())
        .with_timeout(Some(Duration::from_secs(30 * 60)));
    let vmaf = vmaf_supported(&tools.ffmpeg).await;
    if !vmaf {
        eprintln!("Hinweis: ffmpeg ohne libvmaf, VMAF wird als n/a ausgewiesen.");
    }

    let runner = TokioProcessRunner::new(tools.clone());
    let input = BenchInput {
        matrix: &matrix,
        sources: &sources,
        config: &config,
        workdir: &workdir,
        vmaf,
    };
    let runs = run_bench(&input, &runner, &decode, &|msg| eprintln!("Lauf: {msg}")).await;

    let storage = match &args.storage {
        Some(dir) => Some(measure_storage(&sources, dir, &workdir).await?),
        None => None,
    };
    let vmaf_available = runs.iter().any(|r| r.vmaf_min().is_some());
    let report = BenchReport {
        date: chrono::Utc::now().format("%Y-%m-%d").to_string(),
        host: HostInfo::detect(),
        ffmpeg: caps.ffmpeg_version,
        svtav1: caps.svtav1_version,
        xav: caps.xav_version,
        library: matrix.library,
        video_count: sources.len(),
        vmaf_available,
        runs,
        storage,
    };
    std::fs::write(&args.out, report.to_markdown())
        .with_context(|| format!("{} schreiben", args.out.display()))?;
    if let Some(p) = &args.json {
        std::fs::write(p, report.to_json()?)
            .with_context(|| format!("{} schreiben", p.display()))?;
    }
    eprintln!("Bericht: {}", args.out.display());
    Ok(())
}

/// Hat dieses ffmpeg den Filter `libvmaf`?
async fn vmaf_supported(ffmpeg: &Path) -> bool {
    tokio::process::Command::new(ffmpeg)
        .args(["-hide_banner", "-filters"])
        .output()
        .await
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("libvmaf"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::Step;
    use crate::probe_ext::testing::probe;
    use crate::progress::StepProgress;
    use crate::runner::RunError;
    use crate::verify::{DecodeOutput, VerifyError};
    use vp_common::config::effective_config;

    fn config() -> EncoderConfig {
        effective_config(None).unwrap()
    }

    const MATRIX: &str = r#"
parallel_jobs = [2, 1, 2]

[library]
videos = 100
avg_duration_s = 600

[[variant]]
name = "svt-slower"
profile = "av1-svt-essential"
set = { speed = "slower" }

[[variant]]
name = "mainline-p8"
profile = "av1-svt-mainline"
parallel_jobs = [1]
set = { preset = 8, crf = 35 }
"#;

    #[test]
    fn matrix_resolves_overrides_and_jobs() {
        let m = Matrix::parse(MATRIX, &config()).unwrap();
        assert_eq!(m.variants.len(), 2);
        assert_eq!(m.variants[0].parallel_jobs, vec![1, 2]);
        assert_eq!(m.variants[1].parallel_jobs, vec![1]);
        assert_eq!(m.library.videos, 100);
        let Backend::Ffmpeg(p) = &m.variants[1].backend else {
            panic!("expected ffmpeg backend");
        };
        assert_eq!(serde_json::to_value(p).unwrap()["crf"], 35);
        assert_eq!(m.variants[0].backend.tool_name(), "svtav1-essential");
    }

    #[test]
    fn example_matrix_is_valid_for_default_config() {
        let text = include_str!("../../../tools/bench-encoder/matrix.example.toml");
        let m = Matrix::parse(text, &config()).unwrap();
        assert!(m.variants.len() >= 8);
        assert_eq!(m.variants[0].parallel_jobs, vec![1, 2, 3, 4]);
    }

    #[test]
    fn matrix_unknown_profile_names_choices() {
        let text = "[[variant]]\nname = \"x\"\nprofile = \"nope\"\n";
        let err = Matrix::parse(text, &config()).unwrap_err().to_string();
        assert!(err.contains("`x`") && err.contains("`nope`"), "{err}");
        assert!(err.contains("av1-svt-essential"), "{err}");
    }

    #[test]
    fn matrix_rejects_bad_input() {
        let cfg = config();
        let unknown_key = "[[variant]]\nname = \"x\"\nprofile = \"av1-xav\"\nset = { crf = 30 }\n";
        let err = Matrix::parse(unknown_key, &cfg).unwrap_err().to_string();
        assert!(err.contains("`crf`") && err.contains("`xav`"), "{err}");

        let bad_value = "[[variant]]\nname = \"x\"\nprofile = \"av1-svt-essential\"\nset = { speed = \"turbo\" }\n";
        assert!(matches!(
            Matrix::parse(bad_value, &cfg),
            Err(BenchError::InvalidProfile { .. })
        ));

        let dup = "[[variant]]\nname = \"x\"\nprofile = \"av1-xav\"\n[[variant]]\nname = \"x\"\nprofile = \"av1-xav\"\n";
        assert!(matches!(
            Matrix::parse(dup, &cfg),
            Err(BenchError::DuplicateVariant(_))
        ));
        assert!(matches!(
            Matrix::parse("", &cfg),
            Err(BenchError::NoVariants)
        ));
        let zero = "parallel_jobs = [0]\n[[variant]]\nname = \"x\"\nprofile = \"av1-xav\"\n";
        assert!(matches!(
            Matrix::parse(zero, &cfg),
            Err(BenchError::ZeroParallelJobs(_))
        ));
        assert!(matches!(
            Matrix::parse("[[variant]]\nname = 1\n", &cfg),
            Err(BenchError::MatrixSyntax(_))
        ));
    }

    fn video(name: &str, dur: f64, frames: u64, src: u64, out: Option<u64>) -> VideoResult {
        VideoResult {
            name: name.into(),
            duration_s: dur,
            frames: Some(frames),
            source_bytes: src,
            output_bytes: out,
            encode_s: out.map(|_| 1.0),
            vmaf_min: out.map(|_| 90.0),
            vmaf_mean: out.map(|_| 95.0),
            error: out.is_none().then(|| "boom".to_string()),
        }
    }

    #[test]
    fn aggregation_sums_only_successes() {
        let run = RunResult {
            variant: "v".into(),
            profile: "p".into(),
            tool: "ffmpeg".into(),
            parallel_jobs: 2,
            wall_s: 20.0,
            videos: vec![
                video("a", 100.0, 2500, 1000, Some(400)),
                video("b", 300.0, 7500, 3000, Some(1100)),
                video("c", 50.0, 1250, 500, None),
            ],
        };
        assert_eq!(run.frames(), 10_000);
        assert_eq!(run.fps(), Some(500.0));
        assert_eq!(run.media_s(), 400.0);
        assert_eq!(run.realtime_factor(), Some(20.0));
        assert_eq!(run.source_bytes(), 4000);
        assert_eq!(run.output_bytes(), 1500);
        assert_eq!(run.size_ratio(), Some(0.375));
        assert_eq!(run.failures(), 1);
        assert_eq!(run.vmaf_min(), Some(90.0));
        // 100 × 600 s / 20× / 86 400 s
        let lib = Library {
            videos: 100,
            avg_duration_s: 600.0,
        };
        let days = run.library_days(&lib).unwrap();
        assert!((days - 100.0 * 600.0 / 20.0 / 86_400.0).abs() < 1e-12);
    }

    #[test]
    fn aggregation_handles_empty_run() {
        let run = RunResult {
            variant: "v".into(),
            profile: "p".into(),
            tool: "ffmpeg".into(),
            parallel_jobs: 1,
            wall_s: 0.0,
            videos: vec![],
        };
        assert_eq!(run.fps(), None);
        assert_eq!(run.size_ratio(), None);
        assert_eq!(run.library_days(&Library::default()), None);
    }

    /// Schreibt eine Ausgabedatei fester Größe an das letzte Argument.
    struct FakeRunner {
        fail_name: Option<&'static str>,
    }

    impl ProcessRunner for FakeRunner {
        async fn run_step<'a>(
            &'a self,
            step: &'a Step,
            _on_progress: &'a mut (dyn FnMut(StepProgress) + Send),
            _cancel: &'a CancelToken,
        ) -> Result<(), RunError> {
            let args = &step.pipeline[0].args;
            if self
                .fail_name
                .is_some_and(|n| args.iter().any(|a| a.contains(n)))
            {
                return Err(RunError::Cancelled);
            }
            std::fs::write(args.last().unwrap(), vec![0u8; 1000]).unwrap();
            Ok(())
        }
    }

    struct FakeDecode(bool);

    impl DecodeRunner for FakeDecode {
        async fn decode(&self, _: &Path) -> Result<DecodeOutput, VerifyError> {
            unreachable!("bench never decodes")
        }
        async fn vmaf(
            &self,
            _: &Path,
            _: &Path,
            _: f64,
            _: f64,
        ) -> Result<DecodeOutput, VerifyError> {
            Ok(DecodeOutput {
                exit_code: Some(0),
                success: self.0,
                stderr: "VMAF score: 91.5\n".into(),
            })
        }
    }

    fn source(dir: &Path, name: &str) -> Source {
        let path = dir.join(name);
        std::fs::write(&path, vec![1u8; 4000]).unwrap();
        Source {
            path,
            name: name.into(),
            probe: probe(),
            bytes: 4000,
        }
    }

    async fn bench(vmaf_ok: bool, fail: Option<&'static str>) -> Vec<RunResult> {
        let dir = tempfile::tempdir().unwrap();
        let sources = vec![source(dir.path(), "a.mkv"), source(dir.path(), "b.mkv")];
        let matrix = Matrix::parse(
            "parallel_jobs = [1, 2]\n[[variant]]\nname = \"m\"\nprofile = \"av1-svt-mainline\"\n",
            &config(),
        )
        .unwrap();
        let work = dir.path().join("work");
        let cfg = config();
        let input = BenchInput {
            matrix: &matrix,
            sources: &sources,
            config: &cfg,
            workdir: &work,
            vmaf: true,
        };
        run_bench(
            &input,
            &FakeRunner { fail_name: fail },
            &FakeDecode(vmaf_ok),
            &|_| {},
        )
        .await
    }

    #[tokio::test]
    async fn run_bench_collects_runs_per_job_count() {
        let runs = bench(true, None).await;
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].parallel_jobs, 1);
        assert_eq!(runs[1].parallel_jobs, 2);
        for r in &runs {
            assert_eq!(r.videos.len(), 2);
            assert_eq!(r.failures(), 0);
            assert_eq!(r.output_bytes(), 2000);
            assert_eq!(r.frames(), 500);
            assert_eq!(r.vmaf_min(), Some(91.5));
        }
    }

    #[tokio::test]
    async fn run_bench_reports_failures_and_missing_vmaf() {
        let runs = bench(false, Some("a.mkv")).await;
        for r in &runs {
            assert_eq!(r.failures(), 1);
            assert_eq!(r.videos[0].output_bytes, None);
            assert!(r.videos[0].error.is_some());
            assert_eq!(r.vmaf_min(), None, "failed VMAF samples are n/a, not 0");
        }
    }

    #[tokio::test]
    async fn storage_measurement_copies_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let sources = vec![source(dir.path(), "a.mkv")];
        let storage = tempfile::tempdir().unwrap();
        let scratch = dir.path().join("scratch");
        let res = measure_storage(&sources, storage.path(), &scratch)
            .await
            .unwrap();
        assert_eq!(res.bytes, 4000);
        assert_eq!(std::fs::read_dir(storage.path()).unwrap().count(), 0);
    }

    #[test]
    fn list_videos_filters_by_extension() {
        let dir = tempfile::tempdir().unwrap();
        for n in ["b.mkv", "a.MP4", "notes.txt"] {
            std::fs::write(dir.path().join(n), b"x").unwrap();
        }
        let names: Vec<_> = list_videos(dir.path())
            .unwrap()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["a.MP4", "b.mkv"]);
        let empty = tempfile::tempdir().unwrap();
        assert!(matches!(
            list_videos(empty.path()),
            Err(BenchError::NoVideos(_))
        ));
    }
}
