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


def query_schema_files() -> list[Path]:
    return sorted(SCHEMAS.glob("queries/*.schema.json"))


def build_registry() -> Registry:
    resources = [
        (p.as_uri(), Resource.from_contents(load(p), default_specification=DRAFT202012))
        for p in all_schema_files()
    ]
    return Registry().with_resources(resources)


REGISTRY = build_registry()
CATALOG = load(SCHEMAS / "catalog.json")
ENTRIES = CATALOG["entries"]
QUERIES = CATALOG["queries"]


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
        *query_schema_files(),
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
    rows = {k: v for k, v in readme_rows().items() if len(v) == 5}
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


def test_job_retry_orphaned_flag_is_optional_boolean() -> None:
    v = validator_for("commands/job.retry.v1.schema.json")
    base = {"video_id": "01JD7W3K5Q8Z9X2M4N6P8R0T1V", "stage": "encode", "requested_by": "admin"}
    assert errors(v, base) == []
    assert errors(v, {**base, "orphaned": True}) == []
    assert errors(v, {**base, "orphaned": False}) == []
    assert errors(v, {**base, "orphaned": "yes"})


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


MASTERING_DISPLAY = {
    "red_x": 0.708,
    "red_y": 0.292,
    "green_x": 0.17,
    "green_y": 0.797,
    "blue_x": 0.131,
    "blue_y": 0.046,
    "white_x": 0.3127,
    "white_y": 0.329,
    "min_luminance": 0.0,
    "max_luminance": 1000,
}


def _probe_info_example() -> dict:
    return load(SCHEMAS / "examples/video.probed.v1.json")["data"]["probe"]


def test_probe_info_hdr_fields_accept_valid_and_old_probes() -> None:
    v = validator_for("defs/probe-info.schema.json")
    probe = _probe_info_example()
    assert errors(v, probe) == []
    # Old events without the new fields stay valid.
    for key in ("color", "mastering_display", "content_light", "vfr"):
        old = {k: x for k, x in probe.items() if k != key}
        assert errors(v, old) == [], key
    assert errors(v, {**probe, "color": {"range": "pc"}}) == []


@pytest.mark.parametrize(
    "field,value",
    [
        ("mastering_display", {**MASTERING_DISPLAY, "red_x": 1.5}),
        ("mastering_display", {**MASTERING_DISPLAY, "white_y": -0.1}),
        ("mastering_display", {**MASTERING_DISPLAY, "max_luminance": -1}),
        ("mastering_display", {k: x for k, x in MASTERING_DISPLAY.items() if k != "white_y"}),
        ("mastering_display", {**MASTERING_DISPLAY, "extra": 1}),
        ("content_light", {"max_cll": -1, "max_fall": 400}),
        ("content_light", {"max_cll": 1000.5, "max_fall": 400}),
        ("content_light", {"max_cll": 1000}),
        ("color", {"primaries": "bt2020", "unknown_field": "x"}),
        ("color", {"primaries": ""}),
        ("vfr", "yes"),
    ],
)
def test_probe_info_hdr_fields_reject_invalid_values(field: str, value) -> None:
    v = validator_for("defs/probe-info.schema.json")
    assert errors(v, {**_probe_info_example(), field: value})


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


# --------------------------------------------------------------------------
# Queries (Request/Reply)
# --------------------------------------------------------------------------


def test_queries_unique_and_complete() -> None:
    assert len({q["subject"] for q in QUERIES}) == len(QUERIES)
    for q in QUERIES:
        assert q["subject"] == f"vp.{q['name']}"
        for side in ("request", "response"):
            assert q[f"{side}_schema"] == f"queries/{q['name']}.{side}.v{q['version']}.schema.json"
            assert q[f"{side}_example"] == f"examples/queries/{q['name']}.{side}.v{q['version']}.json"
            assert (SCHEMAS / q[f"{side}_schema"]).is_file()
            assert (SCHEMAS / q[f"{side}_example"]).is_file()
        assert q["requesters"] and q["responder"] not in q["requesters"]
        assert q["responder"] in {"catalog", "matcher"}
        assert q["subject"] not in {e["subject"] for e in ENTRIES}


