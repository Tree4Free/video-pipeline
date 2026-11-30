from __future__ import annotations

import numpy as np

from bench_index import synth


def _dist(a: np.ndarray, b: np.ndarray) -> np.ndarray:
    return np.unpackbits(a ^ b, axis=1).sum(axis=1)


def test_reproducible() -> None:
    a = synth.video_frames(np.random.default_rng(7), 500)
    b = synth.video_frames(np.random.default_rng(7), 500)
    c = synth.video_frames(np.random.default_rng(8), 500)
    assert a[0].tobytes() == b[0].tobytes() and a[1].tobytes() == b[1].tobytes()
    assert a[0].tobytes() != c[0].tobytes()


def test_library_reproducible() -> None:
    def run(seed: int) -> bytes:
        return b"".join(c.tobytes() for _, c, _ in synth.library(np.random.default_rng(seed), 5000))

    assert run(3) == run(3)


def test_consecutive_frames_within_flip_bits() -> None:
    codes, _ = synth.video_frames(np.random.default_rng(1), 5000, flip_bits=(2, 12))
    d = _dist(codes[1:], codes[:-1])
    small = d <= 12
    assert d[small].min() >= 2
    # Everything above 12 bits is a scene cut (random hash, distance around 128).
    assert 0.003 < (~small).mean() < 0.06
    assert d[~small].min() > 60


def test_library_length_distribution() -> None:
    videos = list(synth.library(np.random.default_rng(2), 540 * 300))
    lengths = [len(c) for _, c, _ in videos[:-1]]  # the last video is truncated
    assert abs(np.mean(lengths) - 540) < 0.2 * 540
    assert sum(len(c) for _, c, _ in videos) == 540 * 300
    assert [v for v, _, _ in videos] == list(range(1, len(videos) + 1))


def test_low_quality_share() -> None:
    _, q = synth.video_frames(np.random.default_rng(4), 20000)
    assert 0.03 < (q < 50).mean() < 0.07
    assert q.max() <= 100


def test_queries_split() -> None:
    rng = np.random.default_rng(5)
    originals = {i: synth.video_frames(rng, 300) for i in range(1, 11)}
    qs = synth.queries(rng, originals, 10)
    assert [q[0] for q in qs].count(-1) == 5
    vid, codes, _ = qs[0]
    assert len(codes) < len(originals[vid][0])  # frames dropped


def test_long_queries() -> None:
    def make(seed: int):
        rng = np.random.default_rng(seed)
        originals = {i: synth.video_frames(rng, 300) for i in range(1, 11)}
        return originals, synth.long_queries(rng, originals, 10, 1000)

    originals, qs = make(5)
    assert len(qs) == 10 and [q[0] for q in qs].count(-1) == 5
    for vid, codes, qualities in qs:
        assert len(codes) == len(qualities) == 1000
        if vid < 0:
            continue
        # The excerpt (at most a tenth) is in there: many frames are close to the original.
        orig = originals[vid][0]
        d = np.unpackbits(codes[:, None, :] ^ orig[None, :, :], axis=2).sum(axis=2)
        assert 50 <= (d.min(axis=1) <= 6).sum() <= 100
    again = make(5)[1]
    assert all(a[1].tobytes() == b[1].tobytes() for a, b in zip(qs, again, strict=True))
