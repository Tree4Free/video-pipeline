import json
from pathlib import Path

from hash_service.devfaults import fault_for, hash_fault, marker, original_name

NAME = f"E2E hash-fail {marker('hash')} - Titel.mp4"


def test_no_effect_without_env() -> None:
    assert not fault_for(NAME, "hash", {})
    assert not fault_for(NAME, "hash", {"VP_DEV_FAULTS": "0"})
    assert not fault_for(NAME, "hash", {"VP_DEV_FAULTS": "true"})


def test_fires_with_env_and_marker() -> None:
    assert fault_for(NAME, "hash", {"VP_DEV_FAULTS": "1"})


def test_requires_matching_marker() -> None:
    env = {"VP_DEV_FAULTS": "1"}
    assert not fault_for("E2E plain - Titel.mp4", "hash", env)
    assert not fault_for(NAME, "verify", env)


def test_hash_fault_reads_the_original_name_from_the_ingest_marker(tmp_path: Path) -> None:
    # the analyzer renames the file to original.<ext>; the marker keeps the original name
    work = tmp_path / "work" / "01ABC"
    work.mkdir(parents=True)
    video = work / "original.mp4"
    video.write_bytes(b"")
    env = {"VP_DEV_FAULTS": "1"}
    assert not hash_fault(video, env)  # no ingest marker: only the file name counts
    (work / "ingest.json").write_text(json.dumps({"original_name": NAME}), encoding="utf-8")
    assert original_name(video) == NAME
    assert hash_fault(video, env)
    assert not hash_fault(video, {})


def test_original_name_falls_back_to_the_file_name(tmp_path: Path) -> None:
    video = tmp_path / "original.mp4"
    (tmp_path / "ingest.json").write_text("not json", encoding="utf-8")
    assert original_name(video) == "original.mp4"
