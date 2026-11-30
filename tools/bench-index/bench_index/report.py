"""`results.json` and `report.md`."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

MB = 1024 * 1024


def _mb(value: Any) -> str:
    return f"{value / MB:.0f}" if value is not None else "-"


def _ms(value: dict | None) -> str:
    return f"{value['p50']:.1f} / {value['p95']:.1f} / {value['max']:.1f}" if value else "-"


def render(results: dict[str, Any]) -> str:
    env = results["environment"]
    lines = [
        "# Index benchmark",
        "",
        "## Environment",
        "",
        *(f"- {k}: {v}" for k, v in env.items()),
        f"- queries per case: {results['queries']}, seed: {results['seed']}",
        f"- query length: {results.get('query_frames') or 'library-like (mean 540)'} frames",
        "- candidate sample: "
        + ("fixed (pre-#75 baseline)" if results.get("fixed_sample") else "scaled"),
        "",
        "## Results",
        "",
        "| Frames | Type | Status | Build [s] | RSS build [MB] | Peak build [MB] | Snapshot [MB] "
        "| Save [s] | Load [s] | RSS loaded [MB] | Peak loaded [MB] "
        "| Candidates p50/p95/max [ms] | Full query p50/p95/max [ms] | Hit rate / false pos. |",
        "|---|---|---|---|---|---|---|---|---|---|---|---|---|---|",
    ]
    for r in results["cases"]:
        status = r.get("status", "?")
        if status != "ok":
            lines.append(f"| {r['size']:,} | {r['type']} | {status} |" + " - |" * 11)
            continue
        hit, fp = r.get("hit_rate"), r.get("false_positive_rate")
        cells = [
            f"{r['size']:,}",
            r["type"],
            "ok",
            f"{r['build_s']:.1f}",
            _mb(r["rss_build_bytes"]),
            _mb(r["peak_rss_build_bytes"]),
            _mb(r["snapshot_bytes"]),
            f"{r['save_s']:.1f}",
            f"{r['load_s']:.1f}",
            _mb(r["rss_loaded_bytes"]),
            _mb(r["peak_rss_loaded_bytes"]),
            _ms(r.get("candidate_ms")),
            _ms(r.get("full_query_ms")),
            "-" if hit is None else f"{hit:.0%} / {fp:.0%}",
        ]
        lines.append("| " + " | ".join(cells) + " |")
    lines += [
        "",
        "Build time = `Matcher.add_arrays` only (no generation). RSS after load "
        "is measured in a fresh process. `Full query` is the real matcher "
        "query incl. exact comparison; `Candidates` is the FAISS candidate stage.",
        "",
    ]
    return "\n".join(lines)


def write(results: dict[str, Any], out: Path) -> None:
    out.mkdir(parents=True, exist_ok=True)
    (out / "results.json").write_text(json.dumps(results, indent=2))
    (out / "report.md").write_text(render(results))
