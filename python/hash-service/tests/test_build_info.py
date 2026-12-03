"""Build commit lookup (#367)."""

from __future__ import annotations

import subprocess

import pytest

from hash_service import build_info

FULL = "0123456789abcdef0123456789abcdef01234567"


@pytest.fixture(autouse=True)
def _fresh_cache():
    build_info.commit.cache_clear()
    yield
    build_info.commit.cache_clear()


@pytest.mark.parametrize(
    ("value", "expected"),
    [
        (FULL, "0123456789ab"),
        ("abc1234", "abc1234"),
        ("0123456789abcdef0123-dirty", "0123456789ab-dirty"),
        (" ABCDEF1234\n", "abcdef1234"),
        ("", None),
        ("unknown", None),
        ("abc12", None),
        ("xyz1234567", None),
        ("a" * 41, None),
        ("-dirty", None),
    ],
)
def test_normalize(value, expected):
    assert build_info.normalize(value) == expected


def _file(monkeypatch, content):
    monkeypatch.setattr(build_info, "_from_file", lambda: build_info.normalize(content))


def test_file_wins_over_git(monkeypatch):
    _file(monkeypatch, FULL)
    monkeypatch.setattr(build_info, "_from_git", lambda: "ffffffffffff")
    assert build_info.commit() == "0123456789ab"


def test_invalid_file_content_is_ignored(monkeypatch):
    _file(monkeypatch, "garbage")
    monkeypatch.setattr(build_info, "_from_git", lambda: "abcdef123456-dirty")
    assert build_info.commit() == "abcdef123456-dirty"


def test_unknown_without_file_and_git(monkeypatch):
    monkeypatch.setattr(build_info, "_from_file", lambda: None)
    monkeypatch.setattr(build_info, "_from_git", lambda: None)
    assert build_info.commit() == "unknown"


def test_from_file_reads_package_resource(monkeypatch, tmp_path):
    (tmp_path / "BUILD_COMMIT").write_text(FULL)

    class Res:
        def joinpath(self, name):
            return tmp_path / name

    monkeypatch.setattr(build_info.resources, "files", lambda _pkg: Res())
    assert build_info._from_file() == "0123456789ab"
    (tmp_path / "BUILD_COMMIT").write_text("nope")
    assert build_info._from_file() is None
    (tmp_path / "BUILD_COMMIT").unlink()
    assert build_info._from_file() is None


def _git_stub(monkeypatch, outputs):
    def run(cmd, **_kw):
        out = outputs.get(cmd[1])
        if isinstance(out, Exception):
            raise out
        return subprocess.CompletedProcess(cmd, 0, stdout=out or "", stderr="")

    monkeypatch.setattr(build_info.subprocess, "run", run)


def test_git_fallback_clean_and_dirty(monkeypatch):
    _git_stub(monkeypatch, {"rev-parse": "0123456789ab\n", "status": ""})
    assert build_info._from_git() == "0123456789ab"
    _git_stub(monkeypatch, {"rev-parse": "0123456789ab\n", "status": " M x.py\n"})
    assert build_info._from_git() == "0123456789ab-dirty"


def test_git_failure_yields_none(monkeypatch):
    _git_stub(monkeypatch, {"rev-parse": FileNotFoundError("git")})
    assert build_info._from_git() is None
    _git_stub(monkeypatch, {"rev-parse": subprocess.TimeoutExpired("git", 2)})
    assert build_info._from_git() is None
    _git_stub(monkeypatch, {"rev-parse": "not a sha"})
    assert build_info._from_git() is None
