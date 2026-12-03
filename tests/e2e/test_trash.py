"""Scenarios: permanently deleting trash entries, one by one and all at once (#363).

Runs after the scenarios that create trash entries (alphabetical order) and before
`test_coverage.py`; none of the later tests reads the trash.
"""

from __future__ import annotations

from pathlib import Path

from api import Api
from scenarios import REMUX_MKV, Batch, check_timeline

PURGE_TIMEOUT = 60.0


def _trash_ids(api: Api) -> set[int]:
    return {t["id"] for t in api.trash()}


def _files_below_trash(data_dir: Path) -> list[Path]:
    """Everything below `trash/` except the sorter's own index."""
    return [
        p
        for p in (data_dir / "trash").rglob("*")
        if p.is_file() and ".index" not in p.relative_to(data_dir / "trash").parts
    ]


def test_purge_single_entry(api: Api, data_dir: Path, batch: Batch) -> None:
    video = api.wait_for_status(REMUX_MKV, {"STORED"}, 600)
    entry = api.wait_for(
        lambda: next(iter(api.trash_for(video["id"], "original")), None), 60, "trash entry original"
    )
    file = data_dir / entry["path"]
    assert file.is_file()
    others = _trash_ids(api) - {entry["id"]}

    api.post(f"/trash/{entry['id']}/purge", {"confirm": True})

    api.wait_for(
        lambda: entry["id"] not in _trash_ids(api), PURGE_TIMEOUT, "trash entry gone from /trash"
    )
    assert not file.exists(), "file must be deleted from trash/"
    assert others <= _trash_ids(api), "other entries must be untouched"
    check_timeline(api, video["id"], ["trash.added", "trash.purged"])


def test_purge_all_entries(api: Api, data_dir: Path, batch: Batch) -> None:
    entries = api.trash()
    assert entries, "earlier scenarios must have left entries in the trash"
    files = [data_dir / e["path"] for e in entries]
    assert any(f.exists() for f in files)

    api.post("/trash/purge", {"confirm": True, "expected_count": len(entries)})

    api.wait_for(lambda: not api.trash(), PURGE_TIMEOUT, "trash empty")
    assert not any(f.exists() for f in files)
    assert _files_below_trash(data_dir) == []
