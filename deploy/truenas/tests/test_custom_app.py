"""Prüft deploy/truenas/custom-app.yml (Ein-Datei-Variante für TrueNAS-Custom-Apps)."""

import json
import re
import subprocess
import sys
from pathlib import Path

import yaml
from conftest import TRUENAS, docker_usable, require_or_skip

CUSTOM_APP = TRUENAS / "custom-app.yml"
GENERATOR = TRUENAS / "gen_custom_app.py"
NATS_CONF = TRUENAS.parent / "nats" / "nats.conf"
INIT_STORAGE = TRUENAS / "init-storage.sh"

DATA = "/mnt/tank/videos"
STATE = "/mnt/tank/apps/vp"
SERVICES = {
    "storage-init",
    "nats",
    "catalog",
    "analyzer",
    "hash-worker",
    "matcher",
    "sorter",
    "encoder-qsv",
}


def load() -> dict:
    return yaml.safe_load(CUSTOM_APP.read_text(encoding="utf-8"))


def test_generated_file_is_current():
    r = subprocess.run(
        [sys.executable, str(GENERATOR), "--check"],
        capture_output=True,
        text=True,
        check=False,
    )
    assert r.returncode == 0, r.stderr


def test_embedded_configs_match_sources():
    cfg = load()["configs"]
    for name, source in (("nats-conf", NATS_CONF), ("init-storage", INIT_STORAGE)):
        content = cfg[name]["content"].replace("$$", "$")
        assert content.rstrip("\n") == source.read_text(encoding="utf-8").rstrip(
            "\n"
        ), name


def test_no_unescaped_dollar_outside_comments():
    """Compose ersetzt `$VAR`; alles, was nicht interpoliert werden soll, muss `$$` sein."""
    for n, line in enumerate(CUSTOM_APP.read_text(encoding="utf-8").splitlines(), 1):
        if line.lstrip().startswith("#"):
            continue
        assert not re.search(r"(?<!\$)\$(?!\$)", line), f"Zeile {n}: {line}"


def test_all_services_present():
    assert set(load()["services"]) == SERVICES


def test_only_two_host_folders_are_mounted():
    """Datenordner und Config/Datenbank-Ordner: alle Bind-Mounts liegen darunter."""
    for name, svc in load()["services"].items():
        for vol in svc.get("volumes", []):
            host = vol.split(":")[0]
            assert host == DATA or host == STATE or host.startswith(STATE + "/"), (
                name,
                vol,
            )


def test_no_external_files_or_env_files():
    """Nichts relativ zum Repo (`./`, `../`), keine `${VAR}`-Platzhalter, kein env_file."""
    text = CUSTOM_APP.read_text(encoding="utf-8")
    for name, svc in load()["services"].items():
        assert "env_file" not in svc, name
        for vol in svc.get("volumes", []):
            assert not vol.startswith("."), (name, vol)
    assert not re.search(r"(?<!\$)\$\{", re.sub(r"(?m)^\s*#.*$", "", text))


def test_nats_passwords_match_between_server_and_clients():
    services = load()["services"]
    server = services["nats"]["environment"]
    for user, key in (
        ("catalog", "VP_NATS_CATALOG_PASSWORD"),
        ("analyzer", "VP_NATS_ANALYZER_PASSWORD"),
        ("hash-worker", "VP_NATS_HASH_WORKER_PASSWORD"),
        ("matcher", "VP_NATS_MATCHER_PASSWORD"),
        ("sorter", "VP_NATS_SORTER_PASSWORD"),
        ("encoder-qsv", "VP_NATS_ENCODER_PASSWORD"),
    ):
        env = services[user]["environment"]
        assert env["VP_NATS_USER"] == user.replace("-qsv", "")
        assert env["VP_NATS_PASSWORD"] == server[key], user


def test_every_nats_conf_variable_is_provided():
    conf = NATS_CONF.read_text(encoding="utf-8")
    active = "\n".join(
        line for line in conf.splitlines() if not line.lstrip().startswith("#")
    )
    needed = set(re.findall(r"\$(VP_NATS_[A-Z_]+_PASSWORD)", active))
    assert needed <= set(load()["services"]["nats"]["environment"]), needed


def test_services_run_as_fixed_uid():
    for name, svc in load()["services"].items():
        assert svc["user"] == ("0:0" if name == "storage-init" else "568:568"), name


def test_compose_accepts_the_file():
    """`docker compose config` (ohne Daemon) akzeptiert die Datei und lässt die NATS-Konfiguration unverändert."""
    require_or_skip(docker_usable(), "docker compose nicht verfügbar")
    out = subprocess.run(
        [
            "docker",
            "compose",
            "-f",
            str(CUSTOM_APP),
            "--profile",
            "qsv",
            "config",
            "--format",
            "json",
        ],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    cfg = json.loads(out)
    assert set(cfg["services"]) == SERVICES
    # `config` gibt `$` wieder verdoppelt aus; nach dem Rückwandeln muss der Inhalt der Quelle entsprechen
    nats = cfg["configs"]["nats-conf"]["content"].replace("$$", "$")
    assert nats.rstrip("\n") == Path(NATS_CONF).read_text(encoding="utf-8").rstrip("\n")


def test_services_without_data_mount_have_no_storage_root():
    """Ohne `/data`-Mount darf VP_STORAGE_ROOT nicht gesetzt sein (der Start bräche ab)."""
    for name, svc in load()["services"].items():
        targets = [v.split(":")[1] for v in svc.get("volumes", []) if ":" in v]
        root = svc.get("environment", {}).get("VP_STORAGE_ROOT")
        if "/data" not in targets and name not in ("storage-init", "nats"):
            assert not root, (name, root)
