"""Heartbeat und Zustand (ohne NATS)."""

from __future__ import annotations

import json
from datetime import UTC, datetime
from pathlib import Path

import jsonschema
import pytest
from referencing import Registry, Resource

from hash_service.models import Capabilities, Status
from hash_service.runtime import Source, build_heartbeat
from hash_service.runtime.state import ServiceState

SCHEMAS = Path(__file__).resolve().parents[3].parent / "schemas"
SOURCE = Source("hash-worker", "box")
NOW = datetime(2026, 1, 1, tzinfo=UTC)


def hb(state: ServiceState):
    return build_heartbeat("hash-worker", SOURCE, "1.2.3", NOW, 10.0, state)


async def test_status_priority():
    s = ServiceState()
    assert s.status is Status.starting
    s.set_degraded("x")
    s.set_paused(True)
    assert s.status is Status.starting  # starting beats paused and degraded
    s.set_stopping()
    assert s.status is Status.stopping  # stopping beats starting
    s = ServiceState()
    s.set_running()
    assert s.status is Status.running
    s.set_degraded("storage weg")
    assert s.status is Status.degraded
    s.set_paused(True)
    assert s.status is Status.paused
    s.set_stopping()
    assert s.status is Status.stopping
    s2 = ServiceState()
    s2.set_running()
    s2.set_paused(True)
    s2.set_paused(False)
    assert s2.status is Status.running and s2.running_event.is_set()


async def test_detail_only_when_degraded():
    s = ServiceState()
    s.set_running()
    s.set_degraded("storage weg")
    assert hb(s).status_detail == "storage weg"
    s.set_paused(True)
    assert hb(s).status_detail is None


async def test_active_jobs_counted():
    s = ServiceState()
    with s.job():
        with s.job():
            assert hb(s).load.active_jobs == 2
        assert s.active_jobs == 1
    assert hb(s).load.active_jobs == 0


async def test_job_counter_released_on_error():
    s = ServiceState()
    with pytest.raises(RuntimeError), s.job():
        raise RuntimeError("x")
    assert s.active_jobs == 0


async def test_heartbeat_fields():
    s = ServiceState()
    s.capabilities = Capabilities(platform="linux/amd64")
    h = hb(s)
    assert (h.service.value, h.instance, h.host, h.version) == (
        "hash-worker",
        "hash-worker@box",
        "box",
        "1.2.3",
    )
    assert h.capabilities.platform == "linux/amd64" and h.interval_s == 10.0


async def test_heartbeat_commit_optional():
    s = ServiceState()
    assert hb(s).commit is None
    h = build_heartbeat("hash-worker", SOURCE, "1.2.3", NOW, 10.0, s, commit="0123456789ab")
    assert h.commit == "0123456789ab"
    with pytest.raises(ValueError):
        build_heartbeat("hash-worker", SOURCE, "1.2.3", NOW, 10.0, s, commit="nope")


async def test_heartbeat_validates_against_schema():
    s = ServiceState()
    s.set_degraded("x")
    h = build_heartbeat("hash-worker", SOURCE, "1.2.3", NOW, 10.0, s, commit="0123456789ab-dirty")
    data = json.loads(h.model_dump_json(by_alias=True, exclude_none=True))
    assert data["commit"] == "0123456789ab-dirty"
    registry = Registry()
    for path in SCHEMAS.rglob("*.schema.json"):
        doc = json.loads(path.read_text(encoding="utf-8"))
        registry = registry.with_resource(path.resolve().as_uri(), Resource.from_contents(doc))
    schema_path = SCHEMAS / "events" / "service.heartbeat.v1.schema.json"
    schema = json.loads(schema_path.read_text(encoding="utf-8"))
    schema["$id"] = schema_path.resolve().as_uri()
    jsonschema.Draft202012Validator(schema, registry=registry).validate(data)
