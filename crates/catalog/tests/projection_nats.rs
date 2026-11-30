//! Consumer gegen einen echten `nats-server` (Hilfsmodul aus `vp-common`, Issue #9/#11).

#[path = "../../common/tests/support/nats_server.rs"]
mod nats_server;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_nats::jetstream;
use nats_server::NatsServer;
use tokio_util::sync::CancellationToken;
use vp_catalog::db::{self, Writer, videos};
use vp_catalog::live::progress::LiveProgress;
use vp_catalog::live::system_clock;
use vp_catalog::projection::consumer;
use vp_common::generated::{
    EncodeCompletedV1, EncodeRequestedV1, EncodeStartedV1, HashRequestedV1, SortCompletedV1,
    VerifyCompletedV1, VideoHashedV1, VideoIngestedV1, VideoProbedV1, VideoUniqueV1,
};
use vp_common::nats::{
    EventContext, NatsConfig, Publisher, Source, StreamSetup, connect, ensure_streams,
    wait_connected,
};

const VID: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";

fn data<T: serde::de::DeserializeOwned>(ty: &str) -> T {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../schemas/examples")
        .join(format!("{ty}.v1.json"));
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
    serde_json::from_value(v["data"].clone()).unwrap()
}

async fn eventually(what: &str, mut cond: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(15);
    while !cond() {
        assert!(Instant::now() < end, "timeout: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn count_events(readers: &db::Readers) -> i64 {
    readers
        .read_blocking(|c| Ok(c.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))?))
        .unwrap()
}

fn status(readers: &db::Readers) -> Option<videos::VideoStatus> {
    readers
        .read_blocking(|c| Ok(videos::get_by_correlation(c, VID)?.map(|v| v.status)))
        .unwrap()
}

fn start(
    js: &jetstream::Context,
    writer: &Writer,
    progress: &Arc<LiveProgress>,
) -> (
    CancellationToken,
    tokio::task::JoinHandle<anyhow::Result<()>>,
) {
    let token = CancellationToken::new();
    let h = tokio::spawn(consumer::run(
        js.clone(),
        writer.clone(),
        Default::default(),
        Default::default(),
        progress.clone(),
        token.clone(),
        None,
    ));
    (token, h)
}

#[tokio::test]
async fn consumer_projects_published_events() {
    let Some(server) = NatsServer::start() else {
        return;
    };
    let client = connect(&NatsConfig::new(server.url(), "test"))
        .await
        .unwrap();
    wait_connected(&client, Duration::from_secs(10))
        .await
        .unwrap();
    let js = jetstream::new(client.clone());
    ensure_streams(&js, StreamSetup::CreateOrUpdate)
        .await
        .unwrap();
    let publisher = Publisher::new(client, Source::new("analyzer", "test").unwrap());

    let dir = tempfile::tempdir().unwrap();
    let (writer, readers) = db::open(dir.path().join("catalog.db"), 1).unwrap();
    let progress = Arc::new(LiveProgress::new(Arc::new(readers.clone()), system_clock()));
    let ingested: VideoIngestedV1 = data("video.ingested");
    let ctx = EventContext::for_video(&ingested.video_id);

    publisher.publish(&ingested, &ctx).await.unwrap();
    publisher
        .publish(&data::<VideoProbedV1>("video.probed"), &ctx)
        .await
        .unwrap();

    let (token, handle) = start(&js, &writer, &progress);
    eventually("video PROBED", || {
        status(&readers) == Some(videos::VideoStatus::Probed)
    })
    .await;
    assert_eq!(count_events(&readers), 2);

    // Neustart: nichts wird doppelt verarbeitet, neue Events kommen an.
    token.cancel();
    handle.await.unwrap().unwrap();
    publisher
        .publish(&data::<HashRequestedV1>("hash.requested"), &ctx)
        .await
        .unwrap();
    // The job goes to the VP_HASH work queue, which the catalog does not read.
    publisher
        .publish(&data::<VideoHashedV1>("video.hashed"), &ctx)
        .await
        .unwrap();
    let (token, handle) = start(&js, &writer, &progress);
    eventually("video HASHED", || {
        status(&readers) == Some(videos::VideoStatus::Hashed)
    })
    .await;
    assert_eq!(count_events(&readers), 3);
    let mut hash = js.get_stream("VP_HASH").await.unwrap();
    assert_eq!(hash.info().await.unwrap().state.messages, 1);
    token.cancel();
    handle.await.unwrap().unwrap();
}

/// `encode.requested.<profile>` goes to the work queue `VP_ENCODE`, which the catalog does not
/// read (#245). `video.unique` alone queues the video; the run ends in `STORED`.
#[tokio::test]
async fn encode_path_without_encode_requested_projection() {
    let Some(server) = NatsServer::start() else {
        return;
    };
    let client = connect(&NatsConfig::new(server.url(), "test"))
        .await
        .unwrap();
    wait_connected(&client, Duration::from_secs(10))
        .await
        .unwrap();
    let js = jetstream::new(client.clone());
    ensure_streams(&js, StreamSetup::CreateOrUpdate)
        .await
        .unwrap();
    let publisher = Publisher::new(client, Source::new("analyzer", "test").unwrap());

    let dir = tempfile::tempdir().unwrap();
    let (writer, readers) = db::open(dir.path().join("catalog.db"), 1).unwrap();
    let progress = Arc::new(LiveProgress::new(Arc::new(readers.clone()), system_clock()));
    let ingested: VideoIngestedV1 = data("video.ingested");
    let ctx = EventContext::for_video(&ingested.video_id);

    publisher.publish(&ingested, &ctx).await.unwrap();
    publisher
        .publish(&data::<VideoProbedV1>("video.probed"), &ctx)
        .await
        .unwrap();
    publisher
        .publish(&data::<VideoHashedV1>("video.hashed"), &ctx)
        .await
        .unwrap();
    publisher
        .publish(&data::<VideoUniqueV1>("video.unique"), &ctx)
        .await
        .unwrap();
    let requested: EncodeRequestedV1 = data("encode.requested");
    let profile = requested.profile.to_string();
    publisher
        .publish_to(&profile, &requested, &ctx)
        .await
        .unwrap();
    publisher
        .publish(&data::<EncodeStartedV1>("encode.started"), &ctx)
        .await
        .unwrap();
    publisher
        .publish(&data::<EncodeCompletedV1>("encode.completed"), &ctx)
        .await
        .unwrap();
    publisher
        .publish(&data::<VerifyCompletedV1>("verify.completed"), &ctx)
        .await
        .unwrap();
    let mut sorted: SortCompletedV1 = data("sort.completed");
    sorted.replaced_video_id = None;
    publisher.publish(&sorted, &ctx).await.unwrap();

    let (token, handle) = start(&js, &writer, &progress);
    eventually("video STORED", || {
        status(&readers) == Some(videos::VideoStatus::Stored)
    })
    .await;
    let invalid = readers
        .read_blocking(|c| {
            Ok(videos::get_by_correlation(c, VID)?
                .and_then(|v| v.warnings)
                .map(|w| w.matches("invalid_transition").count())
                .unwrap_or(0))
        })
        .unwrap();
    assert_eq!(invalid, 0);
    // The catalog consumed no job: the encode request is still queued.
    let mut encode = js.get_stream("VP_ENCODE").await.unwrap();
    assert_eq!(encode.info().await.unwrap().state.messages, 1);
    token.cancel();
    handle.await.unwrap().unwrap();
}
