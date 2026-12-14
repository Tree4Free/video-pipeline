"""Fixtures for the end-to-end tests (Issue #49).

Two modes:

- Default: start the dev stack (``deploy/dev/compose.yml``, profile ``pipeline``) with a
  temporary data directory and tear it down with ``down -v`` afterwards.
- ``VP_E2E_URL`` set (e.g. ``http://127.0.0.1:8080/api/v1``): test against a running stack.
  ``VP_E2E_DATA_DIR`` must then point to the stack's data directory (``/data``).

``VP_E2E_NO_BUILD=1`` starts the stack from images that are already present (CI builds them
once in a separate job) instead of ``up --build``.

Without docker (or ffmpeg) the stack tests are skipped; with ``VP_REQUIRE_DOCKER=1``
they fail instead. On failures the service logs end up in ``tests/e2e/.logs/``.
"""

from __future__ import annotations

import os
import shutil
import socket
import subprocess
import time
from collections.abc import Callable, Iterator
from dataclasses import dataclass, field
from pathlib import Path

import httpx
import pytest

from api import Api
from media import ffmpeg_usable
from scenarios import Batch, submit_batch

E2E_DIR = Path(__file__).resolve().parent
REPO_ROOT = E2E_DIR.parents[1]
COMPOSE_FILE = REPO_ROOT / "deploy" / "dev" / "compose.yml"
LOG_DIR = E2E_DIR / ".logs"
PROJECT = "vp-e2e"
UP_TIMEOUT_S = 900  # includes the image builds on a cold cache
UP_TIMEOUT_NO_BUILD_S = 180  # images are already there: only the start itself

_failed = False


@pytest.hookimpl(hookwrapper=True)
def pytest_runtest_makereport(item, call):
    global _failed
    outcome = yield
    if outcome.get_result().failed:
        _failed = True


def docker_usable() -> bool:
    """docker CLI, compose plugin and a reachable daemon."""
    if shutil.which("docker") is None:
        return False
    for args in (["compose", "version"], ["info"]):
        if subprocess.run(["docker", *args], capture_output=True, check=False).returncode:
            return False
    return True


def require_or_skip(ok: bool, reason: str) -> None:
    if ok:
        return
    if os.environ.get("VP_REQUIRE_DOCKER") == "1":
        pytest.fail(reason)
    pytest.skip(reason)


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


@dataclass
class Stack:
    base_url: str
    data_dir: Path
    # compose environment of a stack started by the fixture; empty for an external stack
    env: dict[str, str] = field(default_factory=dict)


def _compose(env: dict[str, str], *args: str, check: bool = True):
    cmd = [
        "docker",
        "compose",
        "-p",
        PROJECT,
        "-f",
        str(COMPOSE_FILE),
        "--profile",
        "pipeline",
    ]
    return subprocess.run(
        [*cmd, *args],
        env={**os.environ, **env},
        check=check,
        capture_output=True,
        text=True,
    )


compose = _compose  # public name for helpers (chaos tests, Issue #50)


def _wait_healthy(base_url: str, timeout: float = 180.0) -> None:
    deadline = time.monotonic() + timeout
    last = ""
    while time.monotonic() < deadline:
        try:
            if httpx.get(f"{base_url}/health", timeout=3).status_code == 200:
                return
        except httpx.HTTPError as e:
            last = str(e)
        time.sleep(1)
    pytest.fail(f"catalog did not become healthy at {base_url}: {last}")


@pytest.fixture(scope="session")
def stack(tmp_path_factory: pytest.TempPathFactory) -> Iterator[Stack]:
    require_or_skip(ffmpeg_usable(), "ffmpeg/ffprobe not available on the host")
    url = os.environ.get("VP_E2E_URL")
    if url:
        data = os.environ.get("VP_E2E_DATA_DIR")
        if not data:
            pytest.fail("VP_E2E_URL requires VP_E2E_DATA_DIR (data directory of the stack)")
        _wait_healthy(url)
        yield Stack(url.rstrip("/"), Path(data))
        return

    require_or_skip(docker_usable(), "docker compose not available")
    data_dir = tmp_path_factory.mktemp("vp-data")
    ui_port = free_port()
    env = {
        "VP_DATA_DIR": str(data_dir),
        "VP_UI_PORT": str(ui_port),
        "VP_NATS_PORT": str(free_port()),
        "VP_NATS_MONITOR_PORT": str(free_port()),
        # data directory is owned by the host user so that tests can write to the inbox
        "VP_UID": str(os.getuid()),
        "VP_GID": str(os.getgid()),
    }
    try:
        no_build = os.environ.get("VP_E2E_NO_BUILD") == "1"
        # --no-build: never fall back to a (slow, uncached) build when an image is missing;
        # third-party images (nats, alpine, nats-box) are still pulled
        build = ["--no-build"] if no_build else ["--build"]
        up_timeout = UP_TIMEOUT_NO_BUILD_S if no_build else UP_TIMEOUT_S
        up = _compose(
            env,
            "up",
            "-d",
            *build,
            "--wait",
            "--wait-timeout",
            str(up_timeout),
            check=False,
        )
        if up.returncode != 0:
            _save_logs(env)
            pytest.fail(f"docker compose up failed:\n{up.stdout}\n{up.stderr}")
        base_url = f"http://127.0.0.1:{ui_port}/api/v1"
        _wait_healthy(base_url)
        yield Stack(base_url, data_dir, env)
    finally:
        if _failed:
            _save_logs(env)
        _compose(env, "down", "-v", "--remove-orphans", check=False)


def _save_logs(env: dict[str, str]) -> None:
    LOG_DIR.mkdir(exist_ok=True)
    logs = _compose(env, "logs", "--no-color", "--timestamps", check=False)
    (LOG_DIR / "compose.log").write_text(logs.stdout + logs.stderr, encoding="utf-8")


@pytest.fixture(scope="session")
def data_dir(stack: Stack) -> Path:
    return stack.data_dir


@pytest.fixture(scope="session")
def api(stack: Stack) -> Iterator[Api]:
    client = Api(stack.base_url)
    client.login()
    yield client
    client.close()


@pytest.fixture(scope="session")
def batch(api: Api, data_dir: Path, tmp_path_factory: pytest.TempPathFactory) -> Batch:
    """All scenario inputs are in the inbox; the originals of the duplicate cases are stored."""
    return submit_batch(api, data_dir, tmp_path_factory.mktemp("vp-media"))


@pytest.fixture
def restore_settings(api: Api) -> Iterator[Callable[[str, dict], None]]:
    """Remembers the first value of every key changed through ``put`` and restores it."""
    original: dict[str, dict] = {}

    def put(key: str, value: dict) -> None:
        if key not in original:
            original[key] = api.get_setting(key)[0]["value"]
        api.put_setting(key, value, comment="e2e")

    yield put
    for key, value in original.items():
        api.put_setting(key, value, comment="e2e restore")


def pytest_configure(config: pytest.Config) -> None:
    config.addinivalue_line(
        "markers", "chaos: fault-injection scenarios (tests/e2e/chaos), run only with -m chaos"
    )


def pytest_collection_modifyitems(config: pytest.Config, items: list[pytest.Item]) -> None:
    """Chaos tests need ``-m chaos``; the coverage check runs last (it evaluates the rest)."""
    if "chaos" not in (config.getoption("-m") or ""):
        skip = pytest.mark.skip(reason="chaos scenario: run with -m chaos")
        for item in items:
            if item.get_closest_marker("chaos"):
                item.add_marker(skip)
    items.sort(key=lambda i: i.path.name == "test_coverage.py")
