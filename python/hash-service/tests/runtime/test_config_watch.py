import asyncio
import contextlib
import json
import logging

import nats
from nats.errors import NoServersError
from nats.js.api import KeyValueConfig
from nats.js.errors import BucketNotFoundError, KeyNotFoundError

from hash_service.models import AnalyzerConfig
from hash_service.runtime import ConfigWatch


async def _put(kv, value):
    await kv.put(ConfigWatch.KEY, value if isinstance(value, bytes) else json.dumps(value).encode())


async def _until(cond, timeout=3.0):
    deadline = asyncio.get_running_loop().time() + timeout
    while not cond():
        assert asyncio.get_running_loop().time() < deadline
        await asyncio.sleep(0.02)


async def test_change_observed_within_one_second(nc):
    js = nc.jetstream()
    kv = await js.create_key_value(KeyValueConfig(bucket=ConfigWatch.BUCKET, history=8))
    watch = await ConfigWatch.start(js)
    try:
        assert watch.current().value.matching.distance_tolerance == 31
        await _put(kv, {"matching": {"distance_tolerance": 12}})
        await _until(lambda: watch.current().value.matching.distance_tolerance == 12, timeout=1.0)
        assert watch.current().revision is not None
    finally:
        await watch.stop()


async def test_invalid_update_keeps_previous(nc):
    js = nc.jetstream()
    kv = await js.create_key_value(KeyValueConfig(bucket=ConfigWatch.BUCKET, history=8))
    watch = await ConfigWatch.start(js)
    try:
        await _put(kv, {"matching": {"distance_tolerance": 12}})
        await _until(lambda: watch.current().value.matching.distance_tolerance == 12)
        good = watch.current()
        await _put(kv, b"{kaputt")
        await _put(kv, {"matching": {"distance_tolerance": "x"}})
        await asyncio.sleep(0.5)
        assert watch.current() == good
        await _put(kv, {"matching": {"distance_tolerance": 7}})
        await _until(lambda: watch.current().value.matching.distance_tolerance == 7)
    finally:
        await watch.stop()


async def test_missing_bucket_defaults_then_picks_up_bucket(nc):
    js = nc.jetstream()
    watch = await ConfigWatch.start(js, retry_interval=0.2)
    try:
        await asyncio.sleep(0.3)
        assert watch.current().revision is None
        assert watch.current().value.hashing.sample_interval_s == 1.0
        kv = await js.create_key_value(KeyValueConfig(bucket=ConfigWatch.BUCKET, history=8))
        await _put(kv, {"hashing": {"sample_interval_s": 2.0}})
        await _until(lambda: watch.current().value.hashing.sample_interval_s == 2.0, timeout=3)
    finally:
        await watch.stop()


async def test_delete_falls_back_to_defaults(nc):
    js = nc.jetstream()
    kv = await js.create_key_value(KeyValueConfig(bucket=ConfigWatch.BUCKET, history=8))
    watch = await ConfigWatch.start(js)
    try:
        await _put(kv, {"matching": {"distance_tolerance": 12}})
        await _until(lambda: watch.current().value.matching.distance_tolerance == 12)
        await kv.delete(ConfigWatch.KEY)
        await _until(lambda: watch.current().value.matching.distance_tolerance == 31)
        assert watch.current().revision is None
    finally:
        await watch.stop()


# --- Fehlerbehandlung ohne Server: Fake-JetStream-Kontext -------------------------------------


class _FakeJs:
    """`key_value` liefert nacheinander die Einträge von `script` (Exception → raise)."""

    def __init__(self, script):
        self.script = list(script)

    async def key_value(self, bucket):
        item = self.script.pop(0) if len(self.script) > 1 else self.script[0]
        if isinstance(item, Exception):
            raise item
        return item


async def test_transient_error_keeps_loaded_config(caplog):
    watch = ConfigWatch(_FakeJs([TimeoutError()]), 0.01)
    watch._apply(b'{"matching": {"distance_tolerance": 12}}', 5, False)
    good = watch.current()
    with caplog.at_level(logging.WARNING):
        watch._on_error(TimeoutError())
        watch._on_error(NoServersError())
        watch._on_error(BucketNotFoundError())
    assert watch.current() == good
    msgs = [r.getMessage() for r in caplog.records]
    assert msgs == [
        "KV temporarily unavailable, keeping current config",
        "KV temporarily unavailable, keeping current config",
        "KV bucket missing, keeping last config",
    ]


async def test_missing_bucket_without_load_uses_defaults(caplog):
    watch = ConfigWatch(_FakeJs([BucketNotFoundError()]), 0.01)
    with caplog.at_level(logging.WARNING):
        watch._on_error(BucketNotFoundError())
    assert watch.current().revision is None
    assert [r.getMessage() for r in caplog.records] == ["KV bucket missing, using defaults"]


async def test_transient_error_before_load_keeps_defaults(caplog):
    watch = ConfigWatch(_FakeJs([TimeoutError()]), 0.01)
    with caplog.at_level(logging.WARNING):
        watch._on_error(TimeoutError())
    assert watch.current().revision is None
    assert [r.getMessage() for r in caplog.records] == [
        "KV temporarily unavailable, keeping current config"
    ]


