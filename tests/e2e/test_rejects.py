"""Scenarios: REJECTED by extension, failed probe and duration; reject -> trash."""

from __future__ import annotations

from pathlib import Path

from api import Api
from scenarios import REJECT_EXT, REJECT_PROBE, REJECT_SHORT, Batch, check_timeline


def _reject(api: Api, data_dir: Path, name: str, reason: str) -> dict:
    reject = api.wait_for(
        lambda: next(iter(api.rejects_for(name)), None), 300, f"reject for {name}"
    )
    assert reject["reason_code"] == reason, reject
    assert reject["resolved"] is None
    assert (data_dir / reject["file_path"]).is_file(), reject
    assert reject["file_path"].startswith("rejected/"), reject["file_path"]
    inbox_files = [p.name for p in (data_dir / "inbox").rglob("*") if p.is_file()]
    assert name not in inbox_files
    if reject["video_id"] is not None:
        assert api.get_video(reject["video_id"])["status"] == "REJECTED"
        check_timeline(api, reject["video_id"], ["video.rejected"])
    return reject


def test_unsupported_extension(api: Api, data_dir: Path, batch: Batch) -> None:
    _reject(api, data_dir, REJECT_EXT, "UNSUPPORTED_EXTENSION")


def test_probe_failed_and_trash(api: Api, data_dir: Path, batch: Batch) -> None:
    reject = _reject(api, data_dir, REJECT_PROBE, "PROBE_FAILED")
    old = data_dir / reject["file_path"]

    api.trash_reject(reject["id"])
    entry = api.wait_for(
        lambda: next(
            (
                t
                for t in api.trash()
                if t["kind"] == "reject" and t["video_id"] == reject["video_id"]
            ),
            None,
        ),
        60,
        "trash entry for the reject",
    )
    assert (data_dir / entry["path"]).exists()
    assert not old.exists(), "file must have left rejected/"
    assert api.rejects_for(REJECT_PROBE)[0]["resolved"] == "DELETED"


def test_too_short(api: Api, data_dir: Path, batch: Batch) -> None:
    _reject(api, data_dir, REJECT_SHORT, "TOO_SHORT")
