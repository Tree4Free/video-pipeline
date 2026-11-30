"""Prüft deploy/truenas/compose.yml gegen die Vorgaben aus Design-Doc 11.1."""

import re

from conftest import COMPOSE, ENV_EXAMPLE, referenced_variables

MB = 1024 * 1024
PIPELINE = ["catalog", "analyzer", "hash-worker", "matcher", "sorter", "encoder-qsv"]


def mem(service: dict) -> int:
    limit = service["deploy"]["resources"]["limits"]["memory"]
    return int(limit)  # `config --format json` normalisiert auf Bytes


def test_compose_config_is_valid(cfg, cfg_default):
    assert "encoder-qsv" in cfg["services"]
    assert "encoder-qsv" not in cfg_default["services"]


def test_memory_limits_match_design_doc(cfg):
    s = cfg["services"]
    assert mem(s["matcher"]) == 1536 * MB
    assert mem(s["hash-worker"]) == 512 * MB
    assert float(s["hash-worker"]["deploy"]["resources"]["limits"]["cpus"]) == 3
    assert mem(s["nats"]) == 256 * MB
    for name in ("catalog", "analyzer", "sorter", "encoder-qsv"):
        assert 128 * MB <= mem(s[name]) <= 256 * MB, name


def test_every_service_has_memory_limit(cfg):
    for name, svc in cfg["services"].items():
        assert mem(svc) > 0, name


def test_services_run_as_fixed_uid(cfg):
    for name, svc in cfg["services"].items():
        if name == "storage-init":
            assert svc["user"] == "0:0"
        else:
            assert svc["user"] == "568:568", name


def _mounts(svc: dict) -> dict[str, dict]:
    return {v["target"]: v for v in svc.get("volumes", [])}


def test_data_volume_is_shared(cfg):
    sources = set()
    for name in (
        "storage-init",
        "catalog",
        "analyzer",
        "hash-worker",
        "sorter",
        "encoder-qsv",
    ):
        m = _mounts(cfg["services"][name])["/data"]
        sources.add(m["source"])
    assert sources == {"/mnt/tank/videos"}
    assert _mounts(cfg["services"]["hash-worker"])["/data"].get("read_only") is True
    assert "/data" not in _mounts(cfg["services"]["matcher"])


def test_matcher_state_on_apps_dataset(cfg):
    m = _mounts(cfg["services"]["matcher"])["/state"]
    assert m["source"] == "/mnt/tank/apps/vp/matcher"
    assert not m.get("read_only")


def test_quick_sync_devices_and_group(cfg):
    for name in ("hash-worker", "encoder-qsv"):
        svc = cfg["services"][name]
        assert any(d["source"] == "/dev/dri/renderD128" for d in svc["devices"]), name
        assert svc["group_add"], name
    for name, svc in cfg["services"].items():
        if name not in ("hash-worker", "encoder-qsv"):
            assert "devices" not in svc, name


def test_qsv_encoder_only_in_profile(cfg, cfg_default):
    assert cfg["services"]["encoder-qsv"]["profiles"] == ["qsv"]
    assert "encoder-qsv" not in cfg_default["services"]


def test_ports_bound_to_lan_ip_only(cfg):
    for name, svc in cfg["services"].items():
        for p in svc.get("ports", []):
            ip = p.get("host_ip")
            assert ip and ip != "0.0.0.0", f"{name}: {p}"
    assert {p["host_ip"] for p in cfg["services"]["catalog"]["ports"]} == {
        "192.168.1.10"
    }


def test_nats_monitoring_localhost_only(cfg):
    ports = {p["target"]: p["host_ip"] for p in cfg["services"]["nats"]["ports"]}
    assert ports[8222] == "127.0.0.1"
    assert ports[4222] == "192.168.1.10"


def test_images_use_prefix_and_version(cfg):
    for name in PIPELINE:
        image = cfg["services"][name]["image"]
        assert re.fullmatch(
            r"ghcr\.io/tree4free/video-pipeline/[a-z-]+:latest", image
        ), name


def test_env_example_has_all_referenced_variables():
    # Textprüfung, braucht kein Docker
    referenced = referenced_variables(COMPOSE.read_text())
    defined = set(
        re.findall(r"^([A-Z][A-Z0-9_]*)=", ENV_EXAMPLE.read_text(), re.MULTILINE)
    )
    assert referenced <= defined, sorted(referenced - defined)


def test_env_example_has_no_real_secrets():
    for line in ENV_EXAMPLE.read_text().splitlines():
        if "PASSWORD" in line and "=" in line and not line.startswith("#"):
            assert "CHANGE_ME" in line, line


def test_services_without_data_mount_have_no_storage_root(cfg):
    for name, svc in cfg["services"].items():
        if name in ("storage-init", "nats"):
            continue
        targets = {v["target"] for v in svc.get("volumes", [])}
        root = svc.get("environment", {}).get("VP_STORAGE_ROOT")
        if "/data" not in targets:
            assert not root, (name, root)
