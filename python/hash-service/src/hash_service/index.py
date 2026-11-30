"""Interchangeable candidate indexes for the matcher (design doc 5.4).

Two FAISS binary index types answer the candidate stage (range search with a Hamming radius):

* ``multihash:<nhash>x<bits>``: ``IndexBinaryMultiHash``; a frame is found if at least one of
  ``nhash`` sub-hashes of ``bits`` bits matches exactly. Default ``multihash:16x16``.
* ``hash:<bits>``: ``IndexBinaryHash``; a frame is found if its first ``bits`` bits match exactly.
  Much smaller in RAM, but recall depends on the data and has to be measured (#28, #29).

The matcher stays independent of the type: it only uses :class:`CandidateIndex`. The index type is
an operational choice bound to the snapshot (``VP_MATCHER_INDEX``), not a runtime setting.
"""

from __future__ import annotations

import re
from collections.abc import Mapping
from dataclasses import dataclass
from typing import Literal, Protocol

import faiss
import numpy as np

HASH_BITS = 256
HASH_BYTES = HASH_BITS // 8

IndexKind = Literal["multihash", "hash"]

_MULTIHASH_RE = re.compile(r"multihash:(\d+)x(\d+)")
_HASH_RE = re.compile(r"hash:(\d+)")


@dataclass(frozen=True, slots=True)
class IndexSpec:
    """Index type and its parameters; ``str(spec)`` round-trips through :meth:`parse`."""

    kind: IndexKind = "multihash"
    nhash: int = 16
    bits_per_hash: int = 16
    bits: int = 20

    def __post_init__(self) -> None:
        if self.kind == "multihash":
            if self.nhash < 1 or self.bits_per_hash < 1:
                raise ValueError("nhash and bits_per_hash must be >= 1")
            if self.bits_per_hash > 32:
                raise ValueError("bits_per_hash must be <= 32")
            if self.nhash * self.bits_per_hash > HASH_BITS:
                raise ValueError("nhash * bits_per_hash must not exceed 256")
        elif self.kind == "hash":
            if not 1 <= self.bits <= 32:
                raise ValueError("bits must be in 1..32")
        else:
            raise ValueError(f"unknown index kind {self.kind!r}")

    @classmethod
    def default(cls) -> IndexSpec:
        return cls()

    @classmethod
    def parse(cls, text: str) -> IndexSpec:
        """Parses ``multihash:16x16`` or ``hash:20``; anything else raises ``ValueError``."""
        value = text.strip().lower()
        if m := _MULTIHASH_RE.fullmatch(value):
            return cls("multihash", nhash=int(m[1]), bits_per_hash=int(m[2]))
        if m := _HASH_RE.fullmatch(value):
            return cls("hash", bits=int(m[1]))
        raise ValueError(
            f"invalid index spec {text!r}; expected 'multihash:<n>x<bits>' or 'hash:<bits>'"
        )

    def __str__(self) -> str:
        if self.kind == "multihash":
            return f"multihash:{self.nhash}x{self.bits_per_hash}"
        return f"hash:{self.bits}"

    def to_dict(self) -> dict[str, object]:
        return {
            "kind": self.kind,
            "nhash": self.nhash,
            "bits_per_hash": self.bits_per_hash,
            "bits": self.bits,
        }

    @classmethod
    def from_dict(cls, data: Mapping[str, object]) -> IndexSpec:
        return cls(
            kind=data["kind"],  # type: ignore[arg-type]
            nhash=int(data["nhash"]),  # type: ignore[call-overload]
            bits_per_hash=int(data["bits_per_hash"]),  # type: ignore[call-overload]
            bits=int(data["bits"]),  # type: ignore[call-overload]
        )


class CandidateIndex(Protocol):
    """What the matcher needs from an index. Entries are numbered consecutively from 0."""

    kind: str
    ntotal: int

    def params(self) -> dict[str, object]: ...

    def add(self, codes: np.ndarray) -> None:
        """Appends ``uint8[n, 32]`` codes."""

    def range_search(self, sample: np.ndarray, radius: int) -> tuple[np.ndarray, np.ndarray]:
        """Returns ``(lims, ids)`` of all entries with Hamming distance < ``radius``."""

    def codes(self, start: int, count: int) -> np.ndarray:
        """Returns the codes of entries ``start .. start+count-1`` as a new array."""

    def memory_hint(self) -> int:
        """Rough RAM use in bytes (for logs only)."""


def _empty() -> np.ndarray:
    return np.empty((0, HASH_BYTES), dtype=np.uint8)


class MultiHashIndex:
    """Wrapper around ``faiss.IndexBinaryMultiHash``; the codes live in FAISS' own storage."""

    kind = "multihash"

    def __init__(self, nhash: int = 16, bits_per_hash: int = 16) -> None:
        self.nhash = nhash
        self.bits_per_hash = bits_per_hash
        self._index = faiss.IndexBinaryMultiHash(HASH_BITS, nhash, bits_per_hash)

    @property
    def ntotal(self) -> int:
        return int(self._index.ntotal)

    def params(self) -> dict[str, object]:
        return {"nhash": self.nhash, "bits_per_hash": self.bits_per_hash}

    def add(self, codes: np.ndarray) -> None:
        self._index.add(codes)

    def range_search(self, sample: np.ndarray, radius: int) -> tuple[np.ndarray, np.ndarray]:
        lims, _, ids = self._index.range_search(sample, radius)
        return lims, ids

    def codes(self, start: int, count: int) -> np.ndarray:
        if count == 0:
            return _empty()
        return faiss.downcast_IndexBinary(self._index.storage).reconstruct_n(start, count)

    def memory_hint(self) -> int:
        # storage codes + one 8-byte id per frame and sub-hash (hash tables, rough)
        return self.ntotal * (HASH_BYTES + self.nhash * 8)


class HashIndex:
    """Wrapper around ``faiss.IndexBinaryHash``, which has no flat storage; keeps its own codes."""

    kind = "hash"

    def __init__(self, bits: int = 20) -> None:
        self.bits = bits
        self._index = faiss.IndexBinaryHash(HASH_BITS, bits)
        self._codes = np.empty((1024, HASH_BYTES), dtype=np.uint8)
        self._size = 0

    @property
    def ntotal(self) -> int:
        return self._size

    def params(self) -> dict[str, object]:
        return {"bits": self.bits}

    def reserve(self, total: int) -> None:
        """Grows the code store to hold ``total`` entries without later reallocation."""
        if total > len(self._codes):
            grown = np.empty((total, HASH_BYTES), dtype=np.uint8)
            grown[: self._size] = self._codes[: self._size]
            self._codes = grown

    def add(self, codes: np.ndarray) -> None:
        needed = self._size + len(codes)
        if needed > len(self._codes):
            self.reserve(max(needed, 2 * len(self._codes)))
        self._index.add(codes)
        self._codes[self._size : needed] = codes
        self._size = needed

    def range_search(self, sample: np.ndarray, radius: int) -> tuple[np.ndarray, np.ndarray]:
        lims, _, ids = self._index.range_search(sample, radius)
        return lims, ids

    def codes(self, start: int, count: int) -> np.ndarray:
        return self._codes[start : start + count].copy() if count else _empty()

    def memory_hint(self) -> int:
        return self._size * (HASH_BYTES + 8)


def build(spec: IndexSpec) -> CandidateIndex:
    """Creates an empty index of the given type."""
    if spec.kind == "multihash":
        return MultiHashIndex(spec.nhash, spec.bits_per_hash)
    return HashIndex(spec.bits)
