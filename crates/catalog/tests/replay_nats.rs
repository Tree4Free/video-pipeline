//! `vp-catalog replay` against a real `nats-server` (skipped without one, see `nats_server`).

#[path = "../../common/tests/support/nats_server.rs"]
mod nats_server;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_nats::jetstream;
use nats_server::NatsServer;
use rusqlite::types::Value;
use tokio_util::sync::CancellationToken;
use vp_catalog::db::{self, Readers, Writer};
use vp_catalog::live::progress::LiveProgress;
use vp_catalog::live::system_clock;
use vp_catalog::naming::Naming;
use vp_catalog::projection::consumer;
use vp_catalog::replay::{self, ReplayError, ReplayOptions};
use vp_common::generated::{HashRequestedV1, VideoHashedV1, VideoIngestedV1, VideoProbedV1};
use vp_common::nats::{
    EventContext, NatsConfig, Publisher, Source, StreamSetup, connect, ensure_streams,
    wait_connected,
};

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

/// All rows of a table as debug strings, ordered by the first column.
fn dump(readers: &Readers, sql: &'static str) -> Vec<Vec<Value>> {
    readers
        .read_blocking(move |c| {
            let mut stmt = c.prepare(sql)?;
            let n = stmt.column_count();
            let rows = stmt
                .query_map([], |r| (0..n).map(|i| r.get::<_, Value>(i)).collect())?
                .collect::<rusqlite::Result<Vec<Vec<Value>>>>()?;
            Ok(rows)
        })
        .unwrap()
}

/// Comparable content of both tables (no time columns that depend on the run).
fn snapshot(readers: &Readers) -> (Vec<Vec<Value>>, Vec<Vec<Value>>) {
    (
        dump(readers, "SELECT * FROM events ORDER BY id"),
        dump(
            readers,
            "SELECT correlation_id, original_name, origin, status, sha256_original
             FROM videos ORDER BY correlation_id",
        ),
    )
}

struct Fixture {
    _server: NatsServer,
    js: jetstream::Context,
    _dir: tempfile::TempDir,
}

/// Server, streams and three published events of one video.
async fn fixture() -> Option<Fixture> {
    let server = NatsServer::start()?;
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
    let ingested: VideoIngestedV1 = data("video.ingested");
    let ctx = EventContext::for_video(&ingested.video_id);
    publisher.publish(&ingested, &ctx).await.unwrap();
    publisher
        .publish(&data::<VideoProbedV1>("video.probed"), &ctx)
        .await
        .unwrap();
    publisher
        .publish(&data::<HashRequestedV1>("hash.requested"), &ctx)
        .await
        .unwrap();
    publisher
        .publish(&data::<VideoHashedV1>("video.hashed"), &ctx)
        .await
        .unwrap();
    Some(Fixture {
        _server: server,
        js,
        _dir: tempfile::tempdir().unwrap(),
    })
}

fn open(f: &Fixture, name: &str) -> (Writer, Readers) {
    db::open(f._dir.path().join(name), 1).unwrap()
}

fn opts(allow_partial: bool) -> ReplayOptions {
    ReplayOptions {
        allow_partial,
        batch: 2, // smaller than the stream: more than one batch
    }
}

fn start_live(
    js: &jetstream::Context,
    writer: &Writer,
    readers: &Readers,
) -> (
    CancellationToken,
    tokio::task::JoinHandle<anyhow::Result<()>>,
) {
    let token = CancellationToken::new();
    let progress = Arc::new(LiveProgress::new(Arc::new(readers.clone()), system_clock()));
    let h = tokio::spawn(consumer::run(
        js.clone(),
        writer.clone(),
        Default::default(),
        Default::default(),
        progress,
        token.clone(),
        None,
    ));
    (token, h)
}

#[tokio::test]
async fn replay_equals_live_projection() {
    let Some(f) = fixture().await else { return };
    let (live_w, live_r) = open(&f, "live.db");
    let (token, handle) = start_live(&f.js, &live_w, &live_r);
    eventually("live projection", || {
        dump(&live_r, "SELECT id FROM events").len() == 3
    })
    .await;
    token.cancel();
    handle.await.unwrap().unwrap();

    let (w, r) = open(&f, "replayed.db");
    let stats = replay::run(&f.js, &w, &Naming::default(), opts(false))
        .await
        .unwrap();
    assert_eq!((stats.events, stats.duplicates, stats.invalid), (3, 0, 0));
    assert_eq!(stats.videos, 1);
    assert_eq!(snapshot(&r), snapshot(&live_r));

    // The replay consumer is gone again.
    let stream = f.js.get_stream("VP_EVENTS").await.unwrap();
    assert!(
        stream
            .get_consumer::<jetstream::consumer::pull::Config>(replay::CONSUMER)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn catalog_all_after_replay_sees_only_duplicates() {
    let Some(f) = fixture().await else { return };
    let (w, r) = open(&f, "replayed.db");
    replay::run(&f.js, &w, &Naming::default(), opts(false))
        .await
        .unwrap();
    let before = snapshot(&r);
    // `catalog-all` never ran: it now delivers all three events again.
    let (token, handle) = start_live(&f.js, &w, &r);
    let stream = f.js.get_stream("VP_EVENTS").await.unwrap();
    let end = Instant::now() + Duration::from_secs(15);
    loop {
        if let Ok(mut c) = stream
            .get_consumer::<jetstream::consumer::pull::Config>("catalog-all")
            .await
        {
            let i = c.info().await.unwrap();
            if i.delivered.stream_sequence >= 3 && i.num_ack_pending == 0 {
                break;
            }
        }
        assert!(Instant::now() < end, "timeout: catalog-all caught up");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    token.cancel();
    handle.await.unwrap().unwrap();
    assert_eq!(snapshot(&r), before);
}

#[tokio::test]
async fn non_empty_database_is_rejected() {
    let Some(f) = fixture().await else { return };
    let (w, _r) = open(&f, "used.db");
    replay::run(&f.js, &w, &Naming::default(), opts(false))
        .await
        .unwrap();
    let err = replay::run(&f.js, &w, &Naming::default(), opts(false))
        .await
        .unwrap_err();
    assert!(matches!(err, ReplayError::NotEmpty(3)));
}

#[tokio::test]
async fn truncated_stream_needs_allow_partial() {
    let Some(f) = fixture().await else { return };
    let stream = f.js.get_stream("VP_EVENTS").await.unwrap();
    stream.purge().sequence(3).await.unwrap(); // drops sequences 1 and 2
    let (w, r) = open(&f, "partial.db");
    let err = replay::run(&f.js, &w, &Naming::default(), opts(false))
        .await
        .unwrap_err();
    assert!(matches!(err, ReplayError::Partial(3)));
    assert!(dump(&r, "SELECT id FROM events").is_empty());
    let stats = replay::run(&f.js, &w, &Naming::default(), opts(true))
        .await
        .unwrap();
    assert_eq!((stats.events, stats.first_seq), (1, 3));
}
