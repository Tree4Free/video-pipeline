"""Every state-machine transition (Design-Doc 10) is observed in at least one scenario.

Runs last (see ``pytest_collection_modifyitems`` in conftest.py): the statuses each
scenario video went through are derived from its timeline and compared with
``TRANSITIONS``. What the stack cannot provoke is listed with a reason in ``KNOWN_GAPS``.
"""

from __future__ import annotations

import pytest

from api import Api
from scenarios import ALL_NAMES

# Status set by an event, as in crates/catalog/src/projection/state.rs (TABLE).
EVENT_STATUS = {
    "file.available": "DISCOVERED",
    "video.ingested": "INGESTED",
    "video.probed": "PROBED",
    "hash.requested": "HASH_QUEUED",
    "video.hashed": "HASHED",
    "video.duplicate_detected": "DUPLICATE",
    "encode.requested": "ENCODE_QUEUED",
    "encode.started": "ENCODING",
    "verify.completed": "VERIFIED",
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
    "HASHED -> ENCODE_QUEUED (unique)": ({"HASHED"}, {"ENCODE_QUEUED"}),
    "HASHED -> DUPLICATE": ({"HASHED"}, {"DUPLICATE"}),
    "DUPLICATE -> ENCODE_QUEUED (replace / not duplicate)": ({"DUPLICATE"}, {"ENCODE_QUEUED"}),
    "DUPLICATE -> DISCARDED": ({"DUPLICATE"}, {"DISCARDED"}),
    "ENCODE_QUEUED -> ENCODING": ({"ENCODE_QUEUED"}, {"ENCODING"}),
    "ENCODING -> VERIFIED": ({"ENCODING"}, {"VERIFIED"}),
    "VERIFIED -> STORED": ({"VERIFIED"}, {"STORED"}),
    "VERIFIED -> UNORGANIZED": ({"VERIFIED"}, {"UNORGANIZED"}),
    "UNORGANIZED -> STORED (assigned)": ({"UNORGANIZED"}, {"STORED"}),
    "STORED -> REPLACED": ({"STORED"}, {"REPLACED"}),
    "probe stage -> REJECTED": ({"INGESTED", "PROBED"}, {"REJECTED"}),
    "REJECTED -> retry": ({"REJECTED"}, {"INGESTED", "PROBED", "HASH_QUEUED", "ENCODE_QUEUED"}),
    "hash stage -> REJECTED": ({"HASH_QUEUED"}, {"REJECTED"}),
    "encode stage -> REJECTED": ({"ENCODE_QUEUED", "ENCODING"}, {"REJECTED"}),
    "verify stage -> REJECTED": ({"ENCODING"}, {"REJECTED"}),
    "sort stage -> REJECTED": ({"VERIFIED"}, {"REJECTED"}),
}

# Transitions that the dev stack cannot provoke without changing the services (out of scope
# of #173); each needs a forced failure of the respective service.
KNOWN_GAPS: dict[str, str] = {
    "hash stage -> REJECTED": "HASH_FAILED needs a failing hash worker; no test hook exists",
    "encode stage -> REJECTED": "ENCODE_FAILED needs a failing encoder run; no test hook exists",
    "verify stage -> REJECTED": "VERIFY_FAILED needs a corrupt encoder output; no hook exists",
    "sort stage -> REJECTED": "SORT_NO_RULE is not reachable with the dev sorter config",
}


def derive_path(events: list[dict], final_status: str) -> list[str]:
    """Status sequence of a video from its events; the final status closes the path."""
    path: list[str] = []
    for e in events:
        status = EVENT_STATUS.get(e["type"]) or (
            "ENCODE_QUEUED" if e["type"].startswith("encode.requested") else None
        )
        if status and (not path or path[-1] != status):
            path.append(status)
    if not path or path[-1] != final_status:
        path.append(final_status)  # DISCARDED / REPLACED are set by commands or other videos
    return path


def test_all_transitions_observed(api: Api) -> None:
    observed: set[tuple[str, str]] = set()
    seen = 0
    for name in ALL_NAMES:
        video = api.find_video(name)
        if video is None:
            continue  # e.g. extension reject without video row
        seen += 1
        path = derive_path(api.timeline(video["id"]), video["status"])
        observed.update(zip(path, path[1:], strict=False))
    if seen == 0:
        pytest.skip("no scenario ran in this session")

    missing = [
        label
        for label, (froms, tos) in TRANSITIONS.items()
        if label not in KNOWN_GAPS and not any(f in froms and t in tos for f, t in observed)
    ]
    assert not missing, "transitions not observed: " + ", ".join(missing)


def test_derive_path_without_stack() -> None:
    events = [{"type": t} for t in ("file.available", "video.ingested", "video.rejected")]
    assert derive_path(events, "REJECTED") == ["DISCOVERED", "INGESTED", "REJECTED"]
    stored = [{"type": "sort.completed"}, {"type": "encode.requested.test-fast"}]
    assert derive_path(stored, "REPLACED") == ["STORED", "ENCODE_QUEUED", "REPLACED"]
