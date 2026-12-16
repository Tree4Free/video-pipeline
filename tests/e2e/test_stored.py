"""Scenario: a unique video ends up as STORED in library/ with a complete timeline."""

from __future__ import annotations

from pathlib import Path

from api import Api
from inbox import drop
from media import make_video

ARTIST = "Künstler A"
NAME = f"{ARTIST} - Titel.mp4"

# Event types (schemas/catalog.json, without the `vp.` prefix) in the order the pipeline
# emits them for a unique video dropped into the inbox. Since v0.7 the sort comes first and
# an H.264 video is not encoded by the dev seed's encode rules.
EXPECTED_ORDER = [
    "video.ingested",
    "video.probed",
    "video.hashed",
    "match.completed",
    "video.unique",
    "sort.requested",
    "sort.completed",
]


def _is_subsequence(wanted: list[str], actual: list[str]) -> bool:
    it = iter(actual)
    return all(any(w == a for a in it) for w in wanted)


def test_unique_video_is_stored(api: Api, data_dir: Path, tmp_path: Path) -> None:
    artist = api.create_artist(ARTIST)
    src = make_video(tmp_path / "src.mp4", seconds=6, seed=101)

    drop(src, data_dir, NAME)
    video = api.wait_for_status(NAME, {"STORED"}, timeout=300)

    # file in library/<group>/<artist>/..., inbox is empty
    stored = data_dir / video["stored_path"]
    assert stored.is_file(), f"missing {stored}"
    parts = Path(video["stored_path"]).parts
    assert parts[:3] == ("library", artist["group"], ARTIST), parts
    leftovers = [p for p in (data_dir / "inbox").rglob("*") if p.is_file()]
    assert leftovers == []

    # complete timeline, in order, each event with time and host
    events = api.timeline(video["id"])
    types = [e["type"] for e in events]
    assert _is_subsequence(EXPECTED_ORDER, types), "\n".join(
        f"{e['time']} {e['type']} {e['id']} <- {e.get('causation_id')}" for e in events
    )
    times = [e["time"] for e in events]
    assert times == sorted(times)
    for e in events:
        assert e["time"], e
        assert "@" in e["source"], f"no host in source: {e['source']}"
