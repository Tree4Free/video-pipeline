"""Synthetic frame hashes with a realistic structure.

Videos consist of scenes. A scene starts with a random hash; every following frame flips `k` bits
of its predecessor (`k` uniform in `flip_bits`), like similar consecutive frames that survive the
frame de-duplication. Everything is derived from the given `numpy` generator, so the same seed
yields the same bytes.
"""

from __future__ import annotations

import math
from collections.abc import Iterator

import numpy as np

HASH_BITS = 256
HASH_BYTES = 32
#: Design doc 5.4: 15 min at 1 hash/s, minus 40 % de-duplication.
MEAN_FRAMES_PER_VIDEO = 540
LENGTH_SIGMA = 0.5


def video_frames(
    rng: np.random.Generator,
    n_frames: int,
    flip_bits: tuple[int, int] = (2, 12),
    scene_len: tuple[int, int] = (20, 200),
) -> tuple[np.ndarray, np.ndarray]:
    """Returns `(codes uint8[n, 32], qualities uint8[n])` of one video."""
    lo, hi = flip_bits
    if not 1 <= lo <= hi <= 32:
        raise ValueError("flip_bits must satisfy 1 <= lo <= hi <= 32")
    if n_frames <= 0:
        return np.empty((0, HASH_BYTES), np.uint8), np.empty(0, np.uint8)
    delta = np.zeros((n_frames, HASH_BYTES), np.uint8)
    # One bit slot per flip: positions are distinct, so the Hamming distance is exactly `k`.
    slot = HASH_BITS // hi
    k = rng.integers(lo, hi + 1, n_frames)
    rows = np.arange(n_frames)
    for j in range(hi):
        pos = j * slot + rng.integers(0, slot, n_frames)
        active = (k > j).astype(np.uint8)
        delta[rows, pos >> 3] ^= (np.uint8(1) << (7 - (pos & 7)).astype(np.uint8)) * active
    # Scene starts replace the small delta by a random hash (random distance to the predecessor).
    lengths = rng.integers(scene_len[0], scene_len[1] + 1, math.ceil(n_frames / scene_len[0]))
    starts = np.concatenate(([0], np.cumsum(lengths)))
    starts = starts[starts < n_frames]
    delta[starts] = rng.integers(0, 256, (len(starts), HASH_BYTES), dtype=np.uint8)
    codes = np.bitwise_xor.accumulate(delta, axis=0)
    qualities = rng.integers(50, 101, n_frames).astype(np.uint8)
    low = rng.random(n_frames) < 0.05  # e.g. black frames
    qualities[low] = rng.integers(0, 50, int(low.sum()))
    return codes, qualities


def video_length(rng: np.random.Generator, mean_frames: int = MEAN_FRAMES_PER_VIDEO) -> int:
    """Log-normally distributed video length (in hashes) with the given mean."""
    mu = math.log(mean_frames) - LENGTH_SIGMA**2 / 2
    return int(np.clip(rng.lognormal(mu, LENGTH_SIGMA), 30, 20 * mean_frames))


def library(
    rng: np.random.Generator,
    total_frames: int,
    mean_frames_per_video: int = MEAN_FRAMES_PER_VIDEO,
) -> Iterator[tuple[int, np.ndarray, np.ndarray]]:
    """Yields `(video_id, codes, qualities)` until `total_frames` frames were produced.

    Video IDs start at 1. Works video by video, so the generator needs hardly any memory.
    """
    produced = 0
    video_id = 0
    while produced < total_frames:
        n = min(video_length(rng, mean_frames_per_video), total_frames - produced)
        video_id += 1
        codes, qualities = video_frames(rng, n)
        produced += n
        yield video_id, codes, qualities


def perturb(
    rng: np.random.Generator, codes: np.ndarray, qualities: np.ndarray, max_flips: int = 6
) -> tuple[np.ndarray, np.ndarray]:
    """A disturbed copy: up to `max_flips` bits flipped per frame, 10 % of the frames dropped."""
    n = len(codes)
    keep = rng.random(n) >= 0.1
    keep[0] = True
    codes, qualities = codes[keep].copy(), qualities[keep]
    m = len(codes)
    flips = rng.integers(0, max_flips + 1, m)
    slot = HASH_BITS // max_flips
    rows = np.arange(m)
    for j in range(max_flips):
        pos = j * slot + rng.integers(0, slot, m)
        active = (flips > j).astype(np.uint8)
        codes[rows, pos >> 3] ^= (np.uint8(1) << (7 - (pos & 7)).astype(np.uint8)) * active
    return codes, qualities


def queries(
    rng: np.random.Generator,
    originals: dict[int, tuple[np.ndarray, np.ndarray]],
    n_queries: int,
) -> list[tuple[int, np.ndarray, np.ndarray]]:
    """`(true_video_id, codes, qualities)`; half disturbed copies of `originals`, half new videos.

    New videos have `true_video_id == -1` (no match expected).
    """
    ids = sorted(originals)
    n_hit = min(n_queries // 2, len(ids))
    out: list[tuple[int, np.ndarray, np.ndarray]] = []
    for vid in ids[:n_hit]:
        out.append((vid, *perturb(rng, *originals[vid])))
    for _ in range(n_queries - n_hit):
        out.append((-1, *video_frames(rng, video_length(rng))))
    return out


def long_queries(
    rng: np.random.Generator,
    originals: dict[int, tuple[np.ndarray, np.ndarray]],
    n_queries: int,
    frames: int,
) -> list[tuple[int, np.ndarray, np.ndarray]]:
    """`(true_video_id, codes, qualities)` of `frames` frames each (long new videos).

    Half contain a disturbed excerpt of an original (at most a tenth of `frames`) at a random
    position, padded with new frames; the other half consists of new frames only
    (`true_video_id == -1`).
    """
    ids = sorted(originals)
    n_hit = min(n_queries // 2, len(ids))
    out: list[tuple[int, np.ndarray, np.ndarray]] = []
    for vid in ids[:n_hit]:
        codes, qualities = perturb(rng, *originals[vid])
        m = min(len(codes), max(1, frames // 10))
        codes, qualities = codes[:m], qualities[:m]
        pad_c, pad_q = video_frames(rng, frames - m)
        pos = int(rng.integers(0, frames - m + 1))
        out.append(
            (
                vid,
                np.concatenate([pad_c[:pos], codes, pad_c[pos:]]),
                np.concatenate([pad_q[:pos], qualities, pad_q[pos:]]),
            )
        )
    for _ in range(n_queries - n_hit):
        out.append((-1, *video_frames(rng, frames)))
    return out
