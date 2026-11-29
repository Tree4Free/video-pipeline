"""Seed files in deploy/dev/config validate against schemas/config (no docker needed)."""

from __future__ import annotations

import json
from pathlib import Path

import pytest
from jsonschema import Draft202012Validator

REPO_ROOT = Path(__file__).resolve().parents[2]
SEED_DIR = REPO_ROOT / "deploy" / "dev" / "config"
SCHEMA_DIR = REPO_ROOT / "schemas" / "config"

SEEDS = sorted(SEED_DIR.glob("*.json"))


def test_seed_files_exist() -> None:
    assert {p.stem for p in SEEDS} >= {"analyzer", "encoder"}


@pytest.mark.parametrize("seed", SEEDS, ids=lambda p: p.stem)
def test_seed_matches_schema(seed: Path) -> None:
    schema_path = SCHEMA_DIR / f"{seed.stem}.schema.json"
    assert schema_path.exists(), f"no schema for key {seed.stem!r}"
    schema = json.loads(schema_path.read_text(encoding="utf-8"))
    Draft202012Validator.check_schema(schema)
    errors = list(
        Draft202012Validator(schema).iter_errors(json.loads(seed.read_text()))
    )
    assert not errors, "\n".join(f"{list(e.path)}: {e.message}" for e in errors)


def test_encoder_default_profile_is_defined() -> None:
    cfg = json.loads((SEED_DIR / "encoder.json").read_text(encoding="utf-8"))
    assert cfg["default_profile"] in cfg["profiles"]
