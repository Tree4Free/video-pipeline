"""Roundtrip der generierten pydantic-Modelle gegen schemas/ (Issue #8)."""

import json
from pathlib import Path

import pytest
from pydantic import ValidationError

from hash_service.models import CATALOG, PAYLOADS, QUERIES, SUBJECTS, SchemaModel
from hash_service.models import generated as g

SCHEMAS = Path(__file__).resolve().parents[3] / "schemas"

CONFIG_MODELS: dict[str, type[SchemaModel]] = {
    "analyzer": g.AnalyzerConfig,
    "catalog": g.CatalogConfig,
    "encoder": g.EncoderConfig,
    "hash-service": g.HashServiceConfig,
    "sorter": g.SorterConfig,
}


def _load(path: Path):
    return json.loads(path.read_text(encoding="utf-8"))


def _dump(model: SchemaModel):
    return model.model_dump(mode="json", by_alias=True, exclude_unset=True)


def _assert_same(path: str, original, actual) -> None:
    """Gleichheit; Zahlen werden numerisch verglichen (`25` == `25.0`)."""
    if isinstance(original, dict):
        assert isinstance(actual, dict), path
        assert original.keys() == actual.keys(), path
        for key, value in original.items():
            _assert_same(f"{path}/{key}", value, actual[key])
    elif isinstance(original, list):
        assert isinstance(actual, list) and len(original) == len(actual), path
        for i, (a, b) in enumerate(zip(original, actual, strict=True)):
            _assert_same(f"{path}/{i}", a, b)
    elif isinstance(original, bool) or original is None or isinstance(original, str):
        assert original == actual, path
    else:
        assert float(original) == float(actual), path


@pytest.mark.parametrize("entry", CATALOG, ids=lambda e: f"{e.type}.v{e.version}")
def test_example_roundtrip(entry):
    example = _load(SCHEMAS / entry.example)
    envelope = g.Envelope.model_validate(example)
    assert envelope.type == entry.type
    assert envelope.version == entry.version

    payload = PAYLOADS[(entry.type, entry.version)].model_validate(example["data"])
    _assert_same(entry.type, example["data"], _dump(payload))
    # Umschlag ohne `data` (Datumsformat siehe unten) und Payload getrennt vergleichen.
    dumped = _dump(envelope)
    assert dumped.keys() == example.keys()
    assert dumped["data"] == example["data"]


@pytest.mark.parametrize("service", sorted(CONFIG_MODELS))
def test_config_example_roundtrip(service):
    example = _load(SCHEMAS / "examples" / "config" / f"{service}.json")
    model = CONFIG_MODELS[service].model_validate(example)
    _assert_same(service, example, _dump(model))


def test_config_examples_all_covered():
    on_disk = {p.stem for p in (SCHEMAS / "examples" / "config").glob("*.json")}
    assert on_disk == set(CONFIG_MODELS)


def test_registry_matches_catalog_json():
    entries = _load(SCHEMAS / "catalog.json")["entries"]
    assert len(CATALOG) == len(entries) == len(SUBJECTS) == len(PAYLOADS)
    for raw, entry in zip(entries, CATALOG, strict=True):
        assert entry.type == raw["type"]
        assert entry.version == raw["version"]
        assert entry.kind == raw["kind"]
        assert entry.stream == raw["stream"]
        assert entry.persistent == raw["persistent"]
        assert entry.schema == raw["schema"]
        assert entry.example == raw["example"]
        assert raw["subject"].startswith(entry.subject)
        assert SUBJECTS[entry.subject] is entry or entry.subject in SUBJECTS
        assert (entry.type, entry.version) in PAYLOADS


def test_registry_covers_all_schema_files():
    on_disk = {
        f"{d}/{p.name}" for d in ("events", "commands") for p in (SCHEMAS / d).glob("*.schema.json")
    }
    assert {e.schema for e in CATALOG} == on_disk


def test_subjects_without_profile_suffix():
    assert SUBJECTS["vp.encode.requested"].kind == "command"
    assert SUBJECTS["vp.encode.progress"].stream is None


@pytest.mark.parametrize("bad", ["/abs/x.mkv", "a/../b", "C:/x", "a//b", ""])
def test_logical_path_rejects_dotdot(bad):
    with pytest.raises(ValidationError):
        g.LogicalPath.model_validate(bad)
    assert g.LogicalPath.model_validate("work/01JD/original.mkv")


def test_envelope_rejects_unknown_field():
    example = _load(SCHEMAS / "examples" / "video.probed.v1.json")
    example["unexpected"] = True
    with pytest.raises(ValidationError):
        g.Envelope.model_validate(example)


@pytest.mark.parametrize("entry", QUERIES.values(), ids=lambda e: e.name)
@pytest.mark.parametrize("side", ["request", "response"])
def test_query_example_roundtrip(entry, side):
    raw = next(
        q for q in _load(SCHEMAS / "catalog.json")["queries"] if q["subject"] == entry.subject
    )
    example = _load(SCHEMAS / raw[f"{side}_example"])
    model = getattr(entry, side).model_validate(example)
    _assert_same(entry.name, example, _dump(model))


def test_queries_match_catalog_json():
    raw = _load(SCHEMAS / "catalog.json")["queries"]
    assert list(QUERIES) == [q["subject"] for q in raw]
    assert len(QUERIES) == 3
    for q in raw:
        entry = QUERIES[q["subject"]]
        assert (entry.name, entry.version) == (q["name"], q["version"])
        assert entry.request_schema == q["request_schema"]
        assert entry.response_schema == q["response_schema"]


def test_query_models_reject_invalid():
    entry = QUERIES["vp.catalog.hashes.export"]
    for bad in ({"max_frames": 0}, {"max_frames": 40001}, {"unknown": 1}, {"cursor": ""}):
        with pytest.raises(ValidationError):
            entry.request.model_validate(bad)
    with pytest.raises(ValidationError):
        QUERIES["vp.catalog.artists.list"].request.model_validate({"x": 1})
    with pytest.raises(ValidationError):
        QUERIES["vp.catalog.video.get"].request.model_validate({"video_id": "abc"})
