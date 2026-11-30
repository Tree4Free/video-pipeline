//! Reject-Regeln nach der Probe (Design-Doc 5.2).
//!
//! Reine Funktionen ohne I/O: Der Ingest (#20) ruft zuerst [`check_extension`]
//! (spart unnötige `ffprobe`-Läufe), danach den Probe und schließlich
//! [`evaluate_probe`] bzw. [`evaluate`] auf.
//!
//! Ein hängender `ffprobe` ([`ProbeError::Timeout`]) wird als `PROBE_FAILED`
//! gewertet, weil er meist auf eine defekte Datei hindeutet; bei Fehlalarmen
//! unter NAS-Last kann der Ingest einen Retry vorschalten.

use std::path::Path;

use vp_common::generated::RejectReason;
use vp_common::probe::{ProbeError, ProbeInfo};

/// Höchstzahl der stderr-Zeilen im Detailtext.
pub const STDERR_MAX_LINES: usize = 20;
/// Höchstzahl der stderr-Bytes im Detailtext.
pub const STDERR_MAX_BYTES: usize = 2000;

/// Abweisung mit Begründung; geht 1:1 in `vp.video.rejected` (`reason`, `detail`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reject {
    pub reason: RejectReason,
    pub detail: String,
}

/// Konfigurierbare Regeln (`inbox.extensions`, `probe.min_duration_s`).
#[derive(Debug, Clone, PartialEq)]
pub struct RejectRules {
    /// Positivliste: Kleinbuchstaben, ohne führenden Punkt.
    pub extensions: Vec<String>,
    pub min_duration_s: f64,
}

impl RejectRules {
    /// Normalisiert die Endungen (Kleinbuchstaben, ohne führende Punkte).
    pub fn new<I, S>(extensions: I, min_duration_s: f64) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self {
            extensions: extensions
                .into_iter()
                .map(|e| e.as_ref().trim_start_matches('.').to_lowercase())
                .collect(),
            min_duration_s,
        }
    }
}

impl Default for RejectRules {
    /// Entspricht den Defaults aus `schemas/config/analyzer.schema.json`.
    fn default() -> Self {
        Self::new(
            [
                "mp4", "m4v", "mkv", "mov", "avi", "webm", "wmv", "flv", "mpg", "mpeg", "ts",
                "m2ts", "mts", "3gp", "ogv", "vob",
            ],
            10.0,
        )
    }
}

/// Urteil über eine Inbox-Datei.
// `ProbeInfo` is large but the verdict is short-lived and never stored in bulk.
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum Verdict {
    Accept(ProbeInfo),
    Reject(Reject),
    /// Kein Urteil über die Datei möglich (z. B. `ffprobe` nicht startbar):
    /// nicht abweisen, später erneut versuchen.
    Defer {
        detail: String,
    },
}

/// Endung des Dateinamens (nach dem letzten `.`) in Kleinbuchstaben.
///
/// `None` bei fehlender oder leerer Endung; ein führender Punkt allein
/// (`.mp4`) ist keine Endung.
pub fn file_extension(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty() || ext.is_empty() {
        return None;
    }
    Some(ext.to_lowercase())
}

/// Prüft die Endung gegen die Positivliste (ohne Beachtung der Groß-/Kleinschreibung).
pub fn check_extension(path: &Path, rules: &RejectRules) -> Result<(), Reject> {
    let unsupported = |detail: String| Reject {
        reason: RejectReason::UnsupportedExtension,
        detail,
    };
    let Some(ext) = file_extension(path) else {
        return Err(unsupported("Datei hat keine Endung".to_owned()));
    };
    let listed = rules
        .extensions
        .iter()
        .any(|e| e.trim_start_matches('.').to_lowercase() == ext);
    if listed {
        Ok(())
    } else {
        Err(unsupported(format!(
            "Endung „.{ext}“ nicht in der Positivliste"
        )))
    }
}

