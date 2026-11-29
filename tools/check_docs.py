#!/usr/bin/env python3
"""Check relative links and heading anchors in the Markdown docs (stdlib only).

Scans ``docs/**/*.md`` and ``deploy/**/README.md`` by default. Prints one finding per line
and exits 1 if there is any. Usage: ``python tools/check_docs.py [--root DIR]``.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path
from urllib.parse import unquote

LINK_RE = re.compile(r"(?<!\!)\[[^\]]*\]\(([^)\s]+)(?:\s+\"[^\"]*\")?\)")
HEADING_RE = re.compile(r"^(#{1,6})\s+(.*?)\s*#*\s*$")
FENCE_RE = re.compile(r"^\s*(```|~~~)")
EXTERNAL_RE = re.compile(r"^[a-zA-Z][a-zA-Z0-9+.-]*:")


def slugify(heading: str) -> str:
    """GitHub-style anchor: lowercase, drop punctuation, spaces to hyphens."""
    text = re.sub(r"`|\*|_(?=\S)|\[|\]|<[^>]+>", "", heading).strip().lower()
    text = re.sub(r"[^\w\- ]", "", text, flags=re.UNICODE)
    return text.replace(" ", "-")


def strip_code(lines: list[str]) -> list[tuple[int, str]]:
    """Return (line number, text) for lines outside fenced code blocks, inline code removed."""
    out: list[tuple[int, str]] = []
    fenced = False
    for number, line in enumerate(lines, start=1):
        if FENCE_RE.match(line):
            fenced = not fenced
            continue
        if not fenced:
            out.append((number, re.sub(r"`[^`]*`", "", line)))
    return out


def anchors_of(path: Path, cache: dict[Path, set[str]]) -> set[str]:
    if path not in cache:
        seen: dict[str, int] = {}
        found: set[str] = set()
        for _, line in strip_code(path.read_text(encoding="utf-8").splitlines()):
            match = HEADING_RE.match(line)
            if match:
                slug = slugify(match.group(2))
                count = seen.get(slug, 0)
                seen[slug] = count + 1
                found.add(slug if count == 0 else f"{slug}-{count}")
        cache[path] = found
    return cache[path]


def collect(root: Path) -> list[Path]:
    files = set(root.glob("docs/**/*.md")) | set(root.glob("deploy/**/README.md"))
    return sorted(files)


def check_file(path: Path, root: Path, cache: dict[Path, set[str]]) -> list[str]:
    findings: list[str] = []
    rel = path.relative_to(root)
    for number, line in strip_code(path.read_text(encoding="utf-8").splitlines()):
        for match in LINK_RE.finditer(line):
            target = match.group(1).strip("<>")
            if EXTERNAL_RE.match(target):
                continue
            file_part, _, anchor = target.partition("#")
            dest = (
                path if not file_part else (path.parent / unquote(file_part)).resolve()
            )
            if not dest.exists():
                findings.append(f"{rel}:{number}: missing target {target}")
            elif (
                anchor
                and dest.suffix == ".md"
                and dest.is_file()
                and unquote(anchor).lower() not in anchors_of(dest, cache)
            ):
                findings.append(f"{rel}:{number}: missing anchor {target}")
    return findings


def run(root: Path) -> list[str]:
    root = root.resolve()
    cache: dict[Path, set[str]] = {}
    findings: list[str] = []
    for path in collect(root):
        findings.extend(check_file(path, root, cache))
    return findings


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--root", type=Path, default=Path(__file__).resolve().parent.parent
    )
    findings = run(parser.parse_args(argv).root)
    for finding in findings:
        print(finding)
    print(f"{len(findings)} finding(s)" if findings else "docs links ok")
    return 1 if findings else 0


if __name__ == "__main__":
    sys.exit(main())
