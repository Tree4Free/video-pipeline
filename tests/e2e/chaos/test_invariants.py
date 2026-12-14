"""Invariants against constructed data (no docker needed)."""

from __future__ import annotations

from pathlib import Path
from typing import Any

import pytest

from chaos import invariants as inv


def video(name: str, status: str, cid: str = "C1", **extra: Any) -> dict[str, Any]:
    return {"id": 1, "original_name": name, "status": status, "correlation_id": cid, **extra}


def put(root: Path, rel: str, data: bytes = b"x") -> None:
    path = root / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)


class FakeApi:
    def __init__(self, videos: list[dict] | None = None, duplicates: list[dict] | None = None):
        self.videos = videos or []
        self.duplicates = duplicates or []

    def get(self, path: str, **params: Any) -> Any:
        if path == "/videos":
            return {"items": [v for v in self.videos if params["q"] in v["original_name"]]}
        assert path == "/duplicates"
        return {"items": self.duplicates}


def test_one_record_per_input() -> None:
    api = FakeApi([video("a.mp4", "STORED"), video("b.mp4", "STORED"), video("b.mp4", "STORED")])
    problems = inv.one_record_per_input(api, ["a.mp4", "b.mp4", "c.mp4"])
    assert len(problems) == 2
    assert "'b.mp4': 2" in problems[0] and "'c.mp4': 0" in problems[1]


def test_single_terminal_state() -> None:
    assert inv.single_terminal_state([video("a", "STORED"), video("b", "DUPLICATE")]) == []
    assert "SORT_QUEUED" in inv.single_terminal_state([video("a", "SORT_QUEUED")])[0]


def test_files_accounted_ok(tmp_path: Path) -> None:
    put(tmp_path, "library/Gruppe/A/a.mp4")
    put(tmp_path, "duplicates/C2/v.mp4")
    put(tmp_path, "rejected/C3/r.mp4")
    videos = [
        video("a.mp4", "STORED", "C1", stored_path="library/Gruppe/A/a.mp4"),
        video("v.mp4", "DUPLICATE", "C2"),
        video("r.mp4", "REJECTED", "C3"),
    ]
    assert inv.files_accounted(tmp_path, videos) == []


def test_files_accounted_finds_lost_file_and_leftovers(tmp_path: Path) -> None:
    put(tmp_path, "work/C1/a.mp4")  # rest in work/
    put(tmp_path, "inbox/sub/a.mp4")  # still in the inbox
    put(tmp_path, "staging/C1/out.mp4.part")
    put(tmp_path, "work/C1/ingest.json")  # markers are no leftovers
    put(tmp_path, "staging/C1/sort.json")
    put(tmp_path, "staging/C1/sort.1.json")
    put(tmp_path, "duplicates/C2/ingest.json")  # the marker alone is not the duplicate file
    videos = [
        video("a.mp4", "STORED", "C1", stored_path="library/G/A/a.mp4"),  # file is missing
        video("v.mp4", "DUPLICATE", "C2"),  # nothing in duplicates/C2
    ]
    problems = "\n".join(inv.files_accounted(tmp_path, videos))
    assert "stored file missing" in problems
    assert "inbox still holds inbox/sub/a.mp4" in problems
    assert "leftovers in work/C1: ['work/C1/a.mp4']" in problems
    assert "json" not in problems
    assert "leftovers in staging/C1" in problems
    assert "0 files in duplicates/C2" in problems


def test_files_accounted_ignores_marker_beside_duplicate(tmp_path: Path) -> None:
    put(tmp_path, "duplicates/C2/v.mp4")
    put(tmp_path, "duplicates/C2/ingest.json")
    assert inv.files_accounted(tmp_path, [video("v.mp4", "DUPLICATE", "C2")]) == []


def test_no_duplicate_library_files(tmp_path: Path) -> None:
    put(tmp_path, "library/G/A/one.mp4", b"same")
    put(tmp_path, "library/G/B/two.mp4", b"same")
    put(tmp_path, "library/G/B/three.mp4", b"other")
    problems = inv.no_duplicate_library_files(tmp_path)
    assert len(problems) == 1 and "one.mp4" in problems[0] and "two.mp4" in problems[0]
    (tmp_path / "library/G/B/two.mp4").unlink()
    assert inv.no_duplicate_library_files(tmp_path) == []


def ev(i: str, t: str) -> dict[str, str]:
    return {"id": i, "type": t, "time": "t", "source": "x@y"}


def test_no_duplicate_events() -> None:
    ok = [ev("1", "encode.scheduled"), ev("2", "encode.completed"), ev("3", "sort.completed")]
    assert inv.no_duplicate_events(ok) == []
    twice = [ev("1", "sort.completed"), ev("1", "sort.completed")]
    problems = inv.no_duplicate_events(twice, label="v")
    assert any("event id 1 occurs 2x" in p for p in problems)
    assert any("2x sort.completed" in p for p in problems)
    again = [ev("1", "encode.scheduled"), ev("2", "encode.completed"), ev("3", "encode.completed")]
    assert any("2x encode.completed" in p for p in inv.no_duplicate_events(again))
    retry = {**ev("4", "encode.failed"), "data": {"will_retry": True}}
    assert inv.no_duplicate_events([*again, retry]) == []
    final = {**ev("4", "encode.failed"), "data": {"will_retry": False}}
    assert inv.no_duplicate_events([*again, final]) != []
    # redelivery after a lost ack: two starts, two completions, no failure event in between
    redelivered = [
        ev("1", "encode.scheduled"),
        ev("2", "encode.started"),
        ev("3", "encode.completed"),
        ev("4", "encode.started"),
        ev("5", "encode.completed"),
    ]
    assert inv.no_duplicate_events(redelivered) == []
    assert inv.no_duplicate_events([*redelivered, ev("6", "encode.completed")]) != []


