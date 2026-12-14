"""Worker logic without NATS: fake frame source and fake publisher."""

from __future__ import annotations

import asyncio
import json
from collections.abc import Iterator
from pathlib import Path

import jsonschema
import numpy as np
import pytest
from referencing import Registry, Resource

from hash_service.hashing import DecodedFrame, DecodeError, HashingConfig, HwAccel, ProbeError
from hash_service.models import HashRequestedV1, HashServiceConfig, SchemaModel
from hash_service.runtime import Permanent, Retry, ServiceState, StorageRoot
from hash_service.runtime.decode import Incoming
from hash_service.runtime.envelope import (
    EventContext,
    Source,
    build_envelope,
    envelope_to_json,
)
from hash_service.types import FrameHash
from hash_service.worker import HashWorker, build_hashed_events, hash_method, hashing_config

SCHEMAS = Path(__file__).resolve().parents[3] / "schemas"
REQ_DATA = json.loads((SCHEMAS / "examples/hash.requested.v1.json").read_text("utf-8"))["data"]


def _validator(name: str) -> jsonschema.Draft202012Validator:
    registry = Registry()
    for path in SCHEMAS.rglob("*.schema.json"):
        doc = json.loads(path.read_text(encoding="utf-8"))
        registry = registry.with_resource(path.resolve().as_uri(), Resource.from_contents(doc))
    p = SCHEMAS / name
    schema = json.loads(p.read_text(encoding="utf-8"))
    schema["$id"] = p.resolve().as_uri()
    return jsonschema.Draft202012Validator(schema, registry=registry)


HASHED = _validator("events/video.hashed.v1.schema.json")


def request(path: str = "work/vid/original.mkv") -> HashRequestedV1:
    return HashRequestedV1.model_validate({**REQ_DATA, "path": path})


def frames(n: int) -> list[FrameHash]:
    return [FrameHash(i, float(i), 90, i.to_bytes(32, "big")) for i in range(n)]


# --- config mapping / hash_method -----------------------------------------------------


def test_hashing_config_defaults() -> None:
    cfg, hw = hashing_config(HashServiceConfig())
    assert cfg == HashingConfig(
        sample_interval_s=1.0, quality_tolerance=50, frame_dedupe_distance=10
    )
    assert hw is HwAccel.AUTO


def test_hashing_config_from_model() -> None:
    model = HashServiceConfig.model_validate(
        {
            "hashing": {"sample_interval_s": 0.5, "frame_dedupe_distance": 4, "hwaccel": "none"},
            "matching": {"quality_tolerance": 30},
        }
    )
    cfg, hw = hashing_config(model)
    assert (cfg.sample_interval_s, cfg.frame_dedupe_distance, cfg.quality_tolerance) == (0.5, 4, 30)
    assert hw is HwAccel.NONE


def test_hash_method_names_used_decoder() -> None:
    assert hash_method(HwAccel.QSV).startswith("pdqhash-ffmpeg/")
    assert hash_method(HwAccel.QSV).endswith("+qsv")
    assert hash_method(HwAccel.NONE).endswith("+none")


# --- build_hashed_events --------------------------------------------------------------


def _validate(events) -> None:
    for e in events:
        HASHED.validate(e.model_dump(mode="json", by_alias=True, exclude_none=True))


def _size(event: SchemaModel) -> int:
    env = build_envelope(event, Source("hash-worker", "a-long-host-name"), EventContext.origin())
    return len(envelope_to_json(env))


def test_small_list_is_single_event_without_chunk() -> None:
    cfg = HashingConfig()
    events = build_hashed_events(request(), frames(5), cfg, "pdqhash-ffmpeg/1+none")
    assert len(events) == 1
    e = events[0]
    assert e.chunk is None
    assert [f.frame_number for f in e.frames] == list(range(5))
    assert e.hash_method == "pdqhash-ffmpeg/1+none"
    assert (e.sample_interval_s, e.frame_dedupe_distance, e.quality_tolerance) == (1.0, 10, 50)
    assert e.sha256 == request().sha256
    _validate(events)


