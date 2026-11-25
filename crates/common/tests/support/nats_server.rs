//! Startet einen echten `nats-server` für Integrationstests.
//!
//! Binary: `NATS_SERVER_BIN` oder `nats-server` im PATH. Fehlt es, werden die Tests
//! übersprungen – außer `VP_REQUIRE_NATS_SERVER=1` (CI), dann schlagen sie fehl.

#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub struct NatsServer {
    child: Child,
    pub port: u16,
    pub store_dir: tempfile::TempDir,
}

fn binary() -> String {
    std::env::var("NATS_SERVER_BIN").unwrap_or_else(|_| "nats-server".into())
}

impl NatsServer {
    /// `None`, wenn kein Server verfügbar ist und er nicht verlangt wird.
    pub fn start() -> Option<Self> {
        Self::start_with(None, &[])
    }

    /// Mit Konfigurationsdatei (z. B. `deploy/nats/nats.conf`) und Umgebungsvariablen.
    pub fn start_with(conf: Option<&Path>, env: &[(&str, &str)]) -> Option<Self> {
        let bin = binary();
        if Command::new(&bin).arg("--version").output().is_err() {
            if std::env::var("VP_REQUIRE_NATS_SERVER").as_deref() == Ok("1") {
                panic!("nats-server ({bin}) nicht gefunden, VP_REQUIRE_NATS_SERVER=1");
            }
            eprintln!("nats-server nicht gefunden – Test übersprungen");
            return None;
        }
        let store_dir = tempfile::tempdir().unwrap();
        let log = std::fs::File::create(store_dir.path().join("server.log")).unwrap();
        let mut cmd = Command::new(&bin);
        if let Some(conf) = conf {
            // `-sd` kollidiert mit `store_dir` aus der Datei: Kopie mit angepassten Werten.
            let text = std::fs::read_to_string(conf)
                .unwrap()
                .replace(
                    "store_dir: /var/lib/nats",
                    &format!("store_dir: \"{}\"", store_dir.path().join("js").display()),
                )
                .replace("listen: 0.0.0.0:4222", "listen: 127.0.0.1:-1")
                .replace("http: 0.0.0.0:8222", "http: 127.0.0.1:-1");
            let copy = store_dir.path().join("nats.conf");
            std::fs::write(&copy, text).unwrap();
            cmd.arg("-c").arg(copy);
        } else {
            // Port -1: der Server wählt selbst (kein Wettlauf zwischen parallelen Tests).
            // Explizites Speicherlimit: ohne `max_file_store` richtet der Server sich nach dem
            // freien Plattenplatz, und die Streams (zus. 12 GiB `max_bytes`) passen auf
            // kleinen CI-Runnern nicht hinein. Reserviert wird nur, nichts belegt.
            let conf = format!(
                "listen: 127.0.0.1:-1\nhttp: 127.0.0.1:-1\njetstream {{ store_dir: \"{}\"\n max_file_store: 1TB }}\n",
                store_dir.path().join("js").display()
            );
            let copy = store_dir.path().join("plain.conf");
            std::fs::write(&copy, conf).unwrap();
            cmd.arg("-c").arg(copy);
        }
        cmd.envs(env.iter().copied())
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log));
        let child = cmd.spawn().expect("nats-server starten");
        let mut server = Self {
            child,
            port: 0,
            store_dir,
        };
        let (port, monitor) = server.wait_for_ports();
        server.port = port;
        server.wait_healthy(monitor);
        Some(server)
    }

    /// Liest die vom Server gewählten Ports aus dem Log.
    fn wait_for_ports(&self) -> (u16, u16) {
        let deadline = Instant::now() + Duration::from_secs(15);
        let port_after = |log: &str, marker: &str| -> Option<u16> {
            let line = log.lines().find(|l| l.contains(marker))?;
            line.rsplit(':').next()?.trim().parse().ok()
        };
        while Instant::now() < deadline {
            let log = std::fs::read_to_string(self.store_dir.path().join("server.log"))
                .unwrap_or_default();
            let client = port_after(&log, "Listening for client connections on");
            let monitor = port_after(&log, "Starting http monitor on");
            if let (Some(c), Some(m)) = (client, monitor) {
                return (c, m);
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("nats-server meldet keine Ports");
    }

    fn wait_healthy(&self, monitor: u16) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if let Ok(mut s) = TcpStream::connect(("127.0.0.1", monitor)) {
                let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = s.write_all(b"GET /healthz HTTP/1.0\r\n\r\n");
                let mut buf = String::new();
                let _ = s.read_to_string(&mut buf);
                if buf.starts_with("HTTP/1.1 200") || buf.starts_with("HTTP/1.0 200") {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let log =
            std::fs::read_to_string(self.store_dir.path().join("server.log")).unwrap_or_default();
        panic!("nats-server wurde nicht gesund:\n{log}");
    }

    pub fn url(&self) -> String {
        format!("nats://127.0.0.1:{}", self.port)
    }
}

impl Drop for NatsServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