async def test_run_loop_keeps_config_when_key_value_fails():
    watch = ConfigWatch(_FakeJs([TimeoutError()]), 0.01)
    watch._apply(b'{"matching": {"distance_tolerance": 12}}', 5, False)
    good = watch.current()
    task = asyncio.create_task(watch._run())
    await asyncio.sleep(0.15)
    task.cancel()
    with contextlib.suppress(asyncio.CancelledError):
        await task
    assert watch.current() == good


async def test_delete_uses_defaults_of_the_given_model():
    watch = ConfigWatch(_FakeJs([TimeoutError()]), 0.01, key="analyzer", model=AnalyzerConfig)
    watch._apply(b'{"probe": {"min_duration_s": 5}}', 3, False)
    assert watch.current().value.probe.min_duration_s == 5
    watch._apply(None, 4, True)
    assert isinstance(watch.current().value, AnalyzerConfig)
    assert watch.current().value == AnalyzerConfig()
    assert watch.current().revision is None


class _StalledWatcher:
    """A watcher that never delivers anything (like a nats-py ordered consumer after an outage)."""

    def __init__(self):
        self.stopped = False

    async def updates(self, timeout=5.0):
        await asyncio.sleep(timeout)
        raise TimeoutError

    async def stop(self):
        self.stopped = True


class _FakeKv:
    def __init__(self, get_result):
        self.get_result = get_result
        self.watchers: list[_StalledWatcher] = []

    async def watch(self, key, **kwargs):
        watcher = _StalledWatcher()
        self.watchers.append(watcher)
        return watcher

    async def get(self, key):
        if isinstance(self.get_result, Exception):
            raise self.get_result
        return self.get_result


class _Entry:
    def __init__(self, value, revision):
        self.value = value
        self.revision = revision


async def _run_for(watch, seconds):
    task = asyncio.create_task(watch._run())
    await asyncio.sleep(seconds)
    task.cancel()
    with contextlib.suppress(asyncio.CancelledError):
        await task


async def test_stalled_watcher_missed_change_is_reconciled():
    kv = _FakeKv(_Entry(b'{"matching": {"distance_tolerance": 9}}', 7))
    watch = ConfigWatch(_FakeJs([kv]), 0.05)
    await _run_for(watch, 0.4)
    assert watch.current().value.matching.distance_tolerance == 9
    assert watch.current().revision == 7
    assert len(kv.watchers) >= 2  # a fresh watcher was requested
    assert all(w.stopped for w in kv.watchers)


async def test_stalled_watcher_missed_delete_falls_back_to_defaults():
    kv = _FakeKv(KeyNotFoundError())
    watch = ConfigWatch(_FakeJs([kv]), 0.05)
    watch._apply(b'{"matching": {"distance_tolerance": 12}}', 5, False)
    await _run_for(watch, 0.3)
    assert watch.current().revision is None
    assert watch.current().value.matching.distance_tolerance == 31


async def test_reconcile_in_sync_does_not_recreate_watcher():
    kv = _FakeKv(_Entry(b'{"matching": {"distance_tolerance": 12}}', 5))
    watch = ConfigWatch(_FakeJs([kv]), 0.05)
    watch._apply(b'{"matching": {"distance_tolerance": 12}}', 5, False)
    await _run_for(watch, 0.4)
    assert len(kv.watchers) == 1
    assert kv.watchers[0].stopped  # stopped on cancel


async def test_reconcile_error_keeps_snapshot(caplog):
    kv = _FakeKv(TimeoutError())
    watch = ConfigWatch(_FakeJs([kv]), 0.05)
    watch._apply(b'{"matching": {"distance_tolerance": 12}}', 5, False)
    good = watch.current()
    with caplog.at_level(logging.WARNING):
        await _run_for(watch, 0.3)
    assert watch.current() == good
    assert "KV temporarily unavailable, keeping current config" in [
        r.getMessage() for r in caplog.records
    ]


async def test_reconcile_invalid_config_keeps_previous_without_resync_loop():
    kv = _FakeKv(_Entry(b"{kaputt", 8))
    watch = ConfigWatch(_FakeJs([kv]), 0.05)
    watch._apply(b'{"matching": {"distance_tolerance": 12}}', 5, False)
    good = watch.current()
    await _run_for(watch, 0.5)
    assert watch.current() == good
    assert len(kv.watchers) <= 2  # the rejected revision is remembered, no endless resync


# --- Integration: Server-Ausfall -------------------------------------------------------------


async def test_outage_keeps_snapshot_and_recovers(nats_server):
    nc = await nats.connect(
        nats_server.url, max_reconnect_attempts=-1, reconnect_time_wait=0.1, allow_reconnect=True
    )
    try:
        js = nc.jetstream()
        kv = await js.create_key_value(KeyValueConfig(bucket=ConfigWatch.BUCKET, history=8))
        watch = await ConfigWatch.start(js, retry_interval=0.2)
        try:
            await _put(kv, {"matching": {"distance_tolerance": 12}})
            await _until(lambda: watch.current().value.matching.distance_tolerance == 12)
            good = watch.current()
            nats_server.stop()
            await asyncio.sleep(1.0)  # mehr als 2 Retry-Intervalle
            assert watch.current() == good
            nats_server.start()
            for _ in range(100):
                try:
                    await _put(kv, {"matching": {"distance_tolerance": 7}})
                    break
                except Exception:  # noqa: BLE001
                    await asyncio.sleep(0.2)
            await _until(lambda: watch.current().value.matching.distance_tolerance == 7, 15)
        finally:
            await watch.stop()
    finally:
        await nc.close()
