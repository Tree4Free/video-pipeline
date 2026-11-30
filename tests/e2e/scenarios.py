"""Shared inputs and checks of the state-machine scenarios (Issue #173).

All independent inputs are dropped into the inbox at once (phase 1); variants that need a
stored original (re-encode, cut) follow as soon as the originals are ``STORED`` (phase 2).
The pipeline then works on everything in parallel and every test only waits for its own end
state. Each scenario has its own seeds and artist names (prefix ``E2E <scenario>``).
"""

from __future__ import annotations

from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from api import Api
from inbox import drop
from media import corrupt, make_video, reencode, trim, with_extension

# -- naming schemes (Design-Doc 7.1) ----------------------------------------------------
NAMING_DASH_ARTIST = "E2E Naming Dash"
NAMING_DASH = f"{NAMING_DASH_ARTIST} - Song One - Live.mp4"  # title keeps the 2nd hyphen
NAMING_SPACE_ARTIST = "E2E Naming Space"  # created via API (the scheme needs a known artist)
NAMING_SPACE = f"{NAMING_SPACE_ARTIST} Song Two.mp4"
NAMING_TITLE_ONLY = "E2E Naming Lonely Title.mp4"  # unknown artist, no separator

# -- unorganized -> assigned ------------------------------------------------------------
UNORG = "E2E Unorganized Titel.mp4"
SORT_REJECT = "E2E Sort Reject Titel.mp4"  # unknown artist, dropped by its own test (#196)
SORT_REJECT_RETRY = "E2E Sort Reject Retry Titel.mp4"  # retried with the fallback on (#212)
UNORG_ARTIST = "E2E Unorganized Artist"

# -- duplicates: original (phase 1) and variant (phase 2) -------------------------------
DUP_REPLACE = ("E2E Dup Replace - Original.mp4", "E2E Dup Replace - Variant.mp4")
DUP_DISCARD = ("E2E Dup Discard - Original.mp4", "E2E Dup Discard - Variant.mp4")
DUP_NOT = ("E2E Dup Not - Original.mp4", "E2E Dup Not - Variant.mp4")
PARTIAL = ("E2E Partial - Original.mp4", "E2E Partial - Cut.mp4")

# -- rejects ----------------------------------------------------------------------------
REJECT_EXT = "E2E Reject Ext - Titel.txt"
REJECT_PROBE = "E2E Reject Probe - Titel.mp4"
REJECT_SHORT = "E2E Reject Short - Titel.mp4"
RETRY_SHORT = "E2E Retry Short - Titel.mp4"

# -- stage rejects via dev fault hooks (Issue #181) -------------------------------------
# Hash/verify: marker in the file name, honoured only with VP_DEV_FAULTS=1 (and, for the
# encoder, the `dev-faults` feature). Encode: width 322 px matches a profile rule that
# selects the always failing profile `test-broken` (deploy/dev/config).
REJECT_HASH = "E2E hash-fail __vpfault-hash__ - Titel.mp4"
REJECT_ENCODE = "E2E encode-fail - Titel.mp4"
REJECT_VERIFY = "E2E verify-fail __vpfault-verify__ - Titel.mp4"
BROKEN_PROFILE_WIDTH = 322

ORIGINALS = [DUP_REPLACE[0], DUP_DISCARD[0], DUP_NOT[0], PARTIAL[0]]
ALL_NAMES = [
    NAMING_DASH,
    NAMING_SPACE,
    NAMING_TITLE_ONLY,
    UNORG,
    SORT_REJECT,
    SORT_REJECT_RETRY,
    *DUP_REPLACE,
    *DUP_DISCARD,
    *DUP_NOT,
    *PARTIAL,
    REJECT_EXT,
    REJECT_PROBE,
    REJECT_SHORT,
    RETRY_SHORT,
    REJECT_HASH,
    REJECT_ENCODE,
    REJECT_VERIFY,
]

STORE_TIMEOUT = 600.0  # all videos run in parallel: the first wait pays for the batch


@dataclass
class Batch:
    """Result of the batch: the stored originals by file name."""

    originals: dict[str, dict[str, Any]] = field(default_factory=dict)


def submit_batch(api: Api, data_dir: Path, work: Path) -> Batch:
    """Phase 1 and 2: drop all inputs, wait only for what phase 2 depends on."""
    api.create_artist(NAMING_SPACE_ARTIST)

    # phase 1: everything independent, at once
    for seed, name in enumerate(
        [NAMING_DASH, NAMING_SPACE, NAMING_TITLE_ONLY, UNORG, *ORIGINALS], start=201
    ):
        drop(make_video(work / f"src-{seed}.mp4", seconds=8, seed=seed), data_dir, name)
    drop(make_video(work / "short.mp4", seconds=1, seed=250), data_dir, REJECT_SHORT)
    drop(make_video(work / "short2.mp4", seconds=1, seed=251), data_dir, RETRY_SHORT)
    drop(corrupt(work / "broken.mp4"), data_dir, REJECT_PROBE)
    drop(make_video(work / "hash-fail.mp4", seconds=8, seed=253), data_dir, REJECT_HASH)
    drop(
        make_video(
            work / "encode-fail.mp4", seconds=8, seed=254, size=f"{BROKEN_PROFILE_WIDTH}x240"
        ),
        data_dir,
        REJECT_ENCODE,
    )
    drop(make_video(work / "verify-fail.mp4", seconds=8, seed=255), data_dir, REJECT_VERIFY)
    ext_src = with_extension(make_video(work / "ext.mp4", seconds=8, seed=252), ".txt")
    drop(ext_src, data_dir, REJECT_EXT)

    # phase 2: variants of the stored originals
    batch = Batch()
    for name in ORIGINALS:
        batch.originals[name] = api.wait_for_status(name, {"STORED"}, STORE_TIMEOUT)
    for (orig, variant), fn in [
        (DUP_REPLACE, reencode),
        (DUP_DISCARD, reencode),
        (DUP_NOT, reencode),
        (PARTIAL, trim),
    ]:
        seed = 205 + ORIGINALS.index(orig)  # same source file as dropped in phase 1
        drop(fn(work / f"src-{seed}.mp4", work / f"var-{seed}.mp4"), data_dir, variant)
    return batch


def is_subsequence(wanted: list[str], actual: list[str]) -> bool:
    it = iter(actual)
    return all(any(w == a for a in it) for w in wanted)


def check_timeline(api: Api, video_id: int, expected: list[str]) -> list[dict[str, Any]]:
    """Events as a subsequence in order, chronological, each with time and host."""
    events = api.timeline(video_id)
    types = [e["type"] for e in events]
    assert is_subsequence(expected, types), f"expected {expected} in\n" + "\n".join(types)
    times = [e["time"] for e in events]
    assert times == sorted(times)
    for e in events:
        assert e["time"], e
        assert "@" in e["source"], f"no host in source: {e['source']}"
    return events


# Event types of a video that is encoded and sorted (see test_stored.py).
ENCODED = [
    "file.available",
    "video.ingested",
    "video.probed",
    "video.hashed",
    "video.unique",
    "encode.completed",
    "verify.completed",
]
STORED_TAIL = [*ENCODED, "sort.completed"]
