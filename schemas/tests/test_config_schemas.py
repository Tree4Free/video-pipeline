"""Tests für die Konfigurationsschemas unter schemas/config (Issue #2).

Prüft: Schemas sind gültig, jedes Feld hat einen Default, die Beispiel-
konfigurationen enthalten genau die Defaults, die Beispiele aus dem
Design-Doc (6.4, 7.3) validieren 1:1, und ungültige Werte werden abgewiesen.
"""

import copy
import json
import re
from pathlib import Path

import pytest
import yaml
from jsonschema import Draft202012Validator

SCHEMAS = Path(__file__).resolve().parent.parent
REPO = SCHEMAS.parent
CONFIG_DIR = SCHEMAS / "config"
EXAMPLES_DIR = SCHEMAS / "examples" / "config"
DESIGN_DOC = REPO / "docs" / "design-doc.md"

SERVICES = ["analyzer", "hash-service", "encoder", "sorter", "catalog"]


def load_schema(service: str) -> dict:
    return json.loads((CONFIG_DIR / f"{service}.schema.json").read_text(encoding="utf-8"))


def load_example(service: str) -> dict:
    return json.loads((EXAMPLES_DIR / f"{service}.json").read_text(encoding="utf-8"))


def validator(service: str) -> Draft202012Validator:
    return Draft202012Validator(load_schema(service))


def materialize_defaults(schema: dict) -> dict:
    """Baut aus den `default`-Werten eines Objekt-Schemas die vollständige Konfiguration."""
    result = {}
    for name, prop in schema.get("properties", {}).items():
        if prop.get("type") == "object" and "properties" in prop:
            result[name] = materialize_defaults(prop)
        else:
            result[name] = copy.deepcopy(prop["default"])
    return result


def leaf_properties(schema: dict, path: str = ""):
    for name, prop in schema.get("properties", {}).items():
        sub = f"{path}.{name}" if path else name
        if prop.get("type") == "object" and "properties" in prop:
            yield from leaf_properties(prop, sub)
        else:
            yield sub, prop


def design_doc_yaml(section: str) -> dict:
    """Liest den ersten YAML-Block unterhalb der Überschrift `### <section>`."""
    text = DESIGN_DOC.read_text(encoding="utf-8")
    start = text.index(f"### {section}")
    match = re.compile(r"```yaml\n(.*?)```", re.S).search(text, start)
    assert match, f"kein YAML-Block in Abschnitt {section}"
    return yaml.safe_load(match.group(1))


@pytest.mark.parametrize("service", SERVICES)
def test_schema_is_valid_draft_2020_12(service):
    Draft202012Validator.check_schema(load_schema(service))


@pytest.mark.parametrize("service", SERVICES)
def test_every_setting_has_a_default(service):
    missing = [path for path, prop in leaf_properties(load_schema(service)) if "default" not in prop]
    assert missing == []


@pytest.mark.parametrize("service", SERVICES)
def test_defaults_are_valid(service):
    schema = load_schema(service)
    v = Draft202012Validator(schema)
    defaults = materialize_defaults(schema)
    assert list(v.iter_errors(defaults)) == []
    # Ein leeres Dokument ist gültig: alle Felder sind optional und nehmen den Default an.
    assert list(v.iter_errors({})) == []


@pytest.mark.parametrize("service", SERVICES)
def test_example_contains_exactly_the_defaults(service):
    example = load_example(service)
    assert list(validator(service).iter_errors(example)) == []
    assert example == materialize_defaults(load_schema(service))


def test_encoder_profiles_from_design_doc_6_4_validate_1_to_1():
    doc = design_doc_yaml("6.4")
    config = {**doc["encoder"], "profiles": doc["profiles"]}
    assert list(validator("encoder").iter_errors(config)) == []
    example = load_example("encoder")
    assert example["profiles"] == doc["profiles"]
    for key, value in doc["encoder"].items():
        assert example[key] == value, key


def test_sorter_config_from_design_doc_7_3_validates_1_to_1():
    doc = design_doc_yaml("7.3")["sorter"]
    assert list(validator("sorter").iter_errors(doc)) == []
    example = load_example("sorter")
    for key, value in doc.items():
        assert example[key] == value, key


def test_thresholds_from_design_doc_5_5():
    hashing = load_example("hash-service")
    analyzer = load_example("analyzer")
    assert hashing["matching"]["distance_tolerance"] == 31
    assert hashing["matching"]["quality_tolerance"] == 50
    assert hashing["matching"]["candidate_min_hits"] == 8
    assert hashing["hashing"]["sample_interval_s"] == 1.0
    assert hashing["hashing"]["frame_dedupe_distance"] == 10
    assert analyzer["duplicate_decision"]["match_percent_duplicate"] == 80
    assert analyzer["duplicate_decision"]["match_percent_partial"] == 80


def test_quality_comparison_order_from_design_doc_5_7():
    criteria = load_example("analyzer")["quality_comparison"]["criteria"]
    assert [c["criterion"] for c in criteria] == [
        "resolution",
        "duration",
        "color_depth_hdr",
        "effective_quality",
        "audio",
    ]
    weights = [c["weight"] for c in criteria]
    # Jedes Gewicht übersteigt die Summe aller folgenden → strikte Reihenfolge.
    assert all(w > sum(weights[i + 1 :]) for i, w in enumerate(weights))


def test_encoder_default_profile_exists():
    example = load_example("encoder")
    assert example["default_profile"] in example["profiles"]


def test_analyzer_profile_rule_over_2160p():
    config = {"profile_rules": [{"when": {"min_height": 2161}, "profile": "av1-xav"}]}
    assert list(validator("analyzer").iter_errors(config)) == []


