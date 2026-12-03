//! Verifikation der Ergebnisdatei (Design-Doc 6.6).
//!
//! Pflichtschritte nach dem Encoding:
//! 1. vollständiger Dekodier-Durchlauf (`ffmpeg -v error -xerror … -f null -`);
//!    jede Ausgabe auf stderr oder Exit ≠ 0 ist ein Fehler,
//! 2. Strukturprüfung per `ffprobe` (Zielcodec, Videostream, Dauer, Audiospuren),
//! 3. Größenregel (`keep_original_if_larger`),
//! 4. optional VMAF-Stichprobe (rein informativ).
//!
//! Die Bewertung ([`judge_decode`], [`check_structure`], [`size_decision`]) besteht
//! aus reinen Funktionen; Prozesse stecken hinter [`DecodeRunner`] und
//! [`ProbeRunner`]. Events sendet dieses Modul nicht – das macht der Job-Runner.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::io::AsyncReadExt;
use vp_common::probe::{FfprobeRunner, ProbeError, ProbeInfo, ProbeRunner, Prober};

use crate::config::{EncoderConfig, EncoderConfigExt, ToolPaths, VerifySettings};
use crate::plan::{EncodePlan, PlanMode};

/// Maximale Länge des `detail`-Textes.
const MAX_DETAIL_CHARS: usize = 2000;
/// Maximal gelesene stderr-Bytes eines Laufs.
const MAX_STDERR_BYTES: usize = 64 * 1024;
/// Länge eines VMAF-Ausschnitts in Sekunden.
pub(crate) const VMAF_SAMPLE_LEN_S: f64 = 10.0;
/// Lage der VMAF-Ausschnitte relativ zur Dauer.
pub(crate) const VMAF_SAMPLE_POSITIONS: [f64; 3] = [0.25, 0.5, 0.75];

/// Fehlgeschlagene Prüfung. Serialisiert wie das Enum in
/// `schemas/events/verify.failed.v1.schema.json` (`failed_checks`).
/// Die Reihenfolge der Varianten ist die Reihenfolge in Berichten.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifyCheck {
    Decode,
    VideoCodec,
    VideoStream,
    Duration,
    AudioStreams,
}

/// Infrastrukturfehler, die **kein** Prüfergebnis sind.
#[derive(Debug, thiserror::Error)]
pub enum VerifyError {
    #[error("failed to start {binary}: {source}")]
    Spawn {
        binary: String,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to read metadata of {path}: {source}")]
    Metadata {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Erwartete Eigenschaften der Ergebnisdatei.
#[derive(Debug, Clone, PartialEq)]
pub struct VerifyExpectation {
    pub video_codec: String,
    pub duration_s: f64,
    pub audio_streams: usize,
    pub max_duration_diff_s: f64,
}

impl VerifyExpectation {
    /// Leitet die Erwartung aus Plan und Quell-Probe ab. `None`, wenn die
    /// Quelldauer unbekannt (0) ist, dann ist keine Dauerprüfung möglich.
    pub fn from_plan(plan: &EncodePlan, source: &ProbeInfo, cfg: &VerifySettings) -> Option<Self> {
        (source.duration_s > 0.0).then(|| Self {
            video_codec: plan.video_codec.clone(),
            duration_s: source.duration_s,
            audio_streams: plan.stream_map.audio.len(),
            max_duration_diff_s: cfg.max_duration_diff_s,
        })
    }
}

/// Entscheidung der Größenregel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SizeDecision {
    /// Ergebnis behalten.
    KeepResult,
    /// Ergebnis ist nicht klein genug: verwerfen, die Bibliotheksdatei bleibt
    /// (`vp.encode.skipped`, Design-Doc 6.6).
    Skip,
}

/// Größenregel (6.6, v0.7): Ein **Encoding** wird nur behalten, wenn es mindestens
/// `min_saving_percent` Prozent kleiner ist als die Quelle (Bibliotheksdatei). Sonst
/// [`SizeDecision::Skip`], sofern `keep_original_if_larger` gesetzt ist. „Nicht kleiner“
/// ist immer `Skip` (auch bei 0 %); genau `min_saving_percent` kleiner behält das Ergebnis.
/// Ein Remux-Ergebnis bleibt immer erhalten.
pub fn size_decision(
    source_bytes: u64,
    result_bytes: u64,
    mode: PlanMode,
    keep_original_if_larger: bool,
    min_saving_percent: f64,
) -> SizeDecision {
    let threshold = source_bytes as f64 * (1.0 - min_saving_percent / 100.0);
    let not_small_enough = result_bytes >= source_bytes || result_bytes as f64 > threshold;
    if mode == PlanMode::Encode && keep_original_if_larger && not_small_enough {
        SizeDecision::Skip
    } else {
        SizeDecision::KeepResult
    }
}

/// Ausgabe eines ffmpeg-Laufs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DecodeOutput {
    pub exit_code: Option<i32>,
    pub success: bool,
    pub stderr: String,
}

/// Führt die ffmpeg-Läufe der Verifikation aus. In Tests durch eine Attrappe ersetzbar.
pub trait DecodeRunner: Send + Sync {
    /// Vollständiger Dekodier-Durchlauf. Ein Timeout ist ein Ergebnis
    /// (`success = false`), kein [`VerifyError`].
    fn decode(&self, path: &Path)
    -> impl Future<Output = Result<DecodeOutput, VerifyError>> + Send;

