"""CSV and Markdown report."""

from __future__ import annotations

import csv
from collections.abc import Sequence
from importlib import metadata
from pathlib import Path

from hash_service.hashing import HashingConfig

from .dataset import Manifest
from .evaluate import BASELINE, PARAMS, Row


def _fmt(value: float | None, digits: int = 3) -> str:
    return "n/a" if value is None else f"{value:.{digits}f}"


def write_csv(rows: Sequence[Row], path: Path) -> None:
    variant_names = sorted({n for r in rows for n in r.per_variant})
    header = [
        *PARAMS, "tp", "fp", "fn", "precision", "recall", "f1",
        "typed_precision", "typed_recall", *(f"recall_{n}" for n in variant_names),
    ]  # fmt: skip
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", newline="", encoding="utf-8") as fh:
        writer = csv.writer(fh)
        writer.writerow(header)
        for r in rows:
            m, t = r.detect_metrics, r.typed_metrics
            writer.writerow([
                *(r.params.values[n] for n in PARAMS), r.detect.tp, r.detect.fp, r.detect.fn,
                _fmt(m.precision, 4), _fmt(m.recall, 4), _fmt(m.f1, 4),
                _fmt(t.precision, 4), _fmt(t.recall, 4),
                *(_fmt(r.per_variant.get(n), 4) for n in variant_names),
            ])  # fmt: skip


def _table(header: Sequence[str], body: Sequence[Sequence[str]]) -> list[str]:
    lines = ["| " + " | ".join(header) + " |", "|" + "|".join("---" for _ in header) + "|"]
    return lines + ["| " + " | ".join(r) + " |" for r in body]


def _version() -> str:
    try:
        return metadata.version("vp-hash-service")
    except metadata.PackageNotFoundError:
        return "unknown"


def _f1_key(r: Row) -> tuple[float, int]:
    return (r.detect_metrics.f1 or 0.0, -r.detect.fp)


def write_report(
    rows: Sequence[Row], manifest: Manifest, config: HashingConfig, path: Path
) -> None:
    out = ["# Calibration report", "", "## Environment", ""]
    out += [
        f"- Sources: {len(manifest.sources)}, hard negatives: {len(manifest.negatives)}, "
        f"variants: {len(manifest.variants)}",
        f"- Positive pairs: {len(manifest.truth())}",
        f"- HashingConfig: `{config}`",
        f"- vp-hash-service: {_version()}",
        f"- Baseline: `{BASELINE}`",
        f"- Combinations: {len(rows)}",
        "",
        "Detected = a variant is matched with its source (any type). Typed = additionally "
        "the match type is correct.",
        "",
    ]
    cols = ["value", "TP", "FP", "FN", "P", "R", "F1", "typed P", "typed R"]
    for name in PARAMS:
        subset = [r for r in rows if r.params.is_baseline(except_param=name)]
        if len({r.params.values[name] for r in subset}) < 2:
            continue
        out += [f"## Parameter `{name}` (others at baseline)", ""]
        body = []
        for r in sorted(subset, key=lambda r: r.params.values[name]):
            m, t = r.detect_metrics, r.typed_metrics
            body.append([
                f"{r.params.values[name]:g}", str(r.detect.tp), str(r.detect.fp),
                str(r.detect.fn), _fmt(m.precision), _fmt(m.recall), _fmt(m.f1),
                _fmt(t.precision), _fmt(t.recall),
            ])  # fmt: skip
        out += _table(cols, body) + [""]

    best = sorted(rows, key=_f1_key, reverse=True)
    out += ["## Top 10 by F1", ""]
    top_cols = [*PARAMS, "P", "R", "F1"]
    top = []
    for r in best[:10]:
        m = r.detect_metrics
        top.append([f"{r.params.values[n]:g}" for n in PARAMS]
                   + [_fmt(m.precision), _fmt(m.recall), _fmt(m.f1)])  # fmt: skip
    out += _table(top_cols, top) + [""]

    base = next((r for r in rows if r.params.is_baseline()), None)
    if base is not None:
        expected = {v.variant: v.expected for v in manifest.variants}
        out += ["## Recall per variant at baseline", ""]
        body = []
        for name, rate in sorted(base.per_variant.items()):
            note = "expected: not detected (negative)" if expected[name] == "none" else ""
            body.append([name, str(expected[name]), _fmt(rate), note])
        out += _table(["variant", "expected", "detected", "note"], body) + [""]

    if best:
        out += ["## False positives of the best combination", ""]
        pairs = best[0].fp_pairs
        out += [f"- `{a}` ↔ `{b}`" for a, b in pairs] or ["none"]
        out.append("")
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("\n".join(out), encoding="utf-8")
