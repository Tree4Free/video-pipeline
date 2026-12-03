"""Fixtures für die Tests der NATS-Konfiguration (Issue #4).

Zwei Betriebsarten:

- Standard: Die Tests starten selbst einen `nats-server` mit deploy/nats/nats.conf
  (Binary aus `NATS_SERVER_BIN` oder `PATH`, Daten in einem temporären Ordner).
- `VP_NATS_URL` gesetzt (z. B. `nats://127.0.0.1:4222`): Die Tests laufen gegen
  einen bereits gestarteten Server, etwa den Dev-Stack aus deploy/dev/compose.yml.
  Tests, die einen eigenen Server brauchen (TLS, bcrypt, Konfigurationsprüfung),
  werden dann übersprungen. Die Tests schreiben Testdaten in die Streams – nur
  gegen einen frischen Dev-Stack laufen lassen.

Ist `VP_REQUIRE_NATS_SERVER=1` gesetzt (CI), schlagen Tests fehl statt sie zu
überspringen, wenn kein Binary gefunden wird.
"""

from __future__ import annotations

import asyncio
import json
import os
import shutil
import socket
import subprocess
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path

import nats
import pytest

NATS_DIR = Path(__file__).resolve().parent.parent
REPO_ROOT = NATS_DIR.parent.parent
ENV_EXAMPLE = REPO_ROOT / "deploy" / "dev" / ".env.example"
JETSTREAM_DIR = NATS_DIR / "jetstream"

# `gen_permissions.py` (Namensregel, Broadcast-Liste) liegt neben der nats.conf
sys.path.insert(0, str(NATS_DIR))


def load_env_example() -> dict[str, str]:
    env = {}
    for line in ENV_EXAMPLE.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        key, _, value = line.partition("=")
        env[key.strip()] = value.strip()
    return env


def password_env_var(user: str) -> str:
    return f"VP_NATS_{user.upper().replace('-', '_')}_PASSWORD"


def load_definition(name: str) -> dict:
    return json.loads((JETSTREAM_DIR / f"{name}.json").read_text(encoding="utf-8"))


def nats_server_bin() -> str | None:
    return os.environ.get("NATS_SERVER_BIN") or shutil.which("nats-server")


def require_binary() -> str:
    binary = nats_server_bin()
    if binary:
        return binary
    if os.environ.get("VP_REQUIRE_NATS_SERVER") == "1":
        pytest.fail("nats-server nicht gefunden (NATS_SERVER_BIN oder PATH)")
    pytest.skip("nats-server nicht gefunden (NATS_SERVER_BIN oder PATH)")


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


@dataclass
class Server:
    url: str
    passwords: dict[str, str]
    process: subprocess.Popen | None = None
    log: Path | None = None
    extra: dict = field(default_factory=dict)

    def password(self, user: str) -> str:
        return self.passwords[password_env_var(user)]


def start_server(
    tmp_path: Path, config: str = "nats.conf", env: dict[str, str] | None = None
) -> Server:
    """Startet nats-server mit einer Konfiguration aus deploy/nats."""
    binary = require_binary()
    full_env = {**os.environ, **load_env_example(), **(env or {})}
    port = free_port()
    log = tmp_path / "nats-server.log"
    # Kopie der Konfiguration mit temporärem store_dir (die CLI-Option -sd
    # kollidiert mit store_dir aus der Datei)
    conf_dir = tmp_path / "conf"
    conf_dir.mkdir(exist_ok=True)
    for name in ("nats.conf", "nats-tls.conf"):
        text = (NATS_DIR / name).read_text(encoding="utf-8")
        text = text.replace(
            "store_dir: /var/lib/nats", f'store_dir: "{tmp_path / "js"}"'
        )
        (conf_dir / name).write_text(text, encoding="utf-8")
    args = [
        binary,
        "-c",
        str(conf_dir / config),
        "-a",
        "127.0.0.1",
        "-p",
        str(port),
        "-m",
        str(free_port()),
        "-l",
        str(log),
    ]
    process = subprocess.Popen(args, env=full_env)
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise RuntimeError(
                f"nats-server beendet: {log.read_text() if log.exists() else ''}"
            )
        if log.exists() and "Server is ready" in log.read_text():
            break
        time.sleep(0.05)
    else:
        process.kill()
        raise RuntimeError("nats-server nicht rechtzeitig bereit")
    return Server(f"nats://127.0.0.1:{port}", full_env, process, log)


def stop_server(server: Server) -> None:
    if server.process:
        server.process.terminate()
        server.process.wait(timeout=10)


@pytest.fixture(scope="session")
def nats_server(tmp_path_factory) -> Server:
    url = os.environ.get("VP_NATS_URL")
    if url:
        yield Server(url, {**load_env_example(), **os.environ})
        return
    server = start_server(tmp_path_factory.mktemp("nats"))
    yield server
    stop_server(server)


