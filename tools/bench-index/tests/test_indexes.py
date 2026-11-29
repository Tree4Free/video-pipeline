from __future__ import annotations

from pathlib import Path

import numpy as np
import pytest
from hash_service.matcher import Thresholds

from bench_index import synth
from bench_index.indexes import HashIndex, MultiHashIndex

T = Thresholds()


def _fill(index, n_videos: int = 12):
    rng = np.random.default_rng(11)
    videos = {}
    for vid in range(1, n_videos + 1):
        videos[vid] = synth.video_frames(rng, 400)
        index.add_video(vid, *videos[vid])
    return rng, videos


@pytest.mark.parametrize("make", [MultiHashIndex, lambda: HashIndex(16)], ids=["multihash", "hash"])
def test_finds_own_disturbed_copy_and_roundtrip(make, tmp_path: Path) -> None:
    index = make()
    rng, videos = _fill(index)
    copies = {vid: synth.perturb(rng, *videos[vid]) for vid in (2, 7)}
    for vid, (codes, q) in copies.items():
        assert vid in index.candidates(codes, q, T)
    new = synth.video_frames(rng, 400)
    assert index.candidates(*new, T) == set()

    before = {vid: index.candidates(*copies[vid], T) for vid in copies}
    index.save(tmp_path / "snap")
    loaded = type(index).load(tmp_path / "snap")
    assert {vid: loaded.candidates(*copies[vid], T) for vid in copies} == before


def test_multihash_full_query_matches() -> None:
    index = MultiHashIndex()
    rng, videos = _fill(index)
    codes, q = synth.perturb(rng, *videos[3])
    assert 3 in index.full_query(codes, q, T)
