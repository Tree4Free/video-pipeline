"""Subprocess: `hash_service worker` mirrors its heartbeats into `VP_STATUS_PIPE` (#303)."""

from __future__ import annotations

import json
import os
import queue
import signal
import subprocess
import sys
import threading
from pathlib import Path

import jsonschema
import pytest
from referencing import Registry, Resource

SRC = Path(__file__).resolve().parents[2] / "src"
SCHEMAS = Path(__file__).resolve().parents[4] / "schemas"


def _validator(name: str) -> jsonschema.Draft202012Validator:
    registry = Registry()
    for path in SCHEMAS.rglob("*.schema.json"):
        doc = json.loads(path.read_text(encoding="utf-8"))
        registry = registry.with_resource(path.resolve().as_uri(), Resource.from_contents(doc))
    p = SCHEMAS / name
    schema = json.loads(p.read_text(encoding="utf-8"))
    schema["$id"] = p.resolve().as_uri()
    return jsonschema.Draft202012Validator(schema, registry=registry)


@pytest.mark.skipif(sys.platform == "win32", reason="POSIX FIFOs and signals")
def test_worker_mirrors_heartbeats_to_status_pipe(nats_server, tmp_path):
    fifo = tmp_path / "status.pipe"
    os.mkfifo(fifo)
    root = tmp_path / "data"
    root.mkdir()
    # O_RDWR never blocks on open and guarantees a reader exists when the worker opens its
    # write end (a write-only open without reader fails with ENXIO).
    reader = os.fdopen(os.open(fifo, os.O_RDWR), "r", encoding="utf-8")
    lines: queue.Queue[dict] = queue.Queue()

    def pump() -> None:
        for line in reader:
            lines.put(json.loads(line))

    threading.Thread(target=pump, daemon=True).start()

    envelope_v = _validator("envelope.schema.json")
    heartbeat_v = _validator("events/service.heartbeat.v1.schema.json")
    env = {
        **os.environ,
        "PYTHONPATH": str(SRC),
        "VP_NATS_URL": nats_server.url,
        "VP_HEARTBEAT_INTERVAL_S": "0.3",
        "VP_INSTANCE": "sub",
        "VP_STORAGE_ROOT": str(root),
        "VP_STATUS_PIPE": str(fifo),
    }
    p = subprocess.Popen(
        [sys.executable, "-m", "hash_service", "worker"],
        env=env,
        stderr=subprocess.DEVNULL,
    )

    def wait_for(status: str, timeout: float) -> None:
        while True:
            line = lines.get(timeout=timeout)
            if line["subject"] != "vp.service.heartbeat":
                continue
            envelope_v.validate(line["event"])
            heartbeat_v.validate(line["event"]["data"])
            assert "data_omitted" not in line
            if line["event"]["data"]["status"] == status:
                return

    try:
        wait_for("running", 30)
        p.send_signal(signal.SIGTERM)
        wait_for("stopping", 15)
        assert p.wait(timeout=15) == 0
    finally:
        if p.poll() is None:
            p.kill()
        p.wait()