def sched(i: str) -> dict:
    return ev(i, "encode.scheduled")


def applied(i: str, previous: str = "library/G/A/a.mkv", path: str = "library/G/A/a.mp4") -> dict:
    return {
        **ev(i, "library.reencoded"),
        "data": {"outcome": "applied", "previous_path": previous, "path": path},
    }


def test_one_apply_per_encode() -> None:
    assert inv.one_apply_per_encode([sched("1"), applied("2")]) == []
    assert inv.one_apply_per_encode([sched("1"), applied("2"), sched("3"), applied("4")]) == []
    twice = inv.one_apply_per_encode([sched("1"), applied("2"), applied("3")], label="v")
    assert len(twice) == 1 and "2x library.reencoded applied in encode round 1" in twice[0]
    assert "without encode.scheduled" in inv.one_apply_per_encode([applied("1")])[0]


def trash_added(i: str, original: str, path: str, kind: str = "original") -> dict:
    return {
        **ev(i, "trash.added"),
        "data": {"kind": kind, "original_path": original, "path": path},
    }


def test_reencode_kept_data(tmp_path: Path) -> None:
    v = video("a.mp4", "STORED", stored_path="library/G/A/a.mp4")
    timeline = [
        sched("1"),
        applied("2"),
        trash_added("3", "library/G/A/a.mkv", "trash/C1/a.mkv"),
    ]
    put(tmp_path, "library/G/A/a.mp4")
    assert "trashed file missing" in inv.reencode_kept_data(tmp_path, v, timeline)[0]
    put(tmp_path, "trash/C1/a.mkv")
    assert inv.reencode_kept_data(tmp_path, v, timeline) == []
    assert "no trash.added" in inv.reencode_kept_data(tmp_path, v, timeline[:2])[0]
    (tmp_path / "library/G/A/a.mp4").unlink()
    assert "library file missing" in inv.reencode_kept_data(tmp_path, v, timeline)[0]
    put(tmp_path, "library/G/A/a.mp4")
    other = video("a.mp4", "STORED", stored_path="library/G/A/b.mp4")
    assert "!= stored_path" in inv.reencode_kept_data(tmp_path, other, timeline)[0]


def test_reencode_kept_data_discarded(tmp_path: Path) -> None:
    v = video("a.mp4", "STORED", stored_path="library/G/A/a.mkv")
    discarded = {**ev("2", "library.reencoded"), "data": {"outcome": "discarded"}}
    assert "not in the trash" in inv.reencode_kept_data(tmp_path, v, [discarded])[0]
    put(tmp_path, "trash/C1/out.mp4")
    kept = [discarded, trash_added("3", "staging/C1/out.mp4", "trash/C1/out.mp4", "reject")]
    assert inv.reencode_kept_data(tmp_path, v, kept) == []


def test_encode_settled() -> None:
    done = video("a.mp4", "STORED", encode_status="DONE")
    other = video("b.mp4", "STORED", encode_status="NONE")
    assert inv.encode_settled([done, other], {"a.mp4"}) == []
    for status in ("ENCODING", "FAILED"):
        stuck = video("a.mp4", "STORED", encode_status=status)
        assert status in inv.encode_settled([stuck], {"a.mp4"})[0]


def test_library_playable(tmp_path: Path) -> None:
    put(tmp_path, "library/G/A/a.mp4")
    v = video("a.mp4", "STORED", stored_path="library/G/A/a.mp4")
    assert inv.library_playable(tmp_path, [v], lambda p: True) == []
    assert "does not decode" in inv.library_playable(tmp_path, [v], lambda p: False)[0]
    dup = video("d.mp4", "DUPLICATE")
    assert inv.library_playable(tmp_path, [dup], lambda p: False) == []


def test_no_duplicate_cases() -> None:
    def case(new: int, old: int) -> dict:
        return {"new_video": {"id": new}, "existing_video": {"id": old}}

    assert inv.no_duplicate_cases(FakeApi(duplicates=[case(1, 2), case(3, 2)])) == []
    assert len(inv.no_duplicate_cases(FakeApi(duplicates=[case(1, 2), case(1, 2)]))) == 1


def test_check_all_reports_scenario_and_timeline(tmp_path: Path) -> None:
    v = video("a.mp4", "SORT_QUEUED")
    api = FakeApi([v])
    with pytest.raises(AssertionError) as exc:
        inv.check_all(
            "kill-x", api, tmp_path, [v], {1: [ev("1", "video.probed")]}, decode=lambda p: True
        )
    text = str(exc.value)
    assert "'kill-x'" in text and "SORT_QUEUED" in text and "video.probed" in text


def test_check_all_passes(tmp_path: Path) -> None:
    put(tmp_path, "library/G/A/a.mp4")
    v = video("a.mp4", "STORED", stored_path="library/G/A/a.mp4")
    inv.check_all(
        "ok", FakeApi([v]), tmp_path, [v], {1: [ev("1", "sort.completed")]}, decode=lambda p: True
    )
