"""Pause/Resume per Broadcast-Commands (`vp.service.pause` / `vp.service.resume`)."""

from __future__ import annotations

import asyncio
import logging

from nats.js.client import JetStreamContext

from hash_service.models import ServicePauseV1, ServiceResumeV1
from hash_service.runtime.consumer import (
    ConsumerSpec,
    Delivery,
    ensure_consumer,
    run_consumer,
)
from hash_service.runtime.decode import Incoming
from hash_service.runtime.processed import MemoryProcessedStore
from hash_service.runtime.state import ServiceState

logger = logging.getLogger(__name__)


def command_applies(cmd: ServicePauseV1 | ServiceResumeV1, service: str, instance: str) -> bool:
    """`service` muss passen; `instance` fehlt (= alle) oder ist gleich."""
    return str(cmd.service.value) == service and (cmd.instance is None or cmd.instance == instance)


async def run_pause_control(
    js: JetStreamContext,
    state: ServiceState,
    service: str,
    instance: str,
    stop: asyncio.Event,
) -> None:
    """Zwei Broadcast-Consumer; wirkt auf `state` (Pause nur zur Laufzeit)."""

    async def on_pause(incoming: Incoming[ServicePauseV1], _d: Delivery) -> None:
        _apply(incoming.payload, True, service, instance, state)

    async def on_resume(incoming: Incoming[ServiceResumeV1], _d: Delivery) -> None:
        _apply(incoming.payload, False, service, instance, state)

    pause_sub = await ensure_consumer(
        js, ConsumerSpec.broadcast(service, instance, "vp.service.pause")
    )
    resume_sub = await ensure_consumer(
        js, ConsumerSpec.broadcast(service, instance, "vp.service.resume")
    )
    await asyncio.gather(
        run_consumer(pause_sub, ServicePauseV1, on_pause, MemoryProcessedStore(), stop),
        run_consumer(resume_sub, ServiceResumeV1, on_resume, MemoryProcessedStore(), stop),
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
