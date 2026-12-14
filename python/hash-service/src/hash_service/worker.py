"""Role `worker`: `vp.hash.requested` -> PDQ frame hashes -> `vp.video.hashed` (Design-Doc 5.3).

The worker is stateless. Several instances share the work queue `VP_HASH` through one
durable consumer. Hashing runs in a thread so the event loop stays free for the
`in_progress` keep-alive of `run_consumer` and for the heartbeat.

Idempotency: if a job is redelivered after some chunks were already published, the worker
publishes all chunks again with new event IDs. Matching chunks per `(video_id, chunk.index)`
is the matcher's job (#136).
"""

from __future__ import annotations

import asyncio
import logging
import math
from collections.abc import Callable
from dataclasses import replace
from importlib import metadata
from pathlib import PurePosixPath

from hash_service.devfaults import hash_fault
from hash_service.hashing import (
    FrameHasher,
    FrameSource,
    HashingConfig,
    HashingError,
    HwAccel,
    compute_frame_hashes,
    pdq_hash_rgb,
)
from hash_service.models import (
    Chunk,
    HashRequestedV1,
    HashServiceConfig,
    LogicalPath,
    RejectReason,
    ServiceName,
    VideoHashedV1,
    VideoRejectedV1,
)
from hash_service.models import (
    FrameHash as FrameHashModel,
)
from hash_service.models import (
    HashingConfig as HashingConfigModel,
)
from hash_service.runtime.config import ConfigWatch
from hash_service.runtime.consumer import (
    ConsumerSpec,
    Delivery,
    Permanent,
    Retry,
    ensure_consumer,
    run_consumer_gated,
)
from hash_service.runtime.decode import Incoming
from hash_service.runtime.envelope import (
    EventContext,
    Source,
    build_envelope,
    envelope_to_json,
)
from hash_service.runtime.paths import PathError, StorageRoot
from hash_service.runtime.processed import MemoryProcessedStore
from hash_service.runtime.publish import MAX_MESSAGE_BYTES, Publisher
from hash_service.runtime.service import ServiceRuntime
from hash_service.runtime.state import ServiceState
from hash_service.types import FrameHash
from hash_service.workdir import original_name, rejected_path

logger = logging.getLogger(__name__)

SIZE_RESERVE = 0.9
"""Chunks may fill at most this share of `max_bytes` (headroom for the envelope)."""


def hashing_config(cfg: HashServiceConfig) -> tuple[HashingConfig, HwAccel]:
    """Maps the generated config model onto the hashing parameters (schema defaults apply)."""
    h = cfg.hashing or HashingConfigModel()
    m = cfg.matching
    kwargs: dict[str, float | int] = {}
    if h.sample_interval_s is not None:
        kwargs["sample_interval_s"] = h.sample_interval_s
    if h.frame_dedupe_distance is not None:
        kwargs["frame_dedupe_distance"] = h.frame_dedupe_distance
    if m is not None and m.quality_tolerance is not None:
        kwargs["quality_tolerance"] = m.quality_tolerance
    hwaccel = HwAccel(h.hwaccel) if h.hwaccel is not None else HwAccel.AUTO
    return HashingConfig(**kwargs), hwaccel


def hash_method(hwaccel_used: HwAccel) -> str:
    """E.g. `pdqhash-ffmpeg/0.2.9+qsv`; names the decoder actually used."""
    try:
        version = metadata.version("pdqhash")
    except metadata.PackageNotFoundError:
        version = "unknown"
    return f"pdqhash-ffmpeg/{version}+{hwaccel_used.value}"


def _to_model(frame: FrameHash) -> FrameHashModel:
    return FrameHashModel(
        frame_number=frame.frame_number,
        pdq_hash=frame.hex,
        quality=frame.quality,
        timestamp_s=frame.timestamp_s,
    )


_SIZE_SOURCE = Source("hash-worker", "size-estimate")


def _wire_size(event: VideoHashedV1) -> int:
    return len(envelope_to_json(build_envelope(event, _SIZE_SOURCE, EventContext.origin())))


def build_hashed_events(
    req: HashRequestedV1,
    frames: list[FrameHash],
    cfg: HashingConfig,
    method: str,
    *,
    max_bytes: int = MAX_MESSAGE_BYTES,
) -> list[VideoHashedV1]:
    """One event if it fits into `max_bytes` (with reserve), else evenly sized chunks."""
    models = [_to_model(f) for f in frames]
    limit = int(max_bytes * SIZE_RESERVE)

    def make(part: list[FrameHashModel], chunk: Chunk | None) -> VideoHashedV1:
        return VideoHashedV1(
            video_id=req.video_id,
            sha256=req.sha256,
            frames=part,
            hash_method=method,
            sample_interval_s=cfg.sample_interval_s,
            frame_dedupe_distance=cfg.frame_dedupe_distance,
            quality_tolerance=cfg.quality_tolerance,
            duration_s=req.duration_s,
            chunk=chunk,
        )

    whole = make(models, None)
    total = _wire_size(whole)
    if total <= limit:
        return [whole]
    count = max(2, math.ceil(total / limit))
    while True:
        per = math.ceil(len(models) / count)
        parts = [models[i : i + per] for i in range(0, len(models), per)]
        events = [make(p, Chunk(index=i, count=len(parts))) for i, p in enumerate(parts)]
        if all(_wire_size(e) <= limit for e in events):
            return events
        if per <= 1:
            raise ValueError(f"single frame does not fit into {max_bytes} bytes")
        count = len(parts) + 1


