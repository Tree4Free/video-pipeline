//! Typisierte Konfiguration je Service aus dem KV-Bucket `vp-config` (Design-Doc 4.5).
//!
//! - Schema-Defaults (`schemas/examples/config/<key>.json`) werden mit dem Wert aus dem KV
//!   zusammengeführt (Objekte rekursiv, alles andere ersetzt).
//! - Der gemergte Wert wird gegen `schemas/config/<key>.schema.json` validiert, weil die
//!   generierten Typen nicht alle Schemaregeln (`allOf`/`contains`/`oneOf`) abbilden.
//! - [`ConfigWatch`] beobachtet den Schlüssel; ungültige Werte werden abgelehnt, der alte Wert bleibt.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use async_nats::jetstream::{
    self,
    context::{GetStreamError, GetStreamErrorKind, KeyValueError},
    kv::Operation,
};
use futures::StreamExt;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use tokio::{
    sync::{oneshot, watch},
    task::JoinHandle,
};

use crate::generated::{
    AnalyzerConfig, CatalogConfig, EncoderConfig, HashServiceConfig, SorterConfig,
};

/// Name des KV-Buckets.
pub const BUCKET: &str = "vp-config";
const BUCKET_RETRY: Duration = Duration::from_secs(30);
const WATCH_RETRY: Duration = Duration::from_secs(1);
/// How long `ConfigWatch::start` waits for the stored value before it goes on with defaults.
const INITIAL_LOAD_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("config is not valid JSON: {0}")]
    InvalidJson(serde_json::Error),
    #[error("config violates schema: {}", .0.join("; "))]
    SchemaViolation(Vec<String>),
    #[error("config does not match the generated type: {0}")]
    Deserialize(serde_json::Error),
    #[error("NATS error: {0}")]
    Nats(String),
}

/// Konfigurationstyp eines Services.
pub trait ServiceConfig: DeserializeOwned + Serialize + Clone + Send + Sync + 'static {
    /// Schlüssel im Bucket (`analyzer`, `hash-service`, `encoder`, `sorter`, `catalog`).
    const KEY: &'static str;
    /// JSON-Schema der Konfiguration (gebündelt, ohne externe `$ref`s).
    const SCHEMA: &'static str;
    /// Alle Defaults als JSON.
    const DEFAULTS: &'static str;
    /// Top-level keys that were removed from the schema but may still be stored in the KV
    /// bucket; they are dropped (with a warning) before validation.
    const RETIRED_KEYS: &'static [&'static str] = &[];

    /// Kompilierter Validator (einmal je Typ).
    fn validator() -> &'static jsonschema::Validator;
}

macro_rules! service_config {
    ($ty:ty, $key:literal) => {
        service_config!($ty, $key, retired: []);
    };
    ($ty:ty, $key:literal, retired: [$($retired:literal),* $(,)?]) => {
        impl ServiceConfig for $ty {
            const RETIRED_KEYS: &'static [&'static str] = &[$($retired),*];

            const KEY: &'static str = $key;
            const SCHEMA: &'static str =
                include_str!(concat!("../../../schemas/config/", $key, ".schema.json"));
            const DEFAULTS: &'static str =
                include_str!(concat!("../../../schemas/examples/config/", $key, ".json"));

            fn validator() -> &'static jsonschema::Validator {
                static V: LazyLock<jsonschema::Validator> = LazyLock::new(|| {
                    let schema: Value = serde_json::from_str(<$ty as ServiceConfig>::SCHEMA)
                        .expect("config schema is valid JSON");
                    jsonschema::draft202012::new(&schema).expect("config schema compiles")
                });
                &V
            }
        }
    };
}

service_config!(AnalyzerConfig, "analyzer");
// `skip_if_already_efficient` and `already_efficient` were removed in v0.7 (#340); the
// decision is made by `analyzer.encode_policy` now.
service_config!(
    EncoderConfig,
    "encoder",
    retired: ["skip_if_already_efficient", "already_efficient"]
);
service_config!(SorterConfig, "sorter");
service_config!(CatalogConfig, "catalog");
service_config!(HashServiceConfig, "hash-service");

