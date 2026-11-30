"""Laufzeitzustand eines Service-Prozesses (Quelle für Heartbeat und Pause/Resume)."""

from __future__ import annotations

import asyncio
from collections.abc import Iterator
from contextlib import contextmanager

from hash_service.models import Capabilities, Status


class ServiceState:
    """Statuspriorität: `stopping` > `starting` > `paused` > `degraded` > `running`.

    Wie in Rust (`crates/common/src/heartbeat.rs`). `starting` umfasst nur die
    Laufzeit-Initialisierung bis `set_running()`; Dienste mit langer Anlaufphase (Matcher)
    melden danach `degraded` mit Grund.

    Pause gilt nur zur Laufzeit (kein Persistieren über Neustarts).
    """

    def __init__(self) -> None:
        self.degraded: str | None = None
        self.stopping: bool = False
        self.starting: bool = True
        self.active_jobs: int = 0
        self.capabilities: Capabilities | None = None
        self._paused = False
        self.running_event = asyncio.Event()
        self.running_event.set()
        self.changed = asyncio.Event()

    @property
    def paused(self) -> bool:
        return self._paused

    @property
    def status(self) -> Status:
        if self.stopping:
            return Status.stopping
        if self.starting:
            return Status.starting
        if self._paused:
            return Status.paused
        if self.degraded is not None:
            return Status.degraded
        return Status.running

    def set_paused(self, paused: bool) -> None:
        self._paused = paused
        if paused:
            self.running_event.clear()
        else:
            self.running_event.set()
        self.changed.set()

    def set_degraded(self, reason: str | None) -> None:
        if reason != self.degraded:
            self.degraded = reason
            self.changed.set()

    def set_running(self) -> None:
        """Beendet die Startphase."""
        self.starting = False
        self.changed.set()

    def set_stopping(self) -> None:
        self.stopping = True
        self.changed.set()

    @contextmanager
    def job(self) -> Iterator[None]:
        """Zählt einen laufenden Job (`active_jobs` im Heartbeat)."""
        self.active_jobs += 1
        try:
            yield
        finally:
            self.active_jobs -= 1
