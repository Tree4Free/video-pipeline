//! Naming rules shared with the sorter (Design-Doc 7.1–7.3).
//!
//! The catalog derives alias keys and letter groups with the *configured* sorter rules
//! (`sorter` key in the KV bucket `vp-config`), via the same functions the sorter uses
//! (`vp_common::naming`). Without NATS the defaults apply.

use std::sync::{Arc, RwLock};

use tokio_util::sync::CancellationToken;
use vp_common::config::ConfigWatch;
use vp_common::generated::SorterConfig;
use vp_common::naming::{GroupConfig, MatchConfig, fold, letter_group};

/// Rules for comparison keys and letter groups.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Naming {
    pub matching: MatchConfig,
    pub groups: GroupConfig,
}

impl From<&SorterConfig> for Naming {
    fn from(cfg: &SorterConfig) -> Self {
        Self {
            matching: MatchConfig::from(cfg),
            groups: GroupConfig::from(cfg),
        }
    }
}

impl Naming {
    /// Comparison key of a name (alias key, `match_key`, search needle).
    pub fn fold(&self, s: &str) -> String {
        fold(s, self.matching)
    }

    /// Letter group of an artist.
    pub fn letter_group(&self, artist: &str) -> String {
        letter_group(artist, &self.groups)
    }
}

/// Current rules, updated when the sorter config changes.
#[derive(Debug, Clone, Default)]
pub struct SharedNaming(Arc<RwLock<Naming>>);

impl SharedNaming {
    pub fn new(naming: Naming) -> Self {
        Self(Arc::new(RwLock::new(naming)))
    }

    /// Snapshot of the current rules.
    pub fn get(&self) -> Naming {
        self.0
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn set(&self, naming: Naming) {
        *self
            .0
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = naming;
    }

    /// Follows the `sorter` config until `shutdown`.
    pub fn follow(&self, watch: ConfigWatch<SorterConfig>, shutdown: CancellationToken) {
        let shared = self.clone();
        tokio::spawn(async move {
            let mut rx = watch.subscribe();
            shared.set(Naming::from(&*rx.borrow().value));
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    changed = rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        let naming = Naming::from(&*rx.borrow_and_update().value);
                        tracing::info!("sorter naming rules updated");
                        shared.set(naming);
                    }
                }
            }
            drop(watch);
        });
    }
}
