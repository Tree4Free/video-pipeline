"""The two index types under test behind one interface.

* `multihash`: the real `hash_service.matcher.Matcher` (`IndexBinaryMultiHash`).
* `hash`: `faiss.IndexBinaryHash` directly with its own ID array (second variant of design doc 5.4).

Both answer the candidate stage of the two-stage search (`candidates`): video IDs that were hit by
at least `candidate_min_hits` of the sampled query frames.
"""

from __future__ import annotations

import json
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Protocol

import faiss
import numpy as np
from hash_service import snapshot
from hash_service.idmap import IdMap
from hash_service.matcher import HASH_BITS, Matcher, Thresholds


class Index(Protocol):
    def add_video(self, video_id: int, codes: np.ndarray, qualities: np.ndarray) -> None: ...

    def candidates(self, codes: np.ndarray, qualities: np.ndarray, t: Thresholds) -> set[int]: ...

    def save(self, directory: Path) -> None: ...

    @classmethod
    def load(cls, directory: Path) -> Index: ...


@dataclass(slots=True)
class _Frame:
    """Duck-typed `FrameHash`; `Matcher.add` has no bulk path (see README)."""

    hash: bytes
    quality: int
    frame_number: int = 0
    timestamp_s: float = 0.0


def sample_codes(codes: np.ndarray, qualities: np.ndarray, t: Thresholds) -> np.ndarray:
    """Quality filter and an even sample of at most `t.sample_size` frames, like the matcher."""
    usable = codes[qualities >= t.quality_tolerance]
    if len(usable) <= t.sample_size:
        return usable
    return usable[np.unique(np.linspace(0, len(usable) - 1, t.sample_size).round().astype(int))]


class MultiHashIndex:
    name = "multihash"

    def __init__(self, matcher: Matcher | None = None, ids: IdMap | None = None) -> None:
        self.matcher = matcher or Matcher()
        self.ids = ids or IdMap()
        self.add_seconds = 0.0

    def add_video(self, video_id: int, codes: np.ndarray, qualities: np.ndarray) -> None:
        # Building the frame objects is not part of the matcher; only `add` is timed.
        frames = [_Frame(c.tobytes(), int(q)) for c, q in zip(codes, qualities, strict=True)]
        start = time.perf_counter()
        self.matcher.add(self.ids.intern(f"v{video_id}"), frames, f"{video_id:064x}")
        self.add_seconds += time.perf_counter() - start

    def candidates(self, codes: np.ndarray, qualities: np.ndarray, t: Thresholds) -> set[int]:
        sample = sample_codes(codes, qualities, t)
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
    def load(cls, directory: Path) -> MultiHashIndex:
        state = snapshot.load(directory)
        if state is None:
            raise RuntimeError(f"snapshot in {directory} is unusable")
        return cls(*state)


class HashIndex:
    name = "hash"

    def __init__(self, capacity: int = 0, bits: int = 20) -> None:
        self.bits = bits
        self.index = faiss.IndexBinaryHash(HASH_BITS, bits)
        self.labels = np.full(capacity, -1, dtype=np.int32)
        self.size = 0

    def add_video(self, video_id: int, codes: np.ndarray, qualities: np.ndarray) -> None:
        n = len(codes)
        if self.size + n > len(self.labels):
            grown = np.full(max(self.size + n, 2 * len(self.labels)), -1, dtype=np.int32)
            grown[: self.size] = self.labels[: self.size]
            self.labels = grown
        self.index.add(codes)
        self.labels[self.size : self.size + n] = video_id
        self.size += n

    def candidates(self, codes: np.ndarray, qualities: np.ndarray, t: Thresholds) -> set[int]:
        sample = sample_codes(codes, qualities, t)
        if len(sample) == 0:
            return set()
        lims, _, ids = self.index.range_search(sample, t.distance_tolerance + 1)
        lims = lims.astype(np.int64)
        hits: dict[int, int] = {}
        for i in range(len(sample)):
            for video in np.unique(self.labels[ids[lims[i] : lims[i + 1]]]).tolist():
                hits[video] = hits.get(video, 0) + 1
        needed = min(t.candidate_min_hits, len(sample))
        return {v for v, n in hits.items() if n >= needed}

    def save(self, directory: Path) -> None:
        directory.mkdir(parents=True, exist_ok=True)
        faiss.write_index_binary(self.index, str(directory / "hash.index"))
        np.save(directory / "labels.npy", self.labels[: self.size])
        (directory / "meta.json").write_text(json.dumps({"bits": self.bits}))

    @classmethod
    def load(cls, directory: Path) -> HashIndex:
        meta = json.loads((directory / "meta.json").read_text())
        obj = cls(0, meta["bits"])
        obj.index = faiss.read_index_binary(str(directory / "hash.index"))
        obj.labels = np.load(directory / "labels.npy")
        obj.size = len(obj.labels)
        return obj


TYPES: dict[str, type] = {"multihash": MultiHashIndex, "hash": HashIndex}