/// Objekte rekursiv zusammenführen; alles andere (Arrays, Skalare, `null`) ersetzt den Default.
pub fn merge_defaults(defaults: &Value, overrides: &Value) -> Value {
    match (defaults, overrides) {
        (Value::Object(d), Value::Object(o)) => {
            let mut out = d.clone();
            for (k, ov) in o {
                let merged = match d.get(k) {
                    Some(dv) => merge_defaults(dv, ov),
                    None => ov.clone(),
                };
                out.insert(k.clone(), merged);
            }
            Value::Object(out)
        }
        (_, o) => o.clone(),
    }
}

/// Removes the retired top-level keys of `C` from a stored overlay and returns the removed
/// ones. Anything that is not a JSON object is left untouched.
pub fn strip_retired_keys<C: ServiceConfig>(overlay: &mut Value) -> Vec<&'static str> {
    let Some(map) = overlay.as_object_mut() else {
        return Vec::new();
    };
    C::RETIRED_KEYS
        .iter()
        .copied()
        .filter(|key| map.remove(*key).is_some())
        .collect()
}

/// Wirksame Konfiguration: Defaults, überlagert mit dem Rohwert aus dem KV (falls vorhanden),
/// gegen das Schema validiert.
///
/// Stillgelegte Schlüssel (`ServiceConfig::RETIRED_KEYS`) im Rohwert werden mit einer Warnung
/// verworfen, damit ein alter gespeicherter Stand ladbar bleibt.
pub fn effective_config<C: ServiceConfig>(raw: Option<&[u8]>) -> Result<C, ConfigError> {
    let defaults: Value = serde_json::from_str(C::DEFAULTS).expect("defaults are valid JSON");
    let merged = match raw {
        None => defaults,
        Some(bytes) => {
            let mut overrides: Value =
                serde_json::from_slice(bytes).map_err(ConfigError::InvalidJson)?;
            if !overrides.is_object() {
                return Err(ConfigError::SchemaViolation(vec![
                    "/: config must be a JSON object".into(),
                ]));
            }
            let removed = strip_retired_keys::<C>(&mut overrides);
            if !removed.is_empty() {
                tracing::warn!(key = C::KEY, removed = ?removed, "ignoring retired config keys");
            }
            merge_defaults(&defaults, &overrides)
        }
    };
    let errors: Vec<String> = C::validator()
        .iter_errors(&merged)
        .map(|e| format!("{}: {e}", e.instance_path()))
        .collect();
    if !errors.is_empty() {
        return Err(ConfigError::SchemaViolation(errors));
    }
    serde_json::from_value(merged).map_err(ConfigError::Deserialize)
}

/// Konfigurationsstand; `revision` ist die KV-Revision (`None` = Defaults).
#[derive(Debug)]
pub struct ConfigSnapshot<C> {
    pub value: Arc<C>,
    pub revision: Option<u64>,
}

impl<C> Clone for ConfigSnapshot<C> {
    fn clone(&self) -> Self {
        Self {
            value: self.value.clone(),
            revision: self.revision,
        }
    }
}

/// Beobachtet den Konfigurationsschlüssel eines Services.
pub struct ConfigWatch<C> {
    rx: watch::Receiver<ConfigSnapshot<C>>,
    task: JoinHandle<()>,
}

