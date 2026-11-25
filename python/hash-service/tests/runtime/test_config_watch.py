import asyncio
import json

from nats.js.api import KeyValueConfig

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
