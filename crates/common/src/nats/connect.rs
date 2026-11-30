//! Verbindungsaufbau.

use std::fmt;
use std::path::PathBuf;

use async_nats::{Client, ConnectOptions, Event};

use super::NatsError;

pub const DEFAULT_URL: &str = "nats://127.0.0.1:4222";

/// Verbindungsparameter; `from_env` liest `VP_NATS_URL`, `VP_NATS_USER`,
/// `VP_NATS_PASSWORD` und `VP_NATS_CA_FILE`.
#[derive(Clone, PartialEq, Eq)]
pub struct NatsConfig {
    pub url: String,
    pub user: Option<String>,
    pub password: Option<String>,
    pub ca_file: Option<PathBuf>,
    pub connection_name: String,
}

impl NatsConfig {
    pub fn new(url: impl Into<String>, connection_name: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            user: None,
            password: None,
            ca_file: None,
            connection_name: connection_name.into(),
        }
    }

    pub fn with_credentials(
        mut self,
        user: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        self.user = Some(user.into());
        self.password = Some(password.into());
        self
    }

    pub fn from_env(connection_name: &str) -> Result<Self, NatsError> {
        Self::from_lookup(connection_name, |k| std::env::var(k).ok())
    }

    pub(crate) fn from_lookup(
        connection_name: &str,
        get: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, NatsError> {
        let non_empty = |k: &str| get(k).filter(|v| !v.is_empty());
        let user = non_empty("VP_NATS_USER");
        let password = non_empty("VP_NATS_PASSWORD");
        if user.is_some() != password.is_some() {
            return Err(NatsError::Config(
                "VP_NATS_USER und VP_NATS_PASSWORD müssen zusammen gesetzt sein".into(),
            ));
        }
        Ok(Self {
            url: non_empty("VP_NATS_URL").unwrap_or_else(|| DEFAULT_URL.to_string()),
            user,
            password,
            ca_file: non_empty("VP_NATS_CA_FILE").map(PathBuf::from),
            connection_name: connection_name.to_string(),
        })
    }
}

impl fmt::Debug for NatsConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NatsConfig")
            .field("url", &self.url)
            .field("user", &self.user)
            .field("password", &self.password.as_ref().map(|_| "***"))
            .field("ca_file", &self.ca_file)
            .field("connection_name", &self.connection_name)
            .finish()
    }
}

/// Verbindet zum Server. Der erste Verbindungsversuch darf scheitern (der Client versucht es
/// weiter), Reconnects sind unbegrenzt.
pub async fn connect(cfg: &NatsConfig) -> Result<Client, NatsError> {
    let mut opts = ConnectOptions::new()
        .name(cfg.connection_name.clone())
        .retry_on_initial_connect()
        .max_reconnects(None)
        .event_callback(|event| async move {
            match event {
                Event::Connected => tracing::info!("NATS verbunden"),
                Event::Disconnected => tracing::warn!("NATS-Verbindung verloren"),
                Event::ServerError(e) => tracing::warn!(error = %e, "NATS-Serverfehler"),
                Event::ClientError(e) => tracing::warn!(error = %e, "NATS-Clientfehler"),
                other => tracing::debug!(event = %other, "NATS-Ereignis"),
            }
        });
    if let (Some(user), Some(password)) = (&cfg.user, &cfg.password) {
        opts = opts.user_and_password(user.clone(), password.clone());
    }
    if let Some(ca) = &cfg.ca_file {
        opts = opts.add_root_certificates(ca.clone());
    }
    if cfg.url.starts_with("tls://") {
        opts = opts.require_tls(true);
    }
    opts.connect(cfg.url.as_str())
        .await
        .map_err(|e| NatsError::Connect(e.to_string()))
}

/// Steht die Verbindung gerade? (Für Reconnect-Erkennung, z. B. Cache-Neuladen nach Broadcast-Lücke.)
pub fn is_connected(client: &Client) -> bool {
    client.connection_state() == async_nats::connection::State::Connected
}

/// Wartet, bis die Verbindung steht (`connect` kehrt dank `retry_on_initial_connect` sofort
/// zurück). Für Start-Checks und Tests; Fehler bei Zeitüberschreitung.
pub async fn wait_connected(
    client: &Client,
    timeout: std::time::Duration,
) -> Result<(), NatsError> {
    let deadline = tokio::time::Instant::now() + timeout;
    while client.connection_state() != async_nats::connection::State::Connected {
        if tokio::time::Instant::now() >= deadline {
            return Err(NatsError::Connect(
                "Zeitüberschreitung beim Verbinden".into(),
            ));
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nats_config_debug_hides_password() {
        let cfg = NatsConfig::new("nats://x:4222", "t").with_credentials("analyzer", "geheim");
        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("geheim"));
        assert!(dbg.contains("analyzer"));
    }

    #[test]
    fn nats_config_from_env_defaults() {
        let cfg = NatsConfig::from_lookup("svc", |_| None).unwrap();
        assert_eq!(cfg.url, DEFAULT_URL);
        assert!(cfg.user.is_none() && cfg.password.is_none() && cfg.ca_file.is_none());
        assert_eq!(cfg.connection_name, "svc");
    }

    #[test]
    fn nats_config_from_env_reads_values_and_rejects_half_credentials() {
        let env = |k: &str| match k {
            "VP_NATS_URL" => Some("tls://nas:4222".to_string()),
            "VP_NATS_USER" => Some("encoder".to_string()),
            "VP_NATS_PASSWORD" => Some("pw".to_string()),
            "VP_NATS_CA_FILE" => Some("/etc/ca.pem".to_string()),
            _ => None,
        };
        let cfg = NatsConfig::from_lookup("svc", env).unwrap();
        assert_eq!(cfg.url, "tls://nas:4222");
        assert_eq!(cfg.user.as_deref(), Some("encoder"));
        assert_eq!(cfg.ca_file, Some(PathBuf::from("/etc/ca.pem")));

        let only_user = |k: &str| (k == "VP_NATS_USER").then(|| "x".to_string());
        assert!(NatsConfig::from_lookup("svc", only_user).is_err());
    }
}
