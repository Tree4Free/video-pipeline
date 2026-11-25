"""KV-Bucket vp-config (Design-Doc 4.5): Catalog schreibt, Services lesen und beobachten."""

from __future__ import annotations

import asyncio
import json

import nats
import pytest
from catalog import CATALOG, CONFIG_KEYS, KV_BUCKET, SERVICE_USERS
from conftest import connect, load_definition
from nats.js.api import KeyValueConfig, StorageType


async def ensure_bucket(conn):
    d = load_definition(f"KV_{KV_BUCKET}")
    return await conn.js.create_key_value(
        KeyValueConfig(
            bucket=d["bucket"],
            description=d["description"],
            history=d["history"],
            storage=StorageType(d["storage"]),
            replicas=d["num_replicas"],
            max_value_size=d["max_value_size"],
            max_bytes=d["max_bytes"],
            direct=d["allow_direct"],
        )
    )


@pytest.fixture(scope="module")
def bucket(nats_server):
    async def run():
        catalog = await connect(nats_server, CATALOG)
        kv = await ensure_bucket(catalog)
        for key in set(CONFIG_KEYS.values()):
            await kv.put(key, json.dumps({"key": key}).encode())
        await catalog.close()

    asyncio.run(run())
    return nats_server


def test_only_catalog_creates_bucket(nats_server):
    async def run():
        for user in SERVICE_USERS:
            if user == CATALOG:
                continue
            conn = await connect(nats_server, user)
            with pytest.raises(nats.errors.Error):
                await ensure_bucket(conn)
            await conn.settle()
            assert any("kv_vp-config" in e.lower() for e in conn.errors), user
            await conn.close()

    asyncio.run(run())


def test_catalog_writes_and_reads_history(bucket):
    async def run():
        catalog = await connect(bucket, CATALOG)
        kv = await catalog.js.key_value(KV_BUCKET)
        rev1 = await kv.put("test-history", b'{"v": 1}')
        rev2 = await kv.put("test-history", b'{"v": 2}')
        history = await kv.history("test-history")
        revisions = [e.revision for e in history]
        assert rev1 in revisions and rev2 in revisions
        old = await kv.get("test-history", revision=rev1)
        assert old.value == b'{"v": 1}'
        info = await kv.status()
        assert info.history == 64
        await catalog.close()

    asyncio.run(run())


@pytest.mark.parametrize("user", [u for u in SERVICE_USERS if u != CATALOG])
def test_service_reads_and_watches_but_cannot_write(bucket, user):
    key = CONFIG_KEYS[user]

    async def run():
        conn = await connect(bucket, user)
        kv = await conn.js.key_value(KV_BUCKET)
        entry = await kv.get(key)
        assert json.loads(entry.value)["key"] == key

        watcher = await kv.watch(key)
        first = await watcher.updates(timeout=2)
        assert first is not None and first.key == key

        # Änderung durch den Catalog kommt beim Watcher an
        catalog = await connect(bucket, CATALOG)
        ckv = await catalog.js.key_value(KV_BUCKET)
        await ckv.put(key, json.dumps({"key": key, "changed": True}).encode())
        update = None
        for _ in range(5):
            update = await watcher.updates(timeout=2)
            if update is not None:
                break
        assert update is not None and json.loads(update.value)["changed"] is True
        await catalog.close()

        with pytest.raises(nats.errors.Error):
            await kv.put(key, b"{}")
        await conn.settle()
        assert f"$kv.{KV_BUCKET}.{key}" in conn.denied("Publish")
        await conn.close()

    asyncio.run(run())
