"""Scenario: a cut of a stored video is flagged as partial and can be discarded."""

from __future__ import annotations

from pathlib import Path

from api import Api
from scenarios import PARTIAL, Batch, check_timeline


def test_partial_match_is_discarded(api: Api, data_dir: Path, batch: Batch) -> None:
    original = batch.originals[PARTIAL[0]]
    cut = api.wait_for_status(PARTIAL[1], {"DUPLICATE"}, 600)
    cases = api.wait_for(
        lambda: api.duplicates_for(cut["id"], status=["OPEN"]), 60, "open case for the cut"
    )
    case = cases[0]
    assert case["match_type"] == "partial", case
    assert case["existing_video"]["id"] == original["id"]

    api.resolve_duplicate(case["id"], "discard")
    # the status may still read DUPLICATE right after the command
    api.wait_for_status(PARTIAL[1], {"DISCARDED"}, 120, tolerate={"DUPLICATE"})

    assert (data_dir / original["stored_path"]).is_file()
    assert api.get_video(original["id"])["status"] == "STORED"
    check_timeline(api, cut["id"], ["video.hashed", "video.duplicate_detected"])
