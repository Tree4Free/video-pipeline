//! Fähigkeitserkennung: Welche Werkzeuge und FFmpeg-Encoder sind auf dieser
//! Maschine verfügbar (`ffmpeg -encoders`, `SvtAv1EncApp --version`)?
//!
//! Der Job-Runner (#32) abonniert nur Profile, für die [`Capabilities::supports_profile`]
//! zutrifft, und meldet die Fähigkeiten im Heartbeat (4.4).

use std::collections::BTreeSet;
use std::fmt;
use std::future::Future;
use std::io;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde::Serialize;

use crate::backend;
use crate::config::{Backend, ToolPaths};
use crate::plan::{PlanError, Requirements, Tool};

/// Zeitlimit für einen Erkennungsaufruf.
const DETECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Ausgabe eines Erkennungsaufrufs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Startet ein Werkzeug und sammelt die Ausgabe. In Tests durch eine Attrappe ersetzbar.
pub trait ToolInvoker: Sync {
    fn output<'a>(
        &'a self,
        program: &'a Path,
        args: &'a [&'a str],
    ) -> impl Future<Output = io::Result<ToolOutput>> + Send + 'a;
}

/// Echte Ausführung mit `tokio::process`.
#[derive(Debug, Clone, Copy, Default)]
pub struct TokioToolInvoker;

impl ToolInvoker for TokioToolInvoker {
    async fn output(&self, program: &Path, args: &[&str]) -> io::Result<ToolOutput> {
        let child = tokio::process::Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output();
        let out = tokio::time::timeout(DETECT_TIMEOUT, child)
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Zeitlimit überschritten"))??;
        Ok(ToolOutput {
            success: out.status.success(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}

/// Was auf dieser Maschine verfügbar ist.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Capabilities {
    /// z. B. `6.1.1-3ubuntu5`; `None`, wenn ffmpeg fehlt.
    pub ffmpeg_version: Option<String>,
    /// Namen aus `ffmpeg -encoders` (Video, Audio, Untertitel).
    pub ffmpeg_encoders: BTreeSet<String>,
    /// Erste Zeile von `SvtAv1EncApp --version`; `None`, wenn es fehlt.
    pub svtav1_version: Option<String>,
    /// Version aus der `XAV:`-Zeile von `xav -h` (xav hat kein `--version`); `None`, wenn es fehlt.
    pub xav_version: Option<String>,
}

/// Fehlende Voraussetzung.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "name", rename_all = "snake_case")]
pub enum Missing {
    Tool(Tool),
    FfmpegEncoder(String),
}

impl fmt::Display for Missing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tool(t) => write!(f, "Werkzeug {} fehlt", t.name()),
            Self::FfmpegEncoder(e) => write!(f, "FFmpeg-Encoder {e} fehlt"),
        }
    }
}

/// Fehler von [`Capabilities::supports_profile`].
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum UnsupportedProfile {
    #[error(transparent)]
    Plan(#[from] PlanError),
    #[error("{}", .0.iter().map(ToString::to_string).collect::<Vec<_>>().join(", "))]
    Missing(Vec<Missing>),
}

impl Capabilities {
    pub fn has_tool(&self, tool: Tool) -> bool {
        match tool {
            Tool::Ffmpeg => self.ffmpeg_version.is_some(),
            Tool::SvtAv1EncApp => self.svtav1_version.is_some(),
            Tool::Xav => self.xav_version.is_some(),
        }
    }

    /// Ob das gefundene `SvtAv1EncApp` aus SVT-AV1-Essential stammt
    /// (nur Essential kennt `--speed`/`--quality`).
    pub fn svtav1_is_essential(&self) -> bool {
        self.svtav1_version
            .as_deref()
            .is_some_and(|v| v.to_ascii_lowercase().contains("essential"))
    }

    /// Alle nicht erfüllten Voraussetzungen.
    pub fn missing(&self, req: &Requirements) -> Vec<Missing> {
        let mut missing: Vec<Missing> = req
            .tools
            .iter()
            .filter(|t| !self.has_tool(**t))
            .map(|t| Missing::Tool(*t))
            .collect();
        if self.has_tool(Tool::Ffmpeg) {
            missing.extend(
                req.ffmpeg_encoders
                    .iter()
                    .filter(|e| !self.ffmpeg_encoders.contains(*e))
                    .map(|e| Missing::FfmpegEncoder(e.clone())),
            );
        }
        missing
    }

    /// Ob ein Profil auf dieser Maschine grundsätzlich ausführbar ist.
    /// Audio-/Untertitel-Encoder hängen von der Quelle ab und stehen in
    /// [`crate::EncodePlan::requirements`].
    pub fn supports_profile(&self, profile: &Backend) -> Result<(), UnsupportedProfile> {
        let req = backend::backend_for(profile)?.requirements(profile)?;
        let missing = self.missing(&req);
        if missing.is_empty() {
            Ok(())
        } else {
            Err(UnsupportedProfile::Missing(missing))
        }
    }
}

/// Liest die Encodernamen aus `ffmpeg -hide_banner -encoders`.
pub fn parse_ffmpeg_encoders(output: &str) -> BTreeSet<String> {
    output
        .lines()
        .skip_while(|l| !l.trim_start().starts_with("---"))
        .skip(1)
        .filter_map(|l| {
            let mut parts = l.split_whitespace();
            let flags = parts.next()?;
            let name = parts.next()?;
            (flags.len() == 6 && flags.starts_with(['V', 'A', 'S'])).then(|| name.to_string())
        })
        .collect()
}

/// Version aus der ersten Zeile von `ffmpeg -version`.
pub fn parse_ffmpeg_version(output: &str) -> Option<String> {
    let line = output.lines().next()?;
    let rest = line.split_once(" version ")?.1;
    rest.split_whitespace().next().map(str::to_string)
}

fn first_line(s: &str) -> Option<String> {
    s.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_string)
}

