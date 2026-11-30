"""CLI: Rollen und sauberes Beenden per SIGTERM."""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest

from hash_service.__main__ import main

SRC = Path(__file__).resolve().parents[1] / "src"


def test_version_flag_prints_and_exits_without_starting(capsys):
    with pytest.raises(SystemExit) as e:
        main(["--version"])
    assert e.value.code == 0
    assert capsys.readouterr().out.startswith("vp-hash-service ")


def test_help_lists_both_roles(capsys):
    with pytest.raises(SystemExit) as e:
        main(["--help"])
    assert e.value.code == 0
    assert "{worker,matcher}" in capsys.readouterr().out


def test_unknown_role_rejected():
    with pytest.raises(SystemExit) as e:
        main(["bogus"])
    assert e.value.code == 2


def test_startup_failure_exit_code_1():
    env = {
        **os.environ,
        "PYTHONPATH": str(SRC),
        "VP_NATS_URL": "nats://127.0.0.1:1",
        "VP_NATS_CONNECT_TIMEOUT_S": "2",
    }
    p = subprocess.run(
        [sys.executable, "-m", "hash_service", "worker"],
        env=env,
        capture_output=True,
        text=True,
        timeout=60,
    )
    assert p.returncode == 1
    assert "startup failed" in p.stderr
