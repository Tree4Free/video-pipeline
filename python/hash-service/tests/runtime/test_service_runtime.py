"""ServiceRuntime gegen einen echten nats-server (übersprungen ohne Binary)."""

from __future__ import annotations

import asyncio
import json
from pathlib import Path

import jsonschema
import nats
import pytest
from referencing import Registry, Resource

from hash_service import build_info
from hash_service.models import HashRequestedV1, ServicePauseV1, ServiceResumeV1
from hash_service.runtime import (
    ConsumerSpec,
    EventContext,
    MemoryProcessedStore,
    Publisher,
    ServiceRuntime,
    Source,
    ensure_consumer,
    ensure_streams,
    run_consumer_gated,
)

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


def env_for(server, **extra) -> dict[str, str]:
    return {"VP_NATS_URL": server.url, "VP_INSTANCE": "t1", **extra}


class Heartbeats:
    def __init__(self, nc) -> None:
        self.items: list[dict] = []
        self._nc = nc

    async def start(self) -> None:
        async def cb(msg) -> None:
            self.items.append(json.loads(msg.data))

        await self._nc.subscribe("vp.service.heartbeat", cb=cb)
        await self._nc.flush()

    async def wait(self, cond, timeout: float = 5.0) -> dict:
        deadline = asyncio.get_running_loop().time() + timeout
        while True:
            for hb in reversed(self.items):
                if cond(hb):
                    return hb
            assert asyncio.get_running_loop().time() < deadline, f"kein Heartbeat: {self.items}"
            await asyncio.sleep(0.05)


async def command(nc, payload) -> None:
    await ensure_streams(nc.jetstream())
    await Publisher(nc, Source("catalog", "ui")).publish(payload, EventContext.origin())


async def stop(rt: ServiceRuntime) -> None:
    rt.stop.set()
    await asyncio.wait_for(rt.run_until_stopped(), 10)


async def test_heartbeat_after_start(nats_server, monkeypatch):
    monkeypatch.setattr(build_info, "commit", lambda: "0123456789ab")
    nc = await nats.connect(nats_server.url)
    hbs = Heartbeats(nc)
    await hbs.start()
    rt = await ServiceRuntime.start(
        "hash-worker",
        version="9.9",
        heartbeat_interval_s=0.5,
        env=env_for(nats_server),
        install_signal_handlers=False,
    )
    try:
        hb = await hbs.wait(lambda h: True, timeout=1.0)
        assert hb["source"] == "hash-worker@t1"
        _validator("envelope.schema.json").validate(hb)
        _validator("events/service.heartbeat.v1.schema.json").validate(hb["data"])
        assert hb["data"]["status"] == "running"
        assert hb["data"]["version"] == "9.9"
        assert hb["data"]["commit"] == "0123456789ab"
    finally:
        await stop(rt)
        await nc.close()


async def test_pause_resume_changes_status(nats_server):
    nc = await nats.connect(nats_server.url)
    hbs = Heartbeats(nc)
    await hbs.start()
    rt = await ServiceRuntime.start(
        "hash-worker",
        version="1",
        heartbeat_interval_s=30,
        env=env_for(nats_server),
        install_signal_handlers=False,
    )
    try:
        await hbs.wait(lambda h: h["data"]["status"] == "running")
        n = len(hbs.items)
        # anderer Service / andere Instanz: keine Wirkung
        for p in (
            {"service": "matcher", "requested_by": "u"},
            {"service": "hash-worker", "instance": "hash-worker@other", "requested_by": "u"},
        ):
            await command(nc, ServicePauseV1.model_validate(p))
        await asyncio.sleep(0.5)
        assert not rt.state.paused and len(hbs.items) == n
        await command(
            nc, ServicePauseV1.model_validate({"service": "hash-worker", "requested_by": "u"})
        )
        # Intervall ist 30 s: nur ein Sofort-Heartbeat kann hier ankommen
        await hbs.wait(lambda h: h["data"]["status"] == "paused", timeout=3)
        await command(
            nc, ServiceResumeV1.model_validate({"service": "hash-worker", "requested_by": "u"})
        )
        await hbs.wait(lambda h: h["data"]["status"] == "running" and len(hbs.items) > n + 1, 3)
    finally:
        await stop(rt)
        await nc.close()


