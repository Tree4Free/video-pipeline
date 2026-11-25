"""Fixtures für die Runtime-Tests: echter nats-server mit JetStream (angelehnt an
deploy/nats/tests/conftest.py).

`nats-server` kommt aus `NATS_SERVER_BIN` oder `PATH`; ohne Binary werden die Tests
übersprungen, außer `VP_REQUIRE_NATS_SERVER=1` (CI) – dann schlagen sie fehl.
"""

from __future__ import annotations

import os
import shutil
import socket
import subprocess
import time
from collections.abc import Iterator
from dataclasses import dataclass
from pathlib import Path

import nats
import pytest

REPO_ROOT = Path(__file__).resolve().parents[4]
NATS_DIR = REPO_ROOT / "deploy" / "nats"
ENV_EXAMPLE = REPO_ROOT / "deploy" / "dev" / ".env.example"


def pytest_collection_modifyitems(items):
    for item in items:
        if "nats" in getattr(item, "fixturenames", ()) or any(
            f.startswith("nats_server") for f in getattr(item, "fixturenames", ())
        ):
            item.add_marker(pytest.mark.nats)


def _binary() -> str:
    binary = os.environ.get("NATS_SERVER_BIN") or shutil.which("nats-server")
    if binary:
        return binary
    if os.environ.get("VP_REQUIRE_NATS_SERVER") == "1":
        pytest.fail("nats-server nicht gefunden (NATS_SERVER_BIN oder PATH)")
    pytest.skip("nats-server nicht gefunden (NATS_SERVER_BIN oder PATH)")


def _free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def load_env_example() -> dict[str, str]:
    env = {}
    for line in ENV_EXAMPLE.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if line and not line.startswith("#"):
            key, _, value = line.partition("=")
            env[key.strip()] = value.strip()
    return env


@dataclass
class NatsServer:
    url: str
    store_dir: Path
    log: Path
    env: dict[str, str]
    conf: Path | None = None
    process: subprocess.Popen | None = None

    def password(self, user: str) -> str:
        return self.env[f"VP_NATS_{user.upper().replace('-', '_')}_PASSWORD"]

    def start(self) -> None:
        port = self.url.rsplit(":", 1)[1]
        args = [_binary(), "-a", "127.0.0.1", "-p", port, "-l", str(self.log)]
        if self.conf:
            args += ["-c", str(self.conf), "-m", str(_free_port())]
        else:
            # max_file_store explizit: sonst begrenzt der freie Plattenplatz (CI-Runner) die
            # Reservierung der Streams (max_bytes 10 GB) → "insufficient storage resources".
            plain = self.store_dir.parent / "plain.conf"
            plain.write_text(
                f'jetstream {{ store_dir: "{self.store_dir}", max_file_store: 100GB }}\n',
                encoding="utf-8",
            )
            args += ["-c", str(plain)]
        self.log.unlink(missing_ok=True)
        self.process = subprocess.Popen(args, env=self.env)
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            if self.process.poll() is not None:
                raise RuntimeError(f"nats-server beendet: {self.log.read_text()}")
            if self.log.exists() and "Server is ready" in self.log.read_text():
                return
            time.sleep(0.05)
        self.process.kill()
        raise RuntimeError("nats-server nicht rechtzeitig bereit")

    def stop(self) -> None:
        if self.process and self.process.poll() is None:
            self.process.terminate()
            self.process.wait(timeout=10)

    def restart(self) -> None:
        self.stop()
        self.start()


def _make(tmp_path: Path, *, auth: bool) -> NatsServer:
    env = {**os.environ, **load_env_example()}
    conf = None
    if auth:
        text = (NATS_DIR / "nats.conf").read_text(encoding="utf-8")
        text = text.replace("store_dir: /var/lib/nats", f'store_dir: "{tmp_path / "js"}"')
        conf = tmp_path / "nats.conf"
        conf.write_text(text, encoding="utf-8")
    return NatsServer(
        url=f"nats://127.0.0.1:{_free_port()}",
        store_dir=tmp_path / "js",
        log=tmp_path / "nats-server.log",
        env=env,
        conf=conf,
    )


@pytest.fixture
def nats_server(tmp_path) -> Iterator[NatsServer]:
    """Einfacher Server mit JetStream, ohne Authentifizierung."""
    server = _make(tmp_path, auth=False)
    server.start()
    yield server
    server.stop()


@pytest.fixture
def nats_server_with_auth(tmp_path) -> Iterator[NatsServer]:
    """Server mit deploy/nats/nats.conf und den Dev-Passwörtern."""
    server = _make(tmp_path, auth=True)
    server.start()
    yield server
    server.stop()


@pytest.fixture
async def nc(nats_server):
    client = await nats.connect(nats_server.url)
    yield client
    await client.close()
