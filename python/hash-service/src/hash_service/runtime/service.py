"""Gemeinsame Laufzeit für `hash-worker` und `matcher`: Verbindung, Heartbeat, Pause, Shutdown.

Optionale Umgebungsvariablen neben `VP_NATS_*`: `VP_EXIT_WITH_PARENT` (Shutdown, wenn der
Elternprozess endet) und `VP_STATUS_PIPE` (absoluter Pfad einer FIFO, in die jedes erfolgreich
veröffentlichte Event als JSON-Zeile gespiegelt wird, siehe `hash_service.runtime.status_pipe`).
"""

from __future__ import annotations

import asyncio
import contextlib
import logging
import os
import signal
import socket
from collections.abc import Mapping
from dataclasses import dataclass, field
from datetime import UTC, datetime
from typing import Literal

from nats.aio.client import Client
from nats.js.client import JetStreamContext

from hash_service import build_info
from hash_service.runtime.broadcast import subscribe_broadcast
from hash_service.runtime.connect import NatsSettings, connect
from hash_service.runtime.envelope import Source
from hash_service.runtime.heartbeat import (
    heartbeat_interval_from_env,
    heartbeat_loop,
    send_heartbeat,
)
from hash_service.runtime.logging import init_logging
from hash_service.runtime.logs import start_forwarder
from hash_service.runtime.parent import exit_with_parent_from_env, watch_parent
from hash_service.runtime.paths import StorageRoot
from hash_service.runtime.pause import run_pause_listeners
from hash_service.runtime.publish import Publisher
from hash_service.runtime.state import ServiceState
from hash_service.runtime.status_pipe import StatusMirror, status_pipe_from_env
from hash_service.runtime.streams import ensure_streams

logger = logging.getLogger(__name__)

DEFAULT_CONNECT_TIMEOUT_S = 30.0
LOG_FLUSH_GRACE_S = 3.0
HashServiceName = Literal["hash-worker", "matcher"]