async def test_gated_consumer_pauses(nats_server):
    nc = await nats.connect(nats_server.url)
    js = nc.jetstream()
    await ensure_streams(js)
    rt_state = __import__("hash_service.runtime", fromlist=["ServiceState"]).ServiceState()
    sub = await ensure_consumer(js, ConsumerSpec.work_queue("hash-worker", "vp.hash.requested"))
    pub = Publisher(nc, Source("analyzer", "t"))
    done: list[str] = []
    started = asyncio.Event()
    release = asyncio.Event()

    async def handler(incoming, _d) -> None:
        started.set()
        await release.wait()
        done.append(incoming.payload.path.root)

    def req(n: int) -> HashRequestedV1:
        data = json.loads((SCHEMAS / "examples/hash.requested.v1.json").read_text("utf-8"))["data"]
        data["path"] = f"work/job{n}/original.mkv"
        return HashRequestedV1.model_validate(data)

    stop_ev = asyncio.Event()
    task = asyncio.create_task(
        run_consumer_gated(
            sub,
            HashRequestedV1,
            handler,
            MemoryProcessedStore(),
            stop_ev,
            rt_state,
            fetch_timeout=0.2,
        )
    )
    try:
        await pub.publish(req(1), EventContext.origin())
        await asyncio.wait_for(started.wait(), 5)
        rt_state.set_paused(True)  # Job 1 läuft noch
        await pub.publish(req(2), EventContext.origin())
        release.set()
        await asyncio.sleep(1.0)
        assert done == ["work/job1/original.mkv"]  # Job 2 wird nicht gezogen
        rt_state.set_paused(False)
        deadline = asyncio.get_running_loop().time() + 5
        while len(done) < 2:
            assert asyncio.get_running_loop().time() < deadline
            await asyncio.sleep(0.05)
    finally:
        stop_ev.set()
        await asyncio.wait_for(task, 5)
        await nc.close()


async def test_stop_sends_stopping(nats_server):
    nc = await nats.connect(nats_server.url)
    hbs = Heartbeats(nc)
    await hbs.start()
    rt = await ServiceRuntime.start(
        "matcher",
        version="1",
        heartbeat_interval_s=30,
        env=env_for(nats_server),
        install_signal_handlers=False,
    )
    await hbs.wait(lambda h: h["data"]["status"] == "running")
    await stop(rt)
    await hbs.wait(lambda h: h["data"]["status"] == "stopping", 3)
    await nc.close()


@pytest.mark.parametrize("service", ["hash-worker", "matcher"])
async def test_permissions_worker_and_matcher(nats_server_with_auth, service):
    server = nats_server_with_auth
    env = env_for(
        server,
        VP_NATS_USER=service,
        VP_NATS_PASSWORD=server.password(service),
    )
    rt = await ServiceRuntime.start(
        service, version="1", heartbeat_interval_s=0.2, env=env, install_signal_handlers=False
    )
    try:
        await asyncio.sleep(1.0)
        assert not [t for t in rt.tasks if t.done()], "Hintergrundtask abgestürzt (Rechte?)"
    finally:
        await stop(rt)


def _task_names(rt: ServiceRuntime) -> set[str]:
    return {t.get_name() for t in rt.tasks}


async def test_no_parent_watch_without_flag(nats_server):
    rt = await ServiceRuntime.start(
        "matcher",
        version="1",
        heartbeat_interval_s=30,
        env=env_for(nats_server),
        install_signal_handlers=False,
    )
    try:
        assert "parent-watch" not in _task_names(rt)
    finally:
        await stop(rt)


async def test_parent_watch_with_flag(nats_server):
    rt = await ServiceRuntime.start(
        "matcher",
        version="1",
        heartbeat_interval_s=30,
        env=env_for(nats_server, VP_EXIT_WITH_PARENT="1"),
        install_signal_handlers=False,
    )
    try:
        assert "parent-watch" in _task_names(rt)
    finally:
        await stop(rt)


async def test_invalid_exit_with_parent_fails_before_connecting():
    # Unreachable NATS URL: the ValueError must come first (no connection attempt, no timeout).
    with pytest.raises(ValueError, match="VP_EXIT_WITH_PARENT"):
        await asyncio.wait_for(
            ServiceRuntime.start(
                "matcher",
                version="1",
                env={"VP_NATS_URL": "nats://127.0.0.1:1", "VP_EXIT_WITH_PARENT": "maybe"},
                install_signal_handlers=False,
            ),
            2,
        )


async def test_run_until_stopped_closes_status_mirror_once(nats_server):
    class FakeMirror:
        closed = 0

        def close(self) -> None:
            self.closed += 1

    rt = await ServiceRuntime.start(
        "matcher",
        version="1",
        heartbeat_interval_s=30,
        env=env_for(nats_server),
        install_signal_handlers=False,
    )
    mirror = FakeMirror()
    rt.status_mirror = mirror  # type: ignore[assignment]

    async def failing_close() -> None:
        raise RuntimeError("close failed")

    real_close = rt.nc.close
    rt.nc.close = failing_close  # type: ignore[method-assign]
    try:
        await stop(rt)
    finally:
        rt.nc.close = real_close  # type: ignore[method-assign]
        await real_close()
    assert mirror.closed == 1