def test_every_query_file_is_in_catalog() -> None:
    schemas = {q[f"{s}_schema"] for q in QUERIES for s in ("request", "response")}
    examples = {q[f"{s}_example"] for q in QUERIES for s in ("request", "response")}
    assert schemas == {str(p.relative_to(SCHEMAS)) for p in query_schema_files()}
    assert examples == {str(p.relative_to(SCHEMAS)) for p in SCHEMAS.glob("examples/queries/*.json")}


def test_readme_queries_table_matches_catalog() -> None:
    rows = {k: v for k, v in readme_rows().items() if len(v) == 4}
    assert set(rows) == {q["subject"] for q in QUERIES}
    for q in QUERIES:
        req, resp, requesters, responder = rows[q["subject"]]
        assert req == f"[`{q['request_schema']}`]({q['request_schema']})"
        assert resp == f"[`{q['response_schema']}`]({q['response_schema']})"
        assert requesters == ", ".join(q["requesters"])
        assert responder == q["responder"]


QUERY_SIDES = [(q, s) for q in QUERIES for s in ("request", "response")]
QUERY_IDS = [f"{q['name']}.{s}" for q, s in QUERY_SIDES]


@pytest.mark.parametrize("q,side", QUERY_SIDES, ids=QUERY_IDS)
def test_query_examples_are_valid(q: dict, side: str) -> None:
    body = load(SCHEMAS / q[f"{side}_example"])
    assert errors(validator_for(q[f"{side}_schema"]), body) == []


@pytest.mark.parametrize("q,side", QUERY_SIDES, ids=QUERY_IDS)
def test_query_unknown_property_is_rejected(q: dict, side: str) -> None:
    body = load(SCHEMAS / q[f"{side}_example"])
    body["unexpected_field"] = 1
    assert errors(validator_for(q[f"{side}_schema"]), body)


@pytest.mark.parametrize("max_frames,ok", [(0, False), (1, True), (40000, True), (40001, False)])
def test_hashes_export_max_frames_bounds(max_frames: int, ok: bool) -> None:
    v = validator_for("queries/catalog.hashes.export.request.v1.schema.json")
    assert (errors(v, {"max_frames": max_frames}) == []) is ok


def test_hashes_export_request_rejects_bad_cursor() -> None:
    v = validator_for("queries/catalog.hashes.export.request.v1.schema.json")
    assert errors(v, {"cursor": ""})
    assert errors(v, {"cursor": "x" * 201})
    assert errors(v, {"include_inactive": "yes"})


def test_hashes_export_response_rejects_invalid_hash_and_id() -> None:
    q = next(q for q in QUERIES if q["name"] == "catalog.hashes.export")
    v = validator_for(q["response_schema"])
    base = load(SCHEMAS / q["response_example"])
    bad_hash = copy.deepcopy(base)
    bad_hash["videos"][0]["frames"][0]["pdq_hash"] = "A" * 64
    assert errors(v, bad_hash)
    bad_id = copy.deepcopy(base)
    bad_id["videos"][0]["video_id"] = "not-a-ulid"
    assert errors(v, bad_id)


def test_video_get_request_rejects_non_ulid() -> None:
    v = validator_for("queries/catalog.video.get.request.v1.schema.json")
    assert errors(v, {"video_id": "123"})
    assert errors(v, {})


def test_video_get_response_source_rates() -> None:
    v = validator_for("queries/catalog.video.get.response.v1.schema.json")
    base = load(SCHEMAS / "examples/queries/catalog.video.get.response.v1.json")
    assert errors(v, base) == []
    for key, value in [
        ("audio_channels", 0),
        ("audio_bitrate", -1),
        ("video_bitrate", -1),
        ("audio_channels", 2.5),
    ]:
        bad = copy.deepcopy(base)
        bad["source"][key] = value
        assert errors(v, bad), (key, value)


