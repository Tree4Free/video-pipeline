"""Consistency tests for schemas/.

Checks:
- every schema is valid JSON Schema draft 2020-12 and all $refs resolve,
- payload schemas are closed (additionalProperties: false on every object),
- catalog.json, schema files, examples and README table agree,
- every example is a valid envelope and its data matches the payload schema,
- typical invalid messages are rejected (negative tests).
"""

from __future__ import annotations

import copy
import json
import re
from pathlib import Path

import pytest
from jsonschema import Draft202012Validator
from referencing import Registry, Resource
from referencing.jsonschema import DRAFT202012

SCHEMAS = Path(__file__).resolve().parent.parent
DRAFT = "https://json-schema.org/draft/2020-12/schema"


def load(path: Path) -> dict:
    return json.loads(path.read_text(encoding="utf-8"))


def all_schema_files() -> list[Path]:
    return sorted(p for p in SCHEMAS.rglob("*.schema.json") if "config" not in p.parts)


def payload_schema_files() -> list[Path]:
    return sorted([*SCHEMAS.glob("events/*.schema.json"), *SCHEMAS.glob("commands/*.schema.json")])


def build_registry() -> Registry:
    resources = [
        (p.as_uri(), Resource.from_contents(load(p), default_specification=DRAFT202012))
        for p in all_schema_files()
    ]
    return Registry().with_resources(resources)


REGISTRY = build_registry()
CATALOG = load(SCHEMAS / "catalog.json")
ENTRIES = CATALOG["entries"]


def validator_for(rel: str) -> Draft202012Validator:
    uri = (SCHEMAS / rel).as_uri()
    return Draft202012Validator(
        {"$ref": uri},
        registry=REGISTRY,
        format_checker=Draft202012Validator.FORMAT_CHECKER,
    )


ENVELOPE = validator_for("envelope.schema.json")


def errors(validator: Draft202012Validator, instance) -> list[str]:
    return [
        f"{'/'.join(map(str, e.absolute_path))}: {e.message}"
        for e in validator.iter_errors(instance)
    ]


def entry_id(entry: dict) -> str:
    return f"{entry['type']}.v{entry['version']}"


# --------------------------------------------------------------------------
# Schema files
# --------------------------------------------------------------------------


@pytest.mark.parametrize("path", all_schema_files(), ids=lambda p: str(p.relative_to(SCHEMAS)))
def test_schema_is_valid_draft_2020_12(path: Path) -> None:
    schema = load(path)
    assert schema.get("$schema") == DRAFT
    Draft202012Validator.check_schema(schema)


def iter_refs(node, pointer=""):
    if isinstance(node, dict):
        for key, value in node.items():
            if key == "$ref":
                yield pointer, value
            else:
                yield from iter_refs(value, f"{pointer}/{key}")
    elif isinstance(node, list):
        for i, value in enumerate(node):
            yield from iter_refs(value, f"{pointer}/{i}")


@pytest.mark.parametrize("path", all_schema_files(), ids=lambda p: str(p.relative_to(SCHEMAS)))
def test_all_refs_resolve(path: Path) -> None:
    resolver = REGISTRY.resolver(base_uri=path.as_uri())
    for pointer, ref in iter_refs(load(path)):
        try:
            resolver.lookup(ref)
        except Exception as exc:  # noqa: BLE001
            pytest.fail(f"{path.name}{pointer}: $ref {ref!r} does not resolve: {exc}")


def iter_objects(node, pointer=""):
    """Yield every subschema that describes an object with properties."""
    if isinstance(node, dict):
        if node.get("type") == "object" and "properties" in node:
            yield pointer, node
        for key, value in node.items():
            yield from iter_objects(value, f"{pointer}/{key}")
    elif isinstance(node, list):
        for i, value in enumerate(node):
            yield from iter_objects(value, f"{pointer}/{i}")


@pytest.mark.parametrize(
    "path",
    [
        *payload_schema_files(),
        *SCHEMAS.glob("defs/*.schema.json"),
        SCHEMAS / "envelope.schema.json",
    ],
    ids=lambda p: str(p.relative_to(SCHEMAS)),
)
def test_objects_are_closed(path: Path) -> None:
    schema = load(path)
    found = list(iter_objects(schema))
    for pointer, sub in found:
        assert sub.get("additionalProperties") is False, (
            f"{path.name}{pointer or '/'} must set additionalProperties: false"
        )


@pytest.mark.parametrize("path", payload_schema_files(), ids=lambda p: p.name)
def test_payload_schema_top_level(path: Path) -> None:
    schema = load(path)
    assert schema["type"] == "object"
    assert schema["additionalProperties"] is False
    assert set(schema["required"]) <= set(schema["properties"])