INVALID = [
    ("sorter", {"unorganized_fallback": "nein"}),
    ("analyzer", {"inbox": {"extensions": [".mp4"]}}),
    ("analyzer", {"inbox": {"extensions": []}}),
    ("analyzer", {"inbox": {"stability_period_s": 0}}),
    ("analyzer", {"duplicate_decision": {"match_percent_duplicate": 101}}),
    ("analyzer", {"quality_comparison": {"criteria": [{"criterion": "framerate"}]}}),
    (
        "analyzer",
        {
            "quality_comparison": {
                "criteria": [
                    {"criterion": "resolution", "weight": 16},
                    {"criterion": "resolution", "weight": 8},
                ]
            }
        },
    ),
    ("analyzer", {"profile_rules": [{"when": {}, "profile": "av1-xav"}]}),
    ("analyzer", {"profile_rules": [{"when": {"min_height": 2161}, "profile": "AV1 XAV"}]}),
    ("analyzer", {"unknown": 1}),
    ("hash-service", {"matching": {"distance_tolerance": -1}}),
    ("hash-service", {"matching": {"distance_tolerance": 256}}),
    ("hash-service", {"hashing": {"sample_interval_s": 0}}),
    ("hash-service", {"hashing": {"hwaccel": "cuda"}}),
    ("encoder", {"parallel_jobs": 0}),
    ("encoder", {"container": "avi"}),
    ("encoder", {"profiles": {}}),
    ("encoder", {"profiles": {"x": {"tool": "handbrake"}}}),
    ("encoder", {"profiles": {"x": {"speed": "slow"}}}),
    ("encoder", {"profiles": {"x": {"tool": "ffmpeg"}}}),
    ("encoder", {"profiles": {"x": {"tool": "ffmpeg", "vcodec": "libx265", "speed": "slow"}}}),
    ("encoder", {"profiles": {"x": {"tool": "svtav1-essential", "vcodec": "libsvtav1"}}}),
    ("encoder", {"profiles": {"x": {"tool": "svtav1-essential", "speed": "ultra"}}}),
    ("encoder", {"profiles": {"x": {"tool": "xav", "workers": 0}}}),
    ("encoder", {"profiles": {"x": {"tool": "xav", "target_quality": {"metric": "vmaf"}}}}),
    ("encoder", {"profiles": {"Bad.Name": {"tool": "xav"}}}),
    ("encoder", {"audio": {"transcode_codec": "mp3"}}),
    ("encoder", {"subtitles": {"image_subtitles": "burn_in"}}),
    ("encoder", {"max_retries": -1}),
    ("sorter", {"letter_groups": ["abc", "abc"]}),
    ("sorter", {"letter_groups": ["ABC"]}),
    ("sorter", {"library_root": "/data/library"}),
    ("sorter", {"collision": "overwrite"}),
    ("sorter", {"trash": {"auto_purge_after_days": 0}}),
    ("catalog", {"stuck_jobs": {"state_timeouts_s": {"STORED": 3600}}}),
    ("catalog", {"stuck_jobs": {"default_timeout_s": 10}}),
    ("catalog", {"stuck_jobs": {"watchdog": {"encoding_liveness_s": 120}}}),
    ("catalog", {"stuck_jobs": {"watchdog": {"max_auto_retries": -1}}}),
    ("catalog", {"stuck_jobs": {"watchdog": {"interval_s": 5}}}),
    ("catalog", {"stuck_jobs": {"watchdog": {"enabled": "yes"}}}),
    ("catalog", {"stuck_jobs": {"watchdog": {"unknown": 1}}}),
    ("catalog", {"logs": {"retention_days": 0}}),
    ("catalog", {"logs": {"max_rows": 999}}),
    ("catalog", {"logs": {"unknown": 1}}),
    ("analyzer", {"encode_policy": {"mode": "auto"}}),
    ("analyzer", {"encode_policy": {"mode": False}}),
    ("analyzer", {"encode_policy": {"min_bits_per_pixel": -1}}),
    ("analyzer", {"encode_policy": {"min_size_mb": -1}}),
    ("analyzer", {"encode_policy": {"skip_codecs": ["AV1"]}}),
    ("analyzer", {"encode_policy": {"unknown": 1}}),
    ("encoder", {"min_saving_percent": 100}),
    ("encoder", {"min_saving_percent": -1}),
    ("sorter", {"remux_to_mp4": "ja"}),
]


@pytest.mark.parametrize(("service", "config"), INVALID)
def test_invalid_config_is_rejected(service, config):
    assert list(validator(service).iter_errors(config)) != []


def test_xav_target_quality_object_is_accepted():
    config = {
        "profiles": {
            "av1-xav": {"tool": "xav", "target_quality": {"metric": "cvvdp", "target": 0.95}}
        }
    }
    assert list(validator("encoder").iter_errors(config)) == []


def test_encode_policy_from_design_doc_6_8_validates_1_to_1():
    doc = design_doc_yaml("6.8")
    assert list(validator("analyzer").iter_errors(doc["analyzer"])) == []
    assert list(validator("encoder").iter_errors(doc["encoder"])) == []
    assert load_example("analyzer")["encode_policy"] == doc["analyzer"]["encode_policy"]
    assert load_example("encoder")["min_saving_percent"] == doc["encoder"]["min_saving_percent"]


def test_retired_encoder_keys_rejected_by_schema():
    # Retired in v0.7 (#340); tolerance for stored old values lives in the loader.
    for key, value in (
        ("skip_if_already_efficient", True),
        ("already_efficient", {"video_codecs": ["av1"]}),
    ):
        assert list(validator("encoder").iter_errors({key: value})) != []
    props = load_schema("encoder")["properties"]
    assert "skip_if_already_efficient" not in props
    assert "already_efficient" not in props
