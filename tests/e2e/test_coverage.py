"""Every state-machine transition (Design-Doc 10) is observed in at least one scenario.

Runs last (see ``pytest_collection_modifyitems`` in conftest.py): the statuses each
scenario video went through are derived from its timeline and compared with
``TRANSITIONS``. What the stack cannot provoke is listed with a reason in ``KNOWN_GAPS``.
"""

from __future__ import annotations

import pytest

from api import Api
from scenarios import ALL_NAMES

# Status set by an event, as in crates/catalog/src/projection/state.rs (TABLE). Since v0.7
# `encode.*` and `verify.*` events no longer change the video status (see ENCODE below).
EVENT_STATUS = {
    "file.available": "DISCOVERED",
    "video.ingested": "INGESTED",
    "video.probed": "PROBED",
    "hash.requested": "HASH_QUEUED",
    "video.hashed": "HASHED",
    "video.duplicate_detected": "DUPLICATE",
    "sort.requested": "SORT_QUEUED",
    "sort.unorganized": "UNORGANIZED",
    "sort.completed": "STORED",
    "video.rejected": "REJECTED",
}

# label -> (possible source states, possible target states); Design-Doc 10 diagram.
TRANSITIONS: dict[str, tuple[set[str], set[str]]] = {
    "DISCOVERED -> INGESTED": ({"DISCOVERED"}, {"INGESTED"}),
    "INGESTED -> PROBED": ({"INGESTED"}, {"PROBED"}),
    "PROBED -> HASH_QUEUED": ({"PROBED"}, {"HASH_QUEUED"}),
    "HASH_QUEUED -> HASHED": ({"HASH_QUEUED"}, {"HASHED"}),
    "HASHED -> SORT_QUEUED (unique)": ({"HASHED"}, {"SORT_QUEUED"}),
    "HASHED -> DUPLICATE": ({"HASHED"}, {"DUPLICATE"}),
    "DUPLICATE -> SORT_QUEUED (replace / not duplicate)": ({"DUPLICATE"}, {"SORT_QUEUED"}),
    "DUPLICATE -> DISCARDED": ({"DUPLICATE"}, {"DISCARDED"}),
    "SORT_QUEUED -> STORED": ({"SORT_QUEUED"}, {"STORED"}),
    "SORT_QUEUED -> UNORGANIZED": ({"SORT_QUEUED"}, {"UNORGANIZED"}),
    "UNORGANIZED -> STORED (assigned)": ({"UNORGANIZED"}, {"STORED"}),
    "STORED -> REPLACED": ({"STORED"}, {"REPLACED"}),
    "probe stage -> REJECTED": ({"INGESTED", "PROBED"}, {"REJECTED"}),
    # the sort retry (#212) sorts directly: REJECTED -> STORED / UNORGANIZED
    "REJECTED -> retry": (
        {"REJECTED"},
        {"INGESTED", "PROBED", "HASH_QUEUED", "SORT_QUEUED", "STORED", "UNORGANIZED"},
    ),
    # `hash.requested` does not reach the catalog (Design-Doc 10): the hash worker rejects a
    # PROBED video
    "hash stage -> REJECTED": ({"PROBED", "HASH_QUEUED"}, {"REJECTED"}),
    "sort stage -> REJECTED": ({"SORT_QUEUED"}, {"REJECTED"}),
}

# Encode status of a library video (STORED / UNORGANIZED), Design-Doc 10. Starts with NONE
# at the sort. `library.reencoded` and `encode.select` depend on their payload, see
# `_encode_step`.
ENCODE_EVENT_STATUS = {
    "encode.scheduled": "QUEUED",
    "encode.started": "ENCODING",
    "encode.skipped": "SKIPPED",
}
ENCODE_TRANSITIONS: dict[str, tuple[set[str], set[str]]] = {
    "NONE -> QUEUED (rule / manual)": ({"NONE"}, {"QUEUED"}),
    "QUEUED -> ENCODING": ({"QUEUED"}, {"ENCODING"}),
    "ENCODING -> DONE": ({"ENCODING"}, {"DONE"}),
    "ENCODING -> SKIPPED": ({"ENCODING"}, {"SKIPPED"}),
    "ENCODING -> FAILED": ({"ENCODING"}, {"FAILED"}),
    "NONE -> EXCLUDED": ({"NONE"}, {"EXCLUDED"}),
    "EXCLUDED -> NONE (include)": ({"EXCLUDED"}, {"NONE"}),
    "SKIPPED -> QUEUED (queue again)": ({"SKIPPED"}, {"QUEUED"}),
    "DONE -> QUEUED (confirmed re-encode)": ({"DONE"}, {"QUEUED"}),
    "FAILED -> QUEUED (retry)": ({"FAILED"}, {"QUEUED"}),
}