def test_empty_list_is_valid_single_event() -> None:
    events = build_hashed_events(request(), [], HashingConfig(), "m/1")
    assert len(events) == 1 and events[0].frames == []
    _validate(events)


def test_large_list_is_chunked_in_order() -> None:
    max_bytes = 1024 * 1024
    big = frames(50_000)
    events = build_hashed_events(request(), big, HashingConfig(), "m/1", max_bytes=max_bytes)
    assert len(events) > 1
    assert [e.chunk.index for e in events] == list(range(len(events)))
    assert {e.chunk.count for e in events} == {len(events)}
    assert all(_size(e) <= max_bytes for e in events)
    assert [f.frame_number for e in events for f in e.frames] == [f.frame_number for f in big]
    _validate(events)


def test_single_frame_too_large_raises() -> None:
    with pytest.raises(ValueError):
        build_hashed_events(request(), frames(3), HashingConfig(), "m/1", max_bytes=100)


# --- HashWorker -----------------------------------------------------------------------


class FakeSource:
    def __init__(self, n: int = 3, error: Exception | None = None, hw_error: bool = False) -> None:
        self.n, self.error, self.hw_error = n, error, hw_error
        self.calls: list[HwAccel] = []

    def frames(
        self, path: Path, sample_interval_s: float, hwaccel: HwAccel
    ) -> Iterator[DecodedFrame]:
        self.calls.append(hwaccel)
        if self.error:
            raise self.error
        if self.hw_error and hwaccel is not HwAccel.NONE:
            raise DecodeError("hw broken")
        for i in range(self.n):
            yield DecodedFrame(i * 25, float(i), np.full((2, 2, 3), 10 + i * 40, dtype=np.uint8))


def fake_hasher(rgb: np.ndarray) -> tuple[bytes, int]:
    return bytes([int(rgb[0, 0, 0])]) * 32, 100


class FakePublisher:
    def __init__(self) -> None:
        self.sent: list[tuple[SchemaModel, EventContext]] = []

    async def publish(self, payload: SchemaModel, ctx: EventContext) -> None:
        self.sent.append((payload, ctx))


class FakeDelivery:
    def __init__(self, last: bool = False) -> None:
        self.is_last_attempt = last
        self.envelope = build_envelope(request(), Source("analyzer", "t"), EventContext.origin())


@pytest.fixture
def storage(tmp_path: Path) -> StorageRoot:
    (tmp_path / "work/vid").mkdir(parents=True)
    (tmp_path / "work/vid/original.mkv").write_bytes(b"x")
    return StorageRoot(tmp_path)


def make_worker(storage, source, cfg=None, state=None, max_bytes=4 * 1024 * 1024):
    pub = FakePublisher()
    worker = HashWorker(
        storage,
        pub,  # type: ignore[arg-type]
        lambda: cfg or HashServiceConfig.model_validate({"hashing": {"hwaccel": "none"}}),
        state or ServiceState(),
        max_bytes=max_bytes,
        source=source,
        hasher=fake_hasher,
    )
    return worker, pub


def incoming(delivery: FakeDelivery) -> Incoming[HashRequestedV1]:
    return Incoming(delivery.envelope, request())


async def test_success_publishes_hashed(storage: StorageRoot) -> None:
    worker, pub = make_worker(storage, FakeSource(3))
    d = FakeDelivery()
    await worker.handle(incoming(d), d)  # type: ignore[arg-type]
    assert len(pub.sent) == 1
    event, ctx = pub.sent[0]
    assert event.__class__.__name__ == "VideoHashedV1"
    assert len(event.frames) == 3
    assert event.hash_method.endswith("+none")
    assert (event.sample_interval_s, event.frame_dedupe_distance, event.quality_tolerance) == (
        1.0,
        10,
        50,
    )
    assert ctx.causation_id == d.envelope.id.root
    assert ctx.subject == f"video/{request().video_id.root.root}"
    _validate([event])


