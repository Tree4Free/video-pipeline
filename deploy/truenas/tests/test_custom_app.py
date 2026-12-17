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


def mounts(svc: dict) -> list[tuple[str, str, bool]]:
    """(source, target, read_only) je Volume; versteht kurze und lange Syntax."""
    out = []
    for vol in svc.get("volumes", []):
        if isinstance(vol, str):
            parts = vol.split(":")
            out.append((parts[0], parts[1], len(parts) > 2 and parts[2] == "ro"))
        else:
            out.append((vol["source"], vol["target"], bool(vol.get("read_only"))))
    return out


def strip_settings_and_comments(text: str) -> str:
    """Rohtext ohne Kommentare und ohne den Block `x-settings`."""
    kept, in_settings = [], False
    for line in text.splitlines():
        if line.startswith("x-settings:"):
            in_settings = True
            continue
        if in_settings and (line.startswith(" ") or not line.strip()):
            continue
        in_settings = False
        if line.lstrip().startswith("#"):
            continue
        kept.append(line)
    return "\n".join(kept)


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
            assert isinstance(vol, dict) and vol["type"] == "bind", (name, vol)
            assert vol["bind"].get("create_host_path", True) is True, (name, vol)
        for host, _, _ in mounts(svc):
            assert host == DATA or host == STATE or host.startswith(STATE + "/"), (
                name,
                host,
            )


def test_settings_block_holds_all_user_values():
    """Außerhalb von `x-settings` (und Kommentaren) steht kein Platzhalterwert mehr."""
    rest = strip_settings_and_comments(CUSTOM_APP.read_text(encoding="utf-8"))
    for literal in ("/mnt/tank", "192.168.1.10", "CHANGE-ME", '"107"'):
        assert literal not in rest, literal
    settings = load()["x-settings"]
    assert {"videos-dataset", "apps-dataset", "lan-ip", "render-gid"} <= set(settings)
    assert len(settings["passwords"]) == 8


def test_inbox_protected_dirs_reach_only_the_analyzer():
    """`inbox-protected-dirs` from `x-settings` ends up as VP_INBOX_PROTECTED_DIRS of the analyzer."""
    app = load()
    assert app["x-settings"]["inbox-protected-dirs"] == ""
    for name, svc in app["services"].items():
        env = svc.get("environment") or {}
        if name == "analyzer":
            assert env["VP_INBOX_PROTECTED_DIRS"] == ""
        else:
            assert "VP_INBOX_PROTECTED_DIRS" not in env, name


def test_derived_app_folders_match_dataset():
    s = load()["x-settings"]
    for sub in ("nats", "catalog", "matcher"):
        assert s[f"apps-{sub}"] == f"{s['apps-dataset']}/{sub}"


def test_resolved_mounts_ports_env_unchanged():
    """Aufgelöstes Modell entspricht dem Stand vor der Umstellung auf `x-settings`."""
    services = load()["services"]
    pw = load()["x-settings"]["passwords"]
    expected_mounts = {
        "storage-init": [(DATA, "/data", False), (STATE, "/state", False)],
        "nats": [(f"{STATE}/nats", "/var/lib/nats", False)],
        "catalog": [(DATA, "/data", False), (f"{STATE}/catalog", "/var/lib/vp", False)],
        "analyzer": [(DATA, "/data", False)],
        "hash-worker": [(DATA, "/data", True)],
        "matcher": [(f"{STATE}/matcher", "/state", False)],
        "sorter": [(DATA, "/data", False)],
        "encoder-qsv": [(DATA, "/data", False)],
    }
    for name, want in expected_mounts.items():
        assert mounts(services[name]) == want, name
    ports = {
        name: [
            (p["host_ip"], str(p["published"]), p["target"], p["protocol"])
            for p in svc.get("ports", [])
        ]
        for name, svc in services.items()
    }
    assert ports["nats"] == [
        ("192.168.1.10", "4222", 4222, "tcp"),
        ("127.0.0.1", "8222", 8222, "tcp"),
    ]
    assert ports["catalog"] == [("192.168.1.10", "8080", 8080, "tcp")]
    for name in set(SERVICES) - {"nats", "catalog"}:
        assert not ports[name], name
    assert services["hash-worker"]["group_add"] == ["107"]
    assert services["encoder-qsv"]["group_add"] == ["107"]
    env = services["catalog"]["environment"]
    assert env["VP_CATALOG_PASSWORD_HASH"] == "CHANGE-ME-ARGON2-HASH"
    assert env["VP_NATS_PASSWORD"] == pw["catalog"] == "CHANGE-ME-catalog"
    assert services["nats"]["environment"]["VP_NATS_SYS_PASSWORD"] == "CHANGE-ME-sys"


def test_no_external_files_or_env_files():
    """Nichts relativ zum Repo (`./`, `../`), keine `${VAR}`-Platzhalter, kein env_file."""
    text = CUSTOM_APP.read_text(encoding="utf-8")
    for name, svc in load()["services"].items():
        assert "env_file" not in svc, name
        for host, _, _ in mounts(svc):
            assert not host.startswith("."), (name, host)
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
    for name, svc in cfg["services"].items():
        for vol in svc.get("volumes", []):
            assert vol["bind"].get("create_host_path", True) is True, (name, vol)
    # (`config` normalisiert den Standardwert true weg) `config` gibt `$` verdoppelt aus; der Hash muss nach dem Rückwandeln dem Wert aus der Datei entsprechen
    want = load()["x-settings"]["web-password-hash"]
    got = cfg["services"]["catalog"]["environment"]["VP_CATALOG_PASSWORD_HASH"]
    assert got.replace("$$", "$") == want.replace("$$", "$")
    # (`config` normalisiert den Standardwert true weg) `config` gibt `$` wieder verdoppelt aus; nach dem Rückwandeln muss der Inhalt der Quelle entsprechen
    nats = cfg["configs"]["nats-conf"]["content"].replace("$$", "$")
    assert nats.rstrip("\n") == Path(NATS_CONF).read_text(encoding="utf-8").rstrip("\n")


def test_services_without_data_mount_have_no_storage_root():
    """Ohne `/data`-Mount darf VP_STORAGE_ROOT nicht gesetzt sein (der Start bräche ab)."""
    for name, svc in load()["services"].items():
        targets = [target for _, target, _ in mounts(svc)]
        root = svc.get("environment", {}).get("VP_STORAGE_ROOT")
        if "/data" not in targets and name not in ("storage-init", "nats"):
            assert not root, (name, root)
