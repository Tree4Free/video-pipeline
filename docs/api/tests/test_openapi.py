"""Contract checks for docs/api/openapi.yaml.

Run: pip install -r docs/api/requirements.txt && pytest docs/api
"""

from __future__ import annotations

import re
from pathlib import Path

import pytest
import yaml
from openapi_spec_validator import validate

API_DIR = Path(__file__).resolve().parents[1]
REPO = API_DIR.parents[1]
SPEC_PATH = API_DIR / "openapi.yaml"
README_PATH = API_DIR / "README.md"
WS_PATH = API_DIR / "websocket.md"
DESIGN_DOC = REPO / "docs" / "design-doc.md"

HTTP_METHODS = {"get", "put", "post", "delete", "patch"}
MUTATING = {"put", "post", "delete", "patch"}
# Areas that are not part of the design-doc 9 table but still valid.
EXTRA_AREAS = {"Anmeldung", "Logs", "System"}
# Operations that change state in the catalog only (no pipeline effect).
LOCAL_MUTATIONS = {"login", "logout", "testSortRules"}


@pytest.fixture(scope="module")
def spec() -> dict:
    return yaml.safe_load(SPEC_PATH.read_text(encoding="utf-8"))


def operations(spec: dict):
    for path, item in spec["paths"].items():
        for method, op in item.items():
            if method in HTTP_METHODS:
                yield path, method, op


def ui_areas_from_design_doc() -> list[str]:
    """Area names from the table in design-doc section 9."""
    text = DESIGN_DOC.read_text(encoding="utf-8")
    section = text.split("## 9. Web-UI", 1)[1].split("\n## ", 1)[0]
    return re.findall(r"^\| \*\*(.+?)\*\* \|", section, flags=re.MULTILINE)


def catalog_subjects() -> set[str]:
    """Subjects listed in the event catalog table (design-doc 4.3)."""
    text = DESIGN_DOC.read_text(encoding="utf-8")
    section = text.split("### 4.3 Event-Katalog", 1)[1].split("\n### ", 1)[0]
    subjects: set[str] = set()
    for cell in re.findall(r"^\| (.+?) \|", section, flags=re.MULTILINE):
        names = re.findall(r"`([^`]+)`", cell)
        base = None
        for name in names:
            if name.startswith("vp."):
                subjects.add(name)
                base = name.rsplit(".", 1)[0]
            elif name.startswith(".") and base:
                subjects.add(base + name)
    return subjects


def areas_of(op: dict) -> list[str]:
    area = op.get("x-ui-area")
    return area if isinstance(area, list) else [area]


def test_spec_is_valid_openapi_31(spec: dict) -> None:
    assert spec["openapi"].startswith("3.1")
    validate(spec)


def test_operation_ids_unique(spec: dict) -> None:
    ids = [op["operationId"] for _, _, op in operations(spec)]
    assert len(ids) == len(set(ids)), "duplicate operationId"


def test_design_doc_table_found() -> None:
    assert len(ui_areas_from_design_doc()) == 10


def test_every_operation_has_known_ui_area(spec: dict) -> None:
    known = set(ui_areas_from_design_doc()) | EXTRA_AREAS
    for path, method, op in operations(spec):
        assert "x-ui-area" in op, f"{method.upper()} {path}: x-ui-area missing"
        for area in areas_of(op):
            assert area in known, f"{method.upper()} {path}: unknown area {area!r}"


def test_every_ui_area_is_covered(spec: dict) -> None:
    covered = {a for _, _, op in operations(spec) for a in areas_of(op)}
    missing = set(ui_areas_from_design_doc()) - covered
    assert not missing, f"UI areas without endpoints: {sorted(missing)}"