@pytest.fixture
def own_server_only():
    """Überspringt Tests, die einen eigenen Server starten, im VP_NATS_URL-Modus."""
    if os.environ.get("VP_NATS_URL"):
        pytest.skip("startet einen eigenen nats-server; nicht im VP_NATS_URL-Modus")


class Connection:
    """NATS-Verbindung eines Benutzers, die Rechteverletzungen mitschreibt."""

    def __init__(self, nc, errors: list[str]):
        self.nc = nc
        self.errors = errors
        self.js = nc.jetstream(timeout=2)

    async def settle(self):
        """Wartet, bis der Server alle bisherigen Befehle verarbeitet hat und
        gemeldete Fehler beim error_cb angekommen sind."""
        await self.nc.flush()
        await asyncio.sleep(0.1)

    def denied(self, kind: str) -> set[str]:
        """Subjects (kleingeschrieben), für die der Server eine Rechteverletzung
        gemeldet hat. Vorher `settle()` aufrufen.

        kind: "Publish" oder "Subscription".
        """
        prefix = f"permissions violation for {kind.lower()} to "
        result = set()
        for e in self.errors:
            text = e.lower()
            if prefix in text:
                subject = e[text.index(prefix) + len(prefix) :]
                result.add(subject.strip().strip("'\"").split('"')[0])
        return result

    async def close(self):
        await self.nc.close()


async def connect(
    server: Server, user: str, url: str | None = None, **kwargs
) -> Connection:
    errors: list[str] = []

    async def error_cb(e):
        errors.append(str(e))

    nc = await nats.connect(
        url or server.url,
        user=user,
        password=server.password(user),
        error_cb=error_cb,
        allow_reconnect=False,
        connect_timeout=3,
        **kwargs,
    )
    return Connection(nc, errors)


async def api_request(
    conn: Connection, subject: str, body: dict | None = None, timeout=1.0
):
    """JetStream-API-Anfrage; liefert die Antwort als dict oder None bei Timeout."""
    data = json.dumps(body or {}).encode()
    try:
        msg = await conn.nc.request(subject, data, timeout=timeout)
    except (
        asyncio.TimeoutError,
        nats.errors.TimeoutError,
        nats.errors.NoRespondersError,
    ):
        return None
    return json.loads(msg.data)


async def pull_request(conn: Connection, subject: str, timeout=1.0):
    """Pull request with `no_wait`; returns the raw reply message or None on timeout.

    Without `no_wait` the server holds the request until a message arrives, so an
    empty consumer would never answer. An empty consumer replies with a status
    message (`404 No Messages`) and an empty body.
    """
    data = json.dumps({"batch": 1, "no_wait": True}).encode()
    try:
        return await conn.nc.request(subject, data, timeout=timeout)
    except (
        asyncio.TimeoutError,
        nats.errors.TimeoutError,
        nats.errors.NoRespondersError,
    ):
        return None


async def ensure_streams(conn: Connection, *, allow_update: bool = True) -> None:
    """Legt die Streams aus deploy/nats/jetstream idempotent an.

    Wie die Services (#9, #76): erst nachsehen, dann anlegen. `STREAM.UPDATE` (Angleichen an die
    Referenz) darf nur der Catalog bzw. admin: `allow_update=False` für alle anderen.
    """
    for name in ("VP_EVENTS", "VP_HASH", "VP_ENCODE"):
        definition = load_definition(name)
        # Ein CREATE auf einen bestehenden Stream reserviert den Speicher
        # (max_bytes) erneut und scheitert an max_file_store.
        info = await api_request(conn, f"$JS.API.STREAM.INFO.{name}")
        assert info is not None, f"keine Antwort auf STREAM.INFO {name}: {conn.errors}"
        if "error" not in info:
            if not allow_update:
                continue
            action = "UPDATE"
        else:
            action = "CREATE"
        resp = await api_request(conn, f"$JS.API.STREAM.{action}.{name}", definition)
        assert resp is not None, f"keine Antwort auf {action} {name}: {conn.errors}"
        assert "error" not in resp, resp


async def reset_consumer(stream: str, name: str, server: Server) -> None:
    """Löscht einen Consumer als admin (Services dürfen das nicht), damit Tests mit der
    Konfiguration des festen Namens neu beginnen."""
    admin = await connect(server, "admin")
    try:
        await api_request(admin, f"$JS.API.CONSUMER.DELETE.{stream}.{name}")
    finally:
        await admin.close()


@pytest.fixture(scope="session")
def streams(nats_server):
    async def run():
        conn = await connect(nats_server, "admin")
        try:
            await ensure_streams(conn)
        finally:
            await conn.close()

    asyncio.run(run())
    return nats_server
