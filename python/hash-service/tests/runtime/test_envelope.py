import json
from datetime import UTC, datetime
from pathlib import Path

import pytest
from jsonschema import Draft202012Validator
from referencing import Registry, Resource
from referencing.jsonschema import DRAFT202012

from hash_service.models import CATALOG, PAYLOADS, Envelope, SchemaModel
from hash_service.runtime import (
    EventContext,
    Source,
    build_envelope,
    entry_for,
    envelope_to_json,
)

SCHEMAS = Path(__file__).resolve().parents[4] / "schemas"
SOURCE = Source("hash-worker", "nas-01")
# Events/Commands, die der Hash-Service erzeugt oder liest (schemas/catalog.json)
HASH_SERVICE_TYPES = {
    "hash.requested",
    "video.hashed",
    "video.rejected",
    "match.completed",
    "duplicate.resolve",
    "sort.completed",
    "sort.unorganized",
}


def _registry() -> Registry:
    files = [p for p in SCHEMAS.rglob("*.schema.json") if "config" not in p.parts]
    return Registry().with_resources(
        (
            p.as_uri(),
            Resource.from_contents(
                json.loads(p.read_text(encoding="utf-8")), default_specification=DRAFT202012
            ),
        )
        for p in files
    )


REGISTRY = _registry()


def _validator(rel: str) -> Draft202012Validator:
    return Draft202012Validator(
        {"$ref": (SCHEMAS / rel).as_uri()},
        registry=REGISTRY,
        format_checker=Draft202012Validator.FORMAT_CHECKER,
    )


def _example(entry) -> dict:
    return json.loads((SCHEMAS / entry.example).read_text(encoding="utf-8"))


ENTRIES = [e for e in CATALOG if e.type in HASH_SERVICE_TYPES]


def test_all_hash_service_types_in_catalog():
    assert {e.type for e in ENTRIES} == HASH_SERVICE_TYPES


@pytest.mark.parametrize("entry", ENTRIES, ids=lambda e: e.type)
def test_build_envelope_matches_schema(entry):
    model = PAYLOADS[(entry.type, entry.version)]
    payload = model.model_validate(_example(entry)["data"])
    ctx = EventContext.for_video("01JD7W3K5Q8Z9X2M4N6P8R0T1V")
    env = build_envelope(payload, SOURCE, ctx)
    body = json.loads(envelope_to_json(env))
    assert not list(_validator("envelope.schema.json").iter_errors(body))
    assert not list(_validator(entry.schema).iter_errors(body["data"]))
    assert (body["type"], body["version"], body["source"]) == (entry.type, 1, "hash-worker@nas-01")
    assert body["time"].endswith("Z") and len(body["time"]) == len("2026-11-23T19:44:12.381Z")


def test_envelope_time_is_utc_millis():
    model = PAYLOADS[("hash.requested", 1)]
    payload = model.model_validate(_example(entry_for(model))["data"])
    now = datetime(2026, 1, 2, 3, 4, 5, 678901, tzinfo=UTC)
    body = json.loads(envelope_to_json(build_envelope(payload, SOURCE, EventContext(), now=now)))
    assert body["time"] == "2026-01-02T03:04:05.678Z"


def test_caused_by_copies_correlation():
    model = PAYLOADS[("hash.requested", 1)]
    payload = model.model_validate(_example(entry_for(model))["data"])
    first = build_envelope(payload, SOURCE, EventContext.for_video("01JD7W3K5Q8Z9X2M4N6P8R0T1V"))
    ctx = EventContext.caused_by(first)
    assert ctx.correlation_id == "01JD7W3K5Q8Z9X2M4N6P8R0T1V"
    assert ctx.causation_id == first.id.root
    assert ctx.subject is None
    assert isinstance(first, Envelope)


def test_entry_for_unknown_model_raises():
    class Foo(SchemaModel):
        pass

    with pytest.raises(KeyError):
        entry_for(Foo)


def test_source_sanitizes_host():
    assert str(Source("matcher", "my host!")) == "matcher@my-host-"
    assert str(Source("matcher", "...")) == "matcher@localhost"