@dataclass
class ServiceRuntime:
    service: HashServiceName
    version: str
    nc: Client
    js: JetStreamContext
    publisher: Publisher
    source: Source
    storage_root: StorageRoot | None
    state: ServiceState
    stop: asyncio.Event
    started_at: datetime
    interval_s: float
    status_mirror: StatusMirror | None = None
    commit: str | None = None
    # Not part of `tasks`: its failure must not degrade the service, and it runs past the last
    # heartbeat so that the shutdown messages are still sent.
    log_forwarder: tuple[asyncio.Event, asyncio.Task[None]] | None = None
    tasks: list[asyncio.Task[None]] = field(default_factory=list)
    _reported: set[asyncio.Task[None]] = field(default_factory=set, repr=False)
    _bg: set[asyncio.Task[None]] = field(default_factory=set, repr=False)

    @classmethod
    async def start(
        cls,
        service: HashServiceName,
        *,
        version: str,
        heartbeat_interval_s: float | None = None,
        env: Mapping[str, str] | None = None,
        install_signal_handlers: bool = True,
    ) -> ServiceRuntime:
        env = os.environ if env is None else env
        init_logging(service)
        # Validate before any network I/O: a typo must fail fast.
        exit_with_parent = exit_with_parent_from_env(env)
        status_pipe = status_pipe_from_env(env)
        settings = NatsSettings.from_env(service, env)
        timeout = float(env.get("VP_NATS_CONNECT_TIMEOUT_S") or DEFAULT_CONNECT_TIMEOUT_S)
        # Der Client versucht den ersten Verbindungsaufbau endlos; für den Start begrenzen.
        status_mirror = StatusMirror.open(status_pipe) if status_pipe else None
        if status_mirror is not None:
            logger.info("mirroring published events to status pipe (VP_STATUS_PIPE)")
        nc = await asyncio.wait_for(connect(settings), timeout)
        try:
            js = nc.jetstream()
            await ensure_streams(js)
            root = env.get("VP_STORAGE_ROOT")
            host = env.get("VP_INSTANCE") or env.get("HOSTNAME") or socket.gethostname()
            source = Source(service, host)
            rt = cls(
                service=service,
                version=version,
                nc=nc,
                js=js,
                publisher=Publisher(nc, source, status_mirror),
                source=source,
                storage_root=StorageRoot(root) if root else None,
                state=ServiceState(),
                stop=asyncio.Event(),
                started_at=datetime.now(UTC),
                interval_s=heartbeat_interval_s or heartbeat_interval_from_env(env),
                status_mirror=status_mirror,
                commit=build_info.commit(),
            )
            if install_signal_handlers:
                loop = asyncio.get_running_loop()
                for sig in (signal.SIGTERM, signal.SIGINT):
                    loop.add_signal_handler(sig, rt.stop.set)
            # Core subscriptions open before returning: no command is lost after startup.
            pause_sub = await subscribe_broadcast(nc, "vp.service.pause")
            resume_sub = await subscribe_broadcast(nc, "vp.service.resume")
            rt.tasks = [
                asyncio.create_task(
                    heartbeat_loop(
                        rt.publisher,
                        service,
                        version,
                        rt.started_at,
                        rt.interval_s,
                        rt.state,
                        rt.stop,
                        rt.commit,
                    ),
                    name="heartbeat",
                ),
                asyncio.create_task(
                    run_pause_listeners(
                        pause_sub, resume_sub, rt.state, service, str(source), rt.stop
                    ),
                    name="pause",
                ),
            ]
            if exit_with_parent:
                # The initial parent PID is read here, synchronously, before the task runs.
                rt.tasks.append(
                    asyncio.create_task(
                        watch_parent(rt.stop, initial=os.getppid()), name="parent-watch"
                    )
                )
                logger.info("watching parent process (VP_EXIT_WITH_PARENT)")
            rt.log_forwarder = start_forwarder(nc, source, service)
        except BaseException:
            await nc.close()
            raise
        for task in rt.tasks:
            task.add_done_callback(rt._on_task_done)
        rt.state.set_running()
        logger.info(
            "service started",
            extra={"instance": str(source), "version": version, "commit": rt.commit},
        )
        return rt

    def _on_task_done(self, task: asyncio.Task[None]) -> None:
        """Reports a failed background task immediately (log + `degraded`)."""
        if task.cancelled():
            return
        exc = task.exception()
        if exc is None:
            return
        name = task.get_name()
        self._reported.add(task)
        logger.error(
            "background task failed", extra={"task": name, "error": repr(exc)}, exc_info=exc
        )
        if self.state.stopping:
            return
        self.state.set_degraded(f"Hintergrund-Task {name} ausgefallen: {exc}"[:200])
        if name == "heartbeat":
            logger.critical("heartbeat task died; trying one last heartbeat")
            t = asyncio.create_task(
                send_heartbeat(
                    self.publisher,
                    self.service,
                    self.version,
                    self.started_at,
                    self.interval_s,
                    self.state,
                    commit=self.commit,
                    failure_message="last heartbeat failed",
                ),
                name="heartbeat-last",
            )
            self._bg.add(t)
            t.add_done_callback(self._on_last_heartbeat_done)

    def _on_last_heartbeat_done(self, task: asyncio.Task[None]) -> None:
        """Observes the best-effort last heartbeat; only logs, never changes the service state."""
        self._bg.discard(task)
        if task.cancelled():
            return
        exc = task.exception()
        if exc is not None:
            logger.warning("last heartbeat failed", extra={"error": repr(exc)})

    async def _stop_log_forwarder(self) -> None:
        """Final flush of the log buffer (bounded), before the connection is closed."""
        if self.log_forwarder is None:
            return
        stop, task = self.log_forwarder
        stop.set()
        # `wait_for` cancels the task on timeout.
        with contextlib.suppress(Exception):
            await asyncio.wait_for(task, LOG_FLUSH_GRACE_S)

    async def run_until_stopped(self) -> None:
        """Wartet auf `stop`, sendet den letzten Heartbeat (`stopping`) und schließt sauber.

        Danach werden noch eingereihte Zeilen der Status-Pipe nachgeschrieben (begrenzte Frist).
        """
        await self.stop.wait()
        logger.info("stopping")
        self.state.set_stopping()
        results = await asyncio.gather(*self.tasks, return_exceptions=True)
        for task, r in zip(self.tasks, results, strict=True):
            if isinstance(r, Exception) and task not in self._reported:
                logger.error("background task failed", extra={"error": str(r)})
        await send_heartbeat(
            self.publisher,
            self.service,
            self.version,
            self.started_at,
            self.interval_s,
            self.state,
            commit=self.commit,
        )
        await self._stop_log_forwarder()
        try:
            with contextlib.suppress(Exception):
                # `drain()` hängt mit offenen Pull-Subscriptions; Heartbeat ist bereits geflusht.
                await self.nc.close()
        finally:
            if self.status_mirror is not None:
                # Daemon-Writer: ohne `close` geht der `stopping`-Heartbeat verloren.
                await asyncio.to_thread(self.status_mirror.close)
        logger.info("stopped")
