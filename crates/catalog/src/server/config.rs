//! Kommandozeile und Umgebungsvariablen des Catalog-Servers.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use argon2::password_hash::PasswordHash;
use clap::{Args, Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(name = "vp-catalog", version, about)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
    #[command(flatten)]
    pub server: ServerArgs,
    #[command(flatten)]
    pub runtime: vp_common::runtime::RuntimeArgs,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Liest ein Passwort von stdin und gibt den argon2-PHC-String aus
    /// (für `VP_CATALOG_PASSWORD_HASH`).
    HashPassword,
    /// Baut `videos`, `vpdq_frames`, `rejects` usw. aus der Tabelle `events` neu auf.
    Rebuild {
        /// JSON file with the `sorter` config (as in the KV bucket); its `match`/letter-group
        /// rules determine the alias keys. Default: the sorter defaults.
        #[arg(long)]
        sorter_config: Option<PathBuf>,
    },
    /// Rebuilds an **empty** database from the NATS stream `VP_EVENTS` (own consumer
    /// `catalog-replay`). Stop the catalog first. NATS settings as for the service (`VP_NATS_*`).
    Replay {
        /// JSON file with the `sorter` config. Default: the `sorter` key in the KV bucket
        /// `vp-config`, otherwise the sorter defaults.
        #[arg(long)]
        sorter_config: Option<PathBuf>,
        /// Replay even if the stream no longer starts at sequence 1 (history incomplete).
        #[arg(long)]
        allow_partial: bool,
        /// Messages per fetch and per database transaction.
        #[arg(long, default_value_t = 500, value_parser = clap::value_parser!(u32).range(1..=10_000))]
        batch: u32,
    },
    /// Writes a one-off online backup of `catalog.db` to `--out` (no NATS needed).
    Backup {
        /// Target directory; receives `catalog-<timestamp>.db`.
        #[arg(long)]
        out: PathBuf,
    },
}

#[derive(Debug, Clone, Args)]
pub struct ServerArgs {
    /// Adresse des HTTP-Servers.
    #[arg(long, env = "VP_CATALOG_BIND", default_value = "127.0.0.1:8080")]
    pub bind: SocketAddr,
    /// Pfad der SQLite-Datenbank.
    #[arg(
        long,
        env = "VP_CATALOG_DB",
        default_value = "/data/catalog/catalog.db"
    )]
    pub db: PathBuf,
    /// Verzeichnis der gebauten Web-UI.
    #[arg(long, env = "VP_CATALOG_WEB_DIR", default_value = "web/dist")]
    pub web_dir: PathBuf,
    /// Verzeichnis für den Vorschaubild-Cache (Vorgabe: `thumbs` neben der Datenbank).
    #[arg(long, env = "VP_CATALOG_THUMB_DIR")]
    pub thumb_dir: Option<PathBuf>,
    /// Benutzername des einzigen Benutzers.
    #[arg(long = "user", env = "VP_CATALOG_USER", default_value = "admin")]
    pub user: String,
    /// Gleitende Gültigkeit einer Sitzung in Stunden.
    #[arg(long, env = "VP_CATALOG_SESSION_TTL_HOURS", default_value_t = 12)]
    pub session_ttl_hours: u64,
    /// `Secure`-Attribut am Cookie setzen (nur hinter HTTPS sinnvoll).
    #[arg(long, env = "VP_CATALOG_SECURE_COOKIE")]
    pub secure_cookie: bool,
    /// Eine Service-Instanz gilt als `offline`, wenn ihr letzter Heartbeat älter ist als
    /// dieses Vielfache ihres Heartbeat-Intervalls.
    #[arg(long, env = "VP_SERVICE_OFFLINE_FACTOR", default_value_t = 3.0)]
    pub service_offline_factor: f64,
    /// Directory for the daily backup (`catalog.db` copy, `vp-config` export); unset = off.
    #[arg(long, env = "VP_CATALOG_BACKUP_DIR")]
    pub backup_dir: Option<PathBuf>,
    /// Number of backups kept per kind.
    #[arg(long, env = "VP_CATALOG_BACKUP_KEEP", default_value_t = 7)]
    pub backup_keep: usize,
    /// Interval between backups in hours.
    #[arg(long, env = "VP_CATALOG_BACKUP_INTERVAL_H", default_value_t = 24)]
    pub backup_interval_h: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("VP_CATALOG_PASSWORD_HASH is not set; create one with `vp-catalog hash-password`")]
    MissingPasswordHash,
    #[error("VP_CATALOG_PASSWORD_HASH is not a valid argon2 PHC string: {0}")]
    InvalidPasswordHash(String),
    #[error("session TTL must be at least one hour")]
    InvalidTtl,
    #[error("service offline factor must be a finite number >= 1")]
    InvalidOfflineFactor,
    #[error("backup keep and interval must be at least 1")]
    InvalidBackup,
}

