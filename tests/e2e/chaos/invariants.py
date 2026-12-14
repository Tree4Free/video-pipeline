"""Invariants checked after every chaos scenario (Issue #50, Design-Doc 15).

Pure functions: they take API-shaped dicts and a data directory and return a list of
violation messages (empty = fine), so they are unit-tested without docker.
Folders below ``work/``, ``staging/``, ``duplicates/``, ``rejected/`` and ``trash/`` are named
after the video's ``correlation_id`` (Design-Doc 4.2).
"""

from __future__ import annotations

import hashlib
from collections import Counter
from collections.abc import Callable, Collection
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
            # the ingest marker (`ingest.json`) moves along with the folder by design
            found = [p for p in _files(data_dir / folder / cid) if p.suffix != ".json"]
            if len(found) != 1:
                problems.append(f"{name!r} ({status}): {len(found)} files in {folder}/{cid}")
        for folder in ("work", "staging"):
            # markers (`work/<id>/ingest.json`, `staging/<id>/sort*.json`) stay by design
            rest = [
                p.relative_to(data_dir)
                for p in _files(data_dir / folder / cid)
                if p.suffix != ".json"
            ]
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
    """Event ids are unique; at most one ``sort.completed``; ``encode.completed`` per attempt.

    An attempt is an ``encode.scheduled`` or a retry (``encode.failed`` / ``verify.failed``
    with ``will_retry``); ``encode.requested`` does not reach the catalog. A JetStream
    redelivery after a lost ack (e.g. the encoder lost its connection after publishing
    ``encode.completed``) starts the job again without a failure event: every
    ``encode.started`` therefore counts as an attempt as well (at-least-once delivery).
    """
    prefix = f"{label}: " if label else ""
    problems = []
    ids = Counter(e["id"] for e in timeline)
    problems += [f"{prefix}event id {i} occurs {n}x" for i, n in ids.items() if n > 1]
    types = Counter(e["type"] for e in timeline)
    if types["sort.completed"] > 1:
        problems.append(f"{prefix}{types['sort.completed']}x sort.completed")
    retries = sum(
        1
        for e in timeline
        if e["type"] in ("encode.failed", "verify.failed") and e.get("data", {}).get("will_retry")
    )
    attempts = max(types["encode.scheduled"] + retries, types["encode.started"])
    if types["encode.completed"] > attempts:
        problems.append(
            f"{prefix}{types['encode.completed']}x encode.completed for {attempts} attempt(s) "
            f"({types['encode.scheduled']} scheduled, {retries} retried)"
        )
    return problems


def no_duplicate_cases(api: Getter) -> list[str]:
    """At most one open duplicate case per (new, existing) pair."""
    items = api.get("/duplicates", status=["OPEN"], limit=200)["items"]
    pairs = Counter((d["new_video"]["id"], d["existing_video"]["id"]) for d in items)
    return [f"{n} open duplicate cases for videos {pair}" for pair, n in pairs.items() if n > 1]


def _is_applied(event: dict[str, Any]) -> bool:
    return (
        event["type"] == "library.reencoded" and event.get("data", {}).get("outcome") == "applied"
    )


def _applied(timeline: list[dict[str, Any]]) -> list[dict[str, Any]]:
    return [e for e in timeline if _is_applied(e)]


def one_apply_per_encode(timeline: list[dict[str, Any]], *, label: str = "") -> list[str]:
    """At most one applied ``library.reencoded`` per ``encode.scheduled``, none without one."""
    prefix = f"{label}: " if label else ""
    problems = []
    rounds: list[int] = [0]  # applied count of the pre-schedule round, then one per schedule
    for e in timeline:
        if e["type"] == "encode.scheduled":
            rounds.append(0)
        elif _is_applied(e):
            rounds[-1] += 1
    if rounds[0]:
        problems.append(f"{prefix}library.reencoded applied without encode.scheduled")
    for n, count in enumerate(rounds[1:], start=1):
        if count > 1:
            problems.append(f"{prefix}{count}x library.reencoded applied in encode round {n}")
    return problems


