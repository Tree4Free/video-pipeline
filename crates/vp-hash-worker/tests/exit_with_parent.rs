//! `--exit-with-parent`: the worker stops when its stdin closes (the supervising app ended).

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn stops_when_stdin_closes() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_vp-hash-worker"))
        .args([
            "--server",
            "http://127.0.0.1:9",
            "--token",
            "vpw_test",
            "--status-json",
            "--exit-with-parent",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // Wait until it runs (it keeps trying to reach the server).
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert!(line.contains("connecting"), "{line}");
    assert!(child.try_wait().unwrap().is_none());

    drop(child.stdin.take());
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success(), "{status}");
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "the worker did not stop after stdin closed"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}
