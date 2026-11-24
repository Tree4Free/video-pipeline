"""Einstiegspunkt. Ein Image, zwei Rollen: `worker` (n-fach) und `matcher` (genau einmal)."""

import argparse
import sys

ROLES = ("worker", "matcher")


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="vp-hash-service")
    parser.add_argument("role", choices=ROLES, help="Rolle dieses Prozesses")
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    print(f"vp-hash-service {args.role}: noch nicht implementiert", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