impl<C> Drop for ConfigWatch<C> {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn defaults_snapshot<C: ServiceConfig>() -> ConfigSnapshot<C> {
    ConfigSnapshot {
        value: Arc::new(effective_config::<C>(None).expect("defaults match the schema")),
        revision: None,
    }
}

impl<C: ServiceConfig> ConfigWatch<C> {
    /// Startet die Beobachtung. Fehlt der Bucket oder der Schlüssel, gelten die Defaults
    /// (der Bucket wird im Hintergrund weiter gesucht).
    ///
    /// Waits until the stored value is loaded (at most `INITIAL_LOAD_TIMEOUT`), so that
    /// `current()` right after `start` is the stored config, not the defaults: services read
    /// settings once at startup (e.g. the encoder's profiles and work queues).
    pub async fn start(js: jetstream::Context) -> Result<Self, ConfigError> {
        let (tx, rx) = watch::channel(defaults_snapshot::<C>());
        let (ready_tx, ready_rx) = oneshot::channel();
        let task = tokio::spawn(run::<C>(js, tx, Some(ready_tx)));
        if tokio::time::timeout(INITIAL_LOAD_TIMEOUT, ready_rx)
            .await
            .is_err()
        {
            tracing::warn!(
                key = C::KEY,
                timeout_s = INITIAL_LOAD_TIMEOUT.as_secs(),
                "stored config not loaded in time, starting with defaults until it arrives"
            );
        }
        Ok(Self { rx, task })
    }

