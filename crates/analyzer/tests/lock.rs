//! Zweite Analyzer-Instanz bricht ab (#20), geprüft am echten Binary.
#![cfg(unix)]

use std::process::Command;

#[test]
fn second_instance_fails() {
    let dir = tempfile::tempdir().unwrap();
    let _held = vp_analyzer::lock::InstanceLock::acquire(&dir.path().join("work")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_vp-analyzer"))
        .env("VP_STORAGE_ROOT", dir.path())
        .env("VP_NATS_URL", "nats://127.0.0.1:1")
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("belegt"), "{stderr}");
}
