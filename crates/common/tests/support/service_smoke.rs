//! Prozess-Test für Service-Binaries: starten, Heartbeat empfangen, per SIGTERM beenden.
//!
//! Wird per `#[path]` in die Smoke-Tests der Service-Crates eingebunden (`CARGO_BIN_EXE_*`
//! gibt es nur im eigenen Paket).

#![allow(dead_code)]

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use futures::{FutureExt, StreamExt};

use super::nats_server::NatsServer;

/// Startet `bin` gegen `server`, wartet auf einen Heartbeat von `service` und sendet SIGTERM.
/// Erwartet Exit-Code 0 und einen letzten Heartbeat mit `stopping`.
#[cfg(unix)]
pub async fn starts_sends_heartbeat_and_stops(
    server: &NatsServer,
    bin: &str,
    service: &str,
    envs: &[(&str, String)],
) {
    let client = async_nats::connect(server.url()).await.unwrap();
    let mut sub = client.subscribe("vp.service.heartbeat").await.unwrap();
    async_nats::jetstream::new(client.clone())
        .query_account()
        .await
        .unwrap();

    let mut cmd = Command::new(bin);
    cmd.env("VP_NATS_URL", server.url())
        .env("VP_INSTANCE", "smoke")
        .env("VP_HEARTBEAT_INTERVAL_S", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().expect("Binary starten");

    let wait = async {
        loop {
            let msg = sub.next().await.expect("Abonnement beendet");
            let env: serde_json::Value = serde_json::from_slice(&msg.payload).unwrap();
            if env["data"]["service"] == service && env["data"]["status"] == "running" {
                return env;
            }
        }
    };
    let env = tokio::time::timeout(Duration::from_secs(30), wait)
        .await
        .expect("kein Heartbeat empfangen");
    assert_eq!(env["data"]["instance"], format!("{service}@smoke"));

    let status = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let deadline = Instant::now() + Duration::from_secs(15);
    let exit = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("Prozess beendet sich nicht nach SIGTERM");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(exit.code(), Some(0), "Exit-Code nach SIGTERM");

    let last = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let msg = sub.next().await.expect("Abonnement beendet");
            let env: serde_json::Value = serde_json::from_slice(&msg.payload).unwrap();
            if env["data"]["status"] == "stopping" {
                return;
            }
        }
    })
    .await;
    assert!(last.is_ok(), "kein Heartbeat mit stopping");
}

