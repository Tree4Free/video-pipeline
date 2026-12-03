use std::sync::atomic::AtomicUsize;

use serde_json::{Value, json};

use super::*;
use crate::db::logs::list;

const VID: &str = "01JD7W0000000000000000004A";

/// Wire bytes of a `log.batch` for `service` with the given records.
fn batch_bytes(service: &str, dropped: u64, records: Value) -> Vec<u8> {
    let env = json!({
        "id": "01JD7X0000000000000000004C",
        "type": "log.batch",
        "version": 1,
        "source": format!("{service}@host"),
        "time": "2026-11-23T19:44:13.002Z",
        "data": {
            "service": service,
            "instance": format!("{service}@host"),
            "dropped": dropped,
            "records": records,
        }
    });
    serde_json::to_vec(&env).unwrap()
}

fn record(level: &str, message: &str) -> Value {
    json!({
        "ts": "2026-11-23T19:44:12.5Z",
        "level": level,
        "target": "vp_x::y",
        "message": message,
        "fields": {"s": "text", "n": 3, "b": true},
        "video_id": VID,
    })
}

fn raw(service: &str, records: Value) -> RawBatch {
    RawBatch {
        subject: format!("vp.log.batch.{service}"),
        payload: batch_bytes(service, 0, records),
    }
}

struct Fixture {
    sink: Sink,
    bus_rx: broadcast::Receiver<Arc<StoredLog>>,
}

fn fixture() -> Fixture {
    let (writer, readers) = crate::db::open_in_memory(2).unwrap();
    let bus = LogBus::default();
    Fixture {
        bus_rx: bus.subscribe(),
        sink: Sink {
            writer,
            readers: Arc::new(readers),
            bus,
            inserted: Arc::default(),
        },
    }
}

async fn all(sink: &Sink) -> Vec<StoredLog> {
    sink.readers
        .read(|c| list(c, &LogFilter::default(), None, 500).map(|s| s.items))
        .await
        .unwrap()
}

fn fast() -> IngestOptions {
    IngestOptions {
        flush_interval: Duration::from_millis(30),
        ..IngestOptions::default()
    }
}

#[tokio::test]
async fn stores_batches_from_all_services() {
    let mut fx = fixture();
    let services = [
        "analyzer",
        "encoder",
        "sorter",
        "catalog",
        "hash-worker",
        "matcher",
    ];
    let input = futures::stream::iter(
        services
            .iter()
            .map(|s| raw(s, json!([record("WARN", &format!("hello from {s}"))]))),
    );
    ingest(input, fx.sink.clone(), fast(), CancellationToken::new()).await;

    let rows = all(&fx.sink).await;
    assert_eq!(rows.len(), 6);
    for s in services {
        let r = rows.iter().find(|r| r.service == s).unwrap();
        assert_eq!(r.instance, format!("{s}@host"));
        assert_eq!(r.level, LogLevel::Warn);
        assert_eq!(r.target, "vp_x::y");
        assert_eq!(r.message, format!("hello from {s}"));
        assert_eq!(r.ts, "2026-11-23T19:44:12.500Z");
        assert_eq!(r.video_ulid.as_deref(), Some(VID));
        assert_eq!(r.fields["s"], "text");
        assert_eq!(r.fields["n"], 3.0);
        assert_eq!(r.fields["b"], true);
    }
    // Every stored record reached the bus, in storage order.
    let mut ids = Vec::new();
    while let Ok(l) = fx.bus_rx.try_recv() {
        ids.push(l.id);
    }
    assert_eq!(ids.len(), 6);
    assert!(ids.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(fx.sink.inserted.load(Ordering::Relaxed), 6);
}

#[tokio::test]
async fn bus_carries_integer_video_id_of_known_videos() {
    use crate::db::videos::{self, NewVideo, VideoStatus};
    let mut fx = fixture();
    fx.sink
        .writer
        .call(|conn| {
            videos::insert(
                conn,
                &NewVideo {
                    correlation_id: VID.into(),
                    original_name: "a.mkv".into(),
                    origin: "manual".into(),
                    origin_ref: None,
                    status: VideoStatus::Ingested,
                    sha256_original: "x".into(),
                    created_at: "2026-01-01T00:00:00.000Z".into(),
                },
            )
        })
        .await
        .unwrap();
    let input = futures::stream::iter([raw("encoder", json!([record("INFO", "known")]))]);
    ingest(input, fx.sink.clone(), fast(), CancellationToken::new()).await;
    let l = fx.bus_rx.try_recv().unwrap();
    assert_eq!(l.video_id, Some(1));
    assert_eq!(l.video_ulid.as_deref(), Some(VID));
    let v: Value = serde_json::to_value(&*l).unwrap();
    assert_eq!(v["level"], "INFO");
    assert_eq!(v["correlation_id"], VID);
    assert_eq!(v["video_id"], 1);
}

#[tokio::test]
async fn discards_mismatching_subject_and_malformed_messages() {
    let fx = fixture();
    let spoofed = RawBatch {
        subject: "vp.log.batch.sorter".into(),
        payload: batch_bytes("encoder", 0, json!([record("INFO", "spoofed")])),
    };
    let garbage = RawBatch {
        subject: "vp.log.batch.encoder".into(),
        payload: b"not json".to_vec(),
    };
    let ok = raw("encoder", json!([record("INFO", "fine")]));
    let input = futures::stream::iter([spoofed, garbage, ok]);
    ingest(input, fx.sink.clone(), fast(), CancellationToken::new()).await;
    let rows = all(&fx.sink).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].message, "fine");
}

