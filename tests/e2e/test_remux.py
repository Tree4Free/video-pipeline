"""Scenario: lossless remux of an MKV into MP4 when sorting (Design-Doc 7.5)."""

from __future__ import annotations

from pathlib import Path

from api import Api
from media import video_codec
from scenarios import REMUX_MKV, STORED_TAIL, Batch, check_timeline


def test_mkv_is_remuxed_to_mp4(api: Api, data_dir: Path, batch: Batch) -> None:
    video = api.wait_for_status(REMUX_MKV, {"STORED"}, 600)

    assert video["stored_path"].endswith(".mp4"), video["stored_path"]
    library_file = data_dir / video["stored_path"]
    assert library_file.is_file()
    assert video_codec(library_file) == "h264", "remux must not re-encode"
    assert video["encode_status"] == "NONE"

    events = check_timeline(api, video["id"], STORED_TAIL)
    completed = next(e for e in events if e["type"] == "sort.completed")
    assert completed["data"]["remuxed"] is True, completed
    assert not any(e["type"].startswith("encode.") for e in events)

    # the Matroska original is kept in the trash, not deleted
    entry = api.wait_for(
        lambda: next(iter(api.trash_for(video["id"], "original")), None), 60, "trash entry original"
    )
    assert entry["path"].endswith(".mkv"), entry
    assert (data_dir / entry["path"]).is_file()
