//! Integrationstest des Config-Watch gegen einen echten `nats-server` (JetStream).
//! Wird übersprungen, wenn `nats-server` fehlt – außer `VP_REQUIRE_NATS_SERVER` ist gesetzt (CI).

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use async_nats::jetstream::{self, kv};
use vp_common::config::{ConfigWatch, effective_config};
use vp_common::generated::AnalyzerConfig;

struct Server {
    child: Child,
    url: String,
    bin: String,
    dir: tempfile::TempDir,
}

impl Server {
    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// Restart on the same port and store dir.
    fn restart(&mut self) {
        self.stop();
        let port = self.url.rsplit(':').next().unwrap().to_string();
        self.child = spawn(&self.bin, &port, self.dir.path()).expect("restart nats-server");
        wait_ready(&self.url);
    }
}

fn spawn(bin: &str, port: &str, dir: &std::path::Path) -> std::io::Result<Child> {
    Command::new(bin)
        .args(["-js", "-a", "127.0.0.1", "-p", port, "-sd"])
        .arg(dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

fn wait_ready(url: &str) {
    for _ in 0..100 {
        if std::net::TcpStream::connect(url).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("nats-server did not start");
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_server() -> Option<Server> {
    let bin = std::env::var("NATS_SERVER_BIN").unwrap_or_else(|_| "nats-server".into());
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let dir = tempfile::tempdir().unwrap();
    let child = spawn(&bin, &port.to_string(), dir.path());
    let child = match child {
        Ok(c) => c,
        Err(e) => {
            assert!(
                std::env::var_os("VP_REQUIRE_NATS_SERVER").is_none(),
                "nats-server ({bin}) required but not startable: {e}"
            );
            eprintln!("skipping: nats-server not available ({e})");
            return None;
        }
    };
    let url = format!("127.0.0.1:{port}");
    wait_ready(&url);
    Some(Server {
        child,
        url,
        bin,
        dir,
    })
}

async fn eventually<F: FnMut() -> bool>(f: F) -> bool {
    eventually_within(Duration::from_secs(1), f).await
}

async fn eventually_within<F: FnMut() -> bool>(timeout: Duration, mut f: F) -> bool {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    f()
}

fn min_duration(w: &ConfigWatch<AnalyzerConfig>) -> f64 {
    serde_json::to_value(&*w.current().value).unwrap()["probe"]["min_duration_s"]
        .as_f64()
        .unwrap()
}

async fn bucket(js: &jetstream::Context) -> kv::Store {
    js.create_key_value(kv::Config {
        bucket: "vp-config".into(),
        history: 64,
        ..Default::default()
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn watch_lifecycle() {
    let Some(server) = start_server() else { return };
    let js = jetstream::new(async_nats::connect(&server.url).await.unwrap());
    let default_min = serde_json::to_value(effective_config::<AnalyzerConfig>(None).unwrap())
        .unwrap()["probe"]["min_duration_s"]
        .as_f64()
        .unwrap();

    // fehlender Bucket → Defaults ohne Fehler
    let watch = ConfigWatch::<AnalyzerConfig>::start(js.clone())
        .await
        .unwrap();
    assert_eq!(min_duration(&watch), default_min);
    assert!(watch.current().revision.is_none());

    // Bucket erscheint später, Schlüssel fehlt → weiter Defaults. (Retry-Intervall 30 s ist für
    // den Test zu lang, daher ab hier ein frischer Watch auf dem vorhandenen Bucket.)
    drop(watch);
    let store = bucket(&js).await;
    let watch = ConfigWatch::<AnalyzerConfig>::start(js.clone())
        .await
        .unwrap();
    assert_eq!(min_duration(&watch), default_min);

    // Änderung innerhalb einer Sekunde
    store
        .put(
            "analyzer",
            br#"{"probe":{"min_duration_s":7}}"#.to_vec().into(),
        )
        .await
        .unwrap();
    assert!(
        eventually(|| min_duration(&watch) == 7.0).await,
        "change not observed"
    );
    assert!(watch.current().revision.is_some());

    // ungültiger Wert ändert nichts
    store
        .put(
            "analyzer",
            br#"{"probe":{"min_duration_s":"x"}}"#.to_vec().into(),
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(min_duration(&watch), 7.0);

    // Löschen → Defaults
    store.delete("analyzer").await.unwrap();
    assert!(
        eventually(|| min_duration(&watch) == default_min).await,
        "delete not observed"
    );

    // initialer Wert aus dem KV bei neuem Start
    store
        .put(
            "analyzer",
            br#"{"probe":{"min_duration_s":9}}"#.to_vec().into(),
        )
        .await
        .unwrap();
    let watch2 = ConfigWatch::<AnalyzerConfig>::start(js).await.unwrap();
    assert!(
        eventually(|| min_duration(&watch2) == 9.0).await,
        "initial value not read"
    );
}

/// NATS outage must not reset the snapshot to defaults; after the restart the watch catches up.
#[tokio::test]
async fn outage_keeps_last_config_and_recovers() {
    let Some(mut server) = start_server() else {
        return;
    };
    let opts = async_nats::ConnectOptions::new().retry_on_initial_connect();
    let js = jetstream::new(opts.connect(&server.url).await.unwrap());
    let store = bucket(&js).await;
    let watch = ConfigWatch::<AnalyzerConfig>::start(js.clone())
        .await
        .unwrap();
    store
        .put(
            "analyzer",
            br#"{"probe":{"min_duration_s":7}}"#.to_vec().into(),
        )
        .await
        .unwrap();
    assert!(eventually(|| min_duration(&watch) == 7.0).await);
    let before = watch.current();

    server.stop();
    // Longer than two watch retries: several failed re-watch attempts happen meanwhile.
    tokio::time::sleep(Duration::from_secs(8)).await;
    let during = watch.current();
    assert_eq!(during.revision, before.revision);
    assert_eq!(min_duration(&watch), 7.0);

    server.restart();
    // Reconnect, then write a new value (the store handle reconnects with the client).
    let mut written = false;
    for _ in 0..60 {
        if store
            .put(
                "analyzer",
                br#"{"probe":{"min_duration_s":11}}"#.to_vec().into(),
            )
            .await
            .is_ok()
        {
            written = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(written, "could not write after restart");
    assert!(
        eventually_within(Duration::from_secs(60), || min_duration(&watch) == 11.0).await,
        "new value not observed after restart"
    );
}
