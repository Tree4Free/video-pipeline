"""Helpers for the analyzer's working folder ``work/<id>/`` (read-only for the hash worker)."""

from __future__ import annotations

import json
from pathlib import Path

WORK_PREFIX = "work/"
REJECTED_PREFIX = "rejected/"


def original_name(path: Path) -> str:
    """Original file name of a video in ``work/<id>/``, else the file's own name.

    The analyzer renames the file to ``original.<ext>`` when it takes it over, so the original
    name survives only in its ingest marker (``ingest.json`` next to the file).
    """
    try:
        data = json.loads((path.parent / "ingest.json").read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return path.name
    name = data.get("original_name") if isinstance(data, dict) else None
    return name if isinstance(name, str) and name else path.name


def rejected_path(logical: str) -> str:
    """Logical path a rejected ``work/<id>/<file>`` ends up at (``rejected/<id>/<file>``).

    The hash worker mounts ``/data`` read-only: the analyzer moves the file there when it sees
    the hash worker's ``video.rejected`` (Issue #428). Other paths stay as they are.
    """
    if logical.startswith(WORK_PREFIX):
        return REJECTED_PREFIX + logical[len(WORK_PREFIX) :]
    return logical
