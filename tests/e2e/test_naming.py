"""Scenario: the three file name schemes (Design-Doc 7.1)."""

from __future__ import annotations

from pathlib import Path

from api import Api
from scenarios import (
    NAMING_DASH,
    NAMING_DASH_ARTIST,
    NAMING_SPACE,
    NAMING_SPACE_ARTIST,
    NAMING_TITLE_ONLY,
    STORED_PATH,
    STORED_TAIL,
    Batch,
    check_timeline,
)

GROUP = "def"  # "E2E ..." starts with E


def _assert_stored(api: Api, data_dir: Path, name: str, artist: str, title: str) -> None:
    video = api.wait_for_status(name, {"STORED"}, 600)
    parts = Path(video["stored_path"]).parts
    assert parts[:3] == ("library", GROUP, artist), parts
    assert Path(parts[3]).stem == title, parts
    assert (data_dir / video["stored_path"]).is_file()
    assert video["title"] == title
    check_timeline(api, video["id"], STORED_TAIL)


def test_separator_scheme_keeps_further_hyphens_in_title(
    api: Api, data_dir: Path, batch: Batch
) -> None:
    _assert_stored(api, data_dir, NAMING_DASH, NAMING_DASH_ARTIST, "Song One - Live")


def test_known_artist_scheme_without_separator(api: Api, data_dir: Path, batch: Batch) -> None:
    _assert_stored(api, data_dir, NAMING_SPACE, NAMING_SPACE_ARTIST, "Song Two")


def test_title_only_goes_to_unsorted(api: Api, data_dir: Path, batch: Batch) -> None:
    video = api.wait_for_status(NAMING_TITLE_ONLY, {"UNORGANIZED"}, 600)
    assert video["stored_path"].startswith("library/_Unsortiert/"), video["stored_path"]
    assert (data_dir / video["stored_path"]).is_file()
    check_timeline(api, video["id"], [*STORED_PATH, "sort.unorganized"])
