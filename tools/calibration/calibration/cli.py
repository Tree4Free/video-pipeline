"""Command line: ``python -m calibration {synth,generate,hash,evaluate,run}``."""

from __future__ import annotations

import argparse
import logging
import sys
from pathlib import Path

from hash_service.hashing import HashingConfig, HwAccel

from .dataset import DatasetError, Manifest, generate
from .evaluate import SMOKE_GRID, Grid, GridError, evaluate
from .hashes import hash_all
from .report import write_csv, write_report
from .synth import SynthError, make_hard_negatives, make_sources
from .variants import DEFAULT_VARIANTS, VariantError, load_variants

log = logging.getLogger("calibration")


def _parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(prog="calibration", description=__doc__)
    sub = p.add_subparsers(dest="command", required=True)

    def common(sp: argparse.ArgumentParser, *, sources: bool = False) -> None:
        sp.add_argument("--out", type=Path, required=True, help="working/output directory")
        if sources:
            sp.add_argument("--sources", type=Path, help="directory with source videos")
            sp.add_argument("--negatives", type=Path, help="directory with hard negatives")
            sp.add_argument("--variants", type=Path, help="TOML file overriding the variants")
        sp.add_argument("--sample-interval", type=float, default=1.0, help="seconds between frames")
        sp.add_argument("--hwaccel", default="none", choices=[h.value for h in HwAccel])
        sp.add_argument("--grid", type=Path, help="TOML grid (see grid.example.toml)")

    s = sub.add_parser("synth", help="create synthetic sources and hard negatives")
    s.add_argument("--out", type=Path, required=True)
    s.add_argument("--count", type=int, default=3)
    s.add_argument("--seconds", type=int, default=20)
    common_gen = sub.add_parser("generate", help="create variants and the manifest")
    common(common_gen, sources=True)
    common(sub.add_parser("hash", help="hash the test set"))
    common(sub.add_parser("evaluate", help="evaluate the grid (hashes missing files)"))
    r = sub.add_parser("run", help="synth/generate + hash + evaluate")
    common(r, sources=True)
    r.add_argument("--smoke", action="store_true", help="3 synthetic sources, small grid")
    return p


def _config(args: argparse.Namespace) -> HashingConfig:
    return HashingConfig(sample_interval_s=args.sample_interval)


def _do_hash(args: argparse.Namespace, manifest: Manifest):  # noqa: ANN202
    result = hash_all(manifest, _config(args), args.out / "hashes", HwAccel(args.hwaccel))
    log.info("hashed: %d computed, %d from cache", result.computed, result.cached)
    return result


def _do_evaluate(args: argparse.Namespace, manifest: Manifest, grid: Grid) -> None:
    result = _do_hash(args, manifest)
    rows = evaluate(manifest, result.frames, grid)
    write_csv(rows, args.out / "results.csv")
    write_report(rows, manifest, _config(args), args.out / "report.md")
    log.info("wrote %s and %s", args.out / "results.csv", args.out / "report.md")


def _grid(args: argparse.Namespace, default: Grid | None = None) -> Grid:
    return Grid.load(args.grid) if args.grid else (default or Grid.from_dict({}))


def main(argv: list[str] | None = None) -> int:
    logging.basicConfig(level=logging.INFO, format="%(levelname)s %(message)s")
    args = _parser().parse_args(argv)
    try:
        variants = (
            load_variants(args.variants) if getattr(args, "variants", None) else DEFAULT_VARIANTS
        )
        if args.command == "synth":
            srcs = make_sources(args.out / "sources", args.count, args.seconds)
            make_hard_negatives(args.out / "negatives", srcs, args.seconds)
        elif args.command in ("generate", "run"):
            sources, negatives = args.sources, args.negatives
            if getattr(args, "smoke", False):
                synth = args.out / "synth"
                srcs = make_sources(synth / "sources", 3, 20)
                make_hard_negatives(synth / "negatives", srcs, 20)
                sources, negatives = synth / "sources", synth / "negatives"
            if sources is None:
                raise DatasetError("--sources is required (or use run --smoke)")
            manifest = generate(sources, args.out, variants, negatives)
            if args.command == "run":
                _do_evaluate(args, manifest, _grid(args, SMOKE_GRID if args.smoke else None))
        else:
            manifest = Manifest.load(args.out / "manifest.json")
            if args.command == "hash":
                _do_hash(args, manifest)
            else:
                _do_evaluate(args, manifest, _grid(args))
    except (DatasetError, GridError, VariantError, SynthError) as err:
        log.error("%s", err)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
