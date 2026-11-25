"""Integrationstests gegen einen echten nats-server (JetStream)."""

from __future__ import annotations

import asyncio
import json
from pathlib import Path

import nats
import pytest

from hash_service.models import HashRequestedV1, VideoHashedV1
from hash_service.runtime import (
    ConsumerSpec,
    EventContext,
    MemoryProcessedStore,
    NatsSettings,
    Permanent,
    Publisher,
    Retry,
    Source,
    connect,
    ensure_consumer,
    ensure_streams,
    run_consumer,
)

SCHEMAS = Path(__file__).resolve().parents[4] / "schemas"
SOURCE = Source("hash-worker", "test")


def hash_requested(n: int = 0) -> HashRequestedV1:
    data = json.loads((SCHEMAS / "examples/hash.requested.v1.json").read_text(encoding="utf-8"))
    data = data["data"]
    data["path"] = f"work/job{n}/original.mkv"
    return HashRequestedV1.model_validate(data)


def video_hashed() -> VideoHashedV1:
    data = json.loads((SCHEMAS / "examples/video.hashed.v1.json").read_text(encoding="utf-8"))
    return VideoHashedV1.model_validate(data["data"])


async def wait_for(cond, timeout: float = 10.0) -> None:
    deadline = asyncio.get_running_loop().time() + timeout
    while not cond():
        assert asyncio.get_running_loop().time() < deadline, "Bedingung nicht rechtzeitig erfüllt"
        await asyncio.sleep(0.05)


class Runner:
    """Startet `run_consumer` als Task."""

    def __init__(self, sub, handler, store=None, ack_wait: float = 2.0):
        self.stop = asyncio.Event()
        self.store = store or MemoryProcessedStore()
        self.task = asyncio.create_task(
            run_consumer(
                sub, HashRequestedV1, handler, self.store, self.stop, ack_wait=ack_wait,
                backoff=(0.2,), max_deliver=3, fetch_timeout=0.3,
            )
        )  # fmt: skip

    async def close(self):
        self.stop.set()
        await asyncio.wait_for(self.task, 10)


def spec(ack_wait: float = 2.0, name_suffix: str = "") -> ConsumerSpec:
    base = ConsumerSpec.work_queue("hash-worker", "vp.hash.requested")
    from dataclasses import replace

    return replace(
        base, ack_wait=ack_wait, backoff=(0.2,), max_deliver=3, name=base.name + name_suffix
    )


@pytest.fixture
async def js(nc):
    js = nc.jetstream()
    await ensure_streams(js)
    return js


async def test_ensure_streams_is_idempotent(js):
    await ensure_streams(js)
    for name in ("VP_EVENTS", "VP_HASH", "VP_ENCODE"):
        assert (await js.stream_info(name)).config.name == name


async def test_restart_resumes_at_first_unacked(js, nc, nats_server):
    pub = Publisher(nc, SOURCE)
    for n in range(3):
        await pub.publish(hash_requested(n), EventContext.origin())
    sub = await ensure_consumer(js, spec())
    seen: list[str] = []

    # Erster Lauf: Job 0 bestätigen, dann Server-seitig „Absturz“ bei Job 1 simulieren
    async def handler(inc, _d):
        seen.append(inc.payload.path.root)
        if inc.payload.path.root.endswith("job1/original.mkv"):
            await asyncio.sleep(60)  # hängt → wird nie bestätigt

    runner = Runner(sub, handler, ack_wait=1.0)
    await wait_for(lambda: len(seen) == 2)
    runner.task.cancel()  # Absturz mitten im Job
    await asyncio.gather(runner.task, return_exceptions=True)
    await nc.close()

    nats_server.restart()
    nc2 = await nats.connect(nats_server.url)
    js2 = nc2.jetstream()
    sub2 = await ensure_consumer(js2, spec())
    seen2: list[str] = []

    async def handler2(inc, _d):
        seen2.append(inc.payload.path.root)

    runner2 = Runner(sub2, handler2)
    await wait_for(lambda: len(seen2) == 2, timeout=15)
    await runner2.close()
    # Job 0 war bestätigt und kommt nicht wieder; Reihenfolge von 1/2 hängt von ack_wait ab.
    assert sorted(seen2) == ["work/job1/original.mkv", "work/job2/original.mkv"]
    await nc2.close()