    /// VMAF eines Ausschnitts (Ergebnis gegen Original).
    fn vmaf(
        &self,
        original: &Path,
        result: &Path,
        start_s: f64,
        len_s: f64,
    ) -> impl Future<Output = Result<DecodeOutput, VerifyError>> + Send;
}

/// Argumente des Dekodier-Durchlaufs.
pub fn decode_args(path: &Path) -> Vec<String> {
    ["-hide_banner", "-nostdin", "-v", "error", "-xerror", "-i"]
        .iter()
        .map(|s| (*s).to_string())
        .chain([
            path.display().to_string(),
            "-map".into(),
            "0".into(),
            "-f".into(),
            "null".into(),
            "-".into(),
        ])
        .collect()
}

/// Argumente der VMAF-Stichprobe: Eingang 0 = Ergebnis (distorted), 1 = Original (reference).
pub fn vmaf_args(original: &Path, result: &Path, start_s: f64, len_s: f64) -> Vec<String> {
    let mut args: Vec<String> = ["-hide_banner", "-nostdin", "-v", "info"]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    for input in [result, original] {
        args.extend([
            "-ss".into(),
            format!("{start_s:.3}"),
            "-t".into(),
            format!("{len_s:.3}"),
            "-i".into(),
            input.display().to_string(),
        ]);
    }
    args.extend([
        "-lavfi".into(),
        "[0:v][1:v]libvmaf".into(),
        "-f".into(),
        "null".into(),
        "-".into(),
    ]);
    args
}

/// Liest `VMAF score: 93.41` aus der ffmpeg-Ausgabe.
pub fn parse_vmaf_score(stderr: &str) -> Option<f64> {
    stderr.lines().rev().find_map(|line| {
        let rest = line.split("VMAF score:").nth(1)?;
        rest.trim().parse::<f64>().ok()
    })
}

/// Bewertet den Dekodier-Durchlauf: Fehler bei Exit ≠ 0 **oder** jeder Ausgabe
/// auf stderr (auch bei Exit 0). Rückgabe im Fehlerfall: gekürzter Auszug.
pub fn judge_decode(out: &DecodeOutput) -> Result<(), String> {
    let stderr = out.stderr.trim();
    if out.success && stderr.is_empty() {
        return Ok(());
    }
    let status = match out.exit_code {
        Some(code) => format!("ffmpeg exit {code}"),
        None => "ffmpeg ended without exit code".to_string(),
    };
    let msg = if stderr.is_empty() {
        status
    } else if out.success {
        format!("ffmpeg reported errors despite exit 0: {stderr}")
    } else {
        format!("{status}: {stderr}")
    };
    Err(truncate(&msg, MAX_DETAIL_CHARS))
}

/// Strukturprüfung der Ergebnisdatei gegen die Erwartung.
pub fn check_structure(result: &ProbeInfo, exp: &VerifyExpectation) -> Vec<(VerifyCheck, String)> {
    let mut failed = Vec::new();
    if !result.video_codec.eq_ignore_ascii_case(&exp.video_codec) {
        failed.push((
            VerifyCheck::VideoCodec,
            format!(
                "video codec {} instead of {}",
                result.video_codec, exp.video_codec
            ),
        ));
    }
    let diff = (result.duration_s - exp.duration_s).abs();
    if diff > exp.max_duration_diff_s {
        failed.push((
            VerifyCheck::Duration,
            format!(
                "duration {:.3} s differs by {diff:.3} s from expected {:.3} s (max {:.3} s)",
                result.duration_s, exp.duration_s, exp.max_duration_diff_s
            ),
        ));
    }
    if result.audio_streams.len() != exp.audio_streams {
        failed.push((
            VerifyCheck::AudioStreams,
            format!(
                "{} audio streams instead of {}",
                result.audio_streams.len(),
                exp.audio_streams
            ),
        ));
    }
    failed
}

/// Eingabe von [`Verifier::verify`]. Pfade sind echte Dateisystempfade.
#[derive(Debug, Clone, Copy)]
pub struct VerifyInput<'a> {
    pub original: &'a Path,
    pub original_bytes: u64,
    pub result: &'a Path,
    pub mode: PlanMode,
    pub expect: &'a VerifyExpectation,
}

