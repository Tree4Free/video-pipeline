"""Collects the parts of a chunked `vp.video.hashed` per video (design doc 5.3/5.4)."""

from __future__ import annotations

import logging
import time
from collections.abc import Callable
from dataclasses import dataclass, field

from hash_service.models import FrameHash, VideoHashedV1

logger = logging.getLogger(__name__)

DEFAULT_TTL_S = 3600.0


@dataclass
class _Pending:
    sha256: str
    count: int
    created: float
    parts: dict[int, list[FrameHash]] = field(default_factory=dict)


class ChunkAssembler:
    """Returns the complete frame list once all parts of a video have arrived.

    * Parts may arrive in any order; duplicate parts are ignored.
    * A part with a different `sha256` or `count` than the collected ones means the worker
      hashed again (#25): the collection restarts with the new part.
    * Incomplete collections expire after `ttl_s`.
    """

    def __init__(
        self, ttl_s: float = DEFAULT_TTL_S, clock: Callable[[], float] = time.monotonic
    ) -> None:
        self._ttl = ttl_s
        self._clock = clock
        self._pending: dict[str, _Pending] = {}

    def __len__(self) -> int:
        return len(self._pending)

    def add(self, ev: VideoHashedV1) -> list[FrameHash] | None:
        now = self._clock()
        self._expire(now)
        if ev.chunk is None or ev.chunk.count == 1:
            self._pending.pop(ev.video_id.root.root, None)
            return list(ev.frames)
        video_id = ev.video_id.root.root
        sha256 = ev.sha256.root
        index, count = ev.chunk.index, ev.chunk.count
        if index >= count:
            logger.warning("chunk index out of range, ignored", extra={"video_id": video_id})
            return None
        pending = self._pending.get(video_id)
        if pending is not None and (pending.sha256 != sha256 or pending.count != count):
            logger.info(
                "video re-hashed, restarting chunk collection", extra={"video_id": video_id}
            )
            pending = None
        if pending is None:
            pending = self._pending[video_id] = _Pending(sha256, count, now)
        if index in pending.parts:
            return None
        pending.parts[index] = list(ev.frames)
        if len(pending.parts) < count:
            return None
        del self._pending[video_id]
        return [f for i in range(count) for f in pending.parts[i]]

    def _expire(self, now: float) -> None:
        for video_id in [v for v, p in self._pending.items() if now - p.created > self._ttl]:
            logger.warning("incomplete chunk collection expired", extra={"video_id": video_id})
            del self._pending[video_id]
