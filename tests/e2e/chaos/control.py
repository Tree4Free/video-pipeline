"""Fault injection for the chaos tests (Issue #50).

Every fault is a context manager (or wraps one) and restores the initial state in ``finally``,
also when the test body fails. All docker access goes through two injected callables so the
unit tests run with fakes:

- ``compose(*args, check=True)``: ``docker compose -p vp-e2e ... <args>`` with the stack's
  environment (``conftest.compose``).
- ``docker(*args, check=True)``: plain ``docker <args>``.

``block_data`` approximates "SMB share unreachable" by ``chmod 000`` on a directory of the data
folder on the host. The containers run as ``VP_UID`` (the host user), not as root, so they get
``EACCES`` exactly like on a share that went away. Root on the host would bypass the mode, so
the scenario is skipped there. A real SMB drop (and sleep of the Mac) is not simulated, see
``README.md``.
"""

from __future__ import annotations

import json
import subprocess
import time
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from pathlib import Path
from typing import Any, Protocol


class Runner(Protocol):
    def __call__(self, *args: str, check: bool = True) -> subprocess.CompletedProcess[str]: ...


def docker_cli(*args: str, check: bool = True) -> subprocess.CompletedProcess[str]:
    return subprocess.run(["docker", *args], check=check, capture_output=True, text=True)


def parse_ps(output: str) -> list[dict[str, Any]]:
    """``compose ps --format json`` prints a JSON array or one object per line."""
    text = output.strip()
    if not text:
        return []
    if text.startswith("["):
        return json.loads(text)
    return [json.loads(line) for line in text.splitlines() if line.strip()]


class Control:
    def __init__(
        self,
        compose: Runner,
        data_dir: Path,
        *,
        docker: Runner = docker_cli,
        sleep: Callable[[float], None] = time.sleep,
    ) -> None:
        self.compose = compose
        self.docker = docker
        self.data_dir = data_dir
        self.sleep = sleep

    # -- processes ---------------------------------------------------------------------
    def kill(self, service: str) -> None:
        """``kill -9`` of the service's container (no graceful shutdown)."""
        self.compose("kill", "-s", "SIGKILL", service)

    def start(self, service: str) -> None:
        # `restart: unless-stopped` may already have revived the container; start is a no-op then
        self.compose("start", service)

    @contextmanager
    def killed(self, service: str, delay: float = 3.0) -> Iterator[None]:
        """SIGKILL, wait ``delay`` seconds, start again (in ``finally``)."""
        self.kill(service)
        try:
            self.sleep(delay)
            yield
        finally:
            self.start(service)

    def restart_nats(self) -> None:
        self.compose("restart", "nats")

    def ensure_healthy(self, timeout: int = 300) -> bool:
        """``up -d --wait``: every service running and healthy again? Returns success."""
        res = self.compose("up", "-d", "--wait", "--wait-timeout", str(timeout), check=False)
        return res.returncode == 0

    # -- network -----------------------------------------------------------------------
    def _networks(self, service: str) -> list[tuple[str, str]]:
        """(container name, network name) of the service, from ``compose ps --format json``."""
        rows = parse_ps(self.compose("ps", "-a", "--format", "json", service).stdout)
        return [
            (row["Name"], net)
            for row in rows
            for net in str(row.get("Networks", "")).split(",")
            if net
        ]

    @contextmanager
    def disconnected(self, service: str) -> Iterator[None]:
        """Cut the service from its docker networks; reconnect (with its DNS alias) after."""
        pairs = self._networks(service)
        if not pairs:
            raise RuntimeError(f"no network found for service {service!r}")
        done: list[tuple[str, str]] = []
        try:
            for container, net in pairs:
                self.docker("network", "disconnect", "--force", net, container)
                done.append((container, net))
            yield
        finally:
            for container, net in done:
                self.docker("network", "connect", "--alias", service, net, container, check=False)

    def disconnect(self, service: str, seconds: float) -> None:
        with self.disconnected(service):
            self.sleep(seconds)

    # -- storage -----------------------------------------------------------------------
    @contextmanager
    def blocked(self, subdir: str) -> Iterator[None]:
        """``chmod 000`` on ``<data_dir>/<subdir>``; the previous mode is restored after."""
        target = self.data_dir / subdir
        mode = target.stat().st_mode & 0o7777
        target.chmod(0o000)
        try:
            yield
        finally:
            target.chmod(mode)

    def block_data(self, subdir: str, seconds: float) -> None:
        with self.blocked(subdir):
            self.sleep(seconds)
