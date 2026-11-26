"""Gemeinsame Hilfen: Compose-Ausgabe laden, Docker-Verfügbarkeit prüfen."""

import json
import os
import re
import shutil
import subprocess
from pathlib import Path

import pytest

TRUENAS = Path(__file__).resolve().parent.parent
COMPOSE = TRUENAS / "compose.yml"
ENV_EXAMPLE = TRUENAS / "vp.env.example"


def docker_usable() -> bool:
    if shutil.which("docker") is None:
        return False
    return (
        subprocess.run(
            ["docker", "compose", "version"], capture_output=True, check=False
        ).returncode
        == 0
    )


def require_or_skip(ok: bool, reason: str) -> None:
    if ok:
        return
    if os.environ.get("VP_REQUIRE_DOCKER") == "1":
        pytest.fail(reason)
    pytest.skip(reason)


def compose_config(*profiles: str) -> dict:
    require_or_skip(docker_usable(), "docker compose nicht verfügbar")
    cmd = ["docker", "compose", "-f", str(COMPOSE), "--env-file", str(ENV_EXAMPLE)]
    for p in profiles:
        cmd += ["--profile", p]
    cmd += ["config", "--format", "json"]
    return json.loads(
        subprocess.run(cmd, check=True, capture_output=True, text=True).stdout
    )


@pytest.fixture(scope="session")
def cfg() -> dict:
    return compose_config("qsv")


@pytest.fixture(scope="session")
def cfg_default() -> dict:
    return compose_config()


def referenced_variables(text: str) -> set[str]:
    return set(re.findall(r"\$\{([A-Z][A-Z0-9_]*)", text))
