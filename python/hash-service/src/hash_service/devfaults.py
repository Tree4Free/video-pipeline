"""Dev-only fault injection for the e2e stack (Issue #181). Never active in production.

Two independent guards must both hold: the environment variable ``VP_DEV_FAULTS=1`` and a
marker ``__vpfault-<stage>__`` in the file name. Only the dev compose file sets the variable.
"""

from __future__ import annotations

import json
import logging
import os
from collections.abc import Mapping
from pathlib import Path

logger = logging.getLogger(__name__)

ENV_VAR = "VP_DEV_FAULTS"


def enabled(env: Mapping[str, str] | None = None) -> bool:
    return (os.environ if env is None else env).get(ENV_VAR) == "1"


def marker(stage: str) -> str:
    return f"__vpfault-{stage}__"


def fault_for(name: str, stage: str, env: Mapping[str, str] | None = None) -> bool:
    """True if a fault must be injected for ``stage`` of the file ``name``."""
    return enabled(env) and marker(stage) in name


def original_name(path: Path) -> str:
    """Original file name of a video in ``work/<id>/``, else the file's own name.

    The analyzer renames the file to ``original.<ext>`` when it takes it over, so the marker
    survives only in its ingest marker (``ingest.json`` next to the file).
    """
    try:
        data = json.loads((path.parent / "ingest.json").read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return path.name
    name = data.get("original_name") if isinstance(data, dict) else None
    return name if isinstance(name, str) and name else path.name


def hash_fault(path: Path, env: Mapping[str, str] | None = None) -> bool:
    """True if the hash stage must fail for the video file ``path`` (dev stack only)."""
    return enabled(env) and fault_for(original_name(path), "hash", env)


def warn_if_active() -> None:
    if enabled():
        logger.warning("dev fault injection is ENABLED (%s=1); never use in production", ENV_VAR)