/// Starts `bin` via an intermediate `sh` (the "parent"), which is then killed with SIGKILL.
/// Returns the subscription, the PID of the service process and the (reaped-later) sh child.
#[cfg(unix)]
async fn start_under_parent(
    server: &NatsServer,
    bin: &str,
    service: &str,
    envs: &[(&str, String)],
    exit_with_parent: bool,
) -> (async_nats::Subscriber, u32, std::process::Child) {
    use std::io::{BufRead, BufReader};

    let client = async_nats::connect(server.url()).await.unwrap();
    let mut sub = client.subscribe("vp.service.heartbeat").await.unwrap();
    async_nats::jetstream::new(client.clone())
        .query_account()
        .await
        .unwrap();

    let mut cmd = Command::new("sh");
    // `$0` is `bin`; the service is a background child of `sh`, which prints its PID and waits.
    cmd.args(["-c", r#""$0" & echo $!; wait"#, bin])
        .env("VP_NATS_URL", server.url())
        .env("VP_INSTANCE", "smoke")
        .env("VP_HEARTBEAT_INTERVAL_S", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    if exit_with_parent {
        cmd.env("VP_EXIT_WITH_PARENT", "1");
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let mut parent = cmd.spawn().expect("sh starten");
    let mut line = String::new();
    BufReader::new(parent.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let pid: u32 = line.trim().parse().expect("PID des Dienstes");

    wait_for_status(&mut sub, service, &["running"], Duration::from_secs(30)).await;
    (sub, pid, parent)
}

#[cfg(unix)]
async fn wait_for_status(
    sub: &mut async_nats::Subscriber,
    service: &str,
    statuses: &[&str],
    timeout: Duration,
) {
    let wait = async {
        loop {
            let msg = sub.next().await.expect("Abonnement beendet");
            let env: serde_json::Value = serde_json::from_slice(&msg.payload).unwrap();
            if env["data"]["service"] == service
                && statuses.iter().any(|s| env["data"]["status"] == *s)
            {
                return;
            }
        }
    };
    tokio::time::timeout(timeout, wait)
        .await
        .unwrap_or_else(|_| panic!("kein Heartbeat mit Status {statuses:?}"));
}

/// SIGKILLs the service process on drop (e.g. on panic paths), so a failing test never leaves an
/// orphan behind. Killing an already gone PID is harmless.
#[cfg(unix)]
struct KillOnDrop(u32);

#[cfg(unix)]
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = Command::new("kill")
            .args(["-KILL", &self.0.to_string()])
            .stderr(Stdio::null())
            .status();
    }
}

/// Waits until the process is gone (or a zombie); panics after `timeout`.
#[cfg(unix)]
async fn wait_gone(pid: u32, timeout: Duration, what: &str) {
    let deadline = Instant::now() + timeout;
    while process_alive(pid) {
        assert!(Instant::now() <= deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// `true` while the process exists and is not a zombie.
#[cfg(unix)]
fn process_alive(pid: u32) -> bool {
    let out = Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let stat = String::from_utf8_lossy(&out.stdout);
    let stat = stat.trim();
    !stat.is_empty() && !stat.starts_with('Z')
}

#[cfg(unix)]
fn sigkill(parent: &mut std::process::Child) {
    parent.kill().expect("SIGKILL an Elternprozess");
    parent.wait().unwrap();
}

/// With `VP_EXIT_WITH_PARENT=1` the service shuts down gracefully (heartbeat `stopping`,
/// process gone) after its parent was killed with SIGKILL.
#[cfg(unix)]
pub async fn exits_when_parent_dies(
    server: &NatsServer,
    bin: &str,
    service: &str,
    envs: &[(&str, String)],
) {
    let (mut sub, pid, mut parent) = start_under_parent(server, bin, service, envs, true).await;
    let _guard = KillOnDrop(pid);
    sigkill(&mut parent);
    wait_for_status(&mut sub, service, &["stopping"], Duration::from_secs(15)).await;
    wait_gone(
        pid,
        Duration::from_secs(10),
        "Dienst beendet sich nicht nach Wegfall des Elternprozesses",
    )
    .await;
}

/// Without the variable the service keeps running after its parent was killed.
#[cfg(unix)]
pub async fn keeps_running_without_flag_when_parent_dies(
    server: &NatsServer,
    bin: &str,
    service: &str,
    envs: &[(&str, String)],
) {
    let (mut sub, pid, mut parent) = start_under_parent(server, bin, service, envs, false).await;
    let _guard = KillOnDrop(pid);
    sigkill(&mut parent);
    // Allow more than one watch interval, then expect a further `running` heartbeat.
    tokio::time::sleep(Duration::from_secs(3)).await;
    while sub.next().now_or_never().flatten().is_some() {}
    // Services without a catalog may report `degraded` instead of `running`; either means alive.
    wait_for_status(
        &mut sub,
        service,
        &["running", "degraded"],
        Duration::from_secs(10),
    )
    .await;
    assert!(process_alive(pid), "Dienst lief ohne Flag nicht weiter");
    let _ = Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status();
}

/// With the NATS server killed (SIGKILL), SIGTERM still ends the service within a few seconds
/// via the bounded graceful path (exit code 0, not the hard deadline), see #299. Takes the
/// server by value so it can be killed.
#[cfg(unix)]
pub async fn exits_after_sigterm_while_nats_down(
    server: NatsServer,
    bin: &str,
    service: &str,
    envs: &[(&str, String)],
) {
    let client = async_nats::connect(server.url()).await.unwrap();
    let mut sub = client.subscribe("vp.service.heartbeat").await.unwrap();
    async_nats::jetstream::new(client.clone())
        .query_account()
        .await
        .unwrap();

    let mut cmd = Command::new(bin);
    cmd.env("VP_NATS_URL", server.url())
        .env("VP_INSTANCE", "smoke")
        .env("VP_HEARTBEAT_INTERVAL_S", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().expect("Binary starten");
    let _guard = KillOnDrop(child.id());

    wait_for_status(
        &mut sub,
        service,
        &["running", "degraded"],
        Duration::from_secs(30),
    )
    .await;

    // The `running` heartbeat comes from the runtime start; services (encoder) still set up
    // consumers afterwards, and a NATS outage during that setup is a startup failure (exit 1),
    // not the shutdown path under test. Give the setup time to finish.
    tokio::time::sleep(Duration::from_secs(4)).await;

    // Dropping the server SIGKILLs it; the service then sits in its reconnect loop.
    drop(client);
    drop(server);
    tokio::time::sleep(Duration::from_secs(1)).await;

    let status = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let deadline = Instant::now() + Duration::from_secs(10);
    let exit = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("Prozess beendet sich nicht innerhalb von 10 s nach SIGTERM ohne NATS");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(exit.code(), Some(0), "Exit-Code nach SIGTERM ohne NATS");
}

/// `VP_STATUS_PIPE` (#303): the service mirrors its published heartbeats into a FIFO created
/// here. Expects a `running` heartbeat line that validates against the envelope and heartbeat
/// schemas, and after SIGTERM a final `stopping` line and exit code 0.
#[cfg(unix)]
pub async fn mirrors_events_to_status_pipe(
    server: &NatsServer,
    bin: &str,
    service: &str,
    envs: &[(&str, String)],
) {
    use std::io::{BufRead, BufReader};
    use std::sync::mpsc;

    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("status.pipe");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    // O_RDWR never blocks on open and guarantees a reader exists when the service opens its
    // write end (a write-only open without reader fails with ENXIO).
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&fifo)
        .unwrap();
    let (tx, rx) = mpsc::channel::<serde_json::Value>();
    std::thread::spawn(move || {
        for line in BufReader::new(file).lines() {
            let line = line.expect("read status pipe");
            let _ = tx.send(serde_json::from_str(&line).expect("status line is JSON"));
        }
    });

    let schemas = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schemas");
    let base = "https://schemas.video-pipeline.invalid/";
    let read = |rel: &str| -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(schemas.join(rel)).unwrap()).unwrap()
    };
    let mut registry = jsonschema::Registry::new();
    for rel in [
        "envelope.schema.json",
        "defs/ulid.schema.json",
        "defs/service-name.schema.json",
        "defs/encode-profile.schema.json",
    ] {
        registry = registry.add(format!("{base}{rel}"), read(rel)).unwrap();
    }
    let registry = registry.prepare().unwrap();
    let mut hb_schema = read("events/service.heartbeat.v1.schema.json");
    hb_schema["$id"] = format!("{base}events/service.heartbeat.v1.schema.json").into();
    let envelope_v = jsonschema::options()
        .with_registry(&registry)
        .build(&serde_json::json!({ "$ref": format!("{base}envelope.schema.json") }))
        .unwrap();
    let heartbeat_v = jsonschema::options()
        .with_registry(&registry)
        .build(&hb_schema)
        .unwrap();

    let mut cmd = Command::new(bin);
    cmd.env("VP_NATS_URL", server.url())
        .env("VP_INSTANCE", "smoke")
        .env("VP_HEARTBEAT_INTERVAL_S", "1")
        .env("VP_STATUS_PIPE", &fifo)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().expect("Binary starten");

    let next_status = |wanted: &str, timeout: Duration| {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = rx
                .recv_timeout(left)
                .unwrap_or_else(|_| panic!("no '{wanted}' heartbeat line on the status pipe"));
            if line["subject"] != "vp.service.heartbeat" {
                continue;
            }
            let event = &line["event"];
            let errors: Vec<String> = envelope_v
                .iter_errors(event)
                .chain(heartbeat_v.iter_errors(&event["data"]))
                .map(|e| e.to_string())
                .collect();
            assert!(errors.is_empty(), "{errors:#?}\n{line:#}");
            assert!(line.get("data_omitted").is_none());
            if event["data"]["service"] == service && event["data"]["status"] == wanted {
                return;
            }
        }
    };
    next_status("running", Duration::from_secs(30));

    let status = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    next_status("stopping", Duration::from_secs(15));
    let deadline = Instant::now() + Duration::from_secs(15);
    let exit = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("Prozess beendet sich nicht nach SIGTERM");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(exit.code(), Some(0), "Exit-Code nach SIGTERM");
}
