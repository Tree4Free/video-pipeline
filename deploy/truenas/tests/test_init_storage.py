"""Prüft init-storage.sh in einem Temp-Verzeichnis (nur POSIX-sh nötig)."""

import os
import shutil
import subprocess
from pathlib import Path

import pytest
from conftest import TRUENAS, require_or_skip

SCRIPT = TRUENAS / "init-storage.sh"
EXPECTED = [
    "inbox", "work", "staging", "duplicates", "rejected", "trash",
    "library/_Unsortiert", *[f"library/{g}" for g in
    ("abc", "def", "ghi", "jkl", "mno", "pqrs", "tuv", "wxyz", "0-9")],
]  # fmt: skip


def run(root: Path, env_extra: dict | None = None, path: str | None = None):
    require_or_skip(shutil.which("sh") is not None, "sh fehlt")
    env = {
        "PATH": path or os.environ["PATH"],
        "VP_DATA_DIR": str(root),
        "VP_UID": str(os.getuid()),
        "VP_GID": str(os.getgid()),
        **(env_extra or {}),
    }
    return subprocess.run(
        ["sh", str(SCRIPT)], env=env, capture_output=True, text=True, check=False
    )


def snapshot(root: Path):
    return sorted((str(p.relative_to(root)), p.stat().st_mode) for p in root.rglob("*"))


def test_creates_all_directories(tmp_path):
    r = run(tmp_path)
    assert r.returncode == 0, r.stderr
    for d in EXPECTED:
        assert (tmp_path / d).is_dir(), d
        assert (tmp_path / d).stat().st_mode & 0o7777 == 0o2775, d


def test_idempotent(tmp_path):
    assert run(tmp_path).returncode == 0
    before = snapshot(tmp_path)
    assert run(tmp_path).returncode == 0
    assert snapshot(tmp_path) == before


def test_missing_root_fails(tmp_path):
    assert run(tmp_path / "nope").returncode != 0


def test_refuses_multiple_filesystems(tmp_path):
    # `stat` gemockt: library/abc meldet eine andere Geräte-ID
    bindir = tmp_path / "bin"
    bindir.mkdir()
    real = shutil.which("stat")
    fake = bindir / "stat"
    fake.write_text(
        f'#!/bin/sh\ncase "$3" in */library/abc) echo 999;; *) exec {real} "$@";; esac\n'
    )
    fake.chmod(0o755)
    root = tmp_path / "data"
    root.mkdir()
    r = run(root, path=f"{bindir}:{os.environ['PATH']}")
    assert r.returncode != 0
    assert "Dateisystem" in r.stderr


@pytest.mark.skipif(shutil.which("shellcheck") is None, reason="shellcheck fehlt")
def test_shellcheck_clean():
    assert subprocess.run(["shellcheck", str(SCRIPT)], check=False).returncode == 0