/// Ermittelt die Fähigkeiten dieser Maschine. Fehlende Werkzeuge sind kein
/// Fehler, sondern führen zu leeren Feldern.
pub async fn detect<I: ToolInvoker>(invoker: &I, tools: &ToolPaths) -> Capabilities {
    let mut caps = Capabilities::default();

    match invoker
        .output(&tools.ffmpeg, &["-hide_banner", "-version"])
        .await
    {
        Ok(out) if out.success => {
            caps.ffmpeg_version =
                Some(parse_ffmpeg_version(&out.stdout).unwrap_or_else(|| "unbekannt".into()));
            match invoker
                .output(&tools.ffmpeg, &["-hide_banner", "-encoders"])
                .await
            {
                Ok(enc) if enc.success => caps.ffmpeg_encoders = parse_ffmpeg_encoders(&enc.stdout),
                Ok(enc) => tracing::warn!(stderr = %enc.stderr, "ffmpeg -encoders fehlgeschlagen"),
                Err(e) => tracing::warn!(error = %e, "ffmpeg -encoders fehlgeschlagen"),
            }
        }
        Ok(out) => tracing::warn!(stderr = %out.stderr, "ffmpeg -version fehlgeschlagen"),
        Err(e) => {
            tracing::info!(error = %e, path = %tools.ffmpeg.display(), "ffmpeg nicht gefunden")
        }
    }

    match invoker.output(&tools.svtav1, &["--version"]).await {
        Ok(out) => {
            caps.svtav1_version = first_line(&out.stdout).or_else(|| first_line(&out.stderr));
        }
        Err(e) => {
            tracing::info!(error = %e, path = %tools.svtav1.display(), "SvtAv1EncApp nicht gefunden")
        }
    }

    match invoker.output(&tools.xav, &["-h"]).await {
        Ok(out) => caps.xav_version = parse_xav_version(&out.stdout),
        Err(e) => {
            tracing::info!(error = %e, path = %tools.xav.display(), "xav nicht gefunden")
        }
    }

    caps
}