def reencode_kept_data(
    data_dir: Path, video: dict[str, Any], timeline: list[dict[str, Any]]
) -> list[str]:
    """No file is lost when the sorter applies an encode (Design-Doc 7.6, crash between renames).

    The last applied path is the stored one and exists; every applied encode moved the previous
    library file to the trash (``trash.added`` kind ``original``) and that file exists; a
    discarded result is in the trash as ``reject``.
    """
    name = video["original_name"]
    problems = []
    applied = _applied(timeline)
    if applied:
        path = applied[-1]["data"].get("path")
        if path != video.get("stored_path"):
            problems.append(
                f"{name!r}: applied path {path} != stored_path {video.get('stored_path')}"
            )
        elif not (data_dir / path).is_file():
            problems.append(f"{name!r}: applied library file missing: {path}")
    trashed = [e["data"] for e in timeline if e["type"] == "trash.added"]
    for e in applied:
        previous = e["data"]["previous_path"]
        match = [
            t for t in trashed if t.get("kind") == "original" and t["original_path"] == previous
        ]
        if not match:
            problems.append(f"{name!r}: no trash.added (original) for replaced file {previous}")
        problems += [
            f"{name!r}: trashed file missing: {t['path']}"
            for t in match
            if not (data_dir / t["path"]).is_file()
        ]
    for e in timeline:
        if e["type"] == "library.reencoded" and e.get("data", {}).get("outcome") == "discarded":
            if not any(t.get("kind") == "reject" for t in trashed):
                problems.append(f"{name!r}: discarded encode result is not in the trash")
            break
    return problems


def encode_settled(videos: list[dict[str, Any]], encode_names: Collection[str]) -> list[str]:
    """Videos that must be encoded are ``DONE``: nothing hangs in QUEUED/ENCODING or FAILED."""
    return [
        f"{v['original_name']!r}: encode_status {v.get('encode_status')}, expected DONE"
        for v in videos
        if v["original_name"] in encode_names and v.get("encode_status") != "DONE"
    ]


def library_playable(
    data_dir: Path, videos: list[dict[str, Any]], decode: Callable[[Path], bool]
) -> list[str]:
    """The library file of every stored video decodes without errors."""
    return [
        f"{v['original_name']!r}: library file does not decode: {v['stored_path']}"
        for v in videos
        if v["status"] in ("STORED", "UNORGANIZED")
        and v.get("stored_path")
        and (data_dir / v["stored_path"]).is_file()
        and not decode(data_dir / v["stored_path"])
    ]


def check_all(
    scenario_id: str,
    api: Any,
    data_dir: Path,
    videos: list[dict[str, Any]],
    timelines: dict[int, list[dict[str, Any]]],
    *,
    encode_names: Collection[str] = (),
    decode: Callable[[Path], bool],
) -> None:
    """Run every invariant; on violation fail with scenario id, findings and timelines."""
    problems = (
        one_record_per_input(api, [v["original_name"] for v in videos])
        + single_terminal_state(videos)
        + files_accounted(data_dir, videos)
        + no_duplicate_library_files(data_dir)
        + no_duplicate_cases(api)
        + encode_settled(videos, encode_names)
        + library_playable(data_dir, videos, decode)
    )
    for v in videos:
        timeline = timelines.get(v["id"], [])
        problems += no_duplicate_events(timeline, label=v["original_name"])
        problems += one_apply_per_encode(timeline, label=v["original_name"])
        problems += reencode_kept_data(data_dir, v, timeline)
    if problems:
        lines = [f"chaos scenario {scenario_id!r}: {len(problems)} violation(s)"]
        lines += [f"- {p}" for p in problems]
        for v in videos:
            lines.append(f"timeline {v['original_name']!r} ({v['status']}):")
            lines += [
                f"  {e['time']} {e['source']} {e['type']}" for e in timelines.get(v["id"], [])
            ]
        raise AssertionError("\n".join(lines))
