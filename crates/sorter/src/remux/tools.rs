//! External tools of the remux (ffmpeg, ffprobe) behind a trait, so tests run without them.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use vp_common::generated::ProbeInfo;
use vp_common::probe::{FfprobeRunner, ProbeError, Prober};

use super::decision::RemuxSpec;

/// Failure of an external tool.
#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    /// The tool could not be started (not installed, no permission). Transient or a
    /// configuration problem: the sort is redelivered instead of warning for every video.
    #[error("tool unavailable: {0}")]
    Unavailable(String),
    /// The run failed, timed out or the check was negative: `REMUX_FAILED`.
    #[error("{0}")]
    Failed(String),
}

/// ffmpeg/ffprobe calls of the remux.
pub trait RemuxTools: Send + Sync {
    /// `ffmpeg -nostdin -v error -y -i <src> -map 0 -c copy [-c:s mov_text] [-tag:v hvc1]
    /// -movflags +faststart -f mp4 <out>`
    fn remux(
        &self,
        src: &Path,
        out: &Path,
        spec: &RemuxSpec,
        timeout: Duration,
    ) -> impl Future<Output = Result<(), ToolError>> + Send;

    /// `ffmpeg -nostdin -v error -i <path> -map 0 -c copy -f null -`: reads all packets without
    /// decoding. Fails on a non-zero exit or any output on stderr.
    fn packet_check(
        &self,
        path: &Path,
        timeout: Duration,
    ) -> impl Future<Output = Result<(), ToolError>> + Send;

    /// `ffprobe` of the file.
    fn probe(&self, path: &Path) -> impl Future<Output = Result<ProbeInfo, ToolError>> + Send;
}

/// Time limit of a copy run: a base plus the size at a pessimistic NAS throughput.
pub fn timeout_for(size_bytes: u64) -> Duration {
    const BASE: Duration = Duration::from_secs(60);
    const BYTES_PER_SEC: u64 = 20 * 1024 * 1024;
    BASE + Duration::from_secs(size_bytes / BYTES_PER_SEC)
}

/// Real tools: ffmpeg as a child process, ffprobe through [`Prober`].
#[derive(Debug, Clone)]
pub struct FfmpegTools {
    ffmpeg: PathBuf,
    prober: Prober<FfprobeRunner>,
}

impl FfmpegTools {
    pub fn new(ffmpeg: impl Into<PathBuf>, ffprobe: impl Into<PathBuf>) -> Self {
        Self {
            ffmpeg: ffmpeg.into(),
            prober: Prober::new(FfprobeRunner::new().with_binary(ffprobe)),
        }
    }

    /// Runs ffmpeg with `args`; returns stderr on success.
    async fn run(
        &self,
        args: Vec<std::ffi::OsString>,
        limit: Duration,
    ) -> Result<String, ToolError> {
        let child = tokio::process::Command::new(&self.ffmpeg)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| ToolError::Unavailable(format!("start {}: {e}", self.ffmpeg.display())))?;
        let output = tokio::time::timeout(limit, child.wait_with_output())
            .await
            .map_err(|_| ToolError::Failed(format!("ffmpeg timed out after {limit:?}")))?
            .map_err(|e| ToolError::Failed(format!("wait for ffmpeg: {e}")))?;
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        if !output.status.success() {
            return Err(ToolError::Failed(format!(
                "ffmpeg exited with {}: {}",
                output.status,
                tail(&stderr)
            )));
        }
        Ok(stderr)
    }
}

/// Last lines of ffmpeg's stderr, enough for a warning message.
fn tail(stderr: &str) -> String {
    const MAX: usize = 400;
    let s = stderr.trim();
    if s.len() <= MAX {
        return s.to_owned();
    }
    let mut start = s.len() - MAX;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &s[start..])
}

fn os(s: &str) -> std::ffi::OsString {
    s.into()
}

impl RemuxTools for FfmpegTools {
    async fn remux(
        &self,
        src: &Path,
        out: &Path,
        spec: &RemuxSpec,
        timeout: Duration,
    ) -> Result<(), ToolError> {
        let mut args: Vec<_> = ["-nostdin", "-v", "error", "-y", "-i"].map(os).into();
        args.push(src.into());
        args.extend(["-map", "0", "-c", "copy"].map(os));
        if spec.subtitles_to_mov_text {
            args.extend(["-c:s", "mov_text"].map(os));
        }
        if spec.hvc1 {
            args.extend(["-tag:v", "hvc1"].map(os));
        }
        // The target is a `.part` file, so the muxer must be named explicitly.
        args.extend(["-movflags", "+faststart", "-f", "mp4"].map(os));
        args.push(out.into());
        self.run(args, timeout).await.map(|_| ())
    }

    async fn packet_check(&self, path: &Path, timeout: Duration) -> Result<(), ToolError> {
        let mut args: Vec<_> = ["-nostdin", "-v", "error", "-i"].map(os).into();
        args.push(path.into());
        args.extend(["-map", "0", "-c", "copy", "-f", "null", "-"].map(os));
        let stderr = self.run(args, timeout).await?;
        if stderr.is_empty() {
            Ok(())
        } else {
            Err(ToolError::Failed(format!(
                "packet check reported errors: {}",
                tail(&stderr)
            )))
        }
    }

    async fn probe(&self, path: &Path) -> Result<ProbeInfo, ToolError> {
        let info = self.prober.probe(path).await.map_err(|e| match e {
            ProbeError::Spawn { .. } => ToolError::Unavailable(e.to_string()),
            e => ToolError::Failed(format!("probe of the remuxed file: {e}")),
        })?;
        // Same JSON shape (`schemas/defs/probe-info`), generated type for the events.
        serde_json::to_value(&info)
            .and_then(serde_json::from_value)
            .map_err(|e| ToolError::Failed(format!("probe result does not fit the schema: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_grows_with_size() {
        assert_eq!(timeout_for(0), Duration::from_secs(60));
        assert_eq!(
            timeout_for(10 * 1024 * 1024 * 1024),
            Duration::from_secs(60 + 512)
        );
    }

    #[test]
    fn tail_keeps_the_end_on_char_boundaries() {
        assert_eq!(tail("  short "), "short");
        let long = "ä".repeat(500);
        let t = tail(&long);
        assert!(t.starts_with('…') && t.len() <= 405);
    }

    #[tokio::test]
    async fn missing_binary_is_unavailable() {
        let tools = FfmpegTools::new("/nonexistent/ffmpeg", "/nonexistent/ffprobe");
        let r = tools
            .packet_check(Path::new("x.mp4"), Duration::from_secs(1))
            .await;
        assert!(matches!(r, Err(ToolError::Unavailable(_))), "{r:?}");
        let r = tools.probe(Path::new("x.mp4")).await;
        assert!(matches!(r, Err(ToolError::Unavailable(_))), "{r:?}");
    }
}
