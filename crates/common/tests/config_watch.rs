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
    // `start` waits for the stored value: services read some settings only once at startup.
    let watch2 = ConfigWatch::<AnalyzerConfig>::start(js).await.unwrap();
    assert_eq!(
        min_duration(&watch2),
        9.0,
        "initial value not loaded by start"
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

const ONE: &[u8] = br#"{"probe":{"min_duration_s":7}}"#;
const TWO: &[u8] = br#"{"probe":{"min_duration_s":11}}"#;
const THREE: &[u8] = br#"{"probe":{"min_duration_s":13}}"#;

fn default_min() -> f64 {
    serde_json::to_value(effective_config::<AnalyzerConfig>(None).unwrap()).unwrap()["probe"]
        ["min_duration_s"]
        .as_f64()
        .unwrap()
}

/// Connect a fresh client and return the KV store, retrying while the server comes back up.
async fn store_after_restart(url: &str) -> kv::Store {
    for _ in 0..60 {
        if let Ok(client) = async_nats::connect(url).await {
            let js = jetstream::new(client);
            if let Ok(store) = js.get_key_value("vp-config").await {
                return store;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("could not reach the bucket after restart");
}

/// Scenario A: another client updates the key right after a server restart, then nothing else is
/// written. The watcher must still end up on the new value.
#[tokio::test]
async fn missed_update_during_restart_is_observed() {
    let Some(mut server) = start_server() else {
        return;
    };
    let opts = async_nats::ConnectOptions::new().retry_on_initial_connect();
    let js = jetstream::new(opts.connect(&server.url).await.unwrap());
    let store = bucket(&js).await;
    let watch = ConfigWatch::<AnalyzerConfig>::start(js).await.unwrap();
    store.put("analyzer", ONE.to_vec().into()).await.unwrap();
    assert!(eventually(|| min_duration(&watch) == 7.0).await);

    server.stop();
    tokio::time::sleep(Duration::from_secs(1)).await;
    server.restart();
    let store2 = store_after_restart(&server.url).await;
    store2.put("analyzer", TWO.to_vec().into()).await.unwrap();

    assert!(
        eventually_within(Duration::from_secs(20), || min_duration(&watch) == 11.0).await,
        "update during restart was lost"
    );
}

/// Scenario B: like A, but the key is deleted. The watcher must fall back to the defaults.
#[tokio::test]
async fn missed_delete_during_restart_falls_back_to_defaults() {
    let Some(mut server) = start_server() else {
        return;
    };
    let opts = async_nats::ConnectOptions::new().retry_on_initial_connect();
    let js = jetstream::new(opts.connect(&server.url).await.unwrap());
    let store = bucket(&js).await;
    let watch = ConfigWatch::<AnalyzerConfig>::start(js).await.unwrap();
    store.put("analyzer", ONE.to_vec().into()).await.unwrap();
    assert!(eventually(|| min_duration(&watch) == 7.0).await);

    server.stop();
    tokio::time::sleep(Duration::from_secs(1)).await;
    server.restart();
    let store2 = store_after_restart(&server.url).await;
    store2.delete("analyzer").await.unwrap();

    assert!(
        eventually_within(Duration::from_secs(20), || {
            min_duration(&watch) == default_min() && watch.current().revision.is_none()
        })
        .await,
        "delete during restart was lost"
    );
}

/// TCP proxy in front of the server whose connections can be cut and refused on demand.
struct Proxy {
    addr: String,
    up: std::sync::Arc<std::sync::atomic::AtomicBool>,
    cut: tokio::sync::broadcast::Sender<()>,
    task: tokio::task::JoinHandle<()>,
}

impl Proxy {
    async fn start(target: String) -> Proxy {
        use std::sync::atomic::{AtomicBool, Ordering};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let up = std::sync::Arc::new(AtomicBool::new(true));
        let (cut, _) = tokio::sync::broadcast::channel::<()>(4);
        let (up2, cut2) = (up.clone(), cut.clone());
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut client, _)) = listener.accept().await else {
                    return;
                };
                if !up2.load(Ordering::SeqCst) {
                    continue; // dropped: refuse while down
                }
                let target = target.clone();
                let mut stop = cut2.subscribe();
                tokio::spawn(async move {
                    let Ok(mut server) = tokio::net::TcpStream::connect(target).await else {
                        return;
                    };
                    tokio::select! {
                        _ = tokio::io::copy_bidirectional(&mut client, &mut server) => {}
                        _ = stop.recv() => {}
                    }
                });
            }
        });
        Proxy {
            addr,
            up,
            cut,
            task,
        }
    }

    fn disconnect(&self) {
        self.up.store(false, std::sync::atomic::Ordering::SeqCst);
        let _ = self.cut.send(());
    }

    fn reconnect(&self) {
        self.up.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Scenario C: the server keeps running, only the watcher's client loses its connection. Changes
/// made meanwhile by another client must be seen after reconnecting. `last_is_delete` selects
/// whether the final change is a put (13) or a delete.
async fn client_only_disconnect(last_is_delete: bool) {
    let Some(server) = start_server() else { return };
    let opts = async_nats::ConnectOptions::new().retry_on_initial_connect();
    let writer = jetstream::new(opts.connect(&server.url).await.unwrap());
    let store = bucket(&writer).await;
    let proxy = Proxy::start(server.url.clone()).await;
    let opts = async_nats::ConnectOptions::new().retry_on_initial_connect();
    let js = jetstream::new(opts.connect(&proxy.addr).await.unwrap());
    let watch = ConfigWatch::<AnalyzerConfig>::start(js).await.unwrap();
    store.put("analyzer", ONE.to_vec().into()).await.unwrap();
    assert!(eventually(|| min_duration(&watch) == 7.0).await);

    proxy.disconnect();
    store.put("analyzer", TWO.to_vec().into()).await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    store.delete("analyzer").await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    if !last_is_delete {
        store.put("analyzer", THREE.to_vec().into()).await.unwrap();
    }
    assert_eq!(min_duration(&watch), 7.0, "snapshot changed while offline");
    proxy.reconnect();

    let ok = eventually_within(Duration::from_secs(20), || {
        if last_is_delete {
            min_duration(&watch) == default_min() && watch.current().revision.is_none()
        } else {
            min_duration(&watch) == 13.0
        }
    })
    .await;
    assert!(ok, "changes while client was disconnected were lost");
}

#[tokio::test]
async fn missed_changes_while_client_disconnected_are_observed() {
    client_only_disconnect(false).await;
}

#[tokio::test]
async fn missed_delete_while_client_disconnected_falls_back_to_defaults() {
    client_only_disconnect(true).await;
}
