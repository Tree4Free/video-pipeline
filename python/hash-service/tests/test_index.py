"""Tests for the interchangeable candidate indexes (`hash_service.index`)."""

from __future__ import annotations

import numpy as np
import pytest

from hash_service.index import HASH_BYTES, HashIndex, IndexSpec, MultiHashIndex, build
from hash_service.matcher import Matcher, Thresholds
from hash_service.matcher_service import matcher_index_spec


@pytest.mark.parametrize(
    ("text", "spec"),
    [
        ("multihash:16x16", IndexSpec("multihash", nhash=16, bits_per_hash=16)),
        (" Multihash:8x24 ", IndexSpec("multihash", nhash=8, bits_per_hash=24)),
        ("hash:20", IndexSpec("hash", bits=20)),
    ],
)
def test_parse_valid_roundtrips(text: str, spec: IndexSpec) -> None:
    assert IndexSpec.parse(text) == spec
    assert IndexSpec.parse(str(spec)) == spec
    assert IndexSpec.from_dict(spec.to_dict()) == spec


@pytest.mark.parametrize(
    "text",
    ["", "multihash", "multihash:16", "multihash:0x16", "multihash:17x16", "multihash:2x40"]
    + ["hash", "hash:0", "hash:33", "hash:x", "flat:20", "hash:20:1"],
)
def test_parse_invalid(text: str) -> None:
    with pytest.raises(ValueError):
        IndexSpec.parse(text)


def test_default_is_multihash_16x16() -> None:
    assert IndexSpec.default() == IndexSpec.parse("multihash:16x16")


@pytest.mark.parametrize("spec", ["multihash:16x16", "hash:20"])
def test_wrapper_add_range_search_codes(spec: str) -> None:
    index = build(IndexSpec.parse(spec))
    assert index.ntotal == 0
    assert index.codes(0, 0).shape == (0, HASH_BYTES)
    rng = np.random.default_rng(0)
    codes = rng.integers(0, 256, size=(500, HASH_BYTES), dtype=np.uint8)
    index.add(codes[:200])
    index.add(codes[200:])
    assert index.ntotal == 500
    assert np.array_equal(index.codes(150, 100), codes[150:250])
    lims, ids = index.range_search(codes[[3, 400]], 1)  # distance 0 only
    assert 3 in ids[lims[0] : lims[1]]
    assert 400 in ids[lims[1] : lims[2]]
    assert index.memory_hint() > 0
    assert isinstance(index.params(), dict)


def test_hash_index_grows_beyond_initial_capacity() -> None:
    index = HashIndex(16)
    codes = np.random.default_rng(1).integers(0, 256, size=(5000, HASH_BYTES), dtype=np.uint8)
    for start in range(0, 5000, 700):
        index.add(codes[start : start + 700])
    assert np.array_equal(index.codes(0, 5000), codes)
    assert isinstance(build(IndexSpec.default()), MultiHashIndex)


def _flip(rng: np.random.Generator, codes: np.ndarray, bits: int) -> np.ndarray:
    out = np.unpackbits(codes, axis=1)
    for row in out:
        row[rng.choice(256, size=bits, replace=False)] ^= 1
    return np.packbits(out, axis=1)


def _library(rng: np.random.Generator) -> dict[int, np.ndarray]:
    return {i: rng.integers(0, 256, size=(300, HASH_BYTES), dtype=np.uint8) for i in range(1, 11)}


def _matcher(spec: str, library: dict[int, np.ndarray]) -> Matcher:
    matcher = Matcher(IndexSpec.parse(spec))
    for vid, codes in library.items():
        matcher.add_arrays(vid, codes, np.full(len(codes), 100, np.uint8), f"{vid:064x}")
    return matcher


def _query(matcher: Matcher, codes: np.ndarray, t: Thresholds):
    qualities = np.full(len(codes), 100, np.uint8)
    frames = [_Frame(c.tobytes(), int(q)) for c, q in zip(codes, qualities, strict=True)]
    return matcher.query(frames, "f" * 64, t)


class _Frame:
    def __init__(self, hash_: bytes, quality: int) -> None:
        self.hash, self.quality = hash_, quality
        self.frame_number, self.timestamp_s = 0, 0.0


@pytest.mark.parametrize("flipped", [4, 8, 16])
def test_both_index_types_give_same_query_results(flipped: int) -> None:
    """Disturbed copies and excerpts: same candidates and percentages with the real thresholds."""
    rng = np.random.default_rng(7)
    library = _library(rng)
    t = Thresholds()  # distance_tolerance 31
    results = {}
    for spec in ("multihash:16x16", "hash:20"):
        matcher = _matcher(spec, library)
        probes = [
            _flip(rng_copy := np.random.default_rng(100), library[4], flipped),
            _flip(rng_copy, library[9][50:150], flipped),  # excerpt
            rng_copy.integers(0, 256, size=(200, HASH_BYTES), dtype=np.uint8),  # unrelated
        ]
        results[spec] = [_query(matcher, p, t) for p in probes]

    def strip(matches):  # `candidate_hits` legitimately differs: hash finds fewer sample frames
        return [
            (m.existing_id, m.match_type, m.query_match_pct, m.target_match_pct) for m in matches
        ]

    assert [strip(r) for r in results["multihash:16x16"]] == [strip(r) for r in results["hash:20"]]
    assert all(m.candidate_hits >= t.candidate_min_hits for r in results["hash:20"] for m in r)
    first, excerpt, unrelated = results["hash:20"]
    assert [m.existing_id for m in first] == [4]
    assert [m.existing_id for m in excerpt] == [9]
    assert unrelated == []


def test_matcher_rejects_conflicting_index_arguments() -> None:
    with pytest.raises(ValueError):
        Matcher(IndexSpec.default(), nhash=8)


def test_matcher_index_spec_from_env() -> None:
    assert matcher_index_spec({}) == IndexSpec.default()
    assert matcher_index_spec({"VP_MATCHER_INDEX": ""}) == IndexSpec.default()
    assert matcher_index_spec({"VP_MATCHER_INDEX": "hash:20"}) == IndexSpec("hash", bits=20)
    with pytest.raises(ValueError, match="VP_MATCHER_INDEX"):
        matcher_index_spec({"VP_MATCHER_INDEX": "nonsense"})
