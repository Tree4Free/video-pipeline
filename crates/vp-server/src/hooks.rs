//! Callbacks from the modules into the rest of the pipeline.

use std::future::Future;
use std::pin::Pin;

use vp_catalog::Db;
use vp_catalog::files::reject_video;
use vp_core::VideoId;
use vp_core::events::{EventBus, RejectReason};
use vp_core::paths::StorageRoot;
use vp_hasher::HashHooks;

/// Hooks wired by the server.
#[derive(Debug, Clone)]
pub struct ServerHooks {
    pub db: Db,
    pub bus: EventBus,
    pub storage: StorageRoot,
}

impl HashHooks for ServerHooks {
    fn hash_failed(
        &self,
        video_id: VideoId,
        message: String,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            let storage = self.storage.clone();
            let result = self
                .db
                .call(move |c| {
                    reject_video(c, &storage, video_id, RejectReason::HashFailed, &message)
                        .map_err(|e| vp_catalog::DbError::Conflict(e.to_string()))
                })
                .await;
            match result {
                Ok(Some(event)) => {
                    self.bus.publish(Some(video_id), event);
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::error!(video = %video_id, error = %e, "rejecting the video failed")
                }
            }
        })
    }
}
