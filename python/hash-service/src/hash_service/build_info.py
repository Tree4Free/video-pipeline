"""Build commit of the service (issue #367), reported in the heartbeat.

Order: file `hash_service/BUILD_COMMIT` (written at image/app build time), then `git` in the
package directory (development, editable install), then `unknown`. Same normalization as
`vp-build-info` in Rust: lowercase, 7-40 hex digits shortened to 12, optional `-dirty`.
"""

from __future__ import annotations

import functools
import re
import subprocess
from importlib import resources
from pathlib import Path

SHORT = 12
UNKNOWN = "unknown"
_SHA = re.compile(r"[0-9a-f]{7,40}")


def normalize(value: str) -> str | None:
    """Returns the normalized commit or `None` if `value` is not a (dirty) SHA."""
    v = value.strip().lower()
    sha, dirty = (v.removesuffix("-dirty"), True) if v.endswith("-dirty") else (v, False)
    if not _SHA.fullmatch(sha):
        return None
    return sha[:SHORT] + ("-dirty" if dirty else "")


def _from_file() -> str | None:
    try:
        return normalize(
            resources.files("hash_service").joinpath("BUILD_COMMIT").read_text("ascii")
        )
    except (OSError, ValueError, ModuleNotFoundError):
        return None


def _git(*args: str) -> str | None:
    try:
        out = subprocess.run(
            ["git", *args],
            cwd=Path(__file__).resolve().parent,
            capture_output=True,
            text=True,
            timeout=2,
            check=True,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    return out.stdout.strip()


def _from_git() -> str | None:
    sha = _git("rev-parse", f"--short={SHORT}", "HEAD")
    if sha is None or normalize(sha) is None:
        return None
    dirty = _git("status", "--porcelain", "--untracked-files=no")
    return sha + ("-dirty" if dirty else "")


@functools.cache
def commit() -> str:
    """The build commit (cached), `unknown` if it cannot be determined."""
    return _from_file() or _from_git() or UNKNOWN
