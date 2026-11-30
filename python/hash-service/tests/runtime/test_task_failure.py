"""Failure of background tasks and the start phase (without NATS)."""

from __future__ import annotations

import asyncio
import logging
from datetime import UTC, datetime
from unittest.mock import AsyncMock, MagicMock

from hash_service.models import Status
from hash_service.runtime import ServiceRuntime, Source
from hash_service.runtime.heartbeat import build_heartbeat
from hash_service.runtime.state import ServiceState


def make_runtime() -> ServiceRuntime:
    publisher = MagicMock()
    publisher.source = Source("hash-worker", "box")
    publisher.publish = AsyncMock()
    return ServiceRuntime(
        service="hash-worker",
        version="1",
        nc=MagicMock(),
        js=MagicMock(),
        publisher=publisher,
        source=publisher.source,
        storage_root=None,
        state=ServiceState(),
        stop=asyncio.Event(),
        started_at=datetime(2026, 1, 1, tzinfo=UTC),
        interval_s=10.0,
    )


async def _fail() -> None:
    raise RuntimeError("boom")


async def test_failed_task_reports_degraded_immediately(caplog):
    rt = make_runtime()
    rt.state.set_running()
    task = asyncio.create_task(_fail(), name="pause")
    task.add_done_callback(rt._on_task_done)
    with caplog.at_level(logging.ERROR):
        await asyncio.wait([task])
        await asyncio.sleep(0)
    assert rt.state.status is Status.degraded
    hb = build_heartbeat("hash-worker", rt.source, "1", rt.started_at, 10.0, rt.state)
    assert hb.status_detail and "pause" in hb.status_detail and "boom" in hb.status_detail
    assert any(r.message == "background task failed" for r in caplog.records)


async def test_failed_heartbeat_task_sends_last_heartbeat():
    rt = make_runtime()
    rt.state.set_running()
    task = asyncio.create_task(_fail(), name="heartbeat")
    task.add_done_callback(rt._on_task_done)
    await asyncio.wait([task])
    for _ in range(3):
        await asyncio.sleep(0)
    rt.publisher.publish.assert_awaited()
    assert rt.state.status is Status.degraded


async def test_cancelled_task_is_not_degraded(caplog):
    rt = make_runtime()
    rt.state.set_running()
    task = asyncio.create_task(asyncio.sleep(10), name="pause")
    task.add_done_callback(rt._on_task_done)
    await asyncio.sleep(0)
    task.cancel()
    with caplog.at_level(logging.ERROR):
        await asyncio.wait([task])
    assert rt.state.status is Status.running
    assert not caplog.records


async def test_first_heartbeat_is_starting():
    rt = make_runtime()
    hb = build_heartbeat("hash-worker", rt.source, "1", rt.started_at, 10.0, rt.state)
    assert hb.status is Status.starting
    rt.state.set_running()
    hb = build_heartbeat("hash-worker", rt.source, "1", rt.started_at, 10.0, rt.state)
    assert hb.status is Status.running
