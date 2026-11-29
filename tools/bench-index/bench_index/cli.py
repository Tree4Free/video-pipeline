from __future__ import annotations

import argparse
import tempfile
from pathlib import Path

from . import bench, report
from .indexes import TYPES


def _size(text: str) -> int:
    return int(float(text))


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="bench_index", description=__doc__)
    p.add_argument("--sizes", default="5e6,10e6,20e6", help="frame counts, comma separated")
    p.add_argument("--types", default="multihash,hash", help=f"any of {','.join(TYPES)}")
    p.add_argument("--queries", type=int, default=200)
    p.add_argument("--seed", type=int, default=1)
    p.add_argument("--out", type=Path, required=True)
    p.add_argument("--workdir", type=Path, help="scratch directory for snapshots (default: temp)")
    p.add_argument("--smoke", action="store_true", help="sizes=2e5, queries=20")
    args = p.parse_args(argv)
    sizes = [200_000] if args.smoke else [_size(s) for s in args.sizes.split(",")]
    queries = 20 if args.smoke else args.queries
    types = args.types.split(",")
    if unknown := [t for t in types if t not in TYPES]:
        p.error(f"unknown index type: {', '.join(unknown)}")
    cases = []
    with tempfile.TemporaryDirectory(prefix="bench-index-", dir=args.workdir) as tmp:
        for size in sizes:
            for kind in types:
                print(f"== {kind} @ {size:,} frames", flush=True)
                cases.append(bench.run_case(size, kind, queries, args.seed, Path(tmp)))
    results = {
        "environment": bench.environment(),
        "queries": queries,
        "seed": args.seed,
        "cases": cases,
    }
    report.write(results, args.out)
    print(f"report: {args.out / 'report.md'}")
    return 0