#[test]
fn records_from_batch_maps_and_reports_drops() {
    let now: DateTime<Utc> = "2026-11-23T20:00:00Z".parse().unwrap();
    let decode = |dropped| {
        let bytes = batch_bytes("encoder", dropped, json!([record("TRACE", "m")]));
        decode::<LogBatchV1>(&bytes).unwrap().payload
    };
    assert!(records_from_batch("vp.log.batch.sorter", decode(0), now).is_none());
    assert!(records_from_batch("vp.log.batch", decode(0), now).is_none());

    let plain = records_from_batch("vp.log.batch.encoder", decode(0), now).unwrap();
    assert_eq!(plain.len(), 1);
    assert_eq!(plain[0].level, LogLevel::Trace);

    let rows = records_from_batch("vp.log.batch.encoder", decode(7), now).unwrap();
    assert_eq!(rows.len(), 2);
    let synthetic = &rows[0];
    assert_eq!(synthetic.level, LogLevel::Warn);
    assert_eq!(synthetic.target, SELF_TARGET);
    assert_eq!(synthetic.service, "encoder");
    assert_eq!(synthetic.instance, "encoder@host");
    assert_eq!(synthetic.message, "7 log records dropped by encoder@host");
    assert_eq!(synthetic.fields["dropped"], 7);
    assert_eq!(synthetic.ts, "2026-11-23T20:00:00.000Z");
}

#[tokio::test]
async fn dropped_count_becomes_a_warn_record() {
    let fx = fixture();
    let input = futures::stream::iter([RawBatch {
        subject: "vp.log.batch.matcher".into(),
        payload: batch_bytes("matcher", 12, json!([])),
    }]);
    ingest(input, fx.sink.clone(), fast(), CancellationToken::new()).await;
    let rows = all(&fx.sink).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].level, LogLevel::Warn);
    assert_eq!(rows[0].message, "12 log records dropped by matcher@host");
}

/// A stream fed through a channel, so tests control when messages arrive.
fn channel_stream() -> (
    tokio::sync::mpsc::UnboundedSender<RawBatch>,
    impl Stream<Item = RawBatch> + Unpin,
) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let s = futures::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|m| (m, rx)) });
    (tx, Box::pin(s))
}

