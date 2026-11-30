"""Pause/Resume per Core-Abo auf `vp.service.pause` / `vp.service.resume`."""

from __future__ import annotations

import asyncio
import logging

from nats.aio.client import Client
from nats.aio.subscription import Subscription

from hash_service.models import ServicePauseV1, ServiceResumeV1
from hash_service.runtime.broadcast import run_broadcast, subscribe_broadcast
from hash_service.runtime.decode import Incoming
from hash_service.runtime.processed import MemoryProcessedStore
from hash_service.runtime.state import ServiceState

logger = logging.getLogger(__name__)


def command_applies(cmd: ServicePauseV1 | ServiceResumeV1, service: str, instance: str) -> bool:
    """`service` muss passen; `instance` fehlt (= alle) oder ist gleich."""
    return str(cmd.service.value) == service and (cmd.instance is None or cmd.instance == instance)


async def run_pause_control(
    nc: Client,
    state: ServiceState,
    service: str,
    instance: str,
    stop: asyncio.Event,
) -> None:
    """Zwei Core-Abos; wirkt auf `state` (Pause nur zur Laufzeit)."""
    pause_sub = await subscribe_broadcast(nc, "vp.service.pause")
    resume_sub = await subscribe_broadcast(nc, "vp.service.resume")
    await run_pause_listeners(pause_sub, resume_sub, state, service, instance, stop)


async def run_pause_listeners(
    pause_sub: Subscription,
    resume_sub: Subscription,
    state: ServiceState,
    service: str,
    instance: str,
    stop: asyncio.Event,
) -> None:
    async def on_pause(incoming: Incoming[ServicePauseV1]) -> None:
        _apply(incoming.payload, True, service, instance, state)

    async def on_resume(incoming: Incoming[ServiceResumeV1]) -> None:
        _apply(incoming.payload, False, service, instance, state)

    await asyncio.gather(
        run_broadcast(pause_sub, ServicePauseV1, on_pause, MemoryProcessedStore(1000), stop),
        run_broadcast(resume_sub, ServiceResumeV1, on_resume, MemoryProcessedStore(1000), stop),
    )


def _apply(
    cmd: ServicePauseV1 | ServiceResumeV1,
    paused: bool,
    service: str,
    instance: str,
    state: ServiceState,
) -> None:
    if not command_applies(cmd, service, instance):
        return
    logger.info(
        "service paused" if paused else "service resumed",
        extra={"reason": cmd.reason, "requested_by": cmd.requested_by.root},
    )
    state.set_paused(paused)
