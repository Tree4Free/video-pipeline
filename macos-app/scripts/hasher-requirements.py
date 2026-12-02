#!/usr/bin/env python3
"""Prints the pip requirements of the `hashing` extra that the Mac app bundles, one per line.

The hash worker needs only `pdqhash` (plus ffmpeg and numpy); `vpdq` (reference tool, needs shared
libav) and `faiss-cpu` (matcher, runs on the NAS) stay out. Fails if an excluded name is no longer
in the extra, so this list cannot go stale silently. Stdlib only; runs on Linux and macOS.

Usage: hasher-requirements.py [--pyproject PATH]
"""

import argparse
import re
import sys
import tomllib
from pathlib import Path

EXCLUDED = {
    "vpdq": "reference tool only, needs shared libav",
    "faiss-cpu": "matcher only, runs on the NAS",
}


def normalize(requirement: str) -> str:
    match = re.match(r"\s*([A-Za-z0-9][A-Za-z0-9._-]*)", requirement)
    if not match:
        raise ValueError(f"cannot parse requirement: {requirement!r}")
    return re.sub(r"[-_.]+", "-", match.group(1)).lower()


def select(pyproject: Path) -> list[str]:
    data = tomllib.loads(pyproject.read_text(encoding="utf-8"))
    extra = data["project"]["optional-dependencies"]["hashing"]
    names = {normalize(r): r for r in extra}
    missing = sorted(set(EXCLUDED) - set(names))
    if missing:
        raise SystemExit(
            f"excluded package(s) {missing} no longer in the 'hashing' extra of {pyproject}; "
            "update EXCLUDED in hasher-requirements.py"
        )
    return [r for n, r in names.items() if n not in EXCLUDED]


def main() -> None:
    default = Path(__file__).resolve().parents[2] / "python/hash-service/pyproject.toml"
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pyproject", type=Path, default=default)
    args = parser.parse_args()
    for requirement in select(args.pyproject):
        print(requirement)


if __name__ == "__main__":
    try:
        main()
    except SystemExit:
        raise
    except Exception as exc:  # noqa: BLE001
        print(f"error: {exc}", file=sys.stderr)
        sys.exit(1)
