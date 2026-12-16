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
UNORG_NO_ARTIST = "E2E Unorganized NoArtist Titel.mp4"  # filed explicitly without an artist
UNORG_NO_ARTIST_SEED = 209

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

# -- stage failures via dev fault hooks (Issue #181) --------------------------------------
# Hash/verify: marker in the file name, honoured only with VP_DEV_FAULTS=1 (and, for the
# encoder, the `dev-faults` feature). Encode: width 322 px matches a profile rule that
# selects the always failing profile `test-broken` (deploy/dev/config).
# Since v0.7 a hash failure rejects the video, an encode or verify failure only sets
# `encode_status` FAILED (the video stays in the library). Both are MPEG-4 Part 2 so that
# the seed's `encode_policy` (skip_codecs av1, h264) selects them for encoding.
REJECT_HASH = "E2E hash-fail __vpfault-hash__ - Titel.mp4"
ENCODE_FAIL = "E2E encode-fail - Titel.mp4"
VERIFY_FAIL = "E2E verify-fail __vpfault-verify__ - Titel.mp4"
BROKEN_PROFILE_WIDTH = 322

# -- optional encoding after the sort (Design-Doc 6.8, 7.5, 7.6) ---------------------------
ENC_RULE = "E2E Encode Rule - Titel.mp4"  # MPEG-4: the rule applies, replaced by AV1
ENC_NO_RULE = "E2E Encode NoRule - Titel.mp4"  # H.264: the rule does not apply
ENC_MANUAL = "E2E Encode Manual - Titel.mp4"  # H.264, encoded manually
ENC_SKIP = "E2E Encode Skip - Titel.mp4"  # H.264, manual with `test-bloat` (NOT_SMALLER)
ENC_EXCLUDE = "E2E Encode Exclude - Titel.mp4"  # H.264, exclude / include
ENC_REENCODE = "E2E Encode Reencode - Titel.mp4"  # MPEG-4: encoded by rule, then re-encoded
ENCODE_RETRY = "E2E encode-retry - Titel.mp4"  # MPEG-4, 322 px: FAILED, then retried
REMUX_MKV = "E2E Remux Mkv - Titel.mkv"  # H.264/AAC in Matroska: remuxed to MP4 on sorting
ENC_ARTISTS = [
    "E2E Encode Rule",
    "E2E Encode NoRule",
    "E2E Encode Manual",
    "E2E Encode Skip",
    "E2E Encode Exclude",
    "E2E Encode Reencode",
    "E2E Remux Mkv",
]
BLOAT_PROFILE = "test-bloat"
DEFAULT_PROFILE = "test-fast"  # `default_profile` of deploy/dev/config/encoder.json

ORIGINALS = [DUP_REPLACE[0], DUP_DISCARD[0], DUP_NOT[0], PARTIAL[0]]
ALL_NAMES = [
    NAMING_DASH,
    NAMING_SPACE,
    NAMING_TITLE_ONLY,
    UNORG,
    UNORG_NO_ARTIST,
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
    ENCODE_FAIL,
    VERIFY_FAIL,
    ENCODE_RETRY,
    ENC_REENCODE,
    ENC_RULE,
    ENC_NO_RULE,
    ENC_MANUAL,
    ENC_SKIP,
    ENC_EXCLUDE,
    REMUX_MKV,
]

STORE_TIMEOUT = 600.0  # all videos run in parallel: the first wait pays for the batch


@dataclass
class Batch:
    """Result of the batch: the stored originals by file name."""

    originals: dict[str, dict[str, Any]] = field(default_factory=dict)


def submit_batch(api: Api, data_dir: Path, work: Path) -> Batch:
    """Phase 1 and 2: drop all inputs, wait only for what phase 2 depends on."""
    api.create_artist(NAMING_SPACE_ARTIST)
    for artist in ENC_ARTISTS:  # known artists: all encode scenarios end up STORED
        api.create_artist(artist)

    # phase 1: everything independent, at once
    for seed, name in enumerate(
        [NAMING_DASH, NAMING_SPACE, NAMING_TITLE_ONLY, UNORG, *ORIGINALS], start=201
    ):
        drop(make_video(work / f"src-{seed}.mp4", seconds=8, seed=seed), data_dir, name)
    drop(
        make_video(work / "no-artist.mp4", seconds=8, seed=UNORG_NO_ARTIST_SEED),
        data_dir,
        UNORG_NO_ARTIST,
    )
    drop(make_video(work / "short.mp4", seconds=1, seed=250), data_dir, REJECT_SHORT)
    drop(make_video(work / "short2.mp4", seconds=1, seed=251), data_dir, RETRY_SHORT)
    drop(corrupt(work / "broken.mp4"), data_dir, REJECT_PROBE)
    drop(make_video(work / "hash-fail.mp4", seconds=8, seed=253), data_dir, REJECT_HASH)
    drop(
        make_video(
            work / "encode-fail.mp4",
            seconds=8,
            seed=254,
            size=f"{BROKEN_PROFILE_WIDTH}x240",
            vcodec="mpeg4",
        ),
        data_dir,
        ENCODE_FAIL,
    )
    drop(
        make_video(work / "verify-fail.mp4", seconds=8, seed=255, vcodec="mpeg4"),
        data_dir,
        VERIFY_FAIL,
    )
    # optional encoding: the codec decides whether the seed's encode rules apply
    drop(make_video(work / "enc-rule.mp4", seconds=8, seed=270, vcodec="mpeg4"), data_dir, ENC_RULE)
    for seed, name in enumerate([ENC_NO_RULE, ENC_MANUAL, ENC_SKIP, ENC_EXCLUDE], start=271):
        drop(make_video(work / f"enc-{seed}.mp4", seconds=8, seed=seed), data_dir, name)
    drop(
        make_video(work / "enc-reencode.mp4", seconds=8, seed=276, vcodec="mpeg4"),
        data_dir,
        ENC_REENCODE,
    )
    drop(
        make_video(
            work / "encode-retry.mp4",
            seconds=8,
            seed=256,
            size=f"{BROKEN_PROFILE_WIDTH}x240",
            vcodec="mpeg4",
        ),
        data_dir,
        ENCODE_RETRY,
    )
    drop(make_video(work / "remux.mkv", seconds=8, seed=275), data_dir, REMUX_MKV)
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


# Event types of a video that is sorted into the library (see test_stored.py). Since v0.7
# the sort comes first; encoding is optional and follows later (`REENCODE_PATH`). An inbox
# drop starts with `video.ingested`: the analyzer takes the file over directly (design doc
# 5.1); `file.available` comes only from the download service (phase 2).
STORED_PATH = [
    "video.ingested",
    "video.probed",
    "video.hashed",
    "video.unique",
    "sort.requested",
]
STORED_TAIL = [*STORED_PATH, "sort.completed"]

# Event types of the optional re-encode of a library file (Design-Doc 6.8, 7.6).
REENCODE_PATH = [
    "encode.scheduled",
    "encode.started",
    "encode.completed",
    "verify.completed",
    "library.reencoded",
]