async fn eventually(what: &str, mut cond: impl AsyncFnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !cond().await {
        assert!(Instant::now() < end, "timeout: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn flushes_when_enough_records_are_pending() {
    let fx = fixture();
    let (tx, input) = channel_stream();
    let opts = IngestOptions {
        flush_count: 3,
        flush_interval: Duration::from_secs(3600),
        ..IngestOptions::default()
    };
    let token = CancellationToken::new();
    let task = tokio::spawn(ingest(input, fx.sink.clone(), opts, token.clone()));
    tx.send(raw(
        "encoder",
        json!([record("INFO", "a"), record("INFO", "b")]),
    ))
    .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        all(&fx.sink).await.is_empty(),
        "below the count: no flush yet"
    );
    tx.send(raw("encoder", json!([record("INFO", "c")])))
        .unwrap();
    eventually("count flush", async || all(&fx.sink).await.len() == 3).await;
    token.cancel();
    task.await.unwrap();
}

#[tokio::test]
async fn flushes_after_the_interval() {
    let fx = fixture();
    let (tx, input) = channel_stream();
    let token = CancellationToken::new();
    let task = tokio::spawn(ingest(input, fx.sink.clone(), fast(), token.clone()));
    tx.send(raw("encoder", json!([record("INFO", "late")])))
        .unwrap();
    eventually("time flush", async || all(&fx.sink).await.len() == 1).await;
    token.cancel();
    task.await.unwrap();
}

#[tokio::test]
async fn shutdown_flushes_the_rest() {
    let fx = fixture();
    let (tx, input) = channel_stream();
    let opts = IngestOptions {
        flush_interval: Duration::from_secs(3600),
        ..IngestOptions::default()
    };
    let token = CancellationToken::new();
    let task = tokio::spawn(ingest(input, fx.sink.clone(), opts, token.clone()));
    tx.send(raw("encoder", json!([record("INFO", "last")])))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    token.cancel();
    task.await.unwrap();
    assert_eq!(all(&fx.sink).await.len(), 1);
}

#[test]
fn pending_buffer_is_bounded() {
    let row = |i: usize| NewLog {
        ts: "2026-01-01T00:00:00.000Z".into(),
        service: "a".into(),
        instance: "a@h".into(),
        level: LogLevel::Info,
        target: "t".into(),
        message: i.to_string(),
        fields: Map::new(),
        video_ulid: None,
    };
    let mut p = Pending::default();
    let now = Instant::now();
    assert_eq!(p.push((0..3).map(row).collect(), 4, now), 0);
    assert_eq!(p.push((3..8).map(row).collect(), 4, now), 4);
    assert_eq!(p.rows.len(), 4);
    assert_eq!(p.push(vec![row(9)], 4, now), 1);
    assert!(p.since.is_some());
}

#[tokio::test]
async fn failed_flush_keeps_records_and_waits_for_the_next_interval() {
    let fx = fixture();
    fx.sink
        .writer
        .call(|c| Ok(c.execute_batch("DROP TABLE logs")?))
        .await
        .unwrap();
    let mut pending = Pending::default();
    let long_ago = Instant::now() - Duration::from_secs(3600);
    let rows = records_from_batch(
        "vp.log.batch.encoder",
        decode::<LogBatchV1>(&raw("encoder", json!([record("INFO", "x")])).payload)
            .unwrap()
            .payload,
        Utc::now(),
    )
    .unwrap();
    pending.push(rows, 100, long_ago);
    let mut throttle = WarnThrottle::new(Duration::from_secs(60));
    flush(&fx.sink, &mut pending, &mut throttle).await;
    assert_eq!(pending.rows.len(), 1, "records stay pending");
    assert!(
        pending.since.unwrap() > Instant::now() - Duration::from_secs(60),
        "retry is delayed by a full interval, not immediate"
    );
}

#[test]
fn warnings_are_throttled_per_kind() {
    let mut t = WarnThrottle::new(Duration::from_secs(60));
    let t0 = Instant::now();
    assert_eq!(t.hit("a", 1, t0), Some(1));
    assert_eq!(t.hit("a", 2, t0 + Duration::from_secs(10)), None);
    assert_eq!(t.hit("b", 1, t0 + Duration::from_secs(10)), Some(1));
    assert_eq!(t.hit("a", 1, t0 + Duration::from_secs(30)), None);
    // The next report carries everything suppressed in between.
    assert_eq!(t.hit("a", 1, t0 + Duration::from_secs(61)), Some(4));
    assert_eq!(t.hit("a", 1, t0 + Duration::from_secs(62)), None);
}

/// Counts events of this crate, whatever their level.
struct CountOwn(Arc<AtomicUsize>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CountOwn {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().target().starts_with("vp_catalog") {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
}

#[tokio::test]
async fn storing_batches_emits_no_log_records_itself() {
    use tracing_subscriber::layer::SubscriberExt;
    // Opening the database logs its migrations; that is not part of the measured path.
    let fx = fixture();
    let counter = Arc::new(AtomicUsize::new(0));
    let subscriber = tracing_subscriber::registry().with(CountOwn(counter.clone()));
    let _guard = tracing::subscriber::set_default(subscriber);

    let input = futures::stream::iter(
        (0..100).map(|i| raw("catalog", json!([record("INFO", &format!("m{i}"))]))),
    );
    let opts = IngestOptions {
        flush_count: 10,
        ..fast()
    };
    ingest(input, fx.sink.clone(), opts, CancellationToken::new()).await;
    assert_eq!(all(&fx.sink).await.len(), 100);
    assert_eq!(counter.load(Ordering::SeqCst), 0, "feedback loop");
}

fn log_at(ts: DateTime<Utc>, msg: &str) -> NewLog {
    NewLog {
        ts: millis(ts),
        service: "analyzer".into(),
        instance: "analyzer@h".into(),
        level: LogLevel::Info,
        target: "t".into(),
        message: msg.into(),
        fields: Map::new(),
        video_ulid: None,
    }
}

#[tokio::test]
async fn changed_settings_apply_at_the_next_prune() {
    use vp_common::generated::LogsConfig;
    let fx = fixture();
    let now = Utc::now();
    let rows: Vec<NewLog> = [(30, "d30"), (10, "d10"), (3, "d3"), (2, "d2"), (1, "d1")]
        .into_iter()
        .map(|(d, m)| log_at(now - chrono::Duration::days(d), m))
        .collect();
    fx.sink
        .writer
        .call(move |c| logs::insert_batch(c, "r", &rows).map(|_| ()))
        .await
        .unwrap();
    let settings = SharedLogsSettings::default();
    let msgs = || async {
        all(&fx.sink)
            .await
            .into_iter()
            .map(|l| l.message)
            .collect::<Vec<_>>()
    };

    // Defaults: 14 days.
    let n = prune_now(&fx.sink.writer, &settings.get(), now.into())
        .await
        .unwrap();
    assert_eq!(n, 1);
    assert_eq!(msgs().await, ["d1", "d2", "d3", "d10"]);

    // Shorter retention, no restart.
    settings.set(LogsConfig {
        retention_days: 5.try_into().unwrap(),
        ..LogsConfig::default()
    });
    prune_now(&fx.sink.writer, &settings.get(), now.into())
        .await
        .unwrap();
    assert_eq!(msgs().await, ["d1", "d2", "d3"]);

    // Lower cap: the newest records stay.
    settings.set(LogsConfig {
        max_rows: 2,
        ..LogsConfig::default()
    });
    prune_now(&fx.sink.writer, &settings.get(), now.into())
        .await
        .unwrap();
    assert_eq!(msgs().await, ["d1", "d2"]);
}

#[tokio::test]
async fn retention_task_prunes_on_start_and_on_burst() {
    use vp_common::generated::LogsConfig;
    let fx = fixture();
    let now = Utc::now();
    let old = log_at(now - chrono::Duration::days(40), "old");
    fx.sink
        .writer
        .call(move |c| logs::insert_batch(c, "r", &[old]).map(|_| ()))
        .await
        .unwrap();
    let settings = SharedLogsSettings::new(LogsConfig {
        max_rows: 20,
        ..LogsConfig::default()
    });
    let token = CancellationToken::new();
    let timing = RetentionTiming {
        first: Duration::from_millis(20),
        every: Duration::from_secs(3600),
        poll: Duration::from_millis(10),
    };
    let task = spawn_retention(
        fx.sink.writer.clone(),
        settings,
        fx.sink.inserted.clone(),
        crate::live::system_clock(),
        timing,
        token.clone(),
    );
    eventually("age pruning", async || all(&fx.sink).await.is_empty()).await;

    // Burst: far more than max_rows / 10 inserts trigger a run before `every` passed.
    let rows: Vec<NewLog> = (0..30)
        .map(|i| log_at(now - chrono::Duration::seconds(i), "n"))
        .collect();
    fx.sink
        .writer
        .call(move |c| logs::insert_batch(c, "r", &rows).map(|_| ()))
        .await
        .unwrap();
    fx.sink.inserted.fetch_add(30, Ordering::Relaxed);
    eventually("cap pruning", async || all(&fx.sink).await.len() == 20).await;
    token.cancel();
    task.await.unwrap();
}