def test_artists_list_request_is_empty_object() -> None:
    v = validator_for("queries/catalog.artists.list.request.v1.schema.json")
    assert errors(v, {}) == []
    assert errors(v, {"filter": "x"})


def test_recheck_request_rejects_rehashing_params_and_bad_ids() -> None:
    v = validator_for("queries/matcher.recheck.request.v1.schema.json")
    ids = ["01JD7W3K5Q8Z9X2M4N6P8R0T1V"]
    assert errors(v, {"video_ids": ids}) == []
    assert errors(v, {"video_ids": []})
    assert errors(v, {"video_ids": ids * 2})
    assert errors(v, {"video_ids": ["x"]})
    assert errors(v, {"video_ids": ids, "thresholds": {"sample_interval_s": 1.0}})
    assert errors(v, {"video_ids": ids, "thresholds": {"frame_dedupe_distance": 10}})
    assert errors(v, {"video_ids": ids, "thresholds": {"match_percent_duplicate": 101}})
    assert errors(v, {"video_ids": ids, "sample_size": 0})


def test_recheck_request_distance_tolerance_upper_bound() -> None:
    v = validator_for("queries/matcher.recheck.request.v1.schema.json")
    ids = ["01JD7W3K5Q8Z9X2M4N6P8R0T1V"]
    assert errors(v, {"video_ids": ids, "thresholds": {"distance_tolerance": 255}}) == []
    assert errors(v, {"video_ids": ids, "thresholds": {"distance_tolerance": 256}})


def test_recheck_request_limits_video_count() -> None:
    v = validator_for("queries/matcher.recheck.request.v1.schema.json")
    ids = [f"01JD7W3K5Q8Z9X2M4N6P8R{n:04d}" for n in range(101)]
    assert errors(v, {"video_ids": ids[:100]}) == []
    assert errors(v, {"video_ids": ids})


def test_recheck_response_requires_full_thresholds() -> None:
    q = next(q for q in QUERIES if q["name"] == "matcher.recheck")
    v = validator_for(q["response_schema"])
    body = load(SCHEMAS / q["response_example"])
    del body["thresholds"]["candidate_min_hits"]
    assert errors(v, body)


# --------------------------------------------------------------------------
# v0.7: Sortierung vor Encoding, Encode-Auswahl, Einsetzen der kodierten Fassung
# --------------------------------------------------------------------------

V07_FIELDS = {
    "encode.requested": ["source_sha256"],
    "verify.completed": ["source_sha256"],
    "sort.completed": ["remuxed", "sha256", "result", "warnings"],
    "sort.unorganized": ["remuxed", "sha256", "result", "warnings"],
}


@pytest.mark.parametrize("type_", sorted(V07_FIELDS))
def test_v06_payloads_stay_valid(type_: str) -> None:
    entry = next(e for e in ENTRIES if e["type"] == type_)
    data = copy.deepcopy(load(SCHEMAS / entry["example"])["data"])
    for field in V07_FIELDS[type_]:
        data.pop(field, None)
    assert errors(validator_for(entry["schema"]), data) == []


def test_video_get_response_v06_payload_stays_valid_and_encode_status_enum() -> None:
    v = validator_for("queries/catalog.video.get.response.v1.schema.json")
    base = load(SCHEMAS / "examples/queries/catalog.video.get.response.v1.json")
    for field in ("encode_status", "encode_status_event_id"):
        base.pop(field, None)
    assert errors(v, base) == []
    for status in ["NONE", "QUEUED", "ENCODING", "DONE", "SKIPPED", "FAILED", "EXCLUDED"]:
        assert errors(v, {**base, "encode_status": status}) == [], status
    assert errors(v, {**base, "encode_status": "QUEUD"})
    assert errors(v, {**base, "encode_status_event_id": "x"})


def _example_data(type_: str) -> dict:
    return copy.deepcopy(load(SCHEMAS / "examples" / f"{type_}.v1.json")["data"])


