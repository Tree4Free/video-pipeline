//! Callbacks from the modules into the rest of the pipeline.

use std::future::Future;
use std::pin::Pin;

use vp_catalog::Db;
use vp_catalog::videos::{self, VideoStatus};
use vp_core::VideoId;
use vp_core::events::{EventBus, EventKind, RejectReason};
use vp_hasher::HashHooks;

/// Hooks wired by the server.
#[derive(Debug, Clone)]
pub struct ServerHooks {
    pub db: Db,
    pub bus: EventBus,
}

impl HashHooks for ServerHooks {
    fn hash_failed(
        &self,
        video_id: VideoId,
        message: String,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            if let Err(e) = self
                .db
                .call(move |c| videos::set_status(c, video_id, VideoStatus::Rejected))
                .await
            {
                tracing::error!(video = %video_id, error = %e, "marking the video rejected failed");
            }
            self.bus.publish(
                Some(video_id),
                EventKind::VideoRejected {
                    reason: RejectReason::HashFailed,
                    detail: message,
                },
            );
        })
    }
}
