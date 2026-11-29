"""Precision/recall of the matcher core over a grid of thresholds."""

from __future__ import annotations

import itertools
import tomllib
from collections.abc import Mapping, Sequence
from dataclasses import dataclass, field
from pathlib import Path

from hash_service.matcher import Matcher, Thresholds
from hash_service.types import FrameHash

from .dataset import Manifest

Pair = tuple[str, str]
INT_PARAMS = ("distance_tolerance", "candidate_min_hits", "quality_tolerance", "sample_size")
FLOAT_PARAMS = ("match_percent_duplicate", "match_percent_partial")
PARAMS = ("distance_tolerance", "match_percent_duplicate", "match_percent_partial",
          "candidate_min_hits", "quality_tolerance", "sample_size")  # fmt: skip
BASELINE = Thresholds()
"""Start values (Design-Doc 5.5): the defaults of `Thresholds`."""


class GridError(ValueError):
    pass


@dataclass(frozen=True, slots=True)
class Grid:
    """Value lists per parameter. The baseline value is always included."""

    values: Mapping[str, tuple[float, ...]]

    @classmethod
    def from_dict(cls, data: Mapping[str, object]) -> Grid:
        unknown = set(data) - set(PARAMS)
        if unknown:
            raise GridError(f"unknown grid parameters: {sorted(unknown)}; allowed: {PARAMS}")
        values: dict[str, tuple[float, ...]] = {}
        for name in PARAMS:
            raw = data.get(name, [getattr(BASELINE, name)])
            if not isinstance(raw, list) or not raw:
                raise GridError(f"{name}: expected a non-empty list")
            kind = int if name in INT_PARAMS else float
            parsed: list[float] = []
            for v in raw:
                if isinstance(v, bool) or not isinstance(v, int | float):
                    raise GridError(f"{name}: invalid value {v!r}")
                if kind is int and v != int(v):
                    raise GridError(f"{name}: {v!r} must be an integer")
                parsed.append(kind(v))
            parsed.append(getattr(BASELINE, name))
            values[name] = tuple(sorted(set(parsed)))
        grid = cls(values)
        for combo in grid.combinations():  # validates ranges via Thresholds
            try:
                combo.thresholds()
            except ValueError as err:
                raise GridError(f"invalid grid value: {err}") from err
        return grid

    @classmethod
    def load(cls, path: Path) -> Grid:
        try:
            return cls.from_dict(tomllib.loads(path.read_text(encoding="utf-8")))
        except (OSError, tomllib.TOMLDecodeError) as err:
            raise GridError(f"cannot read grid file {path}: {err}") from err

    def combinations(self) -> list[Params]:
        names = list(PARAMS)
        return [Params(dict(zip(names, c, strict=True)))
                for c in itertools.product(*(self.values[n] for n in names))]  # fmt: skip


@dataclass(frozen=True, slots=True)
class Params:
    values: Mapping[str, float]

    def thresholds(self) -> Thresholds:
        return Thresholds(
            **{k: int(v) if k in INT_PARAMS else float(v) for k, v in self.values.items()}
        )

    def is_baseline(self, except_param: str | None = None) -> bool:
        return all(self.values[n] == getattr(BASELINE, n) for n in PARAMS if n != except_param)


SMOKE_GRID = Grid.from_dict(
    {
        "distance_tolerance": [25, 31],
        "match_percent_duplicate": [80.0, 90.0],
        "candidate_min_hits": [4, 8],
    }
)


@dataclass(frozen=True, slots=True)
class Confusion:
    tp: int
    fp: int
    fn: int


@dataclass(frozen=True, slots=True)
class Metrics:
    precision: float | None
    recall: float | None
    f1: float | None


def confusion(
    pred: Mapping[Pair, str], truth: Mapping[Pair, str], *, typed: bool = False
) -> Confusion:
    """TP/FP/FN of predicted vs. true pairs (pair -> match type).

    With ``typed`` a prediction only counts as TP if its match type equals the truth;
    otherwise it is an FP and the truth pair an FN.
    """
    tp = sum(1 for p, t in pred.items() if p in truth and (not typed or truth[p] == t))
    return Confusion(tp, len(pred) - tp, len(truth) - tp)


def _ratio(num: int, den: int) -> float | None:
    return num / den if den else None


def metrics(c: Confusion) -> Metrics:
    """Precision, recall, F1; ``None`` instead of NaN for 0/0."""
    precision = _ratio(c.tp, c.tp + c.fp)
    recall = _ratio(c.tp, c.tp + c.fn)
    f1 = _ratio(2 * c.tp, 2 * c.tp + c.fp + c.fn)
    return Metrics(precision, recall, f1)


@dataclass(slots=True)
class Row:
    params: Params
    detect: Confusion
    typed: Confusion
    per_variant: dict[str, float | None]
    """Per variant name: share of variant files whose source was detected."""
    fp_pairs: list[Pair] = field(default_factory=list)

    @property
    def detect_metrics(self) -> Metrics:
        return metrics(self.detect)

    @property
    def typed_metrics(self) -> Metrics:
        return metrics(self.typed)


def evaluate(
    manifest: Manifest, frames: Mapping[str, Sequence[FrameHash]], grid: Grid
) -> list[Row]:
    """Builds the index once, then queries every variant per combination."""
    matcher = Matcher()
    ids = {e.id: i for i, e in enumerate(manifest.indexed)}
    names = {i: n for n, i in ids.items()}
    for entry in manifest.indexed:
        matcher.add(ids[entry.id], frames[entry.id], entry.sha256)
    truth = manifest.truth()
    variant_names = sorted({v.variant for v in manifest.variants if v.variant})
    rows: list[Row] = []
    for params in grid.combinations():
        thresholds = params.thresholds()
        pred: dict[Pair, str] = {}
        for v in manifest.variants:
            # Not added to the index: thresholds act without rebuilding it.
            for m in matcher.query(frames[v.id], v.sha256, thresholds):
                pred[(v.id, names[m.existing_id])] = m.match_type
        per_variant = {}
        for name in variant_names:
            files = [v for v in manifest.variants if v.variant == name]
            hit = sum(1 for v in files if (v.id, v.source_id) in pred)
            per_variant[name] = _ratio(hit, len(files))
        rows.append(
            Row(
                params,
                confusion(pred, truth),
                confusion(pred, truth, typed=True),
                per_variant,
                sorted(p for p in pred if p not in truth),
            )
        )
    return rows
