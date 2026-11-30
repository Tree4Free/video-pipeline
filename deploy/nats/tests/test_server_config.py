"""Konfigurationsdateien: Syntax, Pflichtvariablen, TLS, bcrypt, Stream-Definitionen."""

from __future__ import annotations

import asyncio
import os
import ssl
import subprocess
from pathlib import Path

import bcrypt
import nats
import pytest
from catalog import CATALOG_SUBJECTS, STREAMS, subject_matches, subjects_in
from conftest import (
    NATS_DIR,
    connect,
    load_definition,
    load_env_example,
    password_env_var,
    require_binary,
    start_server,
    stop_server,
)

USERS_IN_CONF = (
    "sys",
    "admin",
    "analyzer",
    "hash-worker",
    "matcher",
    "encoder",
    "sorter",
    "catalog",
)


def check_config(config: str, env: dict[str, str]) -> subprocess.CompletedProcess:
    binary = require_binary()
    return subprocess.run(
        [binary, "-c", str(NATS_DIR / config), "-t"],
        env={k: v for k, v in os.environ.items() if not k.startswith("VP_NATS_")} | env,
        capture_output=True,
        text=True,
        check=False,
    )


def make_cert(tmp_path: Path) -> tuple[Path, Path]:
    cert, key = tmp_path / "server.pem", tmp_path / "server-key.pem"
    subprocess.run(
        [
            "openssl",
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:prime256v1",
            "-nodes",
            "-days",
            "1",
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=DNS:localhost,IP:127.0.0.1",
            "-keyout",
            str(key),
            "-out",
            str(cert),
        ],
        check=True,
        capture_output=True,
    )
    return cert, key


def test_env_example_has_all_passwords():
    env = load_env_example()
    for user in USERS_IN_CONF:
        assert env.get(password_env_var(user)), user


def test_config_is_valid(own_server_only):
    result = check_config("nats.conf", load_env_example())
    assert result.returncode == 0, result.stderr


@pytest.mark.parametrize("user", USERS_IN_CONF)
def test_config_requires_every_password(own_server_only, user):
    env = load_env_example()
    del env[password_env_var(user)]
    result = check_config("nats.conf", env)
    assert result.returncode != 0
    assert password_env_var(user) in result.stderr + result.stdout


def test_tls_config_is_valid(own_server_only, tmp_path):
    cert, key = make_cert(tmp_path)
    env = load_env_example() | {
        "VP_NATS_TLS_CERT": str(cert),
        "VP_NATS_TLS_KEY": str(key),
    }
    result = check_config("nats-tls.conf", env)
    assert result.returncode == 0, result.stderr


def test_tls_enforced(own_server_only, tmp_path):
    cert, key = make_cert(tmp_path)
    server = start_server(
        tmp_path,
        "nats-tls.conf",
        {"VP_NATS_TLS_CERT": str(cert), "VP_NATS_TLS_KEY": str(key)},
    )
    try:

        async def run():
            ctx = ssl.create_default_context(cafile=str(cert))
            tls_url = server.url.replace("nats://", "tls://")
            conn = await connect(server, "analyzer", url=tls_url, tls=ctx)
            assert conn.nc.is_connected
            await conn.close()

            # ohne TLS wird die Verbindung abgewiesen
            with pytest.raises((nats.errors.Error, OSError, asyncio.TimeoutError)):
                await nats.connect(
                    server.url,
                    user="analyzer",
                    password=server.password("analyzer"),
                    allow_reconnect=False,
                    max_reconnect_attempts=0,
                    connect_timeout=2,
                )

        asyncio.run(run())
    finally:
        stop_server(server)


def test_bcrypt_password_from_env(own_server_only, tmp_path):
    """Produktiv: bcrypt-Hash statt Klartext in der Umgebungsvariable."""
    hashed = bcrypt.hashpw(b"s3cret-analyzer", bcrypt.gensalt(rounds=11)).decode()
    # In doppelten Anführungszeichen, sonst liest NATS die `$` im Hash als
    # Variablenverweis (siehe README).
    server = start_server(tmp_path, env={"VP_NATS_ANALYZER_PASSWORD": f'"{hashed}"'})
    try:

        async def run():
            nc = await nats.connect(
                server.url,
                user="analyzer",
                password="s3cret-analyzer",
                allow_reconnect=False,
                connect_timeout=2,
            )
            await nc.close()
            with pytest.raises(nats.errors.Error):
                await nats.connect(
                    server.url,
                    user="analyzer",
                    password=hashed,
                    allow_reconnect=False,
                    max_reconnect_attempts=0,
                    connect_timeout=2,
                )

        asyncio.run(run())
    finally:
        stop_server(server)


def test_jetstream_limits(nats_server):
    async def run():
        conn = await connect(nats_server, "admin")
        info = await conn.js.account_info()
        assert (
            info.limits.max_memory == -1 or info.limits.max_memory <= 64 * 1024 * 1024
        )
        assert conn.nc.max_payload == 4 * 1024 * 1024
        await conn.close()

    asyncio.run(run())


# --- Stream-Definitionen (deploy/nats/jetstream) ----------------------------


@pytest.mark.parametrize("stream", STREAMS)
def test_stream_definition_matches_catalog(stream):
    definition = load_definition(stream)
    assert definition["name"] == stream
    patterns = definition["subjects"]
    for s in CATALOG_SUBJECTS:
        matched = any(subject_matches(p, s.name) for p in patterns)
        assert matched == (s.stream == stream), s.name
    # jedes Muster wird von mindestens einem Katalog-Subject genutzt
    for p in patterns:
        assert any(subject_matches(p, s.name) for s in subjects_in(stream)), p


def test_stream_retention():
    assert load_definition("VP_EVENTS")["retention"] == "limits"
    assert load_definition("VP_EVENTS")["deny_delete"] is True
    for stream in ("VP_HASH", "VP_ENCODE"):
        assert load_definition(stream)["retention"] == "workqueue"


def test_kv_definition():
    d = load_definition("KV_vp-config")
    assert d["bucket"] == "vp-config"
    assert d["history"] == 64


@pytest.mark.parametrize(
    ("pattern", "subject", "expected"),
    [
        ("vp.>", "vp.a.b", True),
        ("vp.>", "vp", False),
        ("vp.*", "vp.a", True),
        ("vp.*", "vp.a.b", False),
        ("vp.a", "vp.a", True),
        ("vp.a", "vp.a.b", False),
    ],
)
def test_subject_matches(pattern, subject, expected):
    assert subject_matches(pattern, subject) is expected