/// Ergebnis der Verifikation.
// `ProbeInfo` is large but the report is short-lived and never stored in bulk.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum VerifyReport {
    Passed {
        result: ProbeInfo,
        size: SizeDecision,
        /// Size of the verified result file.
        result_bytes: u64,
        vmaf: Option<f64>,
    },
    Failed {
        failed_checks: Vec<VerifyCheck>,
        detail: String,
    },
}

/// Führt die Verifikation aus.
#[derive(Debug, Clone)]
pub struct Verifier<D, P = FfprobeRunner> {
    decode: D,
    prober: Prober<P>,
    settings: VerifySettings,
    keep_original_if_larger: bool,
    min_saving_percent: f64,
}

impl Verifier<FfmpegDecodeRunner, FfprobeRunner> {
    /// Echte Werkzeuge nach `tools`, Einstellungen aus `cfg`.
    pub fn from_config(cfg: &EncoderConfig, tools: &ToolPaths) -> Self {
        Self::new(
            FfmpegDecodeRunner::new(tools.ffmpeg.clone()),
            Prober::new(FfprobeRunner::new().with_binary(tools.ffprobe.clone())),
            cfg.verify_settings(),
            cfg.keep_original_if_larger,
            cfg.min_saving_percent,
        )
    }
}

impl<D: DecodeRunner, P: ProbeRunner> Verifier<D, P> {
    pub fn new(
        decode: D,
        prober: Prober<P>,
        settings: VerifySettings,
        keep_original_if_larger: bool,
        min_saving_percent: f64,
    ) -> Self {
        Self {
            decode,
            prober,
            settings,
            keep_original_if_larger,
            min_saving_percent,
        }
    }