async def test_duplicate_delivery_processed_once(js, nc):
    pub = Publisher(nc, SOURCE)
    env = await pub.publish(hash_requested(), EventContext.origin())
    # Gleicher Umschlag nochmals mit neuer Msg-Id → zweite Zustellung derselben Event-ID
    from hash_service.runtime import envelope_to_json

    await js.publish("vp.hash.requested", envelope_to_json(env), headers={"Nats-Msg-Id": "dup-2"})
    calls: list[str] = []

    async def handler(inc, _d):
        calls.append(inc.envelope.id.root)

    runner = Runner(await ensure_consumer(js, spec()), handler)
    await wait_for(lambda: runner.task.done() or len(calls) >= 1)
    await asyncio.sleep(1.0)
    await runner.close()
    assert calls == [env.id.root]
    assert (await js.stream_info("VP_HASH")).state.messages == 0  # beide bestätigt


async def test_msg_id_dedupe(js, nc):
    pub = Publisher(nc, SOURCE)
    env = await pub.publish(hash_requested(), EventContext.origin())
    from hash_service.runtime import envelope_to_json

    ack = await js.publish(
        "vp.hash.requested", envelope_to_json(env), headers={"Nats-Msg-Id": env.id.root}
    )
    assert ack.duplicate is True
    assert (await js.stream_info("VP_HASH")).state.messages == 1


async def test_work_queue_distributes(js, nc):
    pub = Publisher(nc, SOURCE)
    for n in range(6):
        await pub.publish(hash_requested(n), EventContext.origin())
    got: dict[str, list[str]] = {"a": [], "b": []}

    def make(name):
        async def handler(inc, _d):
            got[name].append(inc.payload.path.root)
            await asyncio.sleep(0.2)

        return handler

    a = Runner(await ensure_consumer(js, spec()), make("a"))
    b = Runner(await ensure_consumer(js, spec()), make("b"))
    await wait_for(lambda: len(got["a"]) + len(got["b"]) == 6)
    await a.close()
    await b.close()
    assert got["a"] and got["b"]
    assert sorted(got["a"] + got["b"]) == [f"work/job{n}/original.mkv" for n in range(6)]


async def test_unacked_redelivered_after_ack_wait(js, nc):
    await Publisher(nc, SOURCE).publish(hash_requested(), EventContext.origin())
    sub = await ensure_consumer(js, spec(ack_wait=1.0))
    (msg,) = await sub.fetch(1, timeout=2)  # nicht bestätigen
    assert msg.metadata.num_delivered == 1
    await asyncio.sleep(1.5)
    (again,) = await sub.fetch(1, timeout=3)
    assert again.metadata.num_delivered == 2
    await again.ack_sync()


async def test_in_progress_prevents_redelivery(js, nc):
    await Publisher(nc, SOURCE).publish(hash_requested(), EventContext.origin())
    attempts: list[int] = []

    async def handler(_inc, d):
        attempts.append(d.attempt)
        await asyncio.sleep(3.5)  # > 3 × ack_wait; run_consumer sendet in_progress

    runner = Runner(await ensure_consumer(js, spec(ack_wait=1.0)), handler, ack_wait=1.0)
    await wait_for(lambda: runner.store._ids, timeout=10)
    await runner.close()
    assert attempts == [1]