# Transitions that the dev stack cannot provoke; each needs a reason and a follow-up issue.
KNOWN_GAPS: dict[str, str] = {
    "DISCOVERED -> INGESTED": (
        "an inbox drop starts at INGESTED (Design-Doc 5.1); DISCOVERED comes only from "
        "`vp.file.available` of the download service (phase 2, #52)"
    ),
    "PROBED -> HASH_QUEUED": (
        "`vp.hash.requested` lives in VP_HASH and does not reach the catalog (Design-Doc 10)"
    ),
    "HASH_QUEUED -> HASHED": "HASH_QUEUED is not reached in operation (Design-Doc 10)",
}


def derive_path(events: list[dict], final_status: str) -> list[str]:
    """Video status sequence from its events; the final status closes the path."""
    path: list[str] = []
    for e in events:
        status = EVENT_STATUS.get(e["type"])
        if status and (not path or path[-1] != status):
            path.append(status)
    if not path or path[-1] != final_status:
        path.append(final_status)  # DISCARDED / REPLACED are set by commands or other videos
    return path


def _encode_step(event: dict, current: str | None) -> str | None:
    """Encode status after ``event``; ``None`` while the video is not in the library yet."""
    kind, data = event["type"], event.get("data") or {}
    if kind in ("sort.completed", "sort.unorganized"):
        return current or "NONE"  # a manual assignment (sort.completed again) keeps it
    if current is None:
        return None
    if kind in ENCODE_EVENT_STATUS:
        return ENCODE_EVENT_STATUS[kind]
    if kind == "library.reencoded" and data.get("outcome") == "applied":
        return "DONE"
    if kind in ("encode.failed", "verify.failed") and data.get("will_retry") is False:
        return "FAILED"
    if kind == "encode.select":
        if data.get("action") == "exclude":
            return "EXCLUDED"
        if data.get("action") == "include" and current == "EXCLUDED":
            return "NONE"
    return current


def derive_encode_path(events: list[dict], final_encode_status: str) -> list[str]:
    """Encode status sequence of a library video from its events; ``[]`` if never stored."""
    path: list[str] = []
    current: str | None = None
    for e in events:
        current = _encode_step(e, current)
        if current and (not path or path[-1] != current):
            path.append(current)
    if path and path[-1] != final_encode_status:
        path.append(final_encode_status)
    return path


def _missing(
    transitions: dict[str, tuple[set[str], set[str]]], observed: set[tuple[str, str]]
) -> list[str]:
    return [
        label
        for label, (froms, tos) in transitions.items()
        if label not in KNOWN_GAPS and not any(f in froms and t in tos for f, t in observed)
    ]


def test_all_transitions_observed(api: Api) -> None:
    observed: set[tuple[str, str]] = set()
    observed_encode: set[tuple[str, str]] = set()
    seen = 0
    for name in ALL_NAMES:
        video = api.find_video(name)
        if video is None:
            continue  # e.g. extension reject without video row
        seen += 1
        events = api.timeline(video["id"])
        path = derive_path(events, video["status"])
        observed.update(zip(path, path[1:], strict=False))
        encode_path = derive_encode_path(events, video["encode_status"])
        observed_encode.update(zip(encode_path, encode_path[1:], strict=False))
    if seen == 0:
        pytest.skip("no scenario ran in this session")

    missing = _missing(TRANSITIONS, observed)
    assert not missing, "transitions not observed: " + ", ".join(missing)
    missing = _missing(ENCODE_TRANSITIONS, observed_encode)
    assert not missing, "encode transitions not observed: " + ", ".join(missing)


