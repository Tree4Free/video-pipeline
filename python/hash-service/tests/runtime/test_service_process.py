"""Subprozess: sauberes Beenden per SIGTERM (echter nats-server)."""

from __future__ import annotations

import json
import os
import signal
import subprocess
import sys
import time
from pathlib import Path

import pytest

SRC = Path(__file__).resolve().parents[2] / "src"


@pytest.mark.skipif(sys.platform == "win32", reason="POSIX-Signale")
def test_sigterm_exits_cleanly(nats_server, tmp_path):
    env = {
        **os.environ,
        "PYTHONPATH": str(SRC),
        "VP_NATS_URL": nats_server.url,
        "VP_HEARTBEAT_INTERVAL_S": "0.3",
        "VP_INSTANCE": "sub",
        # Matcher lock lives in the state dir; the default /state is not writable on CI runners.
        "VP_STATE_DIR": str(tmp_path / "state"),
    }
    p = subprocess.Popen(
        [sys.executable, "-m", "hash_service", "matcher"],
        env=env,
        stderr=subprocess.PIPE,
        text=True,
    )
    try:
        time.sleep(2.0)
        assert p.poll() is None
        p.send_signal(signal.SIGTERM)
        assert p.wait(timeout=15) == 0
    finally:
        if p.poll() is None:
            p.kill()
    lines = [json.loads(line) for line in p.stderr.read().splitlines() if line.startswith("{")]
    assert any(line["message"] == "stopped" for line in lines)


def _alive(pid: int) -> bool:
    out = subprocess.run(
        ["ps", "-o", "stat=", "-p", str(pid)], capture_output=True, text=True, check=False
    ).stdout.strip()
    return bool(out) and not out.startswith("Z")


@pytest.mark.skipif(sys.platform == "win32", reason="POSIX-Signale")
def test_exits_when_parent_is_killed(nats_server, tmp_path):
    env = {
        **os.environ,
        "PYTHONPATH": str(SRC),
        "VP_NATS_URL": nats_server.url,
        "VP_HEARTBEAT_INTERVAL_S": "0.3",
        "VP_INSTANCE": "sub",
        # Matcher lock lives in the state dir; the default /state is not writable on CI runners.
        "VP_STATE_DIR": str(tmp_path / "state"),
        "VP_EXIT_WITH_PARENT": "1",
    }
    log = tmp_path / "stderr.log"
    with log.open("w") as err:
        # The service is a background child of `sh` (the "parent"); `sh` prints its PID and waits.
        parent = subprocess.Popen(
            ["sh", "-c", '"$0" -m hash_service matcher & echo $!; wait', sys.executable],
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=err,
            text=True,
        )
        pid = int(parent.stdout.readline())
        try:
            time.sleep(2.0)
            assert _alive(pid)
            parent.kill()
            parent.wait(timeout=5)
            deadline = time.monotonic() + 15
            while _alive(pid) and time.monotonic() < deadline:
                time.sleep(0.1)
            assert not _alive(pid), "service still running after parent was killed"
        finally:
            if _alive(pid):
                os.kill(pid, signal.SIGKILL)
    lines = [json.loads(ln) for ln in log.read_text().splitlines() if ln.startswith("{")]
    messages = [ln["message"] for ln in lines]
    assert "parent process exited, shutting down" in messages
    assert "stopped" in messages