async def test_retry_and_permanent(js, nc):
    pub = Publisher(nc, SOURCE)
    await pub.publish(hash_requested(1), EventContext.origin())
    await pub.publish(hash_requested(2), EventContext.origin())
    attempts: dict[str, list[int]] = {}

    async def handler(inc, d):
        path = inc.payload.path.root
        attempts.setdefault(path, []).append(d.attempt)
        if path.endswith("job1/original.mkv"):
            if d.attempt < 2:
                raise Retry("noch nicht")
        else:
            raise Permanent("kaputt")

    runner = Runner(await ensure_consumer(js, spec()), handler)
    await wait_for(lambda: runner.store._ids and "work/job2/original.mkv" in attempts)
    await asyncio.sleep(1.5)
    await runner.close()
    assert attempts["work/job1/original.mkv"] == [1, 2]
    assert attempts["work/job2/original.mkv"] == [1]
    assert (await js.stream_info("VP_HASH")).state.messages == 0


async def test_undecodable_message_is_terminated(js, nc):
    await js.publish("vp.hash.requested", b"garbage")
    called = []

    async def handler(inc, _d):
        called.append(inc)

    runner = Runner(await ensure_consumer(js, spec()), handler)
    await wait_for(lambda: True)
    await asyncio.sleep(1.0)
    await runner.close()
    assert not called
    assert (await js.stream_info("VP_HASH")).state.messages == 0


async def test_core_publish_non_persistent(nc):
    # encode.progress ist nicht persistent → Core-NATS, kein Stream
    from hash_service.models import (
        EncodeProgressV1,
        HashServiceConfig,  # noqa: F401
    )

    sub = await nc.subscribe("vp.encode.progress")
    data = json.loads((SCHEMAS / "examples/encode.progress.v1.json").read_text(encoding="utf-8"))
    await Publisher(nc, Source("hash-worker", "t")).publish(
        EncodeProgressV1.model_validate(data["data"]), EventContext.origin()
    )
    msg = await sub.next_msg(timeout=2)
    assert json.loads(msg.data)["type"] == "encode.progress"


async def test_payload_too_large(js, nc):
    from hash_service.runtime import PayloadTooLarge
    from hash_service.runtime import publish as publish_mod

    pub = Publisher(nc, SOURCE)
    original = publish_mod.MAX_MESSAGE_BYTES
    publish_mod.MAX_MESSAGE_BYTES = 100
    try:
        with pytest.raises(PayloadTooLarge):
            await pub.publish(hash_requested(), EventContext.origin())
    finally:
        publish_mod.MAX_MESSAGE_BYTES = original


async def _connect_as(server, user: str):
    return await connect(
        NatsSettings(
            url=server.url, user=user, password=server.password(user), connection_name=user
        )
    )


async def test_permissions_hash_worker(nats_server_with_auth):
    server = nats_server_with_auth
    worker = await _connect_as(server, "hash-worker")
    analyzer = await _connect_as(server, "analyzer")
    try:
        js = worker.jetstream()
        await ensure_streams(js)  # INFO → CREATE der fehlenden Streams
        spec_ = ConsumerSpec.work_queue("hash-worker", "vp.hash.requested")
        sub = await ensure_consumer(js, spec_)
        await Publisher(analyzer, Source("analyzer", "t")).publish(
            hash_requested(), EventContext.origin()
        )
        (msg,) = await sub.fetch(1, timeout=3)
        await msg.ack_sync()
        env = await Publisher(worker, SOURCE).publish(video_hashed(), EventContext.origin())
        info = await js.stream_info("VP_EVENTS")
        assert info.state.messages >= 1
        assert env.type == "video.hashed"
    finally:
        await worker.close()
        await analyzer.close()


async def test_permissions_matcher(nats_server_with_auth):
    server = nats_server_with_auth
    admin = await _connect_as(server, "admin")
    await ensure_streams(admin.jetstream())
    await admin.close()
    nc = await _connect_as(server, "matcher")
    try:
        await ensure_consumer(nc.jetstream(), ConsumerSpec.durable("matcher", "vp.video.hashed"))
        info = await nc.jetstream().consumer_info("VP_EVENTS", "matcher-video-hashed")
        assert info.config.filter_subject == "vp.video.hashed"
    finally:
        await nc.close()
