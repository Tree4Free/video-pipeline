"""Wait for the moment in a video's life where a fault is injected (Issue #50)."""

from __future__ import annotations

import time
from collections.abc import Iterable
from typing import Any

import httpx

from api import TERMINAL, Api

# Statuses in pipeline order (Design-Doc 10); everything after the target means "phase missed".
ORDER = [
    "DISCOVERED",
    "INGESTED",
    "PROBED",
    "HASH_QUEUED",
    "HASHED",
    "ENCODE_QUEUED",
    "ENCODING",
    "VERIFIED",
]

# States that end a video's run in a chaos scenario (Plan #50, step 4).
END_STATES = {"STORED", "UNORGANIZED", "DUPLICATE", "REJECTED"}


class PhaseMissed(Exception):
    """The video passed the wanted phase (or ended) before the poll saw it."""


def _find(api: Api, name: str) -> dict[str, Any] | None:
    try:
        return api.find_video(name)
    except httpx.HTTPError:
        return None  # catalog restarting: poll again


def wait_until_status(
    api: Api, name: str, statuses: Iterable[str], timeout: float, poll: float = 0.2
) -> dict[str, Any]:
    """Poll until the video has one of ``statuses``; raise ``PhaseMissed`` if it is past them."""
    wanted = set(statuses)
    last = max(ORDER.index(s) for s in wanted)
    deadline = time.monotonic() + timeout
    video = None
    while time.monotonic() < deadline:
        video = _find(api, name)
        if video is not None:
            status = video["status"]
            if status in wanted:
                return video
            if status in TERMINAL or (status in ORDER and ORDER.index(status) > last):
                raise PhaseMissed(f"{name!r} is already {status}, wanted {sorted(wanted)}")
        time.sleep(poll)
    raise AssertionError(
        f"timeout after {timeout:.0f}s waiting for {sorted(wanted)} on {name!r}: "
        f"{video['status'] if video else 'not in catalog'}"
    )


def wait_until_event(
    api: Api, video_id: int, event_type: str, timeout: float, poll: float = 0.5
) -> dict[str, Any]:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            for event in api.timeline(video_id):
                if event["type"] == event_type:
                    return event
        except httpx.HTTPError:
            pass
        time.sleep(poll)
    raise AssertionError(f"timeout after {timeout:.0f}s waiting for event {event_type!r}")


def wait_all_ended(
    api: Api, names: list[str], timeout: float, poll: float = 2.0
) -> list[dict[str, Any]]:
    """Wait until every input is in an end state; tolerates API outages in between."""
    deadline = time.monotonic() + timeout
    seen: dict[str, dict[str, Any] | None] = dict.fromkeys(names)
    while time.monotonic() < deadline:
        for name in names:
            video = _find(api, name)
            if video is not None:
                seen[name] = video
        if all(v is not None and v["status"] in END_STATES for v in seen.values()):
            return [seen[n] for n in names]  # type: ignore[misc]
        time.sleep(poll)
    state = {n: (v["status"] if v else "missing") for n, v in seen.items()}
    raise AssertionError(f"timeout after {timeout:.0f}s, not all in an end state: {state}")
