//! Lossless remux to MP4 before placing a video (design doc 7.5).
//!
//! - [`decide`]: pure decision from the source probe ([`decision`]).
//! - [`RemuxTools`]: ffmpeg/ffprobe behind a trait ([`tools`]).
//! - [`remux_and_check`]: runs the remux into a `.part` file and verifies it (structure check
//!   by probe, packet pass-through without decoding, SHA-256).
//!
//! The only file this module ever deletes is its own `.part` target (a leftover of an aborted run
//! or of a failed check); sources are never touched.

use std::io;
use std::path::Path;

use vp_common::generated::ProbeInfo;

mod decision;
mod tools;

pub use decision::{RemuxDecision, RemuxSpec, decide, is_mp4_source};
pub use tools::{FfmpegTools, RemuxTools, ToolError, timeout_for};

/// Maximum difference of the duration between source and remuxed file.
const MAX_DURATION_DELTA_S: f64 = 1.0;

/// A remuxed and verified file.
#[derive(Debug, Clone, PartialEq)]
pub struct Remuxed {
    /// SHA-256 of the remuxed file.
    pub sha256: String,
    /// Probe of the remuxed file.
    pub result: ProbeInfo,
}

/// Remuxes `src` into `part` and verifies the result. On `Failed` the `.part` file is removed.
pub async fn remux_and_check<T: RemuxTools>(
    tools: &T,
    src: &Path,
    part: &Path,
    spec: &RemuxSpec,
    source: &ProbeInfo,
) -> Result<Remuxed, ToolError> {
    // A `.part` of an earlier run is our own temporary file: the one allowed deletion.
    remove_part(part)
        .map_err(|e| ToolError::Unavailable(format!("remove {}: {e}", part.display())))?;
    let result = run_checked(tools, src, part, spec, source).await;
    if matches!(result, Err(ToolError::Failed(_))) {
        if let Err(e) = remove_part(part) {
            tracing::warn!(path = %part.display(), error = %e, "could not remove failed remux output");
        }
    }
    result
}

async fn run_checked<T: RemuxTools>(
    tools: &T,
    src: &Path,
    part: &Path,
    spec: &RemuxSpec,
    source: &ProbeInfo,
) -> Result<Remuxed, ToolError> {
    let limit = timeout_for(source.size_bytes);
    tools.remux(src, part, spec, limit).await?;
    let result = tools.probe(part).await?;
    check_structure(source, &result)
        .map_err(|e| ToolError::Failed(format!("structure check: {e}")))?;
    tools.packet_check(part, limit).await?;
    let path = part.to_owned();
    let sha256 = tokio::task::spawn_blocking(move || crate::library::hash_file(&path))
        .await
        .map_err(|e| ToolError::Unavailable(format!("hash task: {e}")))?
        .map_err(|e| ToolError::Unavailable(format!("hash {}: {e}", part.display())))?;
    Ok(Remuxed { sha256, result })
}

fn remove_part(part: &Path) -> io::Result<()> {
    match std::fs::remove_file(part) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Compares the remuxed file with the source probe: same streams and codecs, same duration
/// (within 1 s). Optional source fields that are unknown are not compared.
pub fn check_structure(source: &ProbeInfo, result: &ProbeInfo) -> Result<(), String> {
    if !result.container.split(',').any(|c| c == "mp4") {
        return Err(format!("container is {}, not mp4", *result.container));
    }
    if *source.video_codec != *result.video_codec {
        return Err(format!(
            "video codec changed from {} to {}",
            *source.video_codec, *result.video_codec
        ));
    }
    let codecs = |p: &ProbeInfo| -> Vec<String> {
        p.audio_streams
            .iter()
            .map(|a| a.codec.to_string())
            .collect()
    };
    if codecs(source) != codecs(result) {
        return Err(format!(
            "audio streams changed from [{}] to [{}]",
            codecs(source).join(", "),
            codecs(result).join(", ")
        ));
    }
    if source.subtitle_streams.len() != result.subtitle_streams.len() {
        return Err(format!(
            "subtitle streams changed from {} to {}",
            source.subtitle_streams.len(),
            result.subtitle_streams.len()
        ));
    }
    let delta = (source.duration_s - result.duration_s).abs();
    if delta > MAX_DURATION_DELTA_S {
        return Err(format!(
            "duration differs by {delta:.1} s ({:.1} s -> {:.1} s)",
            source.duration_s, result.duration_s
        ));
    }
    if let (Some(a), Some(b)) = (source.extra_video_streams, result.extra_video_streams) {
        if a != b {
            return Err(format!("extra video streams changed from {a} to {b}"));
        }
    }
    if let (Some(a), Some(b)) = (source.attachment_count, result.attachment_count) {
        if a != b {
            return Err(format!("attachments changed from {a} to {b}"));
        }
    }
    if let (Some(a), Some(b)) = (source.cover_art, result.cover_art) {
        if a != b {
            return Err(format!("cover art changed from {a} to {b}"));
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod testing;
#[cfg(test)]
mod tests;
