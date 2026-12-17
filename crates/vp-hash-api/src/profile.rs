//! Hash profiles: everything that makes two sets of frame hashes comparable.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// How frames are sampled from a video.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum Sampling {
    /// video-hasher's automatic rate from the duration (2 fps for short clips down to about
    /// 1800 frames for long videos).
    Auto,
    /// A fixed number of frames per second.
    Fps { fps: f64 },
}

/// The parameters a worker must use to produce comparable hashes.
///
/// The server has one active profile. Results produced with another profile are refused,
/// and changing the active profile means re-hashing the library.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct HashProfile {
    /// Always `vpdq`.
    pub algorithm: String,
    /// Implementation that produces the hashes, e.g. `video-hasher`.
    pub hasher: String,
    /// `major.minor` series of the implementation. Within a series the output is identical.
    pub hasher_series: String,
    /// Frames are scaled to `frame_size × frame_size` before hashing; `0` = native size.
    pub frame_size: u32,
    pub sampling: Sampling,
}

impl Default for HashProfile {
    fn default() -> Self {
        Self {
            algorithm: "vpdq".into(),
            hasher: "video-hasher".into(),
            hasher_series: "0.1".into(),
            frame_size: 512,
            sampling: Sampling::Auto,
        }
    }
}

impl HashProfile {
    /// Stable id: the first 16 hex digits of the SHA-256 of the profile's JSON (fields in
    /// declaration order).
    pub fn id(&self) -> String {
        let json = serde_json::to_vec(self).expect("profile serializes");
        let digest = Sha256::digest(&json);
        hex::encode(&digest[..8])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_is_stable_and_parameter_dependent() {
        let a = HashProfile::default();
        assert_eq!(a.id(), HashProfile::default().id());
        assert_eq!(a.id().len(), 16);
        let b = HashProfile {
            sampling: Sampling::Fps { fps: 1.0 },
            ..HashProfile::default()
        };
        assert_ne!(a.id(), b.id());
        let json = serde_json::to_value(&b).unwrap();
        assert_eq!(json["sampling"]["mode"], "fps");
        let back: HashProfile = serde_json::from_value(json).unwrap();
        assert_eq!(back.id(), b.id());
    }
}
