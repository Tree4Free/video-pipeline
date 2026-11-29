//! Access to the KV bucket `vp-config` behind a trait (mockable in tests).

use std::collections::HashMap;
use std::sync::Mutex;

use async_nats::jetstream::{self, kv};
use futures::future::BoxFuture;
use vp_common::config::BUCKET;

/// NATS limits the history of a KV key to 64 revisions.
const HISTORY: i64 = 64;

/// Current value of a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KvEntry {
    /// KV revision (global stream sequence, not consecutive per key).
    pub revision: u64,
    pub value: Vec<u8>,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The expected revision does not match (or the key exists already on create).
    #[error("revision conflict")]
    Conflict,
    #[error("config store unavailable: {0}")]
    Unavailable(String),
}

pub trait ConfigStore: Send + Sync {
    /// Current entry, `None` if the key does not exist (or was deleted).
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<KvEntry>, StoreError>>;

    /// Writes `value`. `expected = None` creates the key (conflict if it exists);
    /// `Some(rev)` updates only if `rev` is still the latest revision. Returns the new revision.
    fn put<'a>(
        &'a self,
        key: &'a str,
        value: Vec<u8>,
        expected: Option<u64>,
    ) -> BoxFuture<'a, Result<u64, StoreError>>;
}

/// Without NATS: every access fails with `Unavailable` (HTTP 503).
#[derive(Debug, Default)]
pub struct UnavailableStore;

impl ConfigStore for UnavailableStore {
    fn get<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Option<KvEntry>, StoreError>> {
        Box::pin(async { Err(StoreError::Unavailable("no NATS connection".into())) })
    }

    fn put<'a>(
        &'a self,
        _: &'a str,
        _: Vec<u8>,
        _: Option<u64>,
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async { Err(StoreError::Unavailable("no NATS connection".into())) })
    }
}

/// In-memory store with a global revision counter like a JetStream sequence.
#[derive(Debug, Default)]
pub struct MemoryConfigStore {
    inner: Mutex<MemoryInner>,
}

#[derive(Debug, Default)]
struct MemoryInner {
    seq: u64,
    entries: HashMap<String, KvEntry>,
}

impl MemoryConfigStore {
    /// Bumps the global sequence without touching a key (simulates writes to other keys).
    pub fn bump_sequence(&self, by: u64) {
        self.inner.lock().unwrap().seq += by;
    }
}

impl ConfigStore for MemoryConfigStore {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<KvEntry>, StoreError>> {
        Box::pin(async move { Ok(self.inner.lock().unwrap().entries.get(key).cloned()) })
    }

    fn put<'a>(
        &'a self,
        key: &'a str,
        value: Vec<u8>,
        expected: Option<u64>,
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move {
            let mut g = self.inner.lock().unwrap();
            let current = g.entries.get(key).map(|e| e.revision);
            if current != expected {
                return Err(StoreError::Conflict);
            }
            g.seq += 1;
            let revision = g.seq;
            g.entries
                .insert(key.to_owned(), KvEntry { revision, value });
            Ok(revision)
        })
    }
}

/// The real bucket. Created with history on first use if missing.
pub struct NatsConfigStore {
    js: jetstream::Context,
}

impl NatsConfigStore {
    pub fn new(js: jetstream::Context) -> Self {
        Self { js }
    }

    async fn bucket(&self) -> Result<kv::Store, StoreError> {
        match self.js.get_key_value(BUCKET).await {
            Ok(s) => Ok(s),
            Err(get_err) => {
                tracing::info!(bucket = BUCKET, error = %get_err, "KV bucket missing, creating it");
                self.js
                    .create_key_value(kv::Config {
                        bucket: BUCKET.to_owned(),
                        history: HISTORY,
                        description: "Service configuration (video-pipeline)".into(),
                        ..Default::default()
                    })
                    .await
                    .map_err(|e| StoreError::Unavailable(format!("bucket {BUCKET}: {e}")))
            }
        }
    }
}

impl ConfigStore for NatsConfigStore {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<KvEntry>, StoreError>> {
        Box::pin(async move {
            let store = self.bucket().await?;
            let entry = store
                .entry(key)
                .await
                .map_err(|e| StoreError::Unavailable(e.to_string()))?;
            Ok(entry
                .filter(|e| e.operation == kv::Operation::Put)
                .map(|e| KvEntry {
                    revision: e.revision,
                    value: e.value.to_vec(),
                }))
        })
    }

    fn put<'a>(
        &'a self,
        key: &'a str,
        value: Vec<u8>,
        expected: Option<u64>,
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move {
            let store = self.bucket().await?;
            match expected {
                None => store.create(key, value.into()).await.map_err(|e| {
                    if e.kind() == kv::CreateErrorKind::AlreadyExists {
                        StoreError::Conflict
                    } else {
                        StoreError::Unavailable(e.to_string())
                    }
                }),
                Some(rev) => store.update(key, value.into(), rev).await.map_err(|e| {
                    if e.kind() == kv::UpdateErrorKind::WrongLastRevision {
                        StoreError::Conflict
                    } else {
                        StoreError::Unavailable(e.to_string())
                    }
                }),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn memory_store_create_update_conflict() {
        let s = MemoryConfigStore::default();
        assert_eq!(s.get("a").await.unwrap(), None);
        let r1 = s.put("a", b"1".to_vec(), None).await.unwrap();
        assert!(matches!(
            s.put("a", b"x".to_vec(), None).await,
            Err(StoreError::Conflict)
        ));
        s.bump_sequence(3);
        let r2 = s.put("a", b"2".to_vec(), Some(r1)).await.unwrap();
        assert!(r2 > r1 + 3, "global sequence, not per key");
        assert!(matches!(
            s.put("a", b"3".to_vec(), Some(r1)).await,
            Err(StoreError::Conflict)
        ));
        assert_eq!(s.get("a").await.unwrap().unwrap().value, b"2");
    }

    #[tokio::test]
    async fn unavailable_store_fails_every_access() {
        let s = UnavailableStore;
        assert!(matches!(s.get("a").await, Err(StoreError::Unavailable(_))));
        assert!(matches!(
            s.put("a", vec![], None).await,
            Err(StoreError::Unavailable(_))
        ));
    }
}
