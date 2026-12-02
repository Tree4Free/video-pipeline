"""Parent-process watch (`VP_EXIT_WITH_PARENT`, #277) with a fake PID source."""

from __future__ import annotations

import asyncio
import logging

import pytest

from hash_service.runtime.parent import exit_with_parent_from_env, watch_parent

TICK = 0.01


async def test_parent_change_sets_stop(caplog):
    pid = {"v": 4242}
    stop = asyncio.Event()
    task = asyncio.create_task(watch_parent(stop, interval_s=TICK, getppid=lambda: pid["v"]))
    await asyncio.sleep(TICK * 5)
    assert not stop.is_set()
    pid["v"] = 1
    with caplog.at_level(logging.WARNING):
        await asyncio.wait_for(stop.wait(), 1)
        await asyncio.wait_for(task, 1)
    assert "parent process exited, shutting down" in caplog.text


async def test_unchanged_parent_runs_until_external_stop():
    stop = asyncio.Event()
    task = asyncio.create_task(watch_parent(stop, interval_s=TICK, getppid=lambda: 4242))
    await asyncio.sleep(TICK * 10)
    assert not stop.is_set()
    assert not task.done()
    stop.set()
    await asyncio.wait_for(task, 1)


async def test_initial_ppid_one_stops_immediately():
    stop = asyncio.Event()
    await asyncio.wait_for(watch_parent(stop, interval_s=TICK, getppid=lambda: 1), 1)
    assert stop.is_set()


async def test_explicit_initial_is_used():
    stop = asyncio.Event()
    await asyncio.wait_for(watch_parent(stop, interval_s=TICK, getppid=lambda: 7, initial=5), 1)
    assert stop.is_set()


@pytest.mark.parametrize("value", ["1", "true", "TRUE", "yes", "on", "y", "t", " 1 "])
def test_env_on(value):
    assert exit_with_parent_from_env({"VP_EXIT_WITH_PARENT": value}) is True


@pytest.mark.parametrize("value", ["0", "false", "No", "off", "n", "f", ""])
def test_env_off(value):
    assert exit_with_parent_from_env({"VP_EXIT_WITH_PARENT": value}) is False


def test_env_unset_is_off():
    assert exit_with_parent_from_env({}) is False


@pytest.mark.parametrize("value", ["maybe", "2", "enabled"])
def test_env_invalid(value):
    with pytest.raises(ValueError, match="VP_EXIT_WITH_PARENT"):
        exit_with_parent_from_env({"VP_EXIT_WITH_PARENT": value})
