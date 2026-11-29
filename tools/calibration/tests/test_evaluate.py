"""Evaluation without ffmpeg: synthetic PDQ hashes."""

from __future__ import annotations

import numpy as np
import pytest
from hash_service.types import FrameHash

from calibration.dataset import Entry, Manifest
from calibration.evaluate import Confusion, Grid, GridError, confusion, evaluate, metrics


def test_metrics_edge_cases() -> None:
    m = metrics(Confusion(0, 0, 0))  # nothing predicted, nothing to find
    assert (m.precision, m.recall, m.f1) == (None, None, None)
    m = metrics(Confusion(0, 0, 5))  # no predictions, only misses
    assert (m.precision, m.recall, m.f1) == (None, 0.0, 0.0)
    m = metrics(Confusion(0, 4, 0))  # no positives in truth, only false alarms
    assert (m.precision, m.recall, m.f1) == (0.0, None, 0.0)
    m = metrics(Confusion(0, 3, 3))  # everything wrong
    assert (m.precision, m.recall, m.f1) == (0.0, 0.0, 0.0)
    m = metrics(Confusion(3, 1, 1))
    assert (m.precision, m.recall, m.f1) == (0.75, 0.75, 0.75)


def test_confusion_typed() -> None:
    truth = {("a", "x"): "perceptual", ("b", "y"): "partial"}
    pred = {("a", "x"): "partial", ("c", "z"): "perceptual"}
    assert confusion(pred, truth) == Confusion(1, 1, 1)
    assert confusion(pred, truth, typed=True) == Confusion(0, 2, 2)


def test_grid_adds_baseline_and_validates() -> None:
    grid = Grid.from_dict({"distance_tolerance": [24, 38]})
    assert grid.values["distance_tolerance"] == (24, 31, 38)
    assert len(grid.combinations()) == 3


@pytest.mark.parametrize(
    "data, message",
    [
        ({"bogus": [1]}, "unknown grid parameters"),
        ({"distance_tolerance": []}, "non-empty list"),
        ({"distance_tolerance": "31"}, "non-empty list"),
        ({"distance_tolerance": [1.5]}, "must be an integer"),
        ({"distance_tolerance": ["x"]}, "invalid value"),
        ({"distance_tolerance": [300]}, "invalid grid value"),
        ({"candidate_min_hits": [0]}, "invalid grid value"),
    ],
)
def test_grid_rejects_invalid(data: dict, message: str) -> None:
    with pytest.raises(GridError, match=message):
        Grid.from_dict(data)


def _video(rng: np.random.Generator, n: int = 20) -> list[FrameHash]:
    codes = rng.integers(0, 256, size=(n, 32), dtype=np.uint8)
    return [FrameHash(i, float(i), 100, codes[i].tobytes()) for i in range(n)]


def _disturb(rng: np.random.Generator, frames: list[FrameHash], bits: int = 6) -> list[FrameHash]:
    out = []
    for f in frames:
        arr = np.unpackbits(np.frombuffer(f.hash, dtype=np.uint8))
        arr[rng.choice(256, size=bits, replace=False)] ^= 1
        out.append(FrameHash(f.frame_number, f.timestamp_s, f.quality, np.packbits(arr).tobytes()))
    return out


def _sha(n: int) -> str:
    return f"{n:064x}"


def _entry(id_: str, n: int, source: str | None = None, variant: str | None = None,
           expected: str | None = None) -> Entry:  # fmt: skip
    return Entry(id_, f"/x/{id_}", source or id_, variant, _sha(n), expected)


def test_evaluate_true_and_false_positives() -> None:
    rng = np.random.default_rng(1)
    src, other = _video(rng), _video(rng)
    manifest = Manifest(
        sources=[_entry("src", 1)],
        negatives=[_entry("neg", 2)],
        variants=[
            _entry("src__reencode", 3, "src", "reencode", "perceptual"),
            _entry("src__foreign", 4, "src", "foreign", "perceptual"),  # unrelated hashes
        ],
    )
    frames = {
        "src": src,
        "neg": other,
        "src__reencode": _disturb(rng, src),
        "src__foreign": _video(rng),
    }
    (row,) = evaluate(manifest, frames, Grid.from_dict({}))
    assert row.detect == Confusion(tp=1, fp=0, fn=1)
    assert row.typed == Confusion(tp=1, fp=0, fn=1)
    assert row.per_variant == {"foreign": 0.0, "reencode": 1.0}


def test_evaluate_expected_none_counts_as_false_positive() -> None:
    rng = np.random.default_rng(2)
    src = _video(rng)
    manifest = Manifest([_entry("src", 1)], [], [_entry("src__hflip", 2, "src", "hflip", "none")])
    frames = {"src": src, "src__hflip": _disturb(rng, src)}  # still similar -> detected
    (row,) = evaluate(manifest, frames, Grid.from_dict({}))
    assert manifest.truth() == {}
    assert row.detect == Confusion(tp=0, fp=1, fn=0)
    assert row.fp_pairs == [("src__hflip", "src")]


def test_threshold_acts_without_rebuild() -> None:
    rng = np.random.default_rng(3)
    src = _video(rng)
    manifest = Manifest([_entry("src", 1)], [], [_entry("v", 2, "src", "v", "perceptual")])
    frames = {"src": src, "v": _disturb(rng, src, bits=20)}
    rows = evaluate(manifest, frames, Grid.from_dict({"distance_tolerance": [5, 40]}))
    by_tol = {r.params.values["distance_tolerance"]: r.detect.tp for r in rows}
    assert by_tol[5] == 0
    assert by_tol[40] == 1