class HashWorker:
    """Handler for `vp.hash.requested`; pass `handle` to `run_consumer_gated`."""

    def __init__(
        self,
        storage: StorageRoot,
        publisher: Publisher,
        config: Callable[[], HashServiceConfig],
        state: ServiceState,
        *,
        max_bytes: int = MAX_MESSAGE_BYTES,
        source: FrameSource | None = None,
        hasher: FrameHasher = pdq_hash_rgb,
    ) -> None:
        self._storage = storage
        self._publisher = publisher
        self._config = config
        self._state = state
        self._max_bytes = max_bytes
        self._source = source
        self._hasher = hasher

    async def handle(self, incoming: Incoming[HashRequestedV1], delivery: Delivery) -> None:
        req = incoming.payload
        video_id = req.video_id.root.root
        ctx = replace(EventContext.caused_by(incoming.envelope), subject=f"video/{video_id}")
        with self._state.job():
            try:
                path = self._storage.resolve_existing(req.path.root)
            except (FileNotFoundError, PathError) as e:
                await self._reject(req, ctx, f"file missing or invalid path: {e}")
                raise Permanent(f"file missing: {req.path.root}") from e

            cfg, hwaccel = hashing_config(self._config())  # snapshot per job (Design-Doc 4.5)
            if hash_fault(path):
                # Dev only: skip the retry backoff (minutes) and reject right away.
                await self._reject(req, ctx, "dev fault injected")
                return
            try:
                frames, used = await asyncio.to_thread(
                    compute_frame_hashes,
                    path,
                    cfg,
                    hwaccel,
                    source=self._source,
                    hasher=self._hasher,
                )
            except HashingError as e:
                if delivery.is_last_attempt:
                    await self._reject(req, ctx, str(e))
                    return
                raise Retry(str(e)) from e

            events = build_hashed_events(
                req, frames, cfg, hash_method(used), max_bytes=self._max_bytes
            )
            for event in events:
                await self._publisher.publish(event, ctx)
            logger.info(
                "video hashed",
                extra={
                    "video_id": video_id,
                    "frames": len(frames),
                    "chunks": len(events),
                    "hwaccel": used.value,
                },
            )

    async def _reject(self, req: HashRequestedV1, ctx: EventContext, detail: str) -> None:
        """Publishes `video.rejected` (`HASH_FAILED`).

        The path names `rejected/<id>/`: the analyzer owns `work/<id>/` and moves the file there
        when it sees this event (Issue #428).
        """
        logical = req.path.root
        try:
            name = original_name(self._storage.to_physical(logical))
        except PathError:
            name = PurePosixPath(logical).name
        rejected = VideoRejectedV1(
            video_id=req.video_id,
            reason=RejectReason.HASH_FAILED,
            service=ServiceName.hash_worker,
            original_name=name,
            path=LogicalPath(rejected_path(logical)),
            detail=detail[:2000],
        )
        await self._publisher.publish(rejected, ctx)
        logger.error("hashing failed, rejected", extra={"path": logical, "detail": detail})


async def run_worker(rt: ServiceRuntime, *, config_watch: ConfigWatch | None = None) -> None:
    """Runs the worker role until `rt.stop` is set; one job at a time per instance.

    Parallelism comes from running several worker instances on the same durable consumer.
    """
    if rt.storage_root is None:
        raise RuntimeError("VP_STORAGE_ROOT is not set")
    watch = config_watch or await ConfigWatch.start(rt.js)
    worker = HashWorker(
        rt.storage_root,
        rt.publisher,
        lambda: watch.current().value,
        rt.state,
        max_bytes=min(MAX_MESSAGE_BYTES, rt.nc.max_payload or MAX_MESSAGE_BYTES),
    )
    spec = ConsumerSpec.work_queue("hash-worker", "vp.hash.requested")
    sub = await ensure_consumer(rt.js, spec)
    try:
        await run_consumer_gated(
            sub,
            HashRequestedV1,
            worker.handle,
            MemoryProcessedStore(),
            rt.stop,
            rt.state,
            ack_wait=spec.ack_wait,
            max_deliver=spec.max_deliver,
            backoff=spec.backoff,
        )
    finally:
        if config_watch is None:
            await watch.stop()
