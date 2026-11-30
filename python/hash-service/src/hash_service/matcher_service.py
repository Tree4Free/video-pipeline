"""Role `matcher`: `vp.video.hashed` -> index query -> `vp.match.completed` (design doc 5.4/5.8).

All handlers run under one `asyncio.Lock`, so messages are processed strictly one after another,
also across the four consumers. The index lives in memory; it is written to a snapshot in the
state directory periodically and on shutdown, loaded on start and then always reconciled with the
catalog (`vp.catalog.hashes.export`), so a missing or broken snapshot means a full rebuild (#143).
No `vp.video.hashed` is consumed before that has finished; the service reports `degraded`.

Design decisions:

* **Ack of partial chunks:** parts are acknowledged right after they were collected. If the
  process restarts in between, the collected parts are lost; the video is requested again.
* **Idempotence:** a second complete `video.hashed` for an indexed video (same SHA-256 and frame
  count) is queried again without the video itself and `match.completed` is sent again; the
  analyzer is idempotent from stage `Deciding` on (#24).
* **`video.rejected` after hashing does not remove the video from the index.** A retry of the
  same file stays recognisable as a duplicate.
"""

from __future__ import annotations

import asyncio
import contextlib
import logging
import os
from collections.abc import Callable, Mapping
from dataclasses import dataclass, replace
from pathlib import Path

from hash_service import rebuild, snapshot
from hash_service.chunks import ChunkAssembler
from hash_service.idmap import IdMap
from hash_service.index import IndexSpec
from hash_service.lock import DEFAULT_STATE_DIR
from hash_service.matcher import Match, Matcher, Thresholds
from hash_service.models import (
    AnalyzerConfig,
    DuplicateResolution,
    DuplicateResolveV1,
    HashServiceConfig,
    MatchCandidate,
    MatchCompletedV1,
    MatcherRecheckRequestV1,
    MatcherRecheckResponseV1,
    MatchThresholds,
    Result,
    SortCompletedV1,
    TrashAddedV1,
    TrashKind,
    VideoHashedV1,
    VideoId,
)
from hash_service.runtime.config import ConfigWatch
from hash_service.runtime.consumer import (
    ConsumerSpec,
    Delivery,
    ensure_consumer,
    run_consumer_gated,
)
from hash_service.runtime.decode import Incoming
from hash_service.runtime.envelope import EventContext
from hash_service.runtime.processed import MemoryProcessedStore
from hash_service.runtime.publish import Publisher
from hash_service.runtime.query import QueryReplyError, serve
from hash_service.runtime.service import ServiceRuntime
from hash_service.types import FrameHash

logger = logging.getLogger(__name__)


def thresholds(hs: HashServiceConfig, analyzer: AnalyzerConfig) -> Thresholds:
    """Merges `hash-service.matching` and `analyzer.duplicate_decision` (schema defaults apply)."""
    d = Thresholds()
    m = hs.matching
    dd = analyzer.duplicate_decision
    values: dict[str, float | int] = {}
    if m is not None:
        for field, attr in (
            ("distance_tolerance", "distance_tolerance"),
            ("quality_tolerance", "quality_tolerance"),
            ("candidate_min_hits", "candidate_min_hits"),
            ("sample_size", "candidate_sample_frames"),
        ):
            v = getattr(m, attr)
            if v is not None:
                values[field] = v
    if dd is not None:
        if dd.match_percent_duplicate is not None:
            values["match_percent_duplicate"] = dd.match_percent_duplicate
        if dd.match_percent_partial is not None:
            values["match_percent_partial"] = dd.match_percent_partial
    return replace(d, **values)  # type: ignore[arg-type]


def _match_thresholds(thr: Thresholds) -> MatchThresholds:
    return MatchThresholds(
        candidate_min_hits=thr.candidate_min_hits,
        distance_tolerance=thr.distance_tolerance,
        match_percent_duplicate=thr.match_percent_duplicate,
        match_percent_partial=thr.match_percent_partial,
        quality_tolerance=thr.quality_tolerance,
    )


def _frame(f: object) -> FrameHash:
    return FrameHash.from_hex(
        f.frame_number,
        f.timestamp_s,
        f.quality,
        f.pdq_hash,  # type: ignore[attr-defined]
    )


