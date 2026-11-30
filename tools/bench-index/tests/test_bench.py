from __future__ import annotations

import json
import sys
from pathlib import Path

from bench_index import bench, cli, report


def test_smoke_run(tmp_path: Path) -> None:
    assert cli.main(["--smoke", "--out", str(tmp_path / "out")]) == 0
    results = json.loads((tmp_path / "out" / "results.json").read_text())
    by_type = {c["type"]: c for c in results["cases"]}
    assert set(by_type) == {"multihash", "hash"}
    for case in by_type.values():
        assert case["status"] == "ok"
        for key in ("build_s", "rss_loaded_bytes", "snapshot_bytes", "load_s", "candidate_ms"):
            assert key in case
    # Plausibility: disturbed copies are found as candidates.
    assert by_type["multihash"]["hit_rate"] >= 0.95
    assert by_type["hash"]["hit_rate"] >= 0.95
    assert "full_query_ms" in by_type["multihash"] and "full_query_ms" in by_type["hash"]
    md = (tmp_path / "out" / "report.md").read_text()
    assert "multihash" in md and "hash |" in md


def test_peak_rss_unit(monkeypatch) -> None:
    class Usage:
        ru_maxrss = 2048

    monkeypatch.setattr(bench.resource, "getrusage", lambda _: Usage())
    monkeypatch.setattr(sys, "platform", "linux")
    assert bench.peak_rss_bytes() == 2048 * 1024  # kB
    monkeypatch.setattr(sys, "platform", "darwin")
    assert bench.peak_rss_bytes() == 2048  # bytes


def test_oom_is_recorded_and_run_continues(monkeypatch, tmp_path: Path) -> None:
    calls = []

    def fake_child(fn, params):
        calls.append(fn.__name__)
        return {"status": bench.OOM, "error": None}

    monkeypatch.setattr(bench, "run_in_child", fake_child)
    result = bench.run_case(1000, "hash", 4, 1, tmp_path)
    assert result["status"] == "OOM" and calls == ["build_case"]
    md = report.render({"environment": {"cpu": "x"}, "queries": 4, "seed": 1, "cases": [result]})
    assert "OOM" in md


def test_killed_child_is_oom() -> None:
    result = bench.run_in_child(_killed, {})
    assert result["status"] == "OOM"


def _killed(params):  # runs in the spawned child
    import os
    import signal

    os.kill(os.getpid(), signal.SIGKILL)


def test_smoke_with_long_queries(tmp_path: Path) -> None:
    out = tmp_path / "out"
    assert cli.main(["--smoke", "--query-frames", "400", "--types", "hash", "--out", str(out)]) == 0
    results = json.loads((out / "results.json").read_text())
    assert results["query_frames"] == 400
    case = results["cases"][0]
    assert case["status"] == "ok" and 0.0 <= case["hit_rate"] <= 1.0  # short excerpts: borderline
    assert "query length: 400 frames" in (out / "report.md").read_text()


def test_fixed_sample_baseline_is_reported(tmp_path: Path) -> None:
    out = tmp_path / "out"
    args = ["--smoke", "--types", "hash", "--fixed-sample", "--out", str(out)]
    assert cli.main(args) == 0
    assert "fixed (pre-#75 baseline)" in (out / "report.md").read_text()
