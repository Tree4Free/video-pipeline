//! Schutz vor doppelter Verarbeitung.
//!
//! JetStream stellt „mindestens einmal“ zu. Der [`ProcessedStore`] merkt sich die Event-IDs
//! bereits verarbeiteter Nachrichten und ist die **erste** Verteidigungslinie; jeder Handler
//! muss trotzdem idempotent sein (CLAUDE.md). Persistente Varianten bauen die Services selbst
//! (Catalog: SQLite, #11).

use std::collections::{HashSet, VecDeque};
use std::future::Future;
use std::sync::Mutex;

use crate::generated::Ulid;

use super::NatsError;

pub trait ProcessedStore: Send + Sync {
    fn is_processed(&self, event_id: &Ulid)
    -> impl Future<Output = Result<bool, NatsError>> + Send;
    fn mark_processed(&self, event_id: &Ulid)
    -> impl Future<Output = Result<(), NatsError>> + Send;
}

#[derive(Debug, Default)]
struct Inner {
    set: HashSet<Ulid>,
    order: VecDeque<Ulid>,
}

/// Begrenzter In-Memory-Speicher; verdrängt die ältesten Einträge zuerst.
#[derive(Debug)]
pub struct MemoryProcessedStore {
    capacity: usize,
    inner: Mutex<Inner>,
}

impl MemoryProcessedStore {
    pub const DEFAULT_CAPACITY: usize = 100_000;

    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            inner: Mutex::new(Inner::default()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl Default for MemoryProcessedStore {
    fn default() -> Self {
        Self::new(Self::DEFAULT_CAPACITY)
    }
}

impl ProcessedStore for MemoryProcessedStore {
    async fn is_processed(&self, event_id: &Ulid) -> Result<bool, NatsError> {
        Ok(self.lock().set.contains(event_id))
    }

    async fn mark_processed(&self, event_id: &Ulid) -> Result<(), NatsError> {
        let mut inner = self.lock();
        if inner.set.insert(event_id.clone()) {
            inner.order.push_back(event_id.clone());
            while inner.order.len() > self.capacity {
                if let Some(old) = inner.order.pop_front() {
                    inner.set.remove(&old);
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nats::envelope::new_ulid;

    #[tokio::test]
    async fn memory_store_evicts_oldest() {
        let store = MemoryProcessedStore::new(2);
        let ids: Vec<Ulid> = (0..3).map(|_| new_ulid()).collect();
        for id in &ids {
            assert!(!store.is_processed(id).await.unwrap());
            store.mark_processed(id).await.unwrap();
        }
        assert!(!store.is_processed(&ids[0]).await.unwrap());
        assert!(store.is_processed(&ids[1]).await.unwrap());
        assert!(store.is_processed(&ids[2]).await.unwrap());
        store.mark_processed(&ids[2]).await.unwrap(); // doppelt: keine zusätzliche Verdrängung
        assert!(store.is_processed(&ids[1]).await.unwrap());
    }
}