/// Bewertet das Probe-Ergebnis.
pub fn evaluate_probe(result: Result<ProbeInfo, ProbeError>, rules: &RejectRules) -> Verdict {
    let probe_failed = |detail: String| {
        Verdict::Reject(Reject {
            reason: RejectReason::ProbeFailed,
            detail,
        })
    };
    match result {
        // NaN/∞ wären sonst durch den Vergleich unten „durchgerutscht“.
        Ok(p) if !p.duration_s.is_finite() => probe_failed(format!(
            "Ungültige Dauer in ffprobe-Ausgabe: {}",
            p.duration_s
        )),
        Ok(p) if p.duration_s < rules.min_duration_s => Verdict::Reject(Reject {
            reason: RejectReason::TooShort,
            detail: format!(
                "Dauer {} s kürzer als Mindestdauer {} s",
                p.duration_s, rules.min_duration_s
            ),
        }),
        Ok(p) => Verdict::Accept(p),
        Err(ProbeError::NoVideoStream) => Verdict::Reject(Reject {
            reason: RejectReason::NoVideoStream,
            detail: "Datei enthält keinen Videostream".to_owned(),
        }),
        Err(ProbeError::ProcessFailed { exit_code, stderr }) => {
            let code = exit_code.map_or_else(|| "unbekannt".to_owned(), |c| c.to_string());
            probe_failed(format!(
                "ffprobe fehlgeschlagen (Exit-Code {code}): {}",
                truncate_stderr(&stderr, STDERR_MAX_LINES, STDERR_MAX_BYTES)
            ))
        }
        Err(
            e @ (ProbeError::InvalidJson(_) | ProbeError::MissingField(_) | ProbeError::Timeout(_)),
        ) => probe_failed(e.to_string()),
        Err(e @ ProbeError::Spawn { .. }) => Verdict::Defer {
            detail: e.to_string(),
        },
    }
}

/// Komfortfunktion: erst [`check_extension`], dann [`evaluate_probe`].
///
/// Im Ingest besser erst `check_extension` aufrufen, um unnötige
/// `ffprobe`-Läufe zu sparen.
pub fn evaluate(
    path: &Path,
    probe_result: Result<ProbeInfo, ProbeError>,
    rules: &RejectRules,
) -> Verdict {
    match check_extension(path, rules) {
        Ok(()) => evaluate_probe(probe_result, rules),
        Err(reject) => Verdict::Reject(reject),
    }
}

