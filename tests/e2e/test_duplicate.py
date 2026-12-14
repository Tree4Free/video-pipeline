"""Scenarios: DUPLICATE -> replace / discard / not_duplicate (Design-Doc 5.8)."""

from __future__ import annotations

from pathlib import Path

from api import Api
from scenarios import (
    DUP_DISCARD,
    DUP_NOT,
    DUP_REPLACE,
    Batch,
    check_timeline,
)


def _open_case(api: Api, original: dict, variant_name: str, match_type: str) -> tuple[dict, dict]:
    """Wait for the variant to be flagged; returns (variant video, open case)."""
    variant = api.wait_for_status(variant_name, {"DUPLICATE"}, 600)
    cases = api.wait_for(
        lambda: api.duplicates_for(variant["id"], status=["OPEN"]),
        60,
        f"open duplicate case for {variant_name}",
    )
    case = cases[0]
    assert case["match_type"] == match_type, case
    assert case["existing_video"]["id"] == original["id"]
    return variant, case


def _trash_entry(api: Api, video_id: int, kind: str) -> dict:
    return api.wait_for(
        lambda: next(
            (t for t in api.trash() if t["video_id"] == video_id and t["kind"] == kind), None
        ),
        60,
        f"trash entry {kind} for video {video_id}",
    )


def test_replace_stores_new_and_trashes_old(api: Api, data_dir: Path, batch: Batch) -> None:
    original = batch.originals[DUP_REPLACE[0]]
    variant, case = _open_case(api, original, DUP_REPLACE[1], "perceptual")
    assert (data_dir / original["stored_path"]).is_file()

    api.resolve_duplicate(case["id"], "replace")
    stored = api.wait_for_status(DUP_REPLACE[1], {"STORED"}, 600, tolerate={"DUPLICATE"})

    assert (data_dir / stored["stored_path"]).is_file()
    assert api.get_video(original["id"])["status"] == "REPLACED"
    assert not (data_dir / original["stored_path"]).exists(), "old file must have left library/"
    entry = _trash_entry(api, original["id"], "replaced")
    assert (data_dir / entry["path"]).exists()
    assert api.get(f"/duplicates/{case['id']}")["status"] == "REPLACED"
    check_timeline(
        api, variant["id"], ["video.duplicate_detected", "sort.requested", "sort.completed"]
    )


def test_discard_moves_new_file_to_trash(api: Api, data_dir: Path, batch: Batch) -> None:
    original = batch.originals[DUP_DISCARD[0]]
    variant, case = _open_case(api, original, DUP_DISCARD[1], "perceptual")
    dup_dir = data_dir / "duplicates" / variant["correlation_id"]
    assert any(dup_dir.iterdir()), f"duplicate file missing in {dup_dir}"

    api.resolve_duplicate(case["id"], "discard")
    # the status may still read DUPLICATE right after the command
    api.wait_for_status(DUP_DISCARD[1], {"DISCARDED"}, 120, tolerate={"DUPLICATE"})

    entry = _trash_entry(api, variant["id"], "discarded_duplicate")
    assert (data_dir / entry["path"]).exists()
    assert not dup_dir.exists() or not any(dup_dir.iterdir())
    assert (data_dir / original["stored_path"]).is_file(), "the stored original stays"
    assert api.get_video(original["id"])["status"] == "STORED"
    assert api.get(f"/duplicates/{case['id']}")["status"] == "DISCARDED"
    check_timeline(api, variant["id"], ["video.hashed", "video.duplicate_detected"])


def test_not_duplicate_continues_to_stored(api: Api, data_dir: Path, batch: Batch) -> None:
    original = batch.originals[DUP_NOT[0]]
    variant, case = _open_case(api, original, DUP_NOT[1], "perceptual")

    api.resolve_duplicate(case["id"], "not_duplicate")
    stored = api.wait_for_status(DUP_NOT[1], {"STORED"}, 600, tolerate={"DUPLICATE"})

    assert (data_dir / stored["stored_path"]).is_file()
    assert api.get_video(original["id"])["status"] == "STORED"
    assert api.get(f"/duplicates/{case['id']}")["status"] == "NOT_DUPLICATE"
    check_timeline(
        api, variant["id"], ["video.duplicate_detected", "sort.requested", "sort.completed"]
    )
