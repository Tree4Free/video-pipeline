"""Heartbeat (`vp.service.heartbeat`, Core-NATS, nicht persistent)."""

from __future__ import annotations

import asyncio
import contextlib
import logging
import os
import sys
from datetime import datetime

from hash_service.models import Load, ServiceHeartbeatV1, Status
from hash_service.runtime.envelope import EventContext, Source
from hash_service.runtime.publish import Publisher
from hash_service.runtime.state import ServiceState

logger = logging.getLogger(__name__)

DEFAULT_INTERVAL_S = 10.0


def heartbeat_interval_from_env(env: dict[str, str] | os._Environ[str] | None = None) -> float:
    env = os.environ if env is None else env
    raw = env.get("VP_HEARTBEAT_INTERVAL_S")
    try:
        value = float(raw) if raw else DEFAULT_INTERVAL_S
    except ValueError:
        logger.warning("invalid VP_HEARTBEAT_INTERVAL_S", extra={"value": raw})
        return DEFAULT_INTERVAL_S
    return value if value > 0 else DEFAULT_INTERVAL_S


def memory_bytes() -> int | None:
    """Aktueller Resident-Speicher (`/proc/self/statm`), sonst Maximum aus `getrusage`."""
    try:
        with open("/proc/self/statm", encoding="ascii") as f:
            return int(f.read().split()[1]) * os.sysconf("SC_PAGE_SIZE")
    except (OSError, ValueError, IndexError):
        pass
    try:
        import resource

        rss = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
    except (ImportError, OSError):
        return None
    return rss if sys.platform == "darwin" else rss * 1024  # macOS: Bytes, Linux: KiB


def build_heartbeat(
    service: str,
    source: Source,
    version: str,
    started_at: datetime,
    interval_s: float,
    state: ServiceState,
    commit: str | None = None,
) -> ServiceHeartbeatV1:
    status = state.status
    return ServiceHeartbeatV1.model_validate(
        {
            "service": service,
            "instance": str(source),
            "host": source.host,
            "version": version,
            "commit": commit,
            "status": status,
            "status_detail": state.degraded if status is Status.degraded else None,
            "started_at": started_at,
            "interval_s": interval_s,
            "capabilities": state.capabilities,
            "load": Load(active_jobs=state.active_jobs, memory_bytes=memory_bytes()),
        }
    )


async def heartbeat_loop(
    publisher: Publisher,
    service: str,
    version: str,
    started_at: datetime,
    interval_s: float,
    state: ServiceState,
    stop: asyncio.Event,
    commit: str | None = None,
) -> None:
    """Sendet im Intervall und sofort bei `state.changed`; Sendefehler werden nur geloggt.

    Nach `stop` endet die Schleife; den letzten `stopping`-Heartbeat sendet der Aufrufer.
    """
    stop_wait = asyncio.ensure_future(stop.wait())
    try:
        while not stop.is_set():
            state.changed.clear()
            await send_heartbeat(
                publisher, service, version, started_at, interval_s, state, commit=commit
            )
            changed = asyncio.ensure_future(state.changed.wait())
            try:
                await asyncio.wait(
                    {changed, stop_wait}, timeout=interval_s, return_when=asyncio.FIRST_COMPLETED
                )
            finally:
                changed.cancel()
                with contextlib.suppress(asyncio.CancelledError):
                    await changed
    finally:
        stop_wait.cancel()


async def send_heartbeat(
    publisher: Publisher,
    service: str,
    version: str,
    started_at: datetime,
    interval_s: float,
    state: ServiceState,
    *,
    commit: str | None = None,
    failure_message: str = "heartbeat failed",
) -> None:
    try:
        hb = build_heartbeat(
            service, publisher.source, version, started_at, interval_s, state, commit
        )
        await publisher.publish(hb, EventContext.origin())
    except Exception as e:  # noqa: BLE001
        logger.warning(failure_message, extra={"error": str(e)})
