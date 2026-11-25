"""Merker für verarbeitete Event-IDs (Zustellung „mindestens einmal“)."""

from __future__ import annotations

from collections import OrderedDict
from typing import Protocol


class ProcessedStore(Protocol):
    """Handler bleiben trotzdem idempotent (CLAUDE.md); der Store spart nur Arbeit."""

    async def is_processed(self, event_id: str) -> bool: ...

    async def mark_processed(self, event_id: str) -> None: ...


class MemoryProcessedStore:
    def __init__(self, capacity: int = 100_000) -> None:
        self._capacity = capacity
        self._ids: OrderedDict[str, None] = OrderedDict()

    async def is_processed(self, event_id: str) -> bool:
        if event_id in self._ids:
            self._ids.move_to_end(event_id)
            return True
        return False

    async def mark_processed(self, event_id: str) -> None:
        self._ids[event_id] = None
        self._ids.move_to_end(event_id)
        while len(self._ids) > self._capacity:
            self._ids.popitem(last=False)