@dataclass
class MatcherService:
    """Handlers of the matcher role; wire them to consumers with `run_matcher`."""

    publisher: Publisher
    thresholds: Callable[[], Thresholds]
    matcher: Matcher
    ids: IdMap
    assembler: ChunkAssembler

    def __init__(
        self,
        publisher: Publisher,
        thresholds: Callable[[], Thresholds],
        matcher: Matcher | None = None,
        ids: IdMap | None = None,
        assembler: ChunkAssembler | None = None,
    ) -> None:
        self.publisher = publisher
        self.thresholds = thresholds
        self.matcher = matcher if matcher is not None else Matcher()
        self.ids = ids if ids is not None else IdMap()
        self.assembler = assembler if assembler is not None else ChunkAssembler()
        self._lock = asyncio.Lock()
        self._saved_revision: int | None = None

    async def on_hashed(self, incoming: Incoming[VideoHashedV1], delivery: Delivery) -> None:
        ev = incoming.payload
        video_id = ev.video_id.root.root
        async with self._lock:
            parts = self.assembler.add(ev)
            if parts is None:
                return
            frames = [_frame(f) for f in parts]
            thr = self.thresholds()  # snapshot per message (design doc 4.5)
            internal = self.ids.intern(video_id)
            matches = self.matcher.query_and_add(internal, frames, ev.sha256.root, thr)
            done = MatchCompletedV1(
                video_id=ev.video_id,
                sha256=ev.sha256,
                thresholds=_match_thresholds(thr),
                candidates=[self._candidate(m) for m in matches],
                index_size_videos=len(self.matcher),
            )
            ctx = replace(EventContext.caused_by(incoming.envelope), subject=f"video/{video_id}")
            await self.publisher.publish(done, ctx)
            logger.info(
                "match completed",
                extra={
                    "video_id": video_id,
                    "candidates": len(matches),
                    "index_size": len(self.matcher),
                },
            )

    def _candidate(self, m: Match) -> MatchCandidate:
        return MatchCandidate(
            video_id=self.ids.ulid(m.existing_id),
            match_type=m.match_type,
            query_match_pct=m.query_match_pct,
            target_match_pct=m.target_match_pct,
            sample_hits=None if m.match_type == "exact" else m.candidate_hits,
        )

    async def on_recheck(self, req: MatcherRecheckRequestV1) -> MatcherRecheckResponseV1:
        """Recomputes the candidates of indexed videos with overridden thresholds (read-only)."""
        overrides: dict[str, float | int] = {}
        if req.thresholds is not None:
            overrides.update(req.thresholds.model_dump(exclude_none=True))
        if req.sample_size is not None:
            overrides["sample_size"] = req.sample_size
        try:
            thr = replace(self.thresholds(), **overrides)  # type: ignore[arg-type]
        except ValueError as e:
            raise QueryReplyError(400, f"invalid thresholds: {e}") from e
        results: list[Result] = []
        missing: list[VideoId] = []
        async with self._lock:
            for video in req.video_ids:
                ulid = video.root.root
                internal = self.ids.get(ulid)
                matches = (
                    None
                    if internal is None
                    else await asyncio.to_thread(self.matcher.query_indexed, internal, thr)
                )
                if matches is None:
                    missing.append(video)
                else:
                    results.append(
                        Result(video_id=video, candidates=[self._candidate(m) for m in matches])
                    )
        return MatcherRecheckResponseV1(
            thresholds=_match_thresholds(thr), results=results, missing=missing
        )

    async def on_resolve(self, incoming: Incoming[DuplicateResolveV1], delivery: Delivery) -> None:
        cmd = incoming.payload
        async with self._lock:
            new = self.ids.get(cmd.video_id.root.root)
            if cmd.action is DuplicateResolution.not_duplicate:
                existing = self.ids.get(cmd.existing_video_id.root.root)
                if new is not None and existing is not None:
                    self.matcher.add_exception(new, existing)
                else:
                    logger.warning("resolve for unknown video, exception skipped")
            elif cmd.action is DuplicateResolution.discard and new is not None:
                self.matcher.remove(new)
            # `replace` goes via `sort.completed` (replaced_video_id); `defer` changes nothing.

    async def on_sort_completed(
        self, incoming: Incoming[SortCompletedV1], delivery: Delivery
    ) -> None:
        replaced = incoming.payload.replaced_video_id
        if replaced is None:
            return
        async with self._lock:
            self._remove(replaced.root.root)

    async def on_trash_added(self, incoming: Incoming[TrashAddedV1], delivery: Delivery) -> None:
        ev = incoming.payload
        if ev.kind is not TrashKind.discarded_duplicate or ev.video_id is None:
            return
        async with self._lock:
            self._remove(ev.video_id.root.root)

    async def save_snapshot(self, state_dir: Path, *, force: bool = False) -> bool:
        """Writes a snapshot if the index changed since the last one; returns whether it wrote."""
        async with self._lock:
            if not force and self.matcher.revision == self._saved_revision:
                return False
            revision = self.matcher.revision
            # Under the lock so index and id map are consistent; the I/O runs off the loop.
            await asyncio.to_thread(snapshot.save, state_dir, self.matcher, self.ids)
            self._saved_revision = revision
        return True

    def _remove(self, video_id: str) -> None:
        internal = self.ids.get(video_id)
        if internal is not None:
            self.matcher.remove(internal)