def test_readme_coverage_table_matches_spec(spec: dict) -> None:
    """Every operation is listed in the area → endpoint table and vice versa."""
    readme = README_PATH.read_text(encoding="utf-8")
    table = readme.split("## Abdeckung der UI-Bereiche", 1)[1].split("\n## ", 1)[0]
    listed = set(re.findall(r"`(GET|POST|PUT|PATCH|DELETE) (/[^`]*)`", table))
    actual = {(m.upper(), p) for p, m, _ in operations(spec)}
    assert listed == actual, (
        f"missing in README: {sorted(actual - listed)}; "
        f"unknown in README: {sorted(listed - actual)}"
    )
    for area in ui_areas_from_design_doc():
        assert f"| **{area}** |" in table, f"README table lacks area {area}"


def test_every_operation_declares_nats_effect(spec: dict) -> None:
    for path, method, op in operations(spec):
        keys = {"x-nats", "x-nats-command", "x-nats-event", "x-nats-query"} & op.keys()
        assert len(keys) == 1, f"{method.upper()} {path}: exactly one x-nats* key"
        if "x-nats" in op:
            assert op["x-nats"] == "none"
            if method in MUTATING:
                assert op["operationId"] in LOCAL_MUTATIONS, (
                    f"{method.upper()} {path} mutates but declares no NATS subject"
                )


def test_commands_reference_known_subjects(spec: dict) -> None:
    known = catalog_subjects()
    assert "vp.duplicate.resolve" in known  # parser sanity check
    for path, method, op in operations(spec):
        for key, folder in (("x-nats-command", "commands"), ("x-nats-event", "events")):
            if key not in op:
                continue
            nats = op[key]
            subject = nats["subject"]
            assert re.fullmatch(r"vp(\.[a-z_]+)+", subject), subject
            expected = f"schemas/{folder}/{subject.removeprefix('vp.')}.v1.schema.json"
            assert nats["schema"] == expected, f"{method.upper()} {path}"
            pending = op.get("x-nats-pending")
            if pending is not None:
                assert re.fullmatch(r"#\d+", pending), f"{method.upper()} {path}"
            else:
                assert subject in known, (
                    f"{method.upper()} {path}: {subject} not in design-doc 4.3 "
                    "(mark x-nats-pending: '#<issue>' and open a schema issue)"
                )


def test_queries_reference_catalog_queries(spec: dict) -> None:
    import json

    queries = json.loads((REPO / "schemas" / "catalog.json").read_text(encoding="utf-8"))["queries"]
    subjects = {q["subject"] for q in queries}
    for path, method, op in operations(spec):
        if "x-nats-query" in op:
            assert op["x-nats-query"] in subjects, f"{method.upper()} {path}"
            assert f"`{op['x-nats-query']}`" in README_PATH.read_text(encoding="utf-8")


def test_commands_answer_202(spec: dict) -> None:
    for path, method, op in operations(spec):
        if "x-nats-command" in op:
            assert "202" in op["responses"], f"{method.upper()} {path}"


def test_command_descriptions_mention_subject_in_readme(spec: dict) -> None:
    readme = README_PATH.read_text(encoding="utf-8")
    for _, _, op in operations(spec):
        for key in ("x-nats-command", "x-nats-event"):
            if key in op:
                assert f"`{op[key]['subject']}`" in readme


def test_protected_by_default(spec: dict) -> None:
    assert spec["security"] == [{"sessionCookie": []}]
    public = {(p, m) for p, m, op in operations(spec) if op.get("security") == []}
    assert public == {("/auth/login", "post"), ("/health", "get")}
    for path, method, op in operations(spec):
        if (path, method) not in public:
            assert "401" in op["responses"], f"{method.upper()} {path}"


def test_websocket_doc_covers_message_kinds() -> None:
    text = WS_PATH.read_text(encoding="utf-8")
    for kind in (
        "subscribe",
        "unsubscribe",
        "event",
        "heartbeat",
        "progress",
        "log",
        "logs_dropped",
        "ping",
    ):
        assert f'"{kind}"' in text, f"websocket.md lacks message type {kind}"