/// Geprüfte Konfiguration.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub bind: SocketAddr,
    pub db: PathBuf,
    pub web_dir: PathBuf,
    pub thumb_dir: PathBuf,
    pub user: String,
    pub password_hash: String,
    pub session_ttl: Duration,
    pub secure_cookie: bool,
    pub service_offline_factor: f64,
    pub backup: Option<crate::backup::BackupConfig>,
}

impl ServerArgs {
    /// Prüft die Angaben; `password_hash` stammt aus `VP_CATALOG_PASSWORD_HASH`.
    pub fn into_config(self, password_hash: Option<String>) -> Result<ServerConfig, ConfigError> {
        let hash = password_hash
            .filter(|h| !h.trim().is_empty())
            .ok_or(ConfigError::MissingPasswordHash)?;
        let hash = hash.trim().to_owned();
        PasswordHash::new(&hash).map_err(|e| ConfigError::InvalidPasswordHash(e.to_string()))?;
        if self.session_ttl_hours == 0 {
            return Err(ConfigError::InvalidTtl);
        }
        if !self.service_offline_factor.is_finite() || self.service_offline_factor < 1.0 {
            return Err(ConfigError::InvalidOfflineFactor);
        }
        if self.backup_keep == 0 || self.backup_interval_h == 0 {
            return Err(ConfigError::InvalidBackup);
        }
        let backup = self.backup_dir.map(|dir| crate::backup::BackupConfig {
            dir,
            keep: self.backup_keep,
            interval: Duration::from_secs(self.backup_interval_h * 3600),
        });
        let thumb_dir = self.thumb_dir.unwrap_or_else(|| {
            self.db
                .parent()
                .unwrap_or_else(|| std::path::Path::new("."))
                .join("thumbs")
        });
        Ok(ServerConfig {
            bind: self.bind,
            db: self.db,
            thumb_dir,
            web_dir: self.web_dir,
            user: self.user,
            password_hash: hash,
            session_ttl: Duration::from_secs(self.session_ttl_hours * 3600),
            secure_cookie: self.secure_cookie,
            service_offline_factor: self.service_offline_factor,
            backup,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args() -> ServerArgs {
        Cli::parse_from(["vp-catalog"]).server
    }

    #[test]
    fn missing_password_hash_fails() {
        assert!(matches!(
            args().into_config(None),
            Err(ConfigError::MissingPasswordHash)
        ));
        assert!(matches!(
            args().into_config(Some("  ".into())),
            Err(ConfigError::MissingPasswordHash)
        ));
    }

    #[test]
    fn offline_factor_below_one_fails() {
        let hash = "$argon2id$v=19$m=8,t=1,p=1$c29tZXNhbHQ$YWJjZGVmZ2hpamtsbW5vcHFyc3R1dnd4eXo";
        let mut a = args();
        a.service_offline_factor = 0.5;
        assert!(matches!(
            a.into_config(Some(hash.into())),
            Err(ConfigError::InvalidOfflineFactor)
        ));
    }

    #[test]
    fn backup_defaults_and_limits() {
        let hash = "$argon2id$v=19$m=8,t=1,p=1$c29tZXNhbHQ$YWJjZGVmZ2hpamtsbW5vcHFyc3R1dnd4eXo";
        assert!(
            args()
                .into_config(Some(hash.into()))
                .unwrap()
                .backup
                .is_none()
        );
        let mut a = args();
        a.backup_dir = Some("/b".into());
        let b = a
            .clone()
            .into_config(Some(hash.into()))
            .unwrap()
            .backup
            .unwrap();
        assert_eq!((b.keep, b.interval), (7, Duration::from_secs(24 * 3600)));
        a.backup_keep = 0;
        assert!(matches!(
            a.into_config(Some(hash.into())),
            Err(ConfigError::InvalidBackup)
        ));
    }

    #[test]
    fn invalid_phc_string_fails() {
        assert!(matches!(
            args().into_config(Some("not-a-hash".into())),
            Err(ConfigError::InvalidPasswordHash(_))
        ));
    }

    #[test]
    fn valid_hash_and_defaults() {
        let hash = "$argon2id$v=19$m=8,t=1,p=1$c29tZXNhbHQ$YWJjZGVmZ2hpamtsbW5vcHFyc3R1dnd4eXo";
        let c = args().into_config(Some(hash.into())).unwrap();
        assert_eq!(c.bind.to_string(), "127.0.0.1:8080");
        assert_eq!(c.session_ttl, Duration::from_secs(12 * 3600));
        assert_eq!(c.user, "admin");
        assert_eq!(c.service_offline_factor, 3.0);
        assert_eq!(c.thumb_dir, std::path::Path::new("/data/catalog/thumbs"));
    }
}
