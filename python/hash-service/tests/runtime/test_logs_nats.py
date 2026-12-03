"""Log forwarding end to end against a real nats-server (`vp.log.batch.<service>`)."""

from __future__ import annotations

import asyncio
import json
import logging
import os
import queue
import sys
import threading
import time

import nats
import pytest

from hash_service.runtime import ServiceRuntime, logs
from hash_service.runtime.ulid import new_ulid

from .test_logs import batch_validator
from .test_service_runtime import _validator, env_for, stop


@pytest.fixture(autouse=True)
def clean_logging(monkeypatch):
    monkeypatch.delenv("VP_LOG_FORWARD_LEVEL", raising=False)
    monkeypatch.delenv("VP_LOG_LEVEL", raising=False)
    root = logging.getLogger()
    saved, level = root.handlers[:], root.level
    yield
    root.handlers[:] = saved
    root.setLevel(level)
    logs.install_forwarding(None)


class Batches:
    def __init__(self, nc, subject: str) -> None:
        self.items: list[dict] = []
        self._nc = nc
        self._subject = subject

    async def start(self) -> None:
        async def cb(msg) -> None:
            self.items.append(json.loads(msg.data))

        await self._nc.subscribe(self._subject, cb=cb)
        await self._nc.flush()

    async def wait(self, cond, timeout: float = 8.0) -> dict:
        deadline = asyncio.get_running_loop().time() + timeout
        while True:
            for env in self.items:
                for r in env["data"]["records"]:
                    if cond(r):
                        return env
            assert asyncio.get_running_loop().time() < deadline, f"no batch: {self.items}"
            await asyncio.sleep(0.05)


@pytest.mark.parametrize("service", ["hash-worker", "matcher"])
async def test_logs_are_forwarded_as_log_batch(nats_server_with_auth, service):
    server = nats_server_with_auth
    nc = await nats.connect(server.url, user="catalog", password=server.password("catalog"))
    batches = Batches(nc, f"vp.log.batch.{service}")
    await batches.start()
    env = env_for(server, VP_NATS_USER=service, VP_NATS_PASSWORD=server.password(service))
    rt = await ServiceRuntime.start(
        service, version="1", heartbeat_interval_s=30, env=env, install_signal_handlers=False
    )
    try:
        video_id = new_ulid()
        logging.getLogger("hash_service.test").info(
            "hello nats://u:pw@h:4222", extra={"video_id": video_id, "password": "x"}
        )
        found = await batches.wait(lambda r: r["message"].startswith("hello"))
        _validator("envelope.schema.json").validate(found)
        batch_validator().validate(found["data"])
        assert found["type"] == "log.batch"
        assert found["source"] == f"{service}@t1"
        assert found["data"]["service"] == service
        record = next(r for r in found["data"]["records"] if r["message"].startswith("hello"))
        assert record["video_id"] == video_id
        assert record["message"] == "hello nats://u:***@h:4222"
        assert record["fields"]["password"] == "[redacted]"
        # Startup messages logged before the connection are included.
        await batches.wait(lambda r: r["message"] == "service started")
    finally:
        await stop(rt)
        await nc.close()


async def test_shutdown_messages_are_flushed(nats_server):
    nc = await nats.connect(nats_server.url)
    batches = Batches(nc, "vp.log.batch.matcher")
    await batches.start()
    rt = await ServiceRuntime.start(
        "matcher",
        version="1",
        heartbeat_interval_s=30,
        env=env_for(nats_server),
        install_signal_handlers=False,
    )
    logging.getLogger("hash_service.test").warning("last words")
    await stop(rt)
    try:
        await batches.wait(lambda r: r["message"] == "last words", timeout=3)
        await batches.wait(lambda r: r["message"] == "stopping", timeout=3)
    finally:
        await nc.close()


async def test_status_pipe_gets_no_log_batches(nats_server, tmp_path):
    if sys.platform == "win32":
        pytest.skip("POSIX FIFOs")
    fifo = tmp_path / "status.pipe"
    os.mkfifo(fifo)
    reader = os.fdopen(os.open(fifo, os.O_RDWR), "r", encoding="utf-8")
    lines: queue.Queue[dict] = queue.Queue()

    def pump() -> None:
        for line in reader:
            lines.put(json.loads(line))

    threading.Thread(target=pump, daemon=True).start()
    nc = await nats.connect(nats_server.url)
    batches = Batches(nc, "vp.log.batch.hash-worker")
    await batches.start()
    rt = await ServiceRuntime.start(
        "hash-worker",
        version="1",
        heartbeat_interval_s=0.2,
        env=env_for(nats_server, VP_STATUS_PIPE=str(fifo)),
        install_signal_handlers=False,
    )
    try:
        await batches.wait(lambda r: r["message"] == "service started")
        await asyncio.sleep(0.5)
        subjects = []
        while True:
            try:
                subjects.append(lines.get_nowait()["subject"])
            except queue.Empty:
                break
        assert "vp.service.heartbeat" in subjects
        assert not [s for s in subjects if s.startswith("vp.log.batch")]
    finally:
        await stop(rt)
        await nc.close()


async def test_forwarding_off_sends_nothing(nats_server, monkeypatch):
    monkeypatch.setenv("VP_LOG_FORWARD_LEVEL", "off")
    nc = await nats.connect(nats_server.url)
    batches = Batches(nc, "vp.log.batch.>")
    await batches.start()
    rt = await ServiceRuntime.start(
        "matcher",
        version="1",
        heartbeat_interval_s=30,
        env=env_for(nats_server),
        install_signal_handlers=False,
    )
    try:
        assert rt.log_forwarder is None
        logging.getLogger("hash_service.test").error("nope")
        await asyncio.sleep(1.5)
        assert batches.items == []
    finally:
        await stop(rt)
        await nc.close()


async def test_shutdown_with_stopped_nats_server_is_bounded(nats_server):
    rt = await ServiceRuntime.start(
        "hash-worker",
        version="1",
        heartbeat_interval_s=30,
        env=env_for(nats_server),
        install_signal_handlers=False,
    )
    await asyncio.sleep(0.2)
    nats_server.stop()
    for _ in range(100):  # let the client notice the outage
        if not rt.nc.is_connected:
            break
        await asyncio.sleep(0.05)
    logging.getLogger("hash_service.test").error("while down")
    started = time.monotonic()
    rt.stop.set()
    await asyncio.wait_for(rt.run_until_stopped(), 10)
    assert time.monotonic() - started < 10
