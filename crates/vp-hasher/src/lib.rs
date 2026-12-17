//! Hash jobs.
//!
//! - [`dispatcher`]: hands queued hash jobs to workers by weight.
//! - [`results`]: validates and stores frame hashes, records failures.
//! - [`local`]: the built-in worker that hashes inside the server.
//! - [`api`]: the server side of the Hash Worker API for remote workers.
//! - [`tokens`]: worker tokens.
//! - [`settings`]: hashing settings stored in the catalog.

pub mod api;
pub mod dispatcher;
pub mod local;
pub mod results;
pub mod settings;
pub mod tokens;

use std::sync::Arc;

use vp_catalog::Db;
use vp_core::VideoId;
use vp_core::events::EventBus;
use vp_core::paths::StorageRoot;

pub use dispatcher::Dispatcher;
pub use settings::HashSettings;

/// Callbacks into the rest of the pipeline.
pub trait HashHooks: Send + Sync + 'static {
    /// The video cannot be hashed (non-retryable failure or attempts exhausted).
    fn hash_failed(
        &self,
        video_id: VideoId,
        message: String,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>>;
}

/// Shared state of the hasher module.
#[derive(Clone)]
pub struct Hasher {
    pub db: Db,
    pub bus: EventBus,
    pub storage: StorageRoot,
    pub dispatcher: Arc<Dispatcher>,
    pub hooks: Arc<dyn HashHooks>,
    /// Version of the server program, reported in the handshake.
    pub server_version: String,
    /// ffmpeg/ffprobe used by the local worker.
    pub tools: vp_hash_api::hashing::Tools,
}

impl std::fmt::Debug for Hasher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hasher").finish_non_exhaustive()
    }
}

impl Hasher {
    pub fn new(
        db: Db,
        bus: EventBus,
        storage: StorageRoot,
        hooks: Arc<dyn HashHooks>,
        server_version: impl Into<String>,
        tools: vp_hash_api::hashing::Tools,
    ) -> Self {
        Self {
            dispatcher: Arc::new(Dispatcher::new(db.clone())),
            db,
            bus,
            storage,
            hooks,
            server_version: server_version.into(),
            tools,
        }
    }

    /// Current hashing settings.
    pub async fn settings(&self) -> Result<HashSettings, vp_catalog::DbError> {
        self.db.call(|c| settings::load(c)).await
    }
}
