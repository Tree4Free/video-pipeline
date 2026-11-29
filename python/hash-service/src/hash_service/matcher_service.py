"""Role `matcher`: `vp.video.hashed` -> index query -> `vp.match.completed` (design doc 5.4/5.8).

All handlers run under one `asyncio.Lock`, so messages are processed strictly one after another,
also across the four consumers. The index lives in memory only; snapshot and rebuild from the
catalog are #143 (until then the index starts empty after every restart).

Design decisions:

* **Ack of partial chunks:** parts are acknowledged right after they were collected. If the
  process restarts in between, the collected parts are lost; the rebuild from the catalog (#143)
  restores the index and the video is requested again.
* **Idempotence:** a second complete `video.hashed` for an indexed video (same SHA-256 and frame
  count) is queried again without the video itself and `match.completed` is sent again; the
  analyzer is idempotent from stage `Deciding` on (#24).
* **`video.rejected` after hashing does not remove the video from the index.** A retry of the
  same file stays recognisable as a duplicate.
"""

from __future__ import annotations

import asyncio
import logging
from collections.abc import Callable
from dataclasses import dataclass, replace

from hash_service.chunks import ChunkAssembler
from hash_service.idmap import IdMap
from hash_service.matcher import Match, Matcher, Thresholds
from hash_service.models import (
    AnalyzerConfig,
    DuplicateResolution,
    DuplicateResolveV1,
    HashServiceConfig,
    MatchCandidate,
    MatchCompletedV1,
    MatchThresholds,
    SortCompletedV1,
    TrashAddedV1,
    TrashKind,
    VideoHashedV1,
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
                thresholds=MatchThresholds(
                    candidate_min_hits=thr.candidate_min_hits,
                    distance_tolerance=thr.distance_tolerance,
                    match_percent_duplicate=thr.match_percent_duplicate,
                    match_percent_partial=thr.match_percent_partial,
                    quality_tolerance=thr.quality_tolerance,
                ),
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

    def _remove(self, video_id: str) -> None:
        internal = self.ids.get(video_id)
        if internal is not None:
            self.matcher.remove(internal)


async def run_matcher(rt: ServiceRuntime) -> None:
    """Runs the matcher role until `rt.stop` is set."""
    hs_watch = await ConfigWatch.start(rt.js)
    an_watch = await ConfigWatch.start(rt.js, key="analyzer", model=AnalyzerConfig)
    service = MatcherService(
        rt.publisher, lambda: thresholds(hs_watch.current().value, an_watch.current().value)
    )
    try:
        await asyncio.gather(
            _consume(rt, "vp.video.hashed", VideoHashedV1, service.on_hashed),
            _consume(rt, "vp.duplicate.resolve", DuplicateResolveV1, service.on_resolve),
            _consume(rt, "vp.sort.completed", SortCompletedV1, service.on_sort_completed),
            _consume(rt, "vp.trash.added", TrashAddedV1, service.on_trash_added),
        )
    finally:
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
