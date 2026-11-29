"""Reconciles the matcher index with the catalog via `vp.catalog.hashes.export` (design doc 5.4).

Run on every start after the snapshot was loaded: videos missing in the index are added, videos
missing in the catalog are removed, exceptions are applied. Without a snapshot this is a full
rebuild.
"""

from __future__ import annotations

import asyncio
import logging
from dataclasses import dataclass

from nats.aio.client import Client

from hash_service.idmap import IdMap
from hash_service.matcher import Matcher
from hash_service.models import CatalogHashesExportRequestV1, CatalogHashesExportResponseV1
from hash_service.runtime.query import QueryError, request
from hash_service.types import FrameHash

logger = logging.getLogger(__name__)

SUBJECT = "vp.catalog.hashes.export"
MAX_FRAMES_PER_PAGE = 20000
BACKOFF_START_S = 1.0
BACKOFF_MAX_S = 30.0
COMPACT_RATIO = 0.25


@dataclass
class ReconcileStats:
    pages: int = 0
    added: int = 0
    unchanged: int = 0
    removed: int = 0
    exceptions: int = 0
    incomplete: int = 0


async def _page(
    nc: Client, cursor: str | None, stop: asyncio.Event, backoff_start: float, backoff_max: float
) -> CatalogHashesExportResponseV1 | None:
    """One page; retryable errors are retried with backoff. `None` if `stop` was set meanwhile."""
    delay = backoff_start
    while not stop.is_set():
        try:
            return await request(
                nc,
                SUBJECT,
                CatalogHashesExportRequestV1(cursor=cursor, max_frames=MAX_FRAMES_PER_PAGE),
                CatalogHashesExportResponseV1,
                timeout=60.0,
            )
        except QueryError as e:
            if not e.is_retryable:
                raise
            logger.warning(
                "hash export failed, retrying", extra={"error": str(e), "delay_s": delay}
            )
        try:
            await asyncio.wait_for(stop.wait(), delay)
        except TimeoutError:
            pass
        delay = min(delay * 2, backoff_max)
    return None


async def reconcile(
    matcher: Matcher,
    ids: IdMap,
    nc: Client,
    stop: asyncio.Event | None = None,
    *,
    backoff_start_s: float = BACKOFF_START_S,
    backoff_max_s: float = BACKOFF_MAX_S,
) -> ReconcileStats | None:
    """Brings `matcher`/`ids` in line with the catalog; `None` if aborted by `stop`.

    Non-retryable query errors (400/404) are raised as `QueryError`.
    """
    stop = stop if stop is not None else asyncio.Event()
    stats = ReconcileStats()
    seen: set[int] = set()
    pending: dict[str, tuple[str, list[FrameHash]]] = {}
    exceptions: list[tuple[str, str]] = []
    cursor: str | None = None
    while True:
        page = await _page(nc, cursor, stop, backoff_start_s, backoff_max_s)
        if page is None:
            return None
        stats.pages += 1
        for e in page.exceptions or []:
            exceptions.append((e.a.root.root, e.b.root.root))
        for v in page.videos:
            vid = v.video_id.root.root
            _, frames = pending.setdefault(vid, (v.sha256.root, []))
            frames.extend(
                FrameHash.from_hex(f.frame_number, f.timestamp_s, f.quality, f.pdq_hash)
                for f in v.frames
            )
            if v.complete:
                sha, frames = pending.pop(vid)
                internal = ids.intern(vid)
                seen.add(internal)
                if matcher.add(internal, frames, sha):
                    stats.added += 1
                else:
                    stats.unchanged += 1
            # Yield: a page can hold 20000 frames; keep heartbeats flowing.
            await asyncio.sleep(0)
        cursor = page.next_cursor
        if cursor is None:
            break
    stats.incomplete = len(pending)
    if pending:
        logger.warning("export ended with incomplete videos", extra={"count": len(pending)})
    for internal in matcher.video_ids():
        if internal not in seen:
            matcher.remove(internal)
            stats.removed += 1
    for a, b in exceptions:
        ia, ib = ids.get(a), ids.get(b)
        if ia is not None and ib is not None:
            matcher.add_exception(ia, ib)
            stats.exceptions += 1
    if matcher.tombstone_ratio > COMPACT_RATIO:
        matcher.compact()
    logger.info("index reconciled", extra=vars(stats) | {"index_size": len(matcher)})
    return stats
