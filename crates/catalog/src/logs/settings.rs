//! Current retention settings (`CatalogConfig.logs`), updated live.

use std::sync::{Arc, RwLock};

use tokio_util::sync::CancellationToken;
use vp_common::config::ConfigWatch;
use vp_common::generated::{CatalogConfig, LogsConfig};

fn from_config(cfg: &CatalogConfig) -> LogsConfig {
    cfg.logs.clone().unwrap_or_default()
}

/// Current log retention rules; the retention task takes a snapshot per run.
#[derive(Debug, Clone, Default)]
pub struct SharedLogsSettings(Arc<RwLock<LogsConfig>>);

impl SharedLogsSettings {
    pub fn new(cfg: LogsConfig) -> Self {
        Self(Arc::new(RwLock::new(cfg)))
    }

    pub fn get(&self) -> LogsConfig {
        self.0
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn set(&self, cfg: LogsConfig) {
        *self
            .0
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = cfg;
    }

    /// Applies a catalog config; returns `true` if the log settings changed.
    pub fn apply_config(&self, cfg: &CatalogConfig) -> bool {
        let new = from_config(cfg);
        let changed = self.get() != new;
        self.set(new);
        changed
    }

    /// Follows the `catalog` config until `shutdown`.
    pub fn follow(&self, watch: ConfigWatch<CatalogConfig>, shutdown: CancellationToken) {
        let shared = self.clone();
        tokio::spawn(async move {
            let mut rx = watch.subscribe();
            shared.apply_config(&rx.borrow().value);
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    changed = rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        if shared.apply_config(&rx.borrow_and_update().value) {
                            let c = shared.get();
                            tracing::info!(
                                max_rows = c.max_rows,
                                retention_days = c.retention_days.get(),
                                "log retention updated"
                            );
                        }
                    }
                }
            }
            drop(watch);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_changes_are_detected() {
        let s = SharedLogsSettings::default();
        let mut cfg = CatalogConfig {
            logs: None,
            stuck_jobs: None,
        };
        assert!(!s.apply_config(&cfg), "defaults stay defaults");
        cfg.logs = Some(LogsConfig {
            max_rows: 10,
            ..LogsConfig::default()
        });
        assert!(s.apply_config(&cfg));
        assert_eq!(s.get().max_rows, 10);
        assert!(!s.apply_config(&cfg));
        cfg.logs = None;
        assert!(s.apply_config(&cfg));
        assert_eq!(s.get(), LogsConfig::default());
    }
}
