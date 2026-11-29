"""Drop files into the inbox like a real copy: write hidden temp file, then rename."""

from __future__ import annotations

import os
import shutil
from pathlib import Path


def drop(src: Path, data_dir: Path, name: str, *, subdir: str = "") -> Path:
    """Copy ``src`` to ``<data_dir>/inbox/[subdir/]name`` via ``.tmp-<name>`` + rename.

    The analyzer ignores hidden files, so it only ever sees the finished file.
    Returns the final path.
    """
    target_dir = data_dir / "inbox" / subdir
    target_dir.mkdir(parents=True, exist_ok=True)
    tmp = target_dir / f".tmp-{os.getpid()}-{name}"
    shutil.copyfile(src, tmp)
    final = target_dir / name
    tmp.rename(final)
    return final
