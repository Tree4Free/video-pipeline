"""Chaos scenarios (Issue #50): inject a fault in a given phase, expect a clean recovery.

Run with ``pytest tests/e2e -m chaos``; skipped otherwise. Needs the stack started by the
``stack`` fixture (not ``VP_E2E_URL``) and a host user that is not root for ``block_data``.
No media file is deleted by the tests; only files in the throw-away data directory change.
"""

from __future__ import annotations

import os
from collections.abc import Iterator
from pathlib import Path

import pytest

from api import Api
from chaos.control import Control
from chaos.invariants import check_all
from chaos.matrix import SCENARIOS, Scenario
from chaos.phases import PhaseMissed, wait_all_ended, wait_until_phase
from conftest import Stack, compose
from inbox import drop
from media import decodes, make_video, reencode

pytestmark = pytest.mark.chaos

PHASE_TIMEOUT_S = 180.0
END_TIMEOUT_S = 600.0  # the encode of the MPEG-4 input comes on top
KILL_DELAY_S = 3.0
SEED_BASE = 600  # disjoint from the seeds of the state-machine scenarios (201..252)


@pytest.fixture
def ctl(stack: Stack) -> Iterator[Control]:
    if not stack.env:
        pytest.skip("chaos tests need the stack started by the fixture (no VP_E2E_URL)")

    def run(*args: str, check: bool = True):
        return compose(stack.env, *args, check=check)

    control = Control(run, stack.data_dir)
    yield control
    # next scenario starts from a healthy stack; otherwise bring it up again from scratch
    if not control.ensure_healthy():
        run("down", "--remove-orphans", check=False)
        if not control.ensure_healthy(600):
            pytest.fail("stack did not become healthy after the chaos scenario")


def _inject(ctl: Control, s: Scenario) -> None:
    if s.fault == "kill":
        with ctl.killed(s.target, KILL_DELAY_S):
            pass
    elif s.fault == "restart":
        ctl.restart_nats()
    elif s.fault == "disconnect":
        ctl.disconnect(s.target, s.seconds)
    elif s.fault == "block_data":
        if os.geteuid() == 0:
            pytest.skip("root bypasses chmod 000, block_data needs a non-root host user")
        ctl.block_data(s.target, s.seconds)
    else:  # pragma: no cover
        raise ValueError(s.fault)


def _retry_encode(api: Api, video_id: int) -> None:
    """Re-queue a FAILED encode after the fault and wait until the retry is scheduled."""
    api.retry_job(video_id)

    def retry_scheduled() -> bool:
        return any(
            e["type"] == "encode.scheduled" and e["data"].get("reason") == "retry"
            for e in api.timeline(video_id)
        )

    # the status may still read FAILED for a moment: wait for the event first
    api.wait_for(retry_scheduled, 120, "encode.scheduled with reason retry")


@pytest.mark.parametrize("s", SCENARIOS, ids=lambda s: s.id)
def test_chaos(s: Scenario, api: Api, data_dir: Path, ctl: Control, tmp_path: Path) -> None:
    index = SCENARIOS.index(s)
    artist = f"E2E Chaos {index:02d}"
    api.create_artist(artist)
    seed = SEED_BASE + index * 10
    video_args = {"seconds": 60, "size": "640x360"}

    # a stored original, so the matcher path (duplicate) is part of every scenario
    base_name = f"{artist} - Basis.mp4"
    base_src = make_video(tmp_path / "base.mp4", seed=seed, **video_args)
    drop(base_src, data_dir, base_name)
    base = api.wait_for_status(base_name, {"STORED", "UNORGANIZED"}, 300)

    names = [f"{artist} - Titel {i}.mp4" for i in range(s.videos - 1)]
    for i, name in enumerate(names, start=1):
        # the first input is MPEG-4: the encode rule of the dev seed encodes it after storing
        codec = "mpeg4" if i == 1 else "libx264"
        src = make_video(tmp_path / f"v{i}.mp4", seed=seed + i, vcodec=codec, **video_args)
        drop(src, data_dir, name)
    variant = f"{artist} - Variante.mp4"
    drop(reencode(base_src, tmp_path / "variant.mp4"), data_dir, variant)
    names.append(variant)

    try:
        wait_until_phase(api, names[0], s, PHASE_TIMEOUT_S)
    except PhaseMissed as e:
        pytest.skip(f"phase missed: {e}")
    _inject(ctl, s)

    encoded = {names[0]}
    videos = wait_all_ended(api, names, END_TIMEOUT_S, encode_names=encoded)
    if s.retry_failed_encode and videos[0]["encode_status"] == "FAILED":
        _retry_encode(api, videos[0]["id"])
        videos = wait_all_ended(api, names, END_TIMEOUT_S, encode_names=encoded)
    videos.append(api.get_video(base["id"]))
    timelines = {v["id"]: api.timeline(v["id"]) for v in videos}
    check_all(s.id, api, data_dir, videos, timelines, encode_names=encoded, decode=decodes)
