"""Invariants checked after every chaos scenario (Issue #50, Design-Doc 15).

Pure functions: they take API-shaped dicts and a data directory and return a list of
violation messages (empty = fine), so they are unit-tested without docker.
Folders below ``work/``, ``staging/``, ``duplicates/``, ``rejected/`` and ``trash/`` are named
after the video's ``correlation_id`` (Design-Doc 4.2).
"""

from __future__ import annotations

import hashlib
from collections import Counter
from pathlib import Path
from typing import Any, Protocol

END_STATES = {"STORED", "UNORGANIZED", "DUPLICATE", "REJECTED"}


class Getter(Protocol):
    def get(self, path: str, **params: Any) -> Any: ...


def one_record_per_input(api: Getter, names: list[str]) -> list[str]:
    """Every input has exactly one video record (exact match on ``original_name``)."""
    problems = []
    for name in names:
        items = api.get("/videos", q=name, limit=100)["items"]
        count = sum(1 for i in items if i["original_name"] == name)
        if count != 1:
            problems.append(f"{name!r}: {count} video records, expected 1")
    return problems


def single_terminal_state(videos: list[dict[str, Any]]) -> list[str]:
    return [
        f"{v['original_name']!r}: status {v['status']}, expected one of {sorted(END_STATES)}"
        for v in videos
        if v["status"] not in END_STATES
    ]


def _files(path: Path) -> list[Path]:
    return [p for p in path.rglob("*") if p.is_file()] if path.is_dir() else []


def files_accounted(data_dir: Path, videos: list[dict[str, Any]]) -> list[str]:
    """Each input exists at exactly the place its end state demands; no leftovers elsewhere."""
    problems = []
    names = {v["original_name"] for v in videos}
    for leftover in _files(data_dir / "inbox"):
        if leftover.name in names:
            problems.append(f"inbox still holds {leftover.relative_to(data_dir)}")
    for v in videos:
        name, cid, status = v["original_name"], v["correlation_id"], v["status"]
        if status in ("STORED", "UNORGANIZED"):
            stored = v.get("stored_path")
            if not stored or not (data_dir / stored).is_file():
                problems.append(f"{name!r} ({status}): stored file missing: {stored}")
        elif status in ("DUPLICATE", "REJECTED"):
            folder = "duplicates" if status == "DUPLICATE" else "rejected"
            found = _files(data_dir / folder / cid)
            if len(found) != 1:
                problems.append(f"{name!r} ({status}): {len(found)} files in {folder}/{cid}")
        for folder in ("work", "staging"):
            rest = [p.relative_to(data_dir) for p in _files(data_dir / folder / cid)]
            if rest:
                problems.append(f"{name!r}: leftovers in {folder}/{cid}: {[str(p) for p in rest]}")
    return problems


def no_duplicate_library_files(data_dir: Path) -> list[str]:
    """No two files in ``library/`` with the same SHA-256."""
    by_hash: dict[str, list[Path]] = {}
    for path in _files(data_dir / "library"):
        digest = hashlib.sha256()
        with path.open("rb") as f:
            for chunk in iter(lambda: f.read(1 << 20), b""):
                digest.update(chunk)
        by_hash.setdefault(digest.hexdigest(), []).append(path)
    return [
        f"identical library files: {[str(p.relative_to(data_dir)) for p in paths]}"
        for paths in by_hash.values()
        if len(paths) > 1
    ]


def no_duplicate_events(timeline: list[dict[str, Any]], *, label: str = "") -> list[str]:
    """Event ids are unique; at most one ``sort.completed``; ``encode.completed`` per attempt."""
    prefix = f"{label}: " if label else ""
    problems = []
    ids = Counter(e["id"] for e in timeline)
    problems += [f"{prefix}event id {i} occurs {n}x" for i, n in ids.items() if n > 1]
    types = Counter(e["type"] for e in timeline)
    if types["sort.completed"] > 1:
        problems.append(f"{prefix}{types['sort.completed']}x sort.completed")
    if types["encode.completed"] > max(types["encode.requested"], 1):
        problems.append(
            f"{prefix}{types['encode.completed']}x encode.completed "
            f"for {types['encode.requested']} encode.requested"
        )
    return problems


def no_duplicate_cases(api: Getter) -> list[str]:
    """At most one open duplicate case per (new, existing) pair."""
    items = api.get("/duplicates", status=["OPEN"], limit=200)["items"]
    pairs = Counter((d["new_video"]["id"], d["existing_video"]["id"]) for d in items)
    return [f"{n} open duplicate cases for videos {pair}" for pair, n in pairs.items() if n > 1]


def check_all(
    scenario_id: str,
    api: Any,
    data_dir: Path,
    videos: list[dict[str, Any]],
    timelines: dict[int, list[dict[str, Any]]],
) -> None:
    """Run every invariant; on violation fail with scenario id, findings and timelines."""
    problems = (
        one_record_per_input(api, [v["original_name"] for v in videos])
        + single_terminal_state(videos)
        + files_accounted(data_dir, videos)
        + no_duplicate_library_files(data_dir)
        + no_duplicate_cases(api)
    )
    for v in videos:
        problems += no_duplicate_events(timelines.get(v["id"], []), label=v["original_name"])
    if problems:
        lines = [f"chaos scenario {scenario_id!r}: {len(problems)} violation(s)"]
        lines += [f"- {p}" for p in problems]
        for v in videos:
            lines.append(f"timeline {v['original_name']!r} ({v['status']}):")
            lines += [
                f"  {e['time']} {e['source']} {e['type']}" for e in timelines.get(v["id"], [])
            ]
        raise AssertionError("\n".join(lines))