    pub fn current(&self) -> ConfigSnapshot<C> {
        self.rx.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<ConfigSnapshot<C>> {
        self.rx.clone()
    }
}

fn apply<C: ServiceConfig>(
    tx: &watch::Sender<ConfigSnapshot<C>>,
    op: Operation,
    value: &[u8],
    revision: u64,
) {
    if matches!(op, Operation::Put) && tx.borrow().revision == Some(revision) {
        // Replay of the current value after a watcher rebuild: nothing to notify.
        tracing::debug!(key = C::KEY, revision, "config unchanged after re-watch");
        return;
    }
    let snapshot = match op {
        Operation::Put => match effective_config::<C>(Some(value)) {
            Ok(c) => ConfigSnapshot {
                value: Arc::new(c),
                revision: Some(revision),
            },
            Err(e) => {
                tracing::error!(key = C::KEY, revision, error = %e, "invalid config rejected, keeping previous");
                return;
            }
        },
        _ => {
            tracing::warn!(key = C::KEY, revision, "config key removed, using defaults");
            defaults_snapshot::<C>()
        }
    };
    tracing::info!(key = C::KEY, revision, "config updated");
    tx.send_replace(snapshot);
}

/// What to do with the snapshot when the KV bucket cannot be opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FallbackAction {
    UseDefaults,
    Keep,
}

/// Defaults only while nothing was ever loaded and the bucket is verifiably missing;
/// everything else (transient errors, bucket vanished after a load) keeps the current snapshot.
fn on_bucket_error(loaded: bool, missing: bool) -> FallbackAction {
    if !loaded && missing {
        FallbackAction::UseDefaults
    } else {
        FallbackAction::Keep
    }
}

/// True only if the server answered "stream not found" (10059) for the KV stream.
/// Connection errors and timeouts are not "missing".
fn is_bucket_missing(e: &KeyValueError) -> bool {
    std::error::Error::source(e)
        .and_then(|s| s.downcast_ref::<GetStreamError>())
        .is_some_and(|g| match g.kind() {
            GetStreamErrorKind::JetStream(err) => {
                err.error_code() == jetstream::ErrorCode::STREAM_NOT_FOUND
            }
            _ => false,
        })
}

/// Signals `ready` (once) after the initial load: stored value applied, key absent, or bucket
/// verifiably missing (defaults).
fn signal_ready(ready: &mut Option<oneshot::Sender<()>>) {
    if let Some(r) = ready.take() {
        let _ = r.send(());
    }
}

async fn run<C: ServiceConfig>(
    js: jetstream::Context,
    tx: watch::Sender<ConfigSnapshot<C>>,
    mut ready: Option<oneshot::Sender<()>>,
) {
    loop {
        let store = match js.get_key_value(BUCKET).await {
            Ok(s) => s,
            Err(e) => {
                let missing = is_bucket_missing(&e);
                let loaded = tx.borrow().revision.is_some();
                match (on_bucket_error(loaded, missing), missing) {
                    (FallbackAction::UseDefaults, _) => {
                        tracing::warn!(bucket = BUCKET, key = C::KEY, error = %e, "KV bucket missing, using defaults");
                        tx.send_replace(defaults_snapshot::<C>());
                        signal_ready(&mut ready);
                    }
                    (FallbackAction::Keep, true) => {
                        tracing::warn!(bucket = BUCKET, key = C::KEY, error = %e, "KV bucket missing, keeping last config");
                    }
                    (FallbackAction::Keep, false) => {
                        tracing::warn!(bucket = BUCKET, key = C::KEY, error = %e, "KV temporarily unavailable, keeping current config");
                    }
                }
                // A missing bucket is searched slowly; a transient error is retried quickly.
                tokio::time::sleep(if missing { BUCKET_RETRY } else { WATCH_RETRY }).await;
                continue;
            }
        };
        if ready.is_some() {
            // Initial load before the watch; its replay of the same revision is skipped in `apply`.
            match store.entry(C::KEY).await {
                Ok(Some(entry)) => {
                    apply::<C>(&tx, entry.operation, &entry.value, entry.revision);
                    signal_ready(&mut ready);
                }
                Ok(None) => signal_ready(&mut ready),
                Err(e) => tracing::warn!(key = C::KEY, error = %e, "initial config read failed"),
            }
        }
        // `watch_with_history` liefert zuerst den letzten Wert des Schlüssels (falls vorhanden),
        // danach alle Änderungen.
        let mut watcher = match store.watch_with_history(C::KEY).await {
            Ok(w) => w,
            Err(e) => {
                tracing::warn!(key = C::KEY, error = %e, "config watch failed, retrying");
                tokio::time::sleep(WATCH_RETRY).await;
                continue;
            }
        };
        while let Some(item) = watcher.next().await {
            match item {
                Ok(entry) => {
                    apply::<C>(&tx, entry.operation, &entry.value, entry.revision);
                    signal_ready(&mut ready);
                }
                Err(e) => {
                    tracing::warn!(key = C::KEY, error = %e, "config watch error");
                    break;
                }
            }
        }
        tokio::time::sleep(WATCH_RETRY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn defaults_equal_example<C: ServiceConfig + PartialEq + std::fmt::Debug>() {
        let from_example: C = serde_json::from_str(C::DEFAULTS).unwrap();
        assert_eq!(
            effective_config::<C>(None).unwrap(),
            from_example,
            "{}",
            C::KEY
        );
        let schema: Value = serde_json::from_str(C::SCHEMA).unwrap();
        assert!(schema.is_object());
    }

    #[test]
    fn defaults_match_examples_for_all_services() {
        defaults_equal_example::<AnalyzerConfig>();
        defaults_equal_example::<EncoderConfig>();
        defaults_equal_example::<SorterConfig>();
        defaults_equal_example::<CatalogConfig>();
        defaults_equal_example::<HashServiceConfig>();
    }

    #[test]
    fn partial_override_keeps_defaults() {
        let base = effective_config::<AnalyzerConfig>(None).unwrap();
        let cfg = effective_config::<AnalyzerConfig>(Some(br#"{"probe": {"min_duration_s": 5}}"#))
            .unwrap();
        let v = serde_json::to_value(&cfg).unwrap();
        let b = serde_json::to_value(&base).unwrap();
        assert_eq!(v["probe"]["min_duration_s"].as_f64(), Some(5.0));
        assert_eq!(v["inbox"], b["inbox"]);
        assert_eq!(v["duplicate_decision"], b["duplicate_decision"]);
    }

    #[test]
    fn arrays_replace_defaults() {
        let merged = merge_defaults(
            &json!({"a": [1, 2, 3], "b": {"c": 1, "d": 2}}),
            &json!({"a": [9], "b": {"c": 5}}),
        );
        assert_eq!(merged, json!({"a": [9], "b": {"c": 5, "d": 2}}));
    }

    #[test]
    fn invalid_json_rejected() {
        assert!(matches!(
            effective_config::<AnalyzerConfig>(Some(b"{nope")),
            Err(ConfigError::InvalidJson(_))
        ));
        assert!(matches!(
            effective_config::<AnalyzerConfig>(Some(b"[1]")),
            Err(ConfigError::SchemaViolation(_))
        ));
    }

    #[test]
    fn schema_violation_reported_with_path() {
        let Err(ConfigError::SchemaViolation(errs)) =
            effective_config::<AnalyzerConfig>(Some(br#"{"probe": {"min_duration_s": "x"}}"#))
        else {
            panic!("expected schema violation");
        };
        assert!(errs.iter().any(|e| e.starts_with("/probe")), "{errs:?}");
    }

    #[test]
    fn duplicate_quality_criterion_rejected() {
        let base: Value = serde_json::from_str(AnalyzerConfig::DEFAULTS).unwrap();
        let crit = base["quality_comparison"]["criteria"][0].clone();
        let raw = json!({"quality_comparison": {"criteria": [crit.clone(), crit]}});
        let res = effective_config::<AnalyzerConfig>(Some(raw.to_string().as_bytes()));
        assert!(
            matches!(res, Err(ConfigError::SchemaViolation(_))),
            "{res:?}"
        );
    }

    #[test]
    fn retired_encoder_keys_are_ignored() {
        let raw = br#"{"skip_if_already_efficient": false,
            "already_efficient": {"video_codecs": ["av1"], "max_bits_per_pixel_frame": -1},
            "parallel_jobs": 2}"#;
        let cfg = effective_config::<EncoderConfig>(Some(raw)).expect("retired keys tolerated");
        assert_eq!(cfg.parallel_jobs.get(), 2);
    }

    #[test]
    fn strip_retired_keys_reports_removed_keys() {
        let mut v = serde_json::json!({"already_efficient": {}, "parallel_jobs": 2});
        assert_eq!(
            strip_retired_keys::<EncoderConfig>(&mut v),
            ["already_efficient"]
        );
        assert_eq!(v, serde_json::json!({"parallel_jobs": 2}));
        let mut other = serde_json::json!({"already_efficient": {}});
        assert!(strip_retired_keys::<AnalyzerConfig>(&mut other).is_empty());
        assert!(other.get("already_efficient").is_some());
        let mut not_object = serde_json::json!([1]);
        assert!(strip_retired_keys::<EncoderConfig>(&mut not_object).is_empty());
        assert!(effective_config::<EncoderConfig>(Some(b"[1]")).is_err());
    }

    #[test]
    fn unknown_field_rejected() {
        assert!(effective_config::<AnalyzerConfig>(Some(br#"{"bogus": 1}"#)).is_err());
    }

    #[test]
    fn bucket_error_fallback_decision() {
        use FallbackAction::{Keep, UseDefaults};
        assert_eq!(on_bucket_error(false, true), UseDefaults);
        assert_eq!(on_bucket_error(false, false), Keep);
        assert_eq!(on_bucket_error(true, true), Keep);
        assert_eq!(on_bucket_error(true, false), Keep);
    }

    #[test]
    fn transient_error_is_not_missing_bucket() {
        use async_nats::jetstream::context::KeyValueErrorKind;
        assert!(!is_bucket_missing(&KeyValueError::new(
            KeyValueErrorKind::GetBucket
        )));
        let io = std::io::Error::other("connection reset");
        assert!(!is_bucket_missing(&KeyValueError::with_source(
            KeyValueErrorKind::GetBucket,
            io
        )));
        let get = GetStreamError::with_source(GetStreamErrorKind::Request, "timeout");
        assert!(!is_bucket_missing(&KeyValueError::with_source(
            KeyValueErrorKind::GetBucket,
            get
        )));
    }

    #[test]
    fn keys_match_file_names() {
        assert_eq!(AnalyzerConfig::KEY, "analyzer");
        assert_eq!(HashServiceConfig::KEY, "hash-service");
    }
}
