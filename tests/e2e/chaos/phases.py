"""Wait for the moment in a video's life where a fault is injected (Issue #50)."""

from __future__ import annotations

import time
from collections.abc import Callable, Iterable
from typing import Any

import httpx

from api import ENCODE_TERMINAL, TERMINAL, Api

# Video statuses in pipeline order (Design-Doc 10); everything after the target means
# "phase missed". The optional encoding (v0.7) runs on its own axis, see ENCODE_ORDER.
ORDER = [
    "DISCOVERED",
    "INGESTED",
    "PROBED",
    "HASH_QUEUED",
    "HASHED",
    "SORT_QUEUED",
]

# `encode_status` before a terminal value (Design-Doc 10); the library video is stored first.
ENCODE_ORDER = ["NONE", "QUEUED", "ENCODING"]

# Phases that are not a status: reached when the key event is in the timeline and the
# closing event is not yet (Design-Doc 7.6: the sorter is applying the encoded file).
EVENT_PHASES = {"verify.completed": "library.reencoded"}

# States that end a video's run in a chaos scenario (Plan #50, step 4).
END_STATES = {"STORED", "UNORGANIZED", "DUPLICATE", "REJECTED"}


class PhaseMissed(Exception):
    """The video passed the wanted phase (or ended) before the poll saw it."""


def status_phase(status: str, wanted: Iterable[str]) -> bool:
    """True if ``status`` is wanted, False to keep polling, ``PhaseMissed`` if it is past."""
    wanted = set(wanted)
    if status in wanted:
        return True
    last = max(ORDER.index(s) for s in wanted)
    if status in TERMINAL or (status in ORDER and ORDER.index(status) > last):
        raise PhaseMissed(f"already {status}, wanted {sorted(wanted)}")
    return False


def encode_phase(video: dict[str, Any], wanted: Iterable[str]) -> bool:
    """Same for the ``encode_status`` axis; waits through the storing before the encode."""
    wanted = set(wanted)
    last = max(ENCODE_ORDER.index(s) for s in wanted)
    status = video.get("encode_status") or "NONE"
    if status in wanted:
        return True
    if status in ENCODE_TERMINAL or (status in ENCODE_ORDER and ENCODE_ORDER.index(status) > last):
        raise PhaseMissed(f"already encode_status {status}, wanted {sorted(wanted)}")
    if video["status"] in ("DUPLICATE", "REJECTED"):
        raise PhaseMissed(f"ended as {video['status']} without an encode")
    return False


def event_phase(types: Iterable[str], event: str) -> bool:
    """True once ``event`` is in the timeline and its closing event is not."""
    types = set(types)
    closing = EVENT_PHASES[event]
    if closing in types:
        raise PhaseMissed(f"already {closing}, wanted the window after {event}")
    return event in types


def _find(api: Api, name: str) -> dict[str, Any] | None:
    try:
        return api.find_video(name)
    except httpx.HTTPError:
        return None  # catalog restarting: poll again


def wait_until_status(
    api: Api, name: str, statuses: Iterable[str], timeout: float, poll: float = 0.2
) -> dict[str, Any]:
    """Poll until the video has one of ``statuses``; raise ``PhaseMissed`` if it is past them."""
    return _wait(api, name, lambda v: status_phase(v["status"], statuses), statuses, timeout, poll)


def _wait(
    api: Api,
    name: str,
    reached: Callable[[dict[str, Any]], bool],
    wanted: Iterable[str],
    timeout: float,
    poll: float,
) -> dict[str, Any]:
    deadline = time.monotonic() + timeout
    video = None
    while time.monotonic() < deadline:
        video = _find(api, name)
        if video is not None:
            try:
                if reached(video):
                    return video
            except PhaseMissed as e:
                raise PhaseMissed(f"{name!r}: {e}") from None
        time.sleep(poll)
    raise AssertionError(
        f"timeout after {timeout:.0f}s waiting for {sorted(wanted)} on {name!r}: "
        f"{video['status'] if video else 'not in catalog'}"
    )


def wait_until_phase(
    api: Api, name: str, scenario: Any, timeout: float, poll: float = 0.2
) -> dict[str, Any]:
    """Wait for ``scenario.phase`` on the axis ``scenario.axis`` (status | encode | event)."""
    phase = scenario.phase
    if scenario.axis == "status":
        return wait_until_status(api, name, phase, timeout, poll)
    if scenario.axis == "encode":
        return _wait(api, name, lambda v: encode_phase(v, phase), phase, timeout, poll)
    if scenario.axis == "event":

        def reached(video: dict[str, Any]) -> bool:
            try:
                events = api.timeline(video["id"])
            except httpx.HTTPError:
                return False
            return event_phase({e["type"] for e in events}, phase[0])

        return _wait(api, name, reached, phase, timeout, poll)
    raise ValueError(scenario.axis)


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
    api: Api,
    names: list[str],
    timeout: float,
    poll: float = 2.0,
    *,
    encode_names: frozenset[str] | set[str] = frozenset(),
) -> list[dict[str, Any]]:
    """Wait until every input is in an end state; tolerates API outages in between.

    Inputs in ``encode_names`` must also have a final ``encode_status``: right after the
    storing a video is ``STORED`` with ``NONE``, its encode has not started yet.
    """
    deadline = time.monotonic() + timeout
    seen: dict[str, dict[str, Any] | None] = dict.fromkeys(names)

    def ended(name: str, video: dict[str, Any] | None) -> bool:
        if video is None or video["status"] not in END_STATES:
            return False
        if name in encode_names and video["status"] in ("STORED", "UNORGANIZED"):
            return video.get("encode_status") in ENCODE_TERMINAL
        return True

    while time.monotonic() < deadline:
        for name in names:
            video = _find(api, name)
            if video is not None:
                seen[name] = video
        if all(ended(n, v) for n, v in seen.items()):
            return [seen[n] for n in names]  # type: ignore[misc]
        time.sleep(poll)
    state = {
        n: (f"{v['status']}/{v.get('encode_status')}" if v else "missing") for n, v in seen.items()
    }
    raise AssertionError(f"timeout after {timeout:.0f}s, not all ended: {state}")
