"""Fault injection restores the initial state, also on errors (no docker needed)."""

from __future__ import annotations

import json
import subprocess
from pathlib import Path

import pytest

from chaos.control import Control, parse_ps


class Recorder:
    def __init__(self, ps_stdout: str = "") -> None:
        self.calls: list[tuple[str, ...]] = []
        self.ps_stdout = ps_stdout

    def __call__(self, *args: str, check: bool = True) -> subprocess.CompletedProcess[str]:
        self.calls.append(args)
        out = self.ps_stdout if args[0] == "ps" else ""
        return subprocess.CompletedProcess(args, 0, out, "")


PS = json.dumps({"Name": "vp-e2e-encoder-1", "Networks": "vp-e2e_default,other"})


def make(tmp_path: Path, ps: str = PS) -> tuple[Control, Recorder, Recorder, list[float]]:
    compose, docker, sleeps = Recorder(ps), Recorder(), []
    return Control(compose, tmp_path, docker=docker, sleep=sleeps.append), compose, docker, sleeps


def test_parse_ps_accepts_array_and_lines() -> None:
    row = {"Name": "a", "Networks": "n"}
    assert parse_ps(json.dumps([row])) == [row]
    assert parse_ps(json.dumps(row) + "\n" + json.dumps(row)) == [row, row]
    assert parse_ps("  \n") == []


def test_killed_order_and_start_on_error(tmp_path: Path) -> None:
    ctl, compose, _, sleeps = make(tmp_path)
    with pytest.raises(RuntimeError), ctl.killed("encoder", 3):
        assert compose.calls == [("kill", "-s", "SIGKILL", "encoder")]
        raise RuntimeError("test body failed")
    assert compose.calls == [("kill", "-s", "SIGKILL", "encoder"), ("start", "encoder")]
    assert sleeps == [3]


def test_restart_nats(tmp_path: Path) -> None:
    ctl, compose, _, _ = make(tmp_path)
    ctl.restart_nats()
    assert compose.calls == [("restart", "nats")]


def test_disconnect_reconnects_on_error(tmp_path: Path) -> None:
    ctl, _, docker, _ = make(tmp_path)
    with pytest.raises(RuntimeError), ctl.disconnected("encoder"):
        raise RuntimeError("boom")
    assert docker.calls == [
        ("network", "disconnect", "--force", "vp-e2e_default", "vp-e2e-encoder-1"),
        ("network", "disconnect", "--force", "other", "vp-e2e-encoder-1"),
        ("network", "connect", "--alias", "encoder", "vp-e2e_default", "vp-e2e-encoder-1"),
        ("network", "connect", "--alias", "encoder", "other", "vp-e2e-encoder-1"),
    ]


def test_disconnect_reconnects_what_was_cut_when_a_disconnect_fails(tmp_path: Path) -> None:
    ctl, _, docker, _ = make(tmp_path)
    real = docker.__call__

    def flaky(*args: str, check: bool = True):
        if args[:3] == ("network", "disconnect", "--force") and args[3] == "other":
            raise subprocess.CalledProcessError(1, args)
        return real(*args, check=check)

    ctl.docker = flaky  # type: ignore[assignment]
    with pytest.raises(subprocess.CalledProcessError), ctl.disconnected("encoder"):
        pass
    assert ("network", "connect", "--alias", "encoder", "vp-e2e_default", "vp-e2e-encoder-1") in (
        docker.calls
    )


def test_disconnect_without_network_fails(tmp_path: Path) -> None:
    ctl, _, docker, _ = make(tmp_path, ps="")
    with pytest.raises(RuntimeError), ctl.disconnected("encoder"):
        pass
    assert docker.calls == []


def test_disconnect_sleeps_inside(tmp_path: Path) -> None:
    ctl, _, docker, sleeps = make(tmp_path)
    ctl.disconnect("encoder", 30)
    assert sleeps == [30]
    assert len(docker.calls) == 4


def test_blocked_restores_mode_also_on_error(tmp_path: Path) -> None:
    ctl, _, _, _ = make(tmp_path)
    work = tmp_path / "work"
    work.mkdir()
    work.chmod(0o750)
    with pytest.raises(RuntimeError), ctl.blocked("work"):
        assert work.stat().st_mode & 0o777 == 0
        raise RuntimeError("boom")
    assert work.stat().st_mode & 0o7777 == 0o750


def test_block_data_restores_after_sleep(tmp_path: Path) -> None:
    ctl, _, _, sleeps = make(tmp_path)
    (tmp_path / "work").mkdir()
    ctl.block_data("work", 30)
    assert sleeps == [30]
    assert (tmp_path / "work").stat().st_mode & 0o700 == 0o700


def test_ensure_healthy_reports_failure(tmp_path: Path) -> None:
    ctl, compose, _, _ = make(tmp_path)
    assert ctl.ensure_healthy(10)
    assert compose.calls == [("up", "-d", "--wait", "--wait-timeout", "10")]