async def test_hw_fallback_is_reflected_in_hash_method(storage: StorageRoot) -> None:
    cfg = HashServiceConfig.model_validate({"hashing": {"hwaccel": "qsv"}})
    source = FakeSource(2, hw_error=True)
    worker, pub = make_worker(storage, source, cfg)
    d = FakeDelivery()
    await worker.handle(incoming(d), d)  # type: ignore[arg-type]
    assert source.calls == [HwAccel.QSV, HwAccel.NONE]
    assert pub.sent[0][0].hash_method.endswith("+none")


async def test_missing_file_rejects_and_is_permanent(storage: StorageRoot) -> None:
    worker, pub = make_worker(storage, FakeSource())
    d = FakeDelivery()
    inc = Incoming(d.envelope, request("work/other/original.mkv"))
    with pytest.raises(Permanent):
        await worker.handle(inc, d)  # type: ignore[arg-type]
    rejected = pub.sent[0][0]
    assert rejected.__class__.__name__ == "VideoRejectedV1"
    assert rejected.reason.value == "HASH_FAILED"
    assert rejected.service.value == "hash-worker"
    assert rejected.original_name == "original.mkv"
    # the analyzer moves the file there (#428)
    assert rejected.path.root == "rejected/other/original.mkv"


async def test_reject_names_rejected_path_and_original_name(storage: StorageRoot) -> None:
    """#428: the analyzer moves the file to rejected/<id>/; the name comes from ingest.json."""
    (storage.root / "work/vid/ingest.json").write_text(
        json.dumps({"original_name": "Konzert 2024.mkv"}), encoding="utf-8"
    )
    worker, pub = make_worker(storage, FakeSource(error=DecodeError("boom")))
    d = FakeDelivery(last=True)
    await worker.handle(incoming(d), d)  # type: ignore[arg-type]
    rejected = pub.sent[0][0]
    assert rejected.path.root == "rejected/vid/original.mkv"
    assert rejected.original_name == "Konzert 2024.mkv"


@pytest.mark.parametrize("error", [DecodeError("boom"), ProbeError("no stream")])
async def test_decode_error_retries_then_rejects_on_last_attempt(
    storage: StorageRoot, error: Exception
) -> None:
    worker, pub = make_worker(storage, FakeSource(error=error))
    first = FakeDelivery(last=False)
    with pytest.raises(Retry):
        await worker.handle(incoming(first), first)  # type: ignore[arg-type]
    assert pub.sent == []
    last = FakeDelivery(last=True)
    await worker.handle(incoming(last), last)  # type: ignore[arg-type]
    rejected = pub.sent[0][0]
    assert rejected.reason.value == "HASH_FAILED"
    assert str(error) in rejected.detail


async def test_job_counted_and_loop_stays_free(storage: StorageRoot) -> None:
    """Hashing runs in a thread: the event loop keeps running (needed for `in_progress`)."""
    import threading

    started, release = threading.Event(), threading.Event()

    class Blocking(FakeSource):
        def frames(self, path, sample_interval_s, hwaccel):
            started.set()
            release.wait(5)
            yield from super().frames(path, sample_interval_s, hwaccel)

    state = ServiceState()
    worker, pub = make_worker(storage, Blocking(1), state=state)
    d = FakeDelivery()
    task = asyncio.create_task(worker.handle(incoming(d), d))  # type: ignore[arg-type]
    ticks = 0
    while not started.is_set():
        await asyncio.sleep(0.01)
    for _ in range(5):  # loop is responsive while the job is blocked
        await asyncio.sleep(0.01)
        ticks += 1
    assert ticks == 5 and not task.done() and state.active_jobs == 1
    release.set()
    await asyncio.wait_for(task, 5)
    assert state.active_jobs == 0 and len(pub.sent) == 1
