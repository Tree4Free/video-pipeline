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
    _dir: tempfile::TempDir,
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
    let child = Command::new(&bin)
        .args(["-js", "-a", "127.0.0.1", "-p", &port.to_string(), "-sd"])
        .arg(dir.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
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
    for _ in 0..100 {
        if std::net::TcpStream::connect(&url).is_ok() {
            return Some(Server {
                child,
                url,
                _dir: dir,
            });
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("nats-server did not start");
}

async fn eventually<F: FnMut() -> bool>(mut f: F) -> bool {
    let end = Instant::now() + Duration::from_secs(1);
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
