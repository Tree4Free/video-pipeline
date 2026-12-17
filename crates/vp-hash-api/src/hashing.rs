//! Hashing a file with video-hasher according to a [`HashProfile`] (feature `hasher`).
//!
//! Used by the server's local worker and by `vp-hash-worker`, so both produce identical
//! output.

use std::path::{Path, PathBuf};

use video_hasher::{SamplingRate, VideoHasher};

use crate::profile::{HashProfile, Sampling};
use crate::types::{FrameHash, HasherInfo};

/// Name of the implementation reported in the handshake.
pub const IMPLEMENTATION: &str = "video-hasher";

/// Version of the linked video-hasher crate.
pub const HASHER_VERSION: &str = env!("VP_VIDEO_HASHER_VERSION");

/// `hasher` block of the handshake: any profile of this implementation and series.
pub fn hasher_info() -> HasherInfo {
    HasherInfo {
        implementation: IMPLEMENTATION.to_owned(),
        version: HASHER_VERSION.to_owned(),
        profiles: Vec::new(),
    }
}

/// Errors while hashing.
#[derive(Debug, thiserror::Error)]
pub enum HashError {
    /// The profile cannot be produced by this hasher.
    #[error("unsupported profile: {0}")]
    Profile(String),
    /// Hashing failed (ffmpeg error, unreadable file, ...).
    #[error(transparent)]
    Hasher(#[from] video_hasher::Error),
    /// The video produced no frames.
    #[error("no frames could be hashed")]
    NoFrames,
}

impl HashError {
    /// Problems of the environment (I/O, missing tools, missing file) may go away; problems
    /// of the video itself will not.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            HashError::Hasher(
                video_hasher::Error::Io(_)
                    | video_hasher::Error::VideoNotFound(_)
                    | video_hasher::Error::ToolNotFound { .. }
            )
        )
    }
}

/// Progress of a running hash.
#[derive(Debug, Clone, Copy)]
pub struct HashProgress {
    pub frames_hashed: u64,
    /// Estimated 0–100, if the duration is known.
    pub percent: Option<f32>,
}

/// External tools used for hashing.
#[derive(Debug, Clone)]
pub struct Tools {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
}

impl Default for Tools {
    fn default() -> Self {
        Self {
            ffmpeg: "ffmpeg".into(),
            ffprobe: "ffprobe".into(),
        }
    }
}

fn hasher_for(profile: &HashProfile, tools: &Tools) -> Result<VideoHasher, HashError> {
    crate::compat::check_hasher(profile, IMPLEMENTATION, HASHER_VERSION)
        .map_err(|e| HashError::Profile(e.to_string()))?;
    if profile.algorithm != "vpdq" {
        return Err(HashError::Profile(format!(
            "algorithm {:?} is not vpdq",
            profile.algorithm
        )));
    }
    let sampling = match profile.sampling {
        Sampling::Auto => SamplingRate::Auto,
        Sampling::Fps { fps } => SamplingRate::fps(fps)?,
    };
    Ok(VideoHasher::new()
        .sampling_rate(sampling)
        .frame_size((profile.frame_size > 0).then_some(profile.frame_size))
        .ffmpeg_path(&tools.ffmpeg)
        .ffprobe_path(&tools.ffprobe))
}

/// Hashes a file. Blocking: run it on a thread that may block.
///
/// `on_progress` is called after every frame.
pub fn hash_file(
    profile: &HashProfile,
    tools: &Tools,
    path: &Path,
    mut on_progress: impl FnMut(HashProgress),
) -> Result<Vec<FrameHash>, HashError> {
    let hasher = hasher_for(profile, tools)?;
    let hash = hasher.hash_with(path, |p| {
        let percent = p
            .info
            .duration
            .filter(|d| *d > 0.0)
            .map(|d| ((p.frame.timestamp / d) * 100.0).clamp(0.0, 100.0) as f32);
        on_progress(HashProgress {
            frames_hashed: p.frames_hashed as u64,
            percent,
        });
    })?;
    let frames: Vec<FrameHash> = hash
        .frames
        .iter()
        .map(|f| FrameHash {
            frame_number: f.frame_number,
            timestamp_s: f.timestamp,
            quality: f.quality,
            hash: f.hash.to_hex(),
        })
        .collect();
    if frames.is_empty() {
        return Err(HashError::NoFrames);
    }
    Ok(frames)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes a short test video with ffmpeg; `None` if ffmpeg is missing (and not required).
    fn test_video(dir: &Path) -> Option<PathBuf> {
        let path = dir.join("clip.mp4");
        let status = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=duration=3:size=320x240:rate=25",
            ])
            .args(["-pix_fmt", "yuv420p", "-y"])
            .arg(&path)
            .status();
        match status {
            Ok(s) if s.success() => Some(path),
            _ if std::env::var_os("VP_REQUIRE_FFMPEG").is_some() => panic!("ffmpeg is required"),
            _ => None,
        }
    }

    #[test]
    fn hashes_a_video_with_the_default_profile() {
        let dir = tempfile::tempdir().unwrap();
        let Some(video) = test_video(dir.path()) else {
            eprintln!("ffmpeg not available, skipped");
            return;
        };
        let mut calls = 0;
        let frames = hash_file(&HashProfile::default(), &Tools::default(), &video, |_| {
            calls += 1
        })
        .unwrap();
        // Auto sampling: 2 fps for clips up to one minute.
        assert!((5..=7).contains(&frames.len()), "{}", frames.len());
        assert_eq!(calls, frames.len());
        assert!(frames.iter().all(|f| f.hash.len() == 64));
        assert!(
            frames
                .windows(2)
                .all(|w| w[0].timestamp_s < w[1].timestamp_s)
        );
    }

    #[test]
    fn refuses_foreign_profiles() {
        let profile = HashProfile {
            hasher_series: "9.9".into(),
            ..HashProfile::default()
        };
        let err = hash_file(&profile, &Tools::default(), Path::new("/nope"), |_| {}).unwrap_err();
        assert!(matches!(err, HashError::Profile(_)));
    }
}
