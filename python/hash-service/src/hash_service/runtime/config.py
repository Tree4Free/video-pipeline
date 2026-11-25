"""Konfiguration aus dem KV-Bucket `vp-config`, Schlüssel `hash-service` (Design-Doc 4.5)."""

from __future__ import annotations

import asyncio
import contextlib
import json
import logging
from collections.abc import AsyncIterator
from dataclasses import dataclass

from nats.js.client import JetStreamContext
from pydantic import ValidationError

from hash_service.models import HashServiceConfig

logger = logging.getLogger(__name__)


class ConfigError(Exception):
    pass


def parse_config(raw: bytes | None) -> HashServiceConfig:
    """`None` → Schema-Defaults; ungültig → `ConfigError`. Teilwerte erben die Defaults."""
    if raw is None:
        return HashServiceConfig()
    try:
        return HashServiceConfig.model_validate(json.loads(raw))
    except (ValueError, ValidationError) as e:
        raise ConfigError(str(e)) from e


@dataclass(frozen=True)
class ConfigSnapshot:
    value: HashServiceConfig
    revision: int | None  # None = Defaults


class ConfigWatch:
    KEY = "hash-service"
    BUCKET = "vp-config"

    def __init__(self, js: JetStreamContext, retry_interval: float) -> None:
        self._js = js
        self._retry = retry_interval
        self._snapshot = ConfigSnapshot(HashServiceConfig(), None)
        self._subscribers: list[asyncio.Queue[ConfigSnapshot]] = []
        self._task: asyncio.Task[None] | None = None

    @classmethod
    async def start(cls, js: JetStreamContext, *, retry_interval: float = 30.0) -> ConfigWatch:
        watch = cls(js, retry_interval)
        watch._task = asyncio.create_task(watch._run())
        # Anfangszustand kurz abwarten, damit `current()` nach `start` meist schon stimmt.
        await asyncio.sleep(0)
        return watch

    def current(self) -> ConfigSnapshot:
        """Jobs merken sich den Snapshot beim Start (Design-Doc 4.5)."""
        return self._snapshot

    async def subscribe(self) -> AsyncIterator[ConfigSnapshot]:
        queue: asyncio.Queue[ConfigSnapshot] = asyncio.Queue()
        self._subscribers.append(queue)
        try:
            while True:
                yield await queue.get()
        finally:
            self._subscribers.remove(queue)

    async def stop(self) -> None:
        if self._task:
            self._task.cancel()
            with contextlib.suppress(asyncio.CancelledError):
                await self._task

    def _set(self, snap: ConfigSnapshot) -> None:
        self._snapshot = snap
        for q in self._subscribers:
            q.put_nowait(snap)

    def _apply(self, raw: bytes | None, revision: int | None, deleted: bool) -> None:
        if deleted or raw is None:
            logger.warning("config key removed, using defaults", extra={"key": self.KEY})
            self._set(ConfigSnapshot(HashServiceConfig(), None))
            return
        try:
            value = parse_config(raw)
        except ConfigError as e:
            logger.error(
                "invalid config rejected, keeping previous",
                extra={"key": self.KEY, "revision": revision, "error": str(e)},
            )
            return
        logger.info("config updated", extra={"key": self.KEY, "revision": revision})
        self._set(ConfigSnapshot(value, revision))

    async def _run(self) -> None:
        while True:
            try:
                kv = await self._js.key_value(self.BUCKET)
                watcher = await kv.watch(self.KEY, include_history=False, ignore_deletes=False)
                async for entry in watcher:
                    if entry is None:  # Ende des Initialzustands
                        continue
                    deleted = entry.operation in ("DEL", "PURGE")
                    self._apply(entry.value, entry.revision, deleted)
            except asyncio.CancelledError:
                raise
            except Exception as e:  # noqa: BLE001
                logger.warning("KV bucket not available, using defaults", extra={"error": str(e)})
            await asyncio.sleep(self._retry)
