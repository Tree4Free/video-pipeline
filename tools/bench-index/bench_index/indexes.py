"""The index types under test, all through the real `hash_service.matcher.Matcher`.

A type is an `IndexSpec` string (`multihash:16x16`, `hash:20`, `multihash:8x24`, ...); the
aliases `multihash` and `hash` stand for the two defaults. The matcher is used as in operation
(`add_arrays`, `query`, snapshot v2), so build, load and query measure the real code.

`candidates` is the candidate stage of the two-stage search: video IDs that were hit by at least
`candidate_min_hits` of the sampled query frames.
"""

from __future__ import annotations

import time
from dataclasses import dataclass
from pathlib import Path

import numpy as np
from hash_service import snapshot
from hash_service.idmap import IdMap
from hash_service.index import IndexSpec
from hash_service.matcher import Matcher, Thresholds, sample_indices


@dataclass(slots=True)
class _Frame:
    """Duck-typed `FrameHash`; only for `Matcher.query`, which has no array path."""

    hash: bytes
    quality: int
    frame_number: int = 0
    timestamp_s: float = 0.0


def sample_codes(
    codes: np.ndarray, qualities: np.ndarray, t: Thresholds, fixed: bool = False
) -> np.ndarray:
    """Quality filter and the candidate sample, exactly as the matcher draws it.

    `fixed=True` is the pre-#75 behaviour (always `t.sample_size` frames); benchmark only, as a
    baseline for the comparison.
    """
    usable = codes[qualities >= t.quality_tolerance]
    k = len(usable) if len(usable) <= t.sample_size else t.sample_size
    idx = np.unique(np.linspace(0, max(len(usable) - 1, 0), k).round().astype(int))
    return usable[idx if fixed else sample_indices(len(usable), t.sample_size)]


class MatcherIndex:
    """The matcher with a given index type behind the benchmark interface."""

    def __init__(
        self, spec: IndexSpec, matcher: Matcher | None = None, ids: IdMap | None = None
    ) -> None:
        self.spec = spec
        self.matcher = matcher or Matcher(spec)
        self.ids = ids or IdMap()
        self.add_seconds = 0.0

    def add_video(self, video_id: int, codes: np.ndarray, qualities: np.ndarray) -> None:
        start = time.perf_counter()
        self.matcher.add_arrays(
            self.ids.intern(f"v{video_id}"), codes, qualities, f"{video_id:064x}"
        )
        self.add_seconds += time.perf_counter() - start

    def candidates(
        self, codes: np.ndarray, qualities: np.ndarray, t: Thresholds, fixed_sample: bool = False
    ) -> set[int]:
        sample = sample_codes(codes, qualities, t, fixed_sample)
        if len(sample) == 0:
            return set()
        hits = self.matcher._candidate_hits(sample, t.distance_tolerance)  # noqa: SLF001
        needed = min(t.candidate_min_hits, len(sample))
        return {int(self.ids.ulid(v)[1:]) for v, n in hits.items() if n >= needed}

    def full_query(self, codes: np.ndarray, qualities: np.ndarray, t: Thresholds) -> set[int]:
        """Candidate stage plus the exact vPDQ comparison (the real matcher query)."""
        frames = [_Frame(c.tobytes(), int(q)) for c, q in zip(codes, qualities, strict=True)]
        matches = self.matcher.query(frames, "f" * 64, t)
        return {int(self.ids.ulid(m.existing_id)[1:]) for m in matches}

    def save(self, directory: Path) -> None:
        snapshot.save(directory, self.matcher, self.ids)

    @classmethod
    def load(cls, directory: Path, spec: IndexSpec) -> MatcherIndex:
        state = snapshot.load(directory, spec)
        if state is None:
            raise RuntimeError(f"snapshot in {directory} is unusable")
        return cls(spec, *state)


ALIASES = {"multihash": "multihash:16x16", "hash": "hash:20"}


def resolve(token: str) -> IndexSpec:
    """`multihash`, `hash` or any spec string; `ValueError` if invalid."""
    return IndexSpec.parse(ALIASES.get(token, token))