DEFAULT_SNAPSHOT_INTERVAL_S = 300.0
DEGRADED_REBUILD = "index is being built from the catalog"


def snapshot_interval_s(env: Mapping[str, str]) -> float:
    try:
        v = float(env.get("VP_MATCHER_SNAPSHOT_INTERVAL_S") or DEFAULT_SNAPSHOT_INTERVAL_S)
    except ValueError:
        return DEFAULT_SNAPSHOT_INTERVAL_S
    return v if v > 0 else DEFAULT_SNAPSHOT_INTERVAL_S


def matcher_index_spec(env: Mapping[str, str]) -> IndexSpec:
    """Index type from `VP_MATCHER_INDEX` (default `multihash:16x16`); invalid values are fatal.

    The type is bound to the snapshot: changing it means a rebuild at the next start.
    """
    raw = (env.get("VP_MATCHER_INDEX") or "").strip()
    if not raw:
        return IndexSpec.default()
    try:
        return IndexSpec.parse(raw)
    except ValueError as exc:
        raise ValueError(f"VP_MATCHER_INDEX: {exc}") from exc


async def _snapshot_loop(
    service: MatcherService, state_dir: Path, interval_s: float, stop: asyncio.Event
) -> None:
    while True:
        with contextlib.suppress(TimeoutError):
            await asyncio.wait_for(stop.wait(), interval_s)
        if stop.is_set():
            return
        try:
            await service.save_snapshot(state_dir)
        except Exception:
            logger.exception("periodic snapshot failed")


async def run_matcher(
    rt: ServiceRuntime,
    *,
    state_dir: Path | None = None,
    env: Mapping[str, str] | None = None,
) -> None:
    """Runs the matcher role until `rt.stop` is set.

    Start: load snapshot -> reconcile with the catalog (`degraded`) -> consumers. On shutdown a
    final snapshot is written after the consumers have stopped.
    """
    env = os.environ if env is None else env
    state_dir = state_dir or Path(env.get("VP_STATE_DIR") or DEFAULT_STATE_DIR)
    hs_watch = await ConfigWatch.start(rt.js)
    an_watch = await ConfigWatch.start(rt.js, key="analyzer", model=AnalyzerConfig)
    spec = matcher_index_spec(env)
    service = MatcherService(
        rt.publisher,
        lambda: thresholds(hs_watch.current().value, an_watch.current().value),
        matcher=Matcher(spec),
    )
    saver: asyncio.Task[None] | None = None
    ready = False
    try:
        rt.state.set_degraded(DEGRADED_REBUILD)
        loaded = await asyncio.to_thread(snapshot.load, state_dir, spec)
        if loaded is not None:
            service.matcher, service.ids = loaded
            service._saved_revision = loaded[0].revision
            logger.info("snapshot loaded", extra={"index_size": len(loaded[0]), "index": str(spec)})
        stats = await rebuild.reconcile(service.matcher, service.ids, rt.nc, rt.stop)
        if stats is None:  # stopped while waiting for the catalog
            return
        ready = True
        rt.state.set_degraded(None)
        saver = asyncio.create_task(
            _snapshot_loop(service, state_dir, snapshot_interval_s(env), rt.stop),
            name="matcher-snapshot",
        )
        await asyncio.gather(
            _consume(rt, "vp.video.hashed", VideoHashedV1, service.on_hashed),
            _consume(rt, "vp.duplicate.resolve", DuplicateResolveV1, service.on_resolve),
            _consume(rt, "vp.sort.completed", SortCompletedV1, service.on_sort_completed),
            _consume(rt, "vp.trash.added", TrashAddedV1, service.on_trash_added),
            # Only once the index is ready; before that the catalog answers 503.
            serve(
                rt.nc,
                "vp.matcher.recheck",
                MatcherRecheckRequestV1,
                service.on_recheck,
                queue="matcher",
                stop=rt.stop,
            ),
        )
    finally:
        if saver is not None:
            rt.stop.set()
            await saver
        if ready:
            try:
                await service.save_snapshot(state_dir)
            except Exception:
                logger.exception("final snapshot failed")
        await hs_watch.stop()
        await an_watch.stop()


async def _consume(
    rt: ServiceRuntime, subject: str, model: type, handler: Callable[..., object]
) -> None:
    spec = ConsumerSpec.durable("matcher", subject)
    sub = await ensure_consumer(rt.js, spec)
    await run_consumer_gated(
        sub,
        model,
        handler,  # type: ignore[arg-type]
        MemoryProcessedStore(),
        rt.stop,
        rt.state,
        ack_wait=spec.ack_wait,
        max_deliver=spec.max_deliver,
        backoff=spec.backoff,
    )