    /// Prüft die Ergebnisdatei. Reihenfolge: Dekodieren → Struktur → Größe → VMAF.
    /// Ein Dekodier-Fehler bricht nicht ab, damit `failed_checks` vollständig ist.
    pub async fn verify(&self, input: VerifyInput<'_>) -> Result<VerifyReport, VerifyError> {
        let started = Instant::now();
        let mut failures: Vec<(VerifyCheck, String)> = Vec::new();

        let decoded = self.decode.decode(input.result).await?;
        if let Err(detail) = judge_decode(&decoded) {
            failures.push((VerifyCheck::Decode, detail));
        }

        let probed = match self.prober.probe(input.result).await {
            Ok(info) => {
                failures.extend(check_structure(&info, input.expect));
                Some(info)
            }
            Err(ProbeError::NoVideoStream) => {
                failures.push((VerifyCheck::VideoStream, "no video stream".into()));
                None
            }
            Err(err) => {
                failures.push((VerifyCheck::VideoStream, format!("probe failed: {err}")));
                None
            }
        };

        let report = match (probed, failures.is_empty()) {
            (Some(result), true) => {
                let result_bytes = tokio::fs::metadata(input.result)
                    .await
                    .map_err(|source| VerifyError::Metadata {
                        path: input.result.to_path_buf(),
                        source,
                    })?
                    .len();
                let size = size_decision(
                    input.original_bytes,
                    result_bytes,
                    input.mode,
                    self.keep_original_if_larger,
                    self.min_saving_percent,
                );
                let vmaf = if self.settings.sample_vmaf && size == SizeDecision::KeepResult {
                    self.sample_vmaf(input.original, input.result, result.duration_s)
                        .await
                } else {
                    None
                };
                VerifyReport::Passed {
                    result,
                    size,
                    result_bytes,
                    vmaf,
                }
            }
            _ => {
                failures.sort_by_key(|(check, _)| *check);
                failures.dedup_by_key(|(check, _)| *check);
                let failed_checks = failures.iter().map(|(c, _)| *c).collect();
                let detail = failures
                    .iter()
                    .map(|(_, d)| d.as_str())
                    .collect::<Vec<_>>()
                    .join("; ");
                VerifyReport::Failed {
                    failed_checks,
                    detail: truncate(&detail, MAX_DETAIL_CHARS),
                }
            }
        };
        tracing::info!(
            video = %input.result.display(),
            passed = matches!(report, VerifyReport::Passed { .. }),
            elapsed_ms = started.elapsed().as_millis() as u64,
            "verification finished"
        );
        Ok(report)
    }

    /// Minimum der VMAF-Werte dreier Ausschnitte; Fehler sind nie ein fehlgeschlagener Check.
    async fn sample_vmaf(&self, original: &Path, result: &Path, duration_s: f64) -> Option<f64> {
        let len = VMAF_SAMPLE_LEN_S.min(duration_s);
        if len <= 0.0 {
            return None;
        }
        let mut min: Option<f64> = None;
        for pos in VMAF_SAMPLE_POSITIONS {
            let start = (duration_s * pos).min(duration_s - len).max(0.0);
            let score = match self.decode.vmaf(original, result, start, len).await {
                Ok(out) if out.success => parse_vmaf_score(&out.stderr),
                Ok(out) => {
                    tracing::warn!(stderr = %truncate(out.stderr.trim(), 300), "VMAF run failed");
                    None
                }
                Err(err) => {
                    tracing::warn!(%err, "VMAF run could not start");
                    None
                }
            };
            let Some(score) = score else {
                tracing::warn!(start_s = start, "no VMAF score, skipping sample");
                return None;
            };
            min = Some(min.map_or(score, |m| m.min(score)));
        }
        min
    }
}

/// Echter Aufruf von `ffmpeg`.
#[derive(Debug, Clone)]
pub struct FfmpegDecodeRunner {
    ffmpeg: PathBuf,
    timeout: Option<Duration>,
}

impl FfmpegDecodeRunner {
    /// Ohne Zeitgrenze für den Dekodier-Durchlauf (Dauer hängt von der Videolänge ab).
    pub fn new(ffmpeg: impl Into<PathBuf>) -> Self {
        Self {
            ffmpeg: ffmpeg.into(),
            timeout: None,
        }
    }

    pub fn with_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.timeout = timeout;
        self
    }

    async fn run(&self, args: Vec<String>) -> Result<DecodeOutput, VerifyError> {
        let spawn_err = |source| VerifyError::Spawn {
            binary: self.ffmpeg.display().to_string(),
            source,
        };
        let mut child = tokio::process::Command::new(&self.ffmpeg)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(spawn_err)?;
        let mut stderr = child.stderr.take().expect("stderr is piped");

        let work = async {
            // Bis EOF lesen (Pipe nie volllaufen lassen), aber nur den Anfang behalten.
            let mut kept = Vec::new();
            let mut buf = [0u8; 8192];
            loop {
                let n = stderr.read(&mut buf).await?;
                if n == 0 {
                    break;
                }
                let room = MAX_STDERR_BYTES.saturating_sub(kept.len());
                kept.extend_from_slice(&buf[..n.min(room)]);
            }
            let status = child.wait().await?;
            Ok::<_, std::io::Error>((status, kept))
        };
        let done = match self.timeout {
            Some(limit) => match tokio::time::timeout(limit, work).await {
                Ok(res) => res,
                Err(_) => {
                    return Ok(DecodeOutput {
                        exit_code: None,
                        success: false,
                        stderr: format!("timeout after {} s", limit.as_secs()),
                    });
                }
            },
            None => work.await,
        };
        let (status, kept) = done.map_err(spawn_err)?;
        Ok(DecodeOutput {
            exit_code: status.code(),
            success: status.success(),
            stderr: String::from_utf8_lossy(&kept).into_owned(),
        })
    }
}

