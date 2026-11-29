"""Mapping between event video IDs (ULID) and the matcher's internal integer IDs.

The FAISS-based `Matcher` works with `int` IDs; events carry ULIDs (design doc 4.2). The map is
serialisable so the snapshot (#143) can store it next to the index.
"""

from __future__ import annotations


class IdMap:
    """Stable bidirectional ULID <-> int mapping; integers start at 1 and are never reused."""

    def __init__(self) -> None:
        self._to_int: dict[str, int] = {}
        self._to_ulid: dict[int, str] = {}
        self._next = 1

    def __len__(self) -> int:
        return len(self._to_int)

    def intern(self, ulid: str) -> int:
        """Returns the internal ID of `ulid`, assigning a new one on first sight."""
        existing = self._to_int.get(ulid)
        if existing is not None:
            return existing
        internal = self._next
        self._next += 1
        self._to_int[ulid] = internal
        self._to_ulid[internal] = ulid
        return internal

    def get(self, ulid: str) -> int | None:
        return self._to_int.get(ulid)

    def ulid(self, internal: int) -> str:
        """Raises `KeyError` for an unknown internal ID."""
        return self._to_ulid[internal]

    def to_dict(self) -> dict[str, object]:
        return {"next": self._next, "ids": dict(self._to_int)}

    @classmethod
    def from_dict(cls, data: dict[str, object]) -> IdMap:
        ids = data["ids"]
        if not isinstance(ids, dict):
            raise ValueError("invalid IdMap data")
        m = cls()
        for ulid, internal in ids.items():
            m._to_int[str(ulid)] = int(internal)
            m._to_ulid[int(internal)] = str(ulid)
        nxt = data.get("next")
        m._next = max(int(nxt) if isinstance(nxt, int) else 1, max(m._to_ulid, default=0) + 1)
        return m
