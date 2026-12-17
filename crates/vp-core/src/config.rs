//! Static server configuration.
//!
//! Deployment settings (paths, listen address, external tools) come from an optional TOML
//! file and environment variables. Settings that users change at runtime (thresholds,
//! worker weights, naming rules) live in the database and are edited in the web UI.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Errors while loading the configuration.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read config file {}: {source}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid config file {}: {source}", path.display())]
    Parse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
    #[error("invalid value for {name}: {message}")]
    Env { name: &'static str, message: String },
}

/// Paths of the external tools (invoked as processes, never linked).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ToolsConfig {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
}

impl Default for ToolsConfig {
    fn default() -> Self {
        Self {
            ffmpeg: PathBuf::from("ffmpeg"),
            ffprobe: PathBuf::from("ffprobe"),
        }
    }
}

/// Static configuration of `vp-server`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerConfig {
    /// Root of all video folders (`inbox`, `library`, ...). Env: `VP_STORAGE_ROOT`.
    pub storage_root: PathBuf,
    /// Directory for the database and the matcher index snapshot. Env: `VP_DATA_DIR`.
    pub data_dir: PathBuf,
    /// Address of the HTTP server (web UI and APIs). Env: `VP_LISTEN`.
    pub listen: SocketAddr,
    /// External tools.
    pub tools: ToolsConfig,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            storage_root: PathBuf::from("/data"),
            data_dir: PathBuf::from("/config"),
            listen: SocketAddr::from(([0, 0, 0, 0], 8080)),
            tools: ToolsConfig::default(),
        }
    }
}

impl ServerConfig {
    /// Loads the TOML file (if given) and applies environment overrides.
    pub fn load(file: Option<&Path>) -> Result<Self, ConfigError> {
        let mut cfg = match file {
            Some(path) => Self::from_file(path)?,
            None => Self::default(),
        };
        cfg.apply_env(|name| std::env::var(name).ok())?;
        Ok(cfg)
    }

    pub fn from_file(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_owned(),
            source,
        })?;
        toml::from_str(&text).map_err(|source| ConfigError::Parse {
            path: path.to_owned(),
            source,
        })
    }

    /// Applies `VP_*` overrides; `lookup` returns the value of an environment variable.
    pub fn apply_env(
        &mut self,
        lookup: impl Fn(&'static str) -> Option<String>,
    ) -> Result<(), ConfigError> {
        if let Some(v) = lookup("VP_STORAGE_ROOT") {
            self.storage_root = v.into();
        }
        if let Some(v) = lookup("VP_DATA_DIR") {
            self.data_dir = v.into();
        }
        if let Some(v) = lookup("VP_LISTEN") {
            self.listen = v.parse().map_err(|e| ConfigError::Env {
                name: "VP_LISTEN",
                message: format!("{e}"),
            })?;
        }
        if let Some(v) = lookup("VP_FFMPEG") {
            self.tools.ffmpeg = v.into();
        }
        if let Some(v) = lookup("VP_FFPROBE") {
            self.tools.ffprobe = v.into();
        }
        Ok(())
    }

    /// Path of the SQLite database.
    pub fn database_path(&self) -> PathBuf {
        self.data_dir.join("catalog.db")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_and_env_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("vp.toml");
        std::fs::write(
            &file,
            "storage_root = \"/mnt/videos\"\nlisten = \"127.0.0.1:9000\"\n[tools]\nffmpeg = \"/opt/ffmpeg\"\n",
        )
        .unwrap();
        let mut cfg = ServerConfig::from_file(&file).unwrap();
        assert_eq!(cfg.storage_root, PathBuf::from("/mnt/videos"));
        assert_eq!(cfg.listen.port(), 9000);
        assert_eq!(cfg.tools.ffmpeg, PathBuf::from("/opt/ffmpeg"));
        assert_eq!(cfg.tools.ffprobe, PathBuf::from("ffprobe"));

        cfg.apply_env(|name| match name {
            "VP_DATA_DIR" => Some("/var/lib/vp".into()),
            "VP_LISTEN" => Some("0.0.0.0:8081".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(cfg.database_path(), PathBuf::from("/var/lib/vp/catalog.db"));
        assert_eq!(cfg.listen.port(), 8081);

        let err = cfg
            .apply_env(|name| (name == "VP_LISTEN").then(|| "nope".into()))
            .unwrap_err();
        assert!(matches!(
            err,
            ConfigError::Env {
                name: "VP_LISTEN",
                ..
            }
        ));
    }

    #[test]
    fn unknown_keys_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("vp.toml");
        std::fs::write(&file, "nats_url = \"x\"\n").unwrap();
        assert!(matches!(
            ServerConfig::from_file(&file),
            Err(ConfigError::Parse { .. })
        ));
    }
}