# --------------------------------------------------------------------------
# Catalog, files, README
# --------------------------------------------------------------------------


def test_catalog_entries_are_unique_and_complete() -> None:
    keys = [entry_id(e) for e in ENTRIES]
    assert len(keys) == len(set(keys)), "duplicate type/version in catalog.json"
    subjects = [e["subject"] for e in ENTRIES]
    assert len(subjects) == len(set(subjects)), "duplicate subject in catalog.json"
    for e in ENTRIES:
        assert e["kind"] in ("event", "command")
        folder = "events" if e["kind"] == "event" else "commands"
        assert e["schema"] == f"{folder}/{entry_id(e)}.schema.json"
        assert e["example"] == f"examples/{entry_id(e)}.json"
        assert (SCHEMAS / e["schema"]).is_file(), e["schema"]
        assert (SCHEMAS / e["example"]).is_file(), e["example"]
        # Subject = "vp." + type, optionally followed by a routing token (encode profile).
        assert e["subject"] == f"vp.{e['type']}" or e["subject"].startswith(f"vp.{e['type']}.<"), e[
            "subject"
        ]
        if e["persistent"]:
            assert e["stream"] in ("VP_EVENTS", "VP_HASH", "VP_ENCODE")
        else:
            assert e["stream"] is None
        assert e["producers"] and e["consumers"]


def test_every_schema_file_is_in_catalog() -> None:
    in_catalog = {e["schema"] for e in ENTRIES}
    on_disk = {str(p.relative_to(SCHEMAS)) for p in payload_schema_files()}
    assert on_disk == in_catalog


def test_every_example_belongs_to_a_schema() -> None:
    in_catalog = {e["example"] for e in ENTRIES}
    on_disk = {str(p.relative_to(SCHEMAS)) for p in SCHEMAS.glob("examples/*.json")}
    assert on_disk == in_catalog


def readme_rows() -> dict[str, list[str]]:
    rows = {}
    text = (SCHEMAS / "README.md").read_text(encoding="utf-8")
    for line in text.splitlines():
        m = re.match(r"^\|\s*`(vp\.[^`]+)`\s*\|(.*)\|\s*$", line)
        if m:
            rows[m.group(1)] = [c.strip() for c in m.group(2).split("|")]
    return rows


def test_readme_table_matches_catalog() -> None:
    rows = readme_rows()
    assert set(rows) == {e["subject"] for e in ENTRIES}
    for e in ENTRIES:
        kind, schema, producers, consumers, persistent = rows[e["subject"]]
        assert kind == ("Event" if e["kind"] == "event" else "Command"), e["subject"]
        assert schema == f"[`{e['schema']}`]({e['schema']})", e["subject"]
        assert producers == ", ".join(e["producers"]), e["subject"]
        assert consumers == ", ".join(e["consumers"]), e["subject"]
        expected = f"ja ({e['stream']})" if e["persistent"] else "nein"
        assert persistent == expected, e["subject"]


# --------------------------------------------------------------------------
# Examples
# --------------------------------------------------------------------------


@pytest.mark.parametrize("entry", ENTRIES, ids=entry_id)
def test_example_is_valid(entry: dict) -> None:
    message = load(SCHEMAS / entry["example"])
    assert errors(ENVELOPE, message) == []
    assert message["type"] == entry["type"]
    assert message["version"] == entry["version"]
    assert errors(validator_for(entry["schema"]), message["data"]) == []


@pytest.mark.parametrize("entry", ENTRIES, ids=entry_id)
def test_video_events_correlate_by_video_id(entry: dict) -> None:
    data = load(SCHEMAS / entry["example"])
    if "video_id" in data["data"] and "correlation_id" in data:
        assert data["correlation_id"] == data["data"]["video_id"]


# --------------------------------------------------------------------------
# Negative tests
# --------------------------------------------------------------------------


@pytest.mark.parametrize("entry", ENTRIES, ids=entry_id)
def test_unknown_payload_property_is_rejected(entry: dict) -> None:
    data = load(SCHEMAS / entry["example"])["data"]
    data["unexpected_field"] = 1
    assert errors(validator_for(entry["schema"]), data)


@pytest.mark.parametrize("entry", ENTRIES, ids=entry_id)
def test_each_required_property_is_enforced(entry: dict) -> None:
    schema = load(SCHEMAS / entry["schema"])
    data = load(SCHEMAS / entry["example"])["data"]
    validator = validator_for(entry["schema"])
    for prop in schema["required"]:
        broken = copy.deepcopy(data)
        broken.pop(prop, None)
        assert errors(validator, broken), f"{entry_id(entry)}: missing {prop!r} accepted"