impl DecodeRunner for FfmpegDecodeRunner {
    async fn decode(&self, path: &Path) -> Result<DecodeOutput, VerifyError> {
        self.run(decode_args(path)).await
    }

    async fn vmaf(
        &self,
        original: &Path,
        result: &Path,
        start_s: f64,
        len_s: f64,
    ) -> Result<DecodeOutput, VerifyError> {
        self.run(vmaf_args(original, result, start_s, len_s)).await
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use vp_common::probe::RawProbeOutput;

    const H264_JSON: &str = include_str!("../../common/tests/fixtures/probe/h264_mp4.json");
    const VERIFY_FAILED_SCHEMA: &str =
        include_str!("../../../schemas/events/verify.failed.v1.schema.json");

    struct FakeProbe(RawProbeOutput);

    impl ProbeRunner for FakeProbe {
        async fn run(&self, _path: &Path) -> Result<RawProbeOutput, ProbeError> {
            Ok(self.0.clone())
        }
    }

    fn probe_ok(json: &str) -> FakeProbe {
        FakeProbe(RawProbeOutput {
            success: true,
            exit_code: Some(0),
            stdout: json.as_bytes().to_vec(),
            stderr: String::new(),
        })
    }

    fn decode_ok() -> DecodeOutput {
        DecodeOutput {
            exit_code: Some(0),
            success: true,
            stderr: String::new(),
        }
    }

    struct FakeDecode {
        decode: DecodeOutput,
        vmaf: Mutex<Vec<Result<DecodeOutput, ()>>>,
    }

    impl FakeDecode {
        fn new(decode: DecodeOutput) -> Self {
            Self {
                decode,
                vmaf: Mutex::new(Vec::new()),
            }
        }
    }

    impl DecodeRunner for FakeDecode {
        async fn decode(&self, _path: &Path) -> Result<DecodeOutput, VerifyError> {
            Ok(self.decode.clone())
        }

        async fn vmaf(
            &self,
            _o: &Path,
            _r: &Path,
            _s: f64,
            _l: f64,
        ) -> Result<DecodeOutput, VerifyError> {
            match self.vmaf.lock().unwrap().remove(0) {
                Ok(out) => Ok(out),
                Err(()) => Err(VerifyError::Spawn {
                    binary: "ffmpeg".into(),
                    source: std::io::Error::other("boom"),
                }),
            }
        }
    }

    fn vmaf_out(score: f64) -> Result<DecodeOutput, ()> {
        Ok(DecodeOutput {
            exit_code: Some(0),
            success: true,
            stderr: format!("[Parsed_libvmaf_0 @ 0x1] VMAF score: {score}\n"),
        })
    }

    /// Erwartung passend zur Fixture (h264, 2,002 s, 2 Audiospuren).
    fn expectation() -> VerifyExpectation {
        VerifyExpectation {
            video_codec: "h264".into(),
            duration_s: 2.002,
            audio_streams: 2,
            max_duration_diff_s: 1.0,
        }
    }

    fn fixture_info() -> ProbeInfo {
        vp_common::probe::parse_probe_json(H264_JSON.as_bytes()).unwrap()
    }

    fn settings(sample_vmaf: bool) -> VerifySettings {
        VerifySettings {
            max_duration_diff_s: 1.0,
            sample_vmaf,
        }
    }

    async fn run_verify(
        decode: FakeDecode,
        probe: FakeProbe,
        sample_vmaf: bool,
        exp: &VerifyExpectation,
        mode: PlanMode,
        original_bytes: u64,
    ) -> VerifyReport {
        // Die Ergebnisdatei muss für die Größenprüfung existieren.
        let dir = tempfile::tempdir().unwrap();
        let result = dir.path().join("out.mp4");
        std::fs::write(&result, vec![0u8; 1000]).unwrap();
        let verifier = Verifier::new(decode, Prober::new(probe), settings(sample_vmaf), true, 0.0);
        verifier
            .verify(VerifyInput {
                original: Path::new("orig.mkv"),
                original_bytes,
                result: &result,
                mode,
                expect: exp,
            })
            .await
            .unwrap()
    }

    #[test]
    fn judge_decode_fails_on_nonzero_exit() {
        let out = DecodeOutput {
            exit_code: Some(1),
            success: false,
            stderr: String::new(),
        };
        assert!(judge_decode(&out).unwrap_err().contains("exit 1"));
    }

    #[test]
    fn judge_decode_fails_on_stderr_with_exit_zero() {
        let out = DecodeOutput {
            exit_code: Some(0),
            success: true,
            stderr: "[h264 @ 0x1] error while decoding MB\n".into(),
        };
        let detail = judge_decode(&out).unwrap_err();
        assert!(detail.contains("error while decoding MB"), "{detail}");
    }

    #[test]
    fn judge_decode_passes_on_silence() {
        assert_eq!(judge_decode(&decode_ok()), Ok(()));
        let blank = DecodeOutput {
            stderr: " \n".into(),
            ..decode_ok()
        };
        assert_eq!(judge_decode(&blank), Ok(()));
    }

    #[test]
    fn judge_decode_truncates_detail() {
        let out = DecodeOutput {
            exit_code: Some(1),
            success: false,
            stderr: "x".repeat(10_000),
        };
        assert!(judge_decode(&out).unwrap_err().chars().count() <= MAX_DETAIL_CHARS + 1);
    }

    #[test]
    fn structure_passes_for_matching_file() {
        assert!(check_structure(&fixture_info(), &expectation()).is_empty());
    }

    #[test]
    fn structure_detects_wrong_codec() {
        let exp = VerifyExpectation {
            video_codec: "av1".into(),
            ..expectation()
        };
        let failed = check_structure(&fixture_info(), &exp);
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].0, VerifyCheck::VideoCodec);
        // Groß-/Kleinschreibung egal.
        let exp = VerifyExpectation {
            video_codec: "H264".into(),
            ..expectation()
        };
        assert!(check_structure(&fixture_info(), &exp).is_empty());
    }

    #[test]
    fn structure_duration_boundary() {
        let info = fixture_info();
        let at = |diff: f64| {
            let exp = VerifyExpectation {
                duration_s: info.duration_s + diff,
                ..expectation()
            };
            check_structure(&info, &exp)
        };
        assert!(at(1.0).is_empty(), "genau 1,0 s ist erlaubt");
        assert!(at(-1.0).is_empty());
        let failed = at(1.5);
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].0, VerifyCheck::Duration);
        assert_eq!(at(-1.5)[0].0, VerifyCheck::Duration);
    }

    #[test]
    fn structure_detects_audio_count_mismatch() {
        let exp = VerifyExpectation {
            audio_streams: 1,
            ..expectation()
        };
        let failed = check_structure(&fixture_info(), &exp);
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].0, VerifyCheck::AudioStreams);
    }

    #[tokio::test]
    async fn missing_video_stream_maps_to_video_stream_check() {
        let json = include_str!("../../common/tests/fixtures/probe/audio_only_m4a.json");
        let report = run_verify(
            FakeDecode::new(decode_ok()),
            probe_ok(json),
            false,
            &expectation(),
            PlanMode::Encode,
            2000,
        )
        .await;
        let VerifyReport::Failed { failed_checks, .. } = report else {
            panic!("erwartet Failed");
        };
        assert_eq!(failed_checks, vec![VerifyCheck::VideoStream]);
    }

    #[tokio::test]
    async fn probe_failure_maps_to_video_stream_check() {
        let probe = FakeProbe(RawProbeOutput {
            success: false,
            exit_code: Some(1),
            stdout: Vec::new(),
            stderr: "moov atom not found".into(),
        });
        let report = run_verify(
            FakeDecode::new(decode_ok()),
            probe,
            false,
            &expectation(),
            PlanMode::Encode,
            2000,
        )
        .await;
        let VerifyReport::Failed {
            failed_checks,
            detail,
        } = report
        else {
            panic!("erwartet Failed");
        };
        assert_eq!(failed_checks, vec![VerifyCheck::VideoStream]);
        assert!(detail.contains("moov atom"), "{detail}");
    }

    #[tokio::test]
    async fn collects_all_failed_checks() {
        let bad_decode = DecodeOutput {
            exit_code: Some(1),
            success: false,
            stderr: "Invalid data found".into(),
        };
        let exp = VerifyExpectation {
            duration_s: 10.0,
            ..expectation()
        };
        let report = run_verify(
            FakeDecode::new(bad_decode),
            probe_ok(H264_JSON),
            false,
            &exp,
            PlanMode::Encode,
            2000,
        )
        .await;
        let VerifyReport::Failed {
            failed_checks,
            detail,
        } = report
        else {
            panic!("erwartet Failed");
        };
        assert_eq!(
            failed_checks,
            vec![VerifyCheck::Decode, VerifyCheck::Duration]
        );
        assert!(detail.contains("Invalid data found"));
        assert!(detail.contains("duration"));
    }

    #[tokio::test]
    async fn passes_and_decides_size() {
        let report = run_verify(
            FakeDecode::new(decode_ok()),
            probe_ok(H264_JSON),
            false,
            &expectation(),
            PlanMode::Encode,
            2000,
        )
        .await;
        let VerifyReport::Passed {
            result, size, vmaf, ..
        } = report
        else {
            panic!("erwartet Passed");
        };
        assert_eq!(result.video_codec, "h264");
        assert_eq!(size, SizeDecision::KeepResult);
        assert_eq!(vmaf, None);

        // Ergebnis (1000 B) größer als Original (500 B) → verwerfen.
        let report = run_verify(
            FakeDecode::new(decode_ok()),
            probe_ok(H264_JSON),
            false,
            &expectation(),
            PlanMode::Encode,
            500,
        )
        .await;
        assert!(matches!(
            report,
            VerifyReport::Passed {
                size: SizeDecision::Skip,
                result_bytes: 1000,
                ..
            }
        ));
    }

    #[test]
    fn size_decision_rules() {
        use PlanMode::{Encode, Remux};
        use SizeDecision::{KeepResult, Skip};
        // 0 %: equal size is skipped, one byte smaller is kept.
        assert_eq!(size_decision(100, 100, Encode, true, 0.0), Skip);
        assert_eq!(size_decision(100, 99, Encode, true, 0.0), KeepResult);
        assert_eq!(size_decision(100, 101, Encode, true, 0.0), Skip);
        // 10 %: exactly 90 % is kept, just above is skipped.
        assert_eq!(size_decision(100, 90, Encode, true, 10.0), KeepResult);
        assert_eq!(size_decision(100, 91, Encode, true, 10.0), Skip);
        assert_eq!(size_decision(100, 50, Encode, true, 10.0), KeepResult);
        // The rule can be switched off, and remux results are always kept.
        assert_eq!(size_decision(100, 101, Encode, false, 10.0), KeepResult);
        assert_eq!(size_decision(100, 101, Remux, true, 10.0), KeepResult);
    }

    #[test]
    fn parse_vmaf_score_finds_value() {
        let text = "frame=1\n[Parsed_libvmaf_0 @ 0x55] VMAF score: 93.410000\n";
        assert_eq!(parse_vmaf_score(text), Some(93.41));
    }

    #[test]
    fn parse_vmaf_score_none_without_score() {
        assert_eq!(parse_vmaf_score(""), None);
        assert_eq!(parse_vmaf_score("VMAF score: n/a"), None);
    }

    #[tokio::test]
    async fn vmaf_takes_minimum_of_samples() {
        let decode = FakeDecode::new(decode_ok());
        *decode.vmaf.lock().unwrap() = vec![vmaf_out(95.0), vmaf_out(90.5), vmaf_out(93.0)];
        let report = run_verify(
            decode,
            probe_ok(H264_JSON),
            true,
            &expectation(),
            PlanMode::Encode,
            2000,
        )
        .await;
        let VerifyReport::Passed { vmaf, .. } = report else {
            panic!("erwartet Passed");
        };
        assert_eq!(vmaf, Some(90.5));
    }

    #[tokio::test]
    async fn vmaf_failure_is_not_a_failed_check() {
        let decode = FakeDecode::new(decode_ok());
        *decode.vmaf.lock().unwrap() = vec![Err(())];
        let report = run_verify(
            decode,
            probe_ok(H264_JSON),
            true,
            &expectation(),
            PlanMode::Encode,
            2000,
        )
        .await;
        let VerifyReport::Passed { vmaf, .. } = report else {
            panic!("erwartet Passed");
        };
        assert_eq!(vmaf, None);

        // ffmpeg ohne libvmaf: Exit ≠ 0.
        let decode = FakeDecode::new(decode_ok());
        *decode.vmaf.lock().unwrap() = vec![Ok(DecodeOutput {
            exit_code: Some(1),
            success: false,
            stderr: "No such filter: 'libvmaf'".into(),
        })];
        let report = run_verify(
            decode,
            probe_ok(H264_JSON),
            true,
            &expectation(),
            PlanMode::Encode,
            2000,
        )
        .await;
        assert!(matches!(report, VerifyReport::Passed { vmaf: None, .. }));
    }

    #[test]
    fn verify_check_serializes_like_schema() {
        let schema: serde_json::Value = serde_json::from_str(VERIFY_FAILED_SCHEMA).unwrap();
        let mut from_schema: Vec<String> = schema["properties"]["failed_checks"]["items"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        let mut ours: Vec<String> = [
            VerifyCheck::Decode,
            VerifyCheck::VideoCodec,
            VerifyCheck::VideoStream,
            VerifyCheck::Duration,
            VerifyCheck::AudioStreams,
        ]
        .iter()
        .map(|c| {
            serde_json::to_value(c)
                .unwrap()
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
        from_schema.sort();
        ours.sort();
        assert_eq!(ours, from_schema);
    }

    #[test]
    fn decode_args_snapshot() {
        let args = decode_args(Path::new("/w/out.mp4"));
        assert_eq!(
            args.join(" "),
            "-hide_banner -nostdin -v error -xerror -i /w/out.mp4 -map 0 -f null -"
        );
    }

    #[test]
    fn vmaf_args_snapshot() {
        let args = vmaf_args(Path::new("orig.mkv"), Path::new("out.mp4"), 5.0, 10.0);
        assert_eq!(
            args.join(" "),
            "-hide_banner -nostdin -v info -ss 5.000 -t 10.000 -i out.mp4 \
             -ss 5.000 -t 10.000 -i orig.mkv -lavfi [0:v][1:v]libvmaf -f null -"
        );
    }

    #[test]
    fn expectation_from_plan_needs_source_duration() {
        use crate::config::Container;
        use crate::mapping::StreamMap;
        let plan = EncodePlan {
            backend: "ffmpeg",
            mode: PlanMode::Encode,
            container: Container::Mp4,
            video_codec: "av1".into(),
            output: "out.mp4".into(),
            sidecars: vec![],
            stream_map: StreamMap {
                container: Container::Mp4,
                audio: vec![crate::mapping::AudioAction::Copy {
                    index: 0,
                    codec: "aac".into(),
                }],
                subtitles: vec![],
                attachments: false,
                sidecars: vec![],
            },
            steps: vec![],
            warnings: vec![],
            requirements: Default::default(),
        };
        let mut source = crate::probe_ext::testing::probe();
        source.duration_s = 12.5;
        let exp = VerifyExpectation::from_plan(&plan, &source, &settings(false)).unwrap();
        assert_eq!(exp.video_codec, "av1");
        assert_eq!(exp.duration_s, 12.5);
        assert_eq!(exp.audio_streams, 1);
        assert_eq!(exp.max_duration_diff_s, 1.0);
        source.duration_s = 0.0;
        assert!(VerifyExpectation::from_plan(&plan, &source, &settings(false)).is_none());
    }
}
