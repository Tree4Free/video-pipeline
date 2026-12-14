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
    errors = list(Draft202012Validator(schema).iter_errors(json.loads(seed.read_text())))
    assert not errors, "\n".join(f"{list(e.path)}: {e.message}" for e in errors)


def test_encoder_default_profile_is_defined() -> None:
    cfg = json.loads((SEED_DIR / "encoder.json").read_text(encoding="utf-8"))
    assert cfg["default_profile"] in cfg["profiles"]


# -- dev-only fault hooks (Issue #181) must never reach production artefacts ---------------


def _text_files(root: Path) -> list[Path]:
    return [p for p in root.rglob("*") if p.is_file() and p.stat().st_size < 1_000_000]


@pytest.mark.parametrize("rel", ["deploy/truenas", "deploy/macos", "deploy/linux", "deploy/docker"])
def test_no_dev_faults_in_production_deploy(rel: str) -> None:
    for path in _text_files(REPO_ROOT / rel):
        text = path.read_text(encoding="utf-8", errors="ignore")
        assert "VP_DEV_FAULTS" not in text, path
        assert "dev-faults" not in text, path


def test_no_dev_faults_in_image_workflow() -> None:
    for wf in (REPO_ROOT / ".github" / "workflows").glob("*.yml"):
        if wf.name in {"images.yml", "release.yml"}:
            text = wf.read_text(encoding="utf-8")
            assert "VP_DEV_FAULTS" not in text and "dev-faults" not in text, wf


def test_encoder_feature_off_by_default() -> None:
    manifest = (REPO_ROOT / "crates" / "encoder" / "Cargo.toml").read_text(encoding="utf-8")
    assert "dev-faults = []" in manifest
    assert "default" not in manifest.split("[features]")[1].split("[dependencies]")[0]


def test_dev_faults_only_in_dev_compose() -> None:
    compose = (REPO_ROOT / "deploy" / "dev" / "compose.yml").read_text(encoding="utf-8")
    assert compose.count("VP_DEV_FAULTS") >= 2
    assert "&cargo-features vp-encoder/dev-faults" in compose
    assert compose.count("CARGO_FEATURES: *cargo-features") == 4