/// Version aus der Hilfe von `xav -h`. xav kennt kein `--version`; die Hilfe endet mit
/// Zeilen `XAV:  <version>  <datum>` (farbig, mit ANSI-Sequenzen).
fn parse_xav_version(help: &str) -> Option<String> {
    let plain = strip_ansi(help);
    let line = plain
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("XAV:"))?;
    let rest = line.strip_prefix("XAV:")?.trim();
    (!rest.is_empty()).then(|| rest.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// Entfernt CSI-Sequenzen (`ESC [ … <Buchstabe>`).
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for n in chars.by_ref() {
                if n.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::FfmpegProfile;
    use std::collections::HashMap;

    const ENCODERS: &str = "Encoders:
 V..... = Video
 A..... = Audio
 S..... = Subtitle
 .F.... = Frame-level multithreading
 ------
 V....D libx265              libx265 H.265 / HEVC (codec hevc)
 V..... libsvtav1            SVT-AV1(Scalable Video Technology for AV1) encoder (codec av1)
 V....D hevc_videotoolbox    VideoToolbox H.265 Encoder (codec hevc)
 A....D aac                  AAC (Advanced Audio Coding)
 A....D libopus              libopus Opus (codec opus)
 S..... mov_text             3GPP Timed Text subtitle
";

    #[test]
    fn parses_encoder_list() {
        let enc = parse_ffmpeg_encoders(ENCODERS);
        let names: Vec<_> = enc.iter().map(String::as_str).collect();
        assert_eq!(
            names,
            [
                "aac",
                "hevc_videotoolbox",
                "libopus",
                "libsvtav1",
                "libx265",
                "mov_text"
            ]
        );
    }

    #[test]
    fn parses_version() {
        assert_eq!(
            parse_ffmpeg_version("ffmpeg version 7.1 Copyright (c) 2000-2024\nbuilt with"),
            Some("7.1".into())
        );
        assert_eq!(parse_ffmpeg_version("garbage"), None);
    }

    /// Attrappe: Antworten je Programmname, fehlende Programme → NotFound.
    struct FakeInvoker(HashMap<(&'static str, &'static str), ToolOutput>);

    impl ToolInvoker for FakeInvoker {
        fn output<'a>(
            &'a self,
            program: &'a Path,
            args: &'a [&'a str],
        ) -> impl Future<Output = io::Result<ToolOutput>> + Send + 'a {
            let key = self
                .0
                .keys()
                .find(|(p, a)| Path::new(p) == program && args.contains(a))
                .copied();
            let res = match key {
                Some(k) => Ok(self.0[&k].clone()),
                None => Err(io::Error::from(io::ErrorKind::NotFound)),
            };
            async move { res }
        }
    }

    fn ok(stdout: &str) -> ToolOutput {
        ToolOutput {
            success: true,
            stdout: stdout.into(),
            stderr: String::new(),
        }
    }

    fn ffmpeg_profile(vcodec: &str) -> Backend {
        Backend::Ffmpeg(
            serde_json::from_value::<FfmpegProfile>(
                serde_json::json!({"tool": "ffmpeg", "vcodec": vcodec, "crf": 24}),
            )
            .unwrap(),
        )
    }

    fn x265() -> Backend {
        ffmpeg_profile("libx265")
    }

    fn essential() -> Backend {
        Backend::SvtAv1Essential(
            serde_json::from_value(serde_json::json!({"tool": "svtav1-essential"})).unwrap(),
        )
    }

    #[tokio::test]
    async fn detects_tools_and_profiles() {
        let invoker = FakeInvoker(HashMap::from([
            (("ffmpeg", "-version"), ok("ffmpeg version 7.1 Copyright")),
            (("ffmpeg", "-encoders"), ok(ENCODERS)),
            (
                ("SvtAv1EncApp", "--version"),
                ok("SVT-AV1-Essential v3.1.2-Essential (release)\n"),
            ),
        ]));
        let caps = detect(&invoker, &ToolPaths::default()).await;
        assert_eq!(caps.ffmpeg_version.as_deref(), Some("7.1"));
        assert!(caps.svtav1_is_essential());
        assert!(caps.supports_profile(&essential()).is_ok());
        assert!(caps.supports_profile(&x265()).is_ok());
        assert!(caps.supports_profile(&Backend::Remux).is_ok());

        let qsv = ffmpeg_profile("hevc_qsv");
        assert_eq!(
            caps.supports_profile(&qsv),
            Err(UnsupportedProfile::Missing(vec![Missing::FfmpegEncoder(
                "hevc_qsv".into()
            )]))
        );
        let xav = Backend::Xav(serde_json::from_value(serde_json::json!({"tool": "xav"})).unwrap());
        assert_eq!(
            caps.supports_profile(&xav),
            Err(UnsupportedProfile::Missing(vec![Missing::Tool(Tool::Xav)]))
        );
    }

    /// `xav -h` ends with colored version lines (captured from the pinned build, see docs/encoder/xav.md).
    const XAV_HELP: &str = "\x1b[1;95mFormat: xav [options] <INPUT>\x1b[0m\n\
        \x1b[1;96m-w \x1b[1;95m\u{2503} \x1b[1;96m--worker     \x1b[1;97mParallelism\n\
        \n\
        \x1b[1;96mXAV:         \x1b[1;92mv0.1.0-b4664ed  \x1b[1;94m2026-11-20\x1b[0m\n\
        \x1b[1;96mSVT-AV1:     \x1b[1;92mv3.1.2  \x1b[1;94m2026-10-01\x1b[0m\n";

    #[tokio::test]
    async fn detects_xav_version_from_help() {
        let invoker = FakeInvoker(HashMap::from([
            (("ffmpeg", "-version"), ok("ffmpeg version 7.1 Copyright")),
            (("ffmpeg", "-encoders"), ok(ENCODERS)),
            (("xav", "-h"), ok(XAV_HELP)),
        ]));
        let caps = detect(&invoker, &ToolPaths::default()).await;
        assert_eq!(
            caps.xav_version.as_deref(),
            Some("v0.1.0-b4664ed 2026-11-20")
        );
        let xav = Backend::Xav(serde_json::from_value(serde_json::json!({"tool": "xav"})).unwrap());
        assert!(caps.supports_profile(&xav).is_ok());
    }

    #[test]
    fn xav_help_without_version_line_is_not_a_tool() {
        assert_eq!(parse_xav_version("Unknown arg: -h\n"), None);
    }

    #[tokio::test]
    async fn missing_tools_are_reported() {
        let invoker = FakeInvoker(HashMap::new());
        let caps = detect(&invoker, &ToolPaths::default()).await;
        assert_eq!(caps, Capabilities::default());
        assert_eq!(
            caps.supports_profile(&essential()),
            Err(UnsupportedProfile::Missing(vec![
                Missing::Tool(Tool::Ffmpeg),
                Missing::Tool(Tool::SvtAv1EncApp)
            ]))
        );
        // Ohne ffmpeg werden keine Encoder einzeln gemeldet.
        assert_eq!(
            caps.supports_profile(&x265()).unwrap_err().to_string(),
            "Werkzeug ffmpeg fehlt"
        );
    }
}