def test_library_reencoded_outcome_requirements() -> None:
    v = validator_for("events/library.reencoded.v1.schema.json")
    applied = _example_data("library.reencoded")
    assert errors(v, applied) == []
    for field in ("path", "sha256", "result", "settings", "size_before", "size_after", "encode_seconds"):
        bad = {k: x for k, x in applied.items() if k != field}
        assert errors(v, bad), field
    discarded = {
        "video_id": applied["video_id"],
        "outcome": "discarded",
        "profile": applied["profile"],
        "previous_path": applied["previous_path"],
        "reason": "SOURCE_CHANGED",
    }
    assert errors(v, discarded) == []
    assert errors(v, {k: x for k, x in discarded.items() if k != "reason"})
    assert errors(v, {**discarded, "reason": "UNKNOWN"})
    assert errors(v, {**discarded, "outcome": "kept"})


def test_encode_select_profile_only_with_queue() -> None:
    v = validator_for("commands/encode.select.v1.schema.json")
    base = {"video_id": "01JD7W3K5Q8Z9X2M4N6P8R0T1V", "requested_by": "admin"}
    assert errors(v, {**base, "action": "queue"}) == []
    assert errors(v, {**base, "action": "queue", "profile": "av1-xav"}) == []
    for action in ("exclude", "include"):
        assert errors(v, {**base, "action": action}) == []
        assert errors(v, {**base, "action": action, "profile": "av1-xav"}), action
    assert errors(v, {**base, "action": "reencode"})


def test_encode_scheduled_reason_enum() -> None:
    v = validator_for("events/encode.scheduled.v1.schema.json")
    data = _example_data("encode.scheduled")
    for reason in ("rule", "manual", "retry"):
        assert errors(v, {**data, "reason": reason}) == [], reason
    assert errors(v, {**data, "reason": "auto"})


def test_encode_skipped_reason_enum_and_bounds() -> None:
    v = validator_for("events/encode.skipped.v1.schema.json")
    data = _example_data("encode.skipped")
    assert errors(v, {**data, "reason": "TOO_BIG"})
    assert errors(v, {**data, "source_size_bytes": -1})
    assert errors(v, {**data, "min_saving_percent": 101})


def test_encode_status_def_matches_design_doc() -> None:
    v = validator_for("defs/encode-status.schema.json")
    assert errors(v, "QUEUED") == []
    assert errors(v, "queued")


def test_sort_requested_requires_probe_and_path() -> None:
    v = validator_for("commands/sort.requested.v1.schema.json")
    data = _example_data("sort.requested")
    for field in ("video_id", "path", "original_name", "source_probe"):
        assert errors(v, {k: x for k, x in data.items() if k != field}), field
    for field in ("inbox_relpath", "replaces_video_id", "sha256"):
        assert errors(v, {k: x for k, x in data.items() if k != field}) == [], field


def test_log_batch_limits() -> None:
    entry = next(e for e in ENTRIES if e["type"] == "log.batch")
    validator = validator_for(entry["schema"])
    example = load(SCHEMAS / entry["example"])["data"]
    record = example["records"][0]

    def with_records(records: list) -> dict:
        return {**example, "records": records}

    assert errors(validator, with_records([record] * 500)) == []
    assert errors(validator, with_records([record] * 501)) != []
    assert errors(validator, with_records([])) != []
    assert errors(validator, {**example, "dropped": -1}) != []
    assert errors(validator, with_records([{**record, "level": "FATAL"}])) != []
    assert errors(validator, with_records([{**record, "video_id": "not-a-ulid"}])) != []
    assert errors(validator, with_records([{**record, "message": "x" * 8193}])) != []
    assert errors(validator, with_records([{**record, "target": "x" * 257}])) != []
    assert errors(validator, with_records([{**record, "fields": {"a": ["list"]}}])) != []
    assert errors(validator, with_records([{**record, "fields": {"a": "x" * 1025}}])) != []
    too_many = {f"f{i}": i for i in range(33)}
    assert errors(validator, with_records([{**record, "fields": too_many}])) != []
    assert errors(validator, with_records([{**record, "unexpected": 1}])) != []
