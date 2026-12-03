"""Konfiguration aus dem KV-Bucket `vp-config`, Schlüssel `hash-service` (Design-Doc 4.5)."""

from __future__ import annotations

import asyncio
import contextlib
import json
import logging
from collections.abc import AsyncIterator
from dataclasses import dataclass
from typing import Any

from nats.js.client import JetStreamContext
from nats.js.errors import (
    BucketNotFoundError,
    KeyDeletedError,
    KeyNotFoundError,
    NotFoundError,
)
from pydantic import BaseModel, ValidationError

from hash_service.models import HashServiceConfig

logger = logging.getLogger(__name__)


class ConfigError(Exception):
    pass


def parse_config[M: BaseModel](raw: bytes | None, model: type[M] = HashServiceConfig) -> M:  # type: ignore[assignment]
    """`None` → Schema-Defaults; ungültig → `ConfigError`. Teilwerte erben die Defaults."""
    if raw is None:
        return model()
    try:
        return model.model_validate(json.loads(raw))
    except (ValueError, ValidationError) as e:
        raise ConfigError(str(e)) from e


@dataclass(frozen=True)
class ConfigSnapshot[M: BaseModel]:
    value: M
    revision: int | None  # None = Defaults


class ConfigWatch[M: BaseModel]:
    """Watches one key of `vp-config`; `key`/`model` default to the `hash-service` config."""

    KEY = "hash-service"
    BUCKET = "vp-config"

    def __init__(
        self,
        js: JetStreamContext,
        retry_interval: float,
        key: str = KEY,
        model: type[M] = HashServiceConfig,  # type: ignore[assignment]
    ) -> None:
        self._js = js
        self._retry = retry_interval
        self.key = key
        self._model = model
        self._snapshot: ConfigSnapshot[M] = ConfigSnapshot(model(), None)
        self._subscribers: list[asyncio.Queue[ConfigSnapshot[M]]] = []
        self._task: asyncio.Task[None] | None = None
        self._seen_revision: int | None = None  # last revision seen, valid or not

    @classmethod
    async def start(
        cls,
        js: JetStreamContext,
        *,
        retry_interval: float = 30.0,
        key: str = KEY,
        model: type[M] = HashServiceConfig,  # type: ignore[assignment]
    ) -> ConfigWatch[M]:
        watch = cls(js, retry_interval, key, model)
        watch._task = asyncio.create_task(watch._run())
        # Anfangszustand kurz abwarten, damit `current()` nach `start` meist schon stimmt.
        await asyncio.sleep(0)
        return watch

    def current(self) -> ConfigSnapshot[M]:
        """Jobs merken sich den Snapshot beim Start (Design-Doc 4.5)."""
        return self._snapshot

    async def subscribe(self) -> AsyncIterator[ConfigSnapshot[M]]:
        queue: asyncio.Queue[ConfigSnapshot[M]] = asyncio.Queue()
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

    def _set(self, snap: ConfigSnapshot[M]) -> None:
        self._snapshot = snap
        for q in self._subscribers:
            q.put_nowait(snap)

    def _apply(self, raw: bytes | None, revision: int | None, deleted: bool) -> None:
        if deleted or raw is None:
            logger.warning("config key removed, using defaults", extra={"key": self.key})
            self._seen_revision = None
            self._set(ConfigSnapshot(self._model(), None))
            return
        self._seen_revision = revision
        try:
            value = parse_config(raw, self._model)
        except ConfigError as e:
            logger.error(
                "invalid config rejected, keeping previous",
                extra={"key": self.key, "revision": revision, "error": str(e)},
            )
            return
        logger.info("config updated", extra={"key": self.key, "revision": revision})
        self._set(ConfigSnapshot(value, revision))

    async def _run(self) -> None:
        while True:
            try:
                kv = await self._js.key_value(self.BUCKET)
                watcher = await kv.watch(self.key, include_history=False, ignore_deletes=False)
                try:
                    await self._consume(kv, watcher)
                finally:
                    # Never leave an orphaned ordered consumer behind (also on cancel).
                    with contextlib.suppress(Exception):
                        await watcher.stop()
            except asyncio.CancelledError:
                raise
            except Exception as e:  # noqa: BLE001
                self._on_error(e)
            await asyncio.sleep(self._retry)

    async def _consume(self, kv: Any, watcher: Any) -> None:
        """Apply watcher updates; returns when the watcher looks stalled (caller recreates it).

        The nats-py ordered consumer can silently stall after a server outage, so an idle
        period of `retry_interval` triggers a reconcile against the KV itself.
        """
        while True:
            try:
                entry = await watcher.updates(timeout=self._retry)
            except TimeoutError:
                if await self._reconcile(kv):
                    continue
                return
            if entry is None:  # end of initial state
                continue
            deleted = entry.operation in ("DEL", "PURGE")
            self._apply(entry.value, entry.revision, deleted)

    async def _reconcile(self, kv: Any) -> bool:
        """True if the watcher is in sync; False if it missed something or the KV failed."""
        try:
            entry = await kv.get(self.key)
        except (KeyNotFoundError, KeyDeletedError):
            if self._snapshot.revision is None:
                return True
            logger.warning("config watcher missed a delete, resyncing", extra={"key": self.key})
            self._apply(None, None, True)
            return False
        except asyncio.CancelledError:
            raise
        except Exception as e:  # noqa: BLE001
            self._on_error(e)
            return False
        if entry.revision == self._seen_revision:
            return True
        logger.warning(
            "config watcher missed an update, resyncing",
            extra={"key": self.key, "revision": entry.revision},
        )
        self._apply(entry.value, entry.revision, False)
        return False

    def _on_error(self, e: Exception) -> None:
        """Defaults only while nothing was loaded and the bucket is verifiably missing."""
        missing = isinstance(e, BucketNotFoundError | NotFoundError)
        loaded = self._snapshot.revision is not None
        extra = {"bucket": self.BUCKET, "key": self.key, "error": str(e) or type(e).__name__}
        if missing and not loaded:
            logger.warning("KV bucket missing, using defaults", extra=extra)
            self._set(ConfigSnapshot(self._model(), None))
        elif missing:
            logger.warning("KV bucket missing, keeping last config", extra=extra)
        else:
            logger.warning("KV temporarily unavailable, keeping current config", extra=extra)
