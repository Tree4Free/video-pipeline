"""Scenario: UNORGANIZED -> assigned manually -> STORED (Design-Doc 7.3)."""

from __future__ import annotations

from pathlib import Path

from api import Api
from scenarios import STORED_PATH, UNORG, UNORG_ARTIST, Batch, check_timeline


def test_unorganized_then_assigned(api: Api, data_dir: Path, batch: Batch) -> None:
    video = api.wait_for_status(UNORG, {"UNORGANIZED"}, 600)
    old_path = video["stored_path"]
    assert old_path.startswith("library/_Unsortiert/"), old_path
    assert (data_dir / old_path).is_file()

    api.assign_unsorted(video["id"], artist_name=UNORG_ARTIST, title="Titel")
    stored = api.wait_for_status(UNORG, {"STORED"}, 120, tolerate={"UNORGANIZED"})

    parts = Path(stored["stored_path"]).parts
    assert parts[:3] == ("library", "def", UNORG_ARTIST), parts
    assert (data_dir / stored["stored_path"]).is_file()
    assert not (data_dir / old_path).exists()
    check_timeline(api, video["id"], [*STORED_PATH, "sort.unorganized", "sort.completed"])
