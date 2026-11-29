"""Smoke run with real ffmpeg videos (marker `native`)."""

from __future__ import annotations

import csv

import pytest

from calibration.cli import main

pytestmark = pytest.mark.native


def test_run_smoke_then_evaluate_with_other_grid_uses_cache(tmp_path, caplog) -> None:
    out = tmp_path / "out"
    assert main(["run", "--smoke", "--out", str(out)]) == 0
    report = (out / "report.md").read_text(encoding="utf-8")
    assert "## Parameter `distance_tolerance`" in report
    assert "| value | TP | FP | FN | P | R | F1 |" in report
    with (out / "results.csv").open(newline="") as fh:
        rows = list(csv.DictReader(fh))
    assert len(rows) == 8 and "precision" in rows[0] and "recall_hflip" in rows[0]

    grid = tmp_path / "grid.toml"
    grid.write_text("match_percent_partial = [70.0, 90.0]\n")
    caplog.set_level("INFO")
    assert main(["evaluate", "--out", str(out), "--grid", str(grid)]) == 0
    assert "0 computed, 27 from cache" in caplog.text
    assert "## Parameter `match_percent_partial`" in (out / "report.md").read_text()