def test_derive_path_without_stack() -> None:
    events = [{"type": t} for t in ("file.available", "video.ingested", "video.rejected")]
    assert derive_path(events, "REJECTED") == ["DISCOVERED", "INGESTED", "REJECTED"]
    stored = [{"type": t} for t in ("video.hashed", "sort.requested", "sort.completed")]
    assert derive_path(stored, "REPLACED") == ["HASHED", "SORT_QUEUED", "STORED", "REPLACED"]
    # encode events do not change the video status
    with_encode = [*stored, {"type": "encode.scheduled"}, {"type": "encode.started"}]
    assert derive_path(with_encode, "STORED") == ["HASHED", "SORT_QUEUED", "STORED"]


def _e(kind: str, **data: object) -> dict:
    return {"type": kind, "data": data}


def test_derive_encode_path_without_stack() -> None:
    sorted_ = [_e("sort.requested"), _e("sort.completed")]
    done = [
        *sorted_,
        _e("encode.scheduled"),
        _e("encode.started"),
        _e("library.reencoded", outcome="applied"),
    ]
    assert derive_encode_path(done, "DONE") == ["NONE", "QUEUED", "ENCODING", "DONE"]
    # a never stored video has no encode path; a stored one starts with NONE
    assert derive_encode_path([_e("video.rejected")], "NONE") == []
    assert derive_encode_path(sorted_, "NONE") == ["NONE"]
    # an encode.* event before the sort does not count
    assert derive_encode_path([_e("encode.scheduled"), *sorted_], "NONE") == ["NONE"]
    # manual assignment (sort.unorganized, then sort.completed) keeps the status
    assigned = [_e("sort.unorganized"), _e("encode.scheduled"), _e("sort.completed")]
    assert derive_encode_path(assigned, "QUEUED") == ["NONE", "QUEUED"]


def test_derive_encode_path_skipped_failed_excluded() -> None:
    sorted_ = [_e("sort.completed")]
    skipped = [*sorted_, _e("encode.scheduled"), _e("encode.started"), _e("encode.skipped")]
    assert derive_encode_path(skipped, "SKIPPED") == ["NONE", "QUEUED", "ENCODING", "SKIPPED"]
    queued_again = [*skipped, _e("encode.scheduled"), _e("encode.started")]
    assert derive_encode_path(queued_again, "DONE")[-4:] == [
        "SKIPPED",
        "QUEUED",
        "ENCODING",
        "DONE",
    ]
    failed = [
        *sorted_,
        _e("encode.scheduled"),
        _e("encode.started"),
        _e("encode.failed", will_retry=True),
        _e("encode.started"),
        _e("encode.failed", will_retry=False),
    ]
    assert derive_encode_path(failed, "FAILED") == ["NONE", "QUEUED", "ENCODING", "FAILED"]
    verify_failed = [*sorted_, _e("encode.scheduled"), _e("verify.failed", will_retry=False)]
    assert derive_encode_path(verify_failed, "FAILED") == ["NONE", "QUEUED", "FAILED"]
    # confirmed re-encode (DONE -> QUEUED) and retry of a failed encode (FAILED -> QUEUED)
    done = [*sorted_, _e("encode.scheduled"), _e("library.reencoded", outcome="applied")]
    again = [*done, _e("encode.select", action="queue"), _e("encode.scheduled")]
    assert derive_encode_path(again, "DONE")[-3:] == ["DONE", "QUEUED", "DONE"]
    retried = [*failed, _e("job.retry"), _e("encode.scheduled", reason="retry")]
    assert derive_encode_path(retried, "DONE")[3:6] == ["FAILED", "QUEUED", "DONE"]
    excluded = [
        *sorted_,
        _e("encode.select", action="exclude"),
        _e("encode.select", action="include"),
    ]
    assert derive_encode_path(excluded, "NONE") == ["NONE", "EXCLUDED", "NONE"]
    # `include` of a video that is not excluded changes nothing; `queue` neither
    other = [*sorted_, _e("encode.select", action="include"), _e("encode.select", action="queue")]
    assert derive_encode_path(other, "NONE") == ["NONE"]
    # discarded results leave the status as it is (the catalog sets SKIPPED from the reason)
    discarded = [*sorted_, _e("library.reencoded", outcome="discarded")]
    assert derive_encode_path(discarded, "NONE") == ["NONE"]
