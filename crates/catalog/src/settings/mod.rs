//! Configuration API building blocks (issue #15, Design-Doc 4.5): the KV store behind a trait,
//! validation of the stored overlay and the change diff for `vp.config.changed`.

pub mod diff;
pub mod kv;
pub mod validate;

pub use diff::diff_paths;
pub use kv::{
    ConfigStore, KvEntry, MemoryConfigStore, NatsConfigStore, StoreError, UnavailableStore,
};
pub use validate::{ValidationIssue, validate};

use vp_common::config::ServiceConfig;
use vp_common::generated::{
    AnalyzerConfig, CatalogConfig, EncoderConfig, HashServiceConfig, SorterConfig,
};

/// Keys of the bucket `vp-config` (one per service).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConfigKey {
    Analyzer,
    HashService,
    Encoder,
    Sorter,
    Catalog,
}

impl ConfigKey {
    pub const ALL: [ConfigKey; 5] = [
        Self::Analyzer,
        Self::HashService,
        Self::Encoder,
        Self::Sorter,
        Self::Catalog,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Analyzer => <AnalyzerConfig as ServiceConfig>::KEY,
            Self::HashService => <HashServiceConfig as ServiceConfig>::KEY,
            Self::Encoder => <EncoderConfig as ServiceConfig>::KEY,
            Self::Sorter => <SorterConfig as ServiceConfig>::KEY,
            Self::Catalog => <CatalogConfig as ServiceConfig>::KEY,
        }
    }

    /// Drops retired top-level keys (removed from the schema, possibly still stored) from
    /// `value` and returns them; see `vp_common::config::strip_retired_keys`.
    pub fn strip_retired(self, value: &mut serde_json::Value) -> Vec<&'static str> {
        use vp_common::config::strip_retired_keys;
        match self {
            Self::Analyzer => strip_retired_keys::<AnalyzerConfig>(value),
            Self::HashService => strip_retired_keys::<HashServiceConfig>(value),
            Self::Encoder => strip_retired_keys::<EncoderConfig>(value),
            Self::Sorter => strip_retired_keys::<SorterConfig>(value),
            Self::Catalog => strip_retired_keys::<CatalogConfig>(value),
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }

    /// Path of the JSON schema in the repository (`schema_ref` of the API).
    pub fn schema_ref(self) -> String {
        format!("schemas/config/{}.schema.json", self.as_str())
    }
}
