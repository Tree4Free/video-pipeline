//! Protocol versions and compatibility rules.
//!
//! - The **major** version changes on any incompatible change. Server and worker must
//!   agree on it.
//! - A **minor** version only adds optional fields or endpoints. Unknown fields are ignored
//!   on both sides, so a worker with a newer minor version works with an older server, and
//!   the server accepts every minor version from [`MIN_SUPPORTED_MINOR`] on.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::profile::HashProfile;

/// Protocol version implemented by this crate.
pub const PROTOCOL_VERSION: ProtocolVersion = ProtocolVersion { major: 1, minor: 1 };

/// Oldest minor version of the current major version that the server still accepts.
pub const MIN_SUPPORTED_MINOR: u16 = 0;

/// `major.minor`, serialized as a string like `"1.0"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProtocolVersion {
    pub major: u16,
    pub minor: u16,
}

impl fmt::Display for ProtocolVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

impl FromStr for ProtocolVersion {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (major, minor) = s
            .trim()
            .split_once('.')
            .ok_or_else(|| format!("protocol version {s:?} is not major.minor"))?;
        Ok(Self {
            major: major
                .parse()
                .map_err(|_| format!("invalid major version in {s:?}"))?,
            minor: minor
                .parse()
                .map_err(|_| format!("invalid minor version in {s:?}"))?,
        })
    }
}

impl Serialize for ProtocolVersion {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for ProtocolVersion {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// Why a worker was refused at the handshake.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CompatError {
    #[error(
        "protocol version {worker} is not supported; the server speaks {server_major}.{min_minor} to {server_major}.{max_minor}"
    )]
    Protocol {
        worker: ProtocolVersion,
        server_major: u16,
        min_minor: u16,
        max_minor: u16,
    },
    #[error("worker cannot produce the active hash profile {active_profile}")]
    ProfileMismatch { active_profile: String },
    #[error(
        "hasher {implementation} {version} is not supported; the active profile needs {required_implementation} {required_series}.x"
    )]
    HasherVersion {
        implementation: String,
        version: String,
        required_implementation: String,
        required_series: String,
    },
}

/// Checks the worker's protocol version against this server.
#[allow(clippy::absurd_extreme_comparisons)] // MIN_SUPPORTED_MINOR is 0 in protocol 1.
pub fn check_protocol(worker: ProtocolVersion) -> Result<(), CompatError> {
    if worker.major != PROTOCOL_VERSION.major || worker.minor < MIN_SUPPORTED_MINOR {
        return Err(CompatError::Protocol {
            worker,
            server_major: PROTOCOL_VERSION.major,
            min_minor: MIN_SUPPORTED_MINOR,
            max_minor: PROTOCOL_VERSION.minor,
        });
    }
    Ok(())
}

/// Checks that a hasher can produce hashes of `profile`: same implementation and the
/// same `major.minor` series. Within a series the hasher output must stay identical.
pub fn check_hasher(
    profile: &HashProfile,
    implementation: &str,
    version: &str,
) -> Result<(), CompatError> {
    let err = || CompatError::HasherVersion {
        implementation: implementation.to_owned(),
        version: version.to_owned(),
        required_implementation: profile.hasher.clone(),
        required_series: profile.hasher_series.clone(),
    };
    if implementation != profile.hasher {
        return Err(err());
    }
    let series = version
        .trim()
        .trim_start_matches('v')
        .splitn(3, '.')
        .take(2)
        .collect::<Vec<_>>()
        .join(".");
    if series != profile.hasher_series {
        return Err(err());
    }
    Ok(())
}

/// Checks that the worker can produce the active profile: it lists the profile id, or it
/// lists no ids at all (it can produce any profile of its hasher series).
pub fn check_profile(active: &HashProfile, offered: &[String]) -> Result<(), CompatError> {
    let id = active.id();
    if offered.is_empty() || offered.contains(&id) {
        Ok(())
    } else {
        Err(CompatError::ProfileMismatch { active_profile: id })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats() {
        let v: ProtocolVersion = "1.3".parse().unwrap();
        assert_eq!(v, ProtocolVersion { major: 1, minor: 3 });
        assert_eq!(serde_json::to_string(&v).unwrap(), "\"1.3\"");
        assert!("1".parse::<ProtocolVersion>().is_err());
        assert!("a.b".parse::<ProtocolVersion>().is_err());
    }

    #[test]
    fn protocol_rules() {
        assert!(check_protocol(PROTOCOL_VERSION).is_ok());
        // A newer minor version is fine: it only adds optional things.
        assert!(
            check_protocol(ProtocolVersion {
                major: PROTOCOL_VERSION.major,
                minor: PROTOCOL_VERSION.minor + 5
            })
            .is_ok()
        );
        let err = check_protocol(ProtocolVersion { major: 2, minor: 0 }).unwrap_err();
        assert!(matches!(
            err,
            CompatError::Protocol {
                server_major: 1,
                ..
            }
        ));
        assert!(check_protocol(ProtocolVersion { major: 0, minor: 9 }).is_err());
    }

    #[test]
    fn hasher_series_must_match() {
        let p = HashProfile::default();
        assert!(check_hasher(&p, "video-hasher", "0.1.0").is_ok());
        assert!(check_hasher(&p, "video-hasher", "v0.1.7").is_ok());
        assert!(check_hasher(&p, "video-hasher", "0.2.0").is_err());
        assert!(check_hasher(&p, "video-hasher", "0.10.0").is_err());
        assert!(check_hasher(&p, "vpdq-python", "0.1.0").is_err());
    }

    #[test]
    fn profile_must_be_offered() {
        let p = HashProfile::default();
        assert!(check_profile(&p, &[p.id()]).is_ok());
        assert!(check_profile(&p, &[]).is_ok());
        let err = check_profile(&p, &["other".into()]).unwrap_err();
        assert_eq!(
            err,
            CompatError::ProfileMismatch {
                active_profile: p.id()
            }
        );
    }
}