@pytest.mark.parametrize(
    "path",
    [
        "/data/work/x/original.mkv",
        "\\\\nas\\data\\x.mkv",
        "C:/data/x.mkv",
        "work/../etc/passwd",
        "../work/x.mkv",
        "work/x/..",
        "work//x.mkv",
        "",
    ],
)
def test_logical_path_rejects_unsafe_paths(path: str) -> None:
    assert errors(validator_for("defs/logical-path.schema.json"), path)


@pytest.mark.parametrize(
    "path",
    [
        "inbox/Konzerte/2024/Lena Muster - Sommerlied.mp4",
        "library/_Unsortiert/..hidden..name.mp4",
        "library/0-9/2Raumwohnung/Titel.mp4",
        "trash/01JD7W3K5Q8Z9X2M4N6P8R0T1V/original.mkv",
        "inbox",
    ],
)
def test_logical_path_accepts_relative_paths(path: str) -> None:
    assert errors(validator_for("defs/logical-path.schema.json"), path) == []


ENVELOPE_BREAKS = {
    "lowercase ulid": ("id", "01jd7w3k5q8z9x2m4n6p8r0t1v"),
    "ulid with I": ("id", "01JD7W3K5Q8Z9X2M4N6P8R0TIV"),
    "ulid too long": ("id", "01JD7W3K5Q8Z9X2M4N6P8R0T1VV"),
    "time without zone": ("time", "2026-11-23T19:44:12.381"),
    "time with offset": ("time", "2026-11-23T20:44:12+01:00"),
    "source without host": ("source", "analyzer"),
    "unknown service": ("source", "foo@nas-01"),
    "type with vp prefix": ("type", "vp"),
    "version zero": ("version", 0),
    "data not object": ("data", []),
    "subject without kind": ("subject", "4711"),
}


@pytest.mark.parametrize("field,value", ENVELOPE_BREAKS.values(), ids=ENVELOPE_BREAKS.keys())
def test_envelope_rejects_invalid_values(field: str, value) -> None:
    message = load(SCHEMAS / "examples/video.ingested.v1.json")
    message[field] = value
    assert errors(ENVELOPE, message)


def test_envelope_rejects_unknown_field() -> None:
    message = load(SCHEMAS / "examples/video.ingested.v1.json")
    message["specversion"] = "1.0"
    assert errors(ENVELOPE, message)


def test_trash_purge_requires_exactly_one_target() -> None:
    v = validator_for("commands/trash.purge.v1.schema.json")
    assert errors(v, {"requested_by": "admin", "all": True}) == []
    assert errors(v, {"requested_by": "admin", "trash_ids": ["01JD80A2B4C6D8E0F1G3H5J7K9"]}) == []
    assert errors(v, {"requested_by": "admin"})
    assert errors(
        v, {"requested_by": "admin", "all": True, "trash_ids": ["01JD80A2B4C6D8E0F1G3H5J7K9"]}
    )
    assert errors(v, {"requested_by": "admin", "all": False})
    assert errors(v, {"requested_by": "admin", "trash_ids": []})


@pytest.mark.parametrize(
    "rel,data",
    [
        ("defs/reject-reason.schema.json", "UNKNOWN"),
        ("defs/match-type.schema.json", "fuzzy"),
        ("defs/duplicate-resolution.schema.json", "delete"),
        (
            "defs/sha256.schema.json",
            "9F2C4E1A7B3D5F6081A2B3C4D5E6F708192A3B4C5D6E7F8091A2B3C4D5E6F7081",
        ),
        ("defs/percent.schema.json", 100.5),
        ("defs/encode-profile.schema.json", "AV1 SVT"),
        (
            "defs/frame-hash.schema.json",
            {"frame_number": 0, "timestamp_s": 0, "quality": 50, "pdq_hash": "abc"},
        ),
    ],
)
def test_defs_reject_invalid_values(rel: str, data) -> None:
    assert errors(validator_for(rel), data)


def test_reject_reasons_match_design_doc() -> None:
    assert load(SCHEMAS / "defs/reject-reason.schema.json")["enum"] == [
        "UNSUPPORTED_EXTENSION",
        "PROBE_FAILED",
        "NO_VIDEO_STREAM",
        "TOO_SHORT",
        "HASH_FAILED",
        "ENCODE_FAILED",
        "VERIFY_FAILED",
        "SORT_NO_RULE",
        "MANUAL",
    ]