/// Behält die letzten `max_lines` nicht-leeren Zeilen, höchstens `max_bytes`
/// Bytes (UTF-8-sicher). Wurde gekürzt, steht `"…\n"` voran.
pub fn truncate_stderr(stderr: &str, max_lines: usize, max_bytes: usize) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect();
    let mut truncated = lines.len() > max_lines;
    let mut text = lines[lines.len().saturating_sub(max_lines)..].join("\n");
    if text.len() > max_bytes {
        let mut start = text.len() - max_bytes;
        while !text.is_char_boundary(start) {
            start += 1;
        }
        text = text[start..].to_owned();
        truncated = true;
    }
    if truncated {
        format!("…\n{text}")
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use vp_common::probe::HdrFormat;

    use super::*;

    fn probe_with_duration(d: f64) -> ProbeInfo {
        ProbeInfo {
            container: "matroska,webm".into(),
            video_codec: "h264".into(),
            width: 1920,
            height: 1080,
            fps: Some(25.0),
            bit_depth: Some(8),
            hdr: HdrFormat::Sdr,
            duration_s: d,
            size_bytes: 1000,
            bitrate: None,
            audio_streams: vec![],
            subtitle_streams: vec![],
            cover_art: None,
            extra_video_streams: None,
            attachment_count: None,
            color: None,
            mastering_display: None,
            content_light: None,
            vfr: None,
        }
    }

    fn reject_of(v: Verdict) -> Reject {
        match v {
            Verdict::Reject(r) => r,
            other => panic!("expected reject, got {other:?}"),
        }
    }

    fn json_err() -> serde_json::Error {
        serde_json::from_str::<serde_json::Value>("{").unwrap_err()
    }

    #[test]
    fn accepts_supported_extension_case_insensitive() {
        let rules = RejectRules::default();
        assert!(check_extension(Path::new("a/b.MP4"), &rules).is_ok());
        assert!(check_extension(Path::new("b.Mkv"), &rules).is_ok());
        let upper = RejectRules {
            extensions: vec!["MP4".into(), ".Mkv".into()],
            min_duration_s: 10.0,
        };
        assert!(check_extension(Path::new("x.mp4"), &upper).is_ok());
        assert!(check_extension(Path::new("x.mkv"), &upper).is_ok());
    }

    #[test]
    fn rejects_unknown_extension() {
        let r = check_extension(Path::new("a.txt"), &RejectRules::default()).unwrap_err();
        assert_eq!(r.reason, RejectReason::UnsupportedExtension);
        assert!(r.detail.contains(".txt"));
    }

    #[test]
    fn rejects_missing_extension() {
        for name in ["video", "video.", ".mp4"] {
            let r = check_extension(Path::new(name), &RejectRules::default()).unwrap_err();
            assert_eq!(r.reason, RejectReason::UnsupportedExtension, "{name}");
        }
    }

    #[test]
    fn extension_from_file_name_not_directory() {
        let r = check_extension(Path::new("a.mp4/clip"), &RejectRules::default()).unwrap_err();
        assert_eq!(r.reason, RejectReason::UnsupportedExtension);
        assert_eq!(file_extension(Path::new("a.mp4/clip")), None);
        assert_eq!(file_extension(Path::new("x/clip.MKV")), Some("mkv".into()));
    }

    #[test]
    fn rules_normalize_extension_list() {
        let rules = RejectRules::new([".MP4", "Mkv"], 5.0);
        assert_eq!(rules.extensions, ["mp4", "mkv"]);
    }

    #[test]
    fn too_short_below_minimum() {
        let rules = RejectRules::default();
        let r = reject_of(evaluate_probe(Ok(probe_with_duration(9.5)), &rules));
        assert_eq!(r.reason, RejectReason::TooShort);
        assert_eq!(r.detail, "Dauer 9.5 s kürzer als Mindestdauer 10 s");
        let r = reject_of(evaluate_probe(
            Ok(probe_with_duration(10.0 - 0.001)),
            &rules,
        ));
        assert_eq!(r.reason, RejectReason::TooShort);
    }

    #[test]
    fn non_finite_duration_is_probe_failed() {
        for d in [f64::NAN, f64::INFINITY] {
            let r = reject_of(evaluate_probe(
                Ok(probe_with_duration(d)),
                &RejectRules::default(),
            ));
            assert_eq!(r.reason, RejectReason::ProbeFailed);
        }
    }

    #[test]
    fn exact_minimum_is_accepted() {
        let v = evaluate_probe(Ok(probe_with_duration(10.0)), &RejectRules::default());
        assert!(matches!(v, Verdict::Accept(_)));
    }

    #[test]
    fn zero_minimum_accepts_everything() {
        let rules = RejectRules::new(["mp4"], 0.0);
        let v = evaluate_probe(Ok(probe_with_duration(0.0)), &rules);
        assert!(matches!(v, Verdict::Accept(_)));
    }

    #[test]
    fn no_video_stream_rejected() {
        let r = reject_of(evaluate_probe(
            Err(ProbeError::NoVideoStream),
            &RejectRules::default(),
        ));
        assert_eq!(r.reason, RejectReason::NoVideoStream);
    }

    #[test]
    fn process_failed_is_probe_failed_with_stderr() {
        let stderr = (0..100)
            .map(|i| format!("Zeile {i} ä"))
            .collect::<Vec<_>>()
            .join("\n");
        let r = reject_of(evaluate_probe(
            Err(ProbeError::ProcessFailed {
                exit_code: Some(1),
                stderr,
            }),
            &RejectRules::default(),
        ));
        assert_eq!(r.reason, RejectReason::ProbeFailed);
        assert!(
            r.detail
                .starts_with("ffprobe fehlgeschlagen (Exit-Code 1): …\n")
        );
        assert!(r.detail.contains("Zeile 99 ä"));
        assert!(!r.detail.contains("Zeile 10 ä"));
    }

    #[test]
    fn invalid_json_is_probe_failed() {
        let r = reject_of(evaluate_probe(
            Err(ProbeError::InvalidJson(json_err())),
            &RejectRules::default(),
        ));
        assert_eq!(r.reason, RejectReason::ProbeFailed);
    }

    #[test]
    fn missing_field_is_probe_failed() {
        let r = reject_of(evaluate_probe(
            Err(ProbeError::MissingField("duration")),
            &RejectRules::default(),
        ));
        assert_eq!(r.reason, RejectReason::ProbeFailed);
        assert!(r.detail.contains("duration"));
    }

    #[test]
    fn timeout_is_probe_failed() {
        let r = reject_of(evaluate_probe(
            Err(ProbeError::Timeout(Duration::from_secs(60))),
            &RejectRules::default(),
        ));
        assert_eq!(r.reason, RejectReason::ProbeFailed);
    }

    #[test]
    fn spawn_error_defers() {
        let err = ProbeError::Spawn {
            binary: "ffprobe".into(),
            source: std::io::Error::from(std::io::ErrorKind::NotFound),
        };
        let v = evaluate_probe(Err(err), &RejectRules::default());
        assert!(matches!(v, Verdict::Defer { .. }));
    }

    #[test]
    fn evaluate_checks_extension_before_probe() {
        let v = evaluate(
            Path::new("a.txt"),
            Ok(probe_with_duration(60.0)),
            &RejectRules::default(),
        );
        assert_eq!(reject_of(v).reason, RejectReason::UnsupportedExtension);
        let v = evaluate(
            Path::new("a.mp4"),
            Ok(probe_with_duration(60.0)),
            &RejectRules::default(),
        );
        assert!(matches!(v, Verdict::Accept(_)));
    }

    #[test]
    fn truncate_keeps_last_lines() {
        let input = (0..100)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let out = truncate_stderr(&input, 3, 2000);
        assert_eq!(out, "…\n97\n98\n99");
    }

    #[test]
    fn truncate_respects_byte_limit_on_char_boundary() {
        let input = "ä".repeat(500);
        let out = truncate_stderr(&input, 20, 101);
        let body = out.strip_prefix("…\n").expect("truncated marker");
        assert!(body.len() <= 101);
        assert!(body.chars().all(|c| c == 'ä'));
    }

    #[test]
    fn truncate_short_input_unchanged() {
        assert_eq!(truncate_stderr("a\n\nb\n", 20, 2000), "a\nb");
        assert_eq!(truncate_stderr("", 20, 2000), "");
    }

    fn repo_json(rel: &str) -> serde_json::Value {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(rel);
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn reject_reason_matches_schema_enum() {
        use RejectReason::*;
        let all = [
            UnsupportedExtension,
            ProbeFailed,
            NoVideoStream,
            TooShort,
            HashFailed,
            EncodeFailed,
            VerifyFailed,
            SortNoRule,
            Manual,
        ];
        let ours: Vec<String> = all
            .iter()
            .map(|r| {
                serde_json::to_value(r)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        let schema = repo_json("schemas/defs/reject-reason.schema.json");
        let theirs: Vec<String> = schema["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect();
        assert_eq!(ours, theirs);
    }

    #[test]
    fn default_rules_match_config_example() {
        let cfg = repo_json("schemas/examples/config/analyzer.json");
        let exts: Vec<String> = cfg["inbox"]["extensions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect();
        let rules = RejectRules::default();
        assert_eq!(rules.extensions, exts);
        assert_eq!(
            rules.min_duration_s,
            cfg["probe"]["min_duration_s"].as_f64().unwrap()
        );
    }
}
