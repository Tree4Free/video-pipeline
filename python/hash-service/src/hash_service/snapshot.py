"""Snapshot of the matcher state in the state directory (design doc 5.4).

`matcher/` (v2 directory with `meta.json` and `.npy` files, see `Matcher.save_snapshot`) and
`idmap.json` (ULID <-> internal ID). A v1 file `matcher.snapshot` is outdated and is removed on
the next save; without `matcher/` the caller rebuilds from the catalog. Both carry the matcher
`revision`; a mismatch (e.g. crash between the two renames) makes the snapshot unusable, and
the caller rebuilds from the catalog.
"""

from __future__ import annotations

import contextlib
import json
import logging
import os
from pathlib import Path

from hash_service.idmap import IdMap
from hash_service.index import IndexSpec
from hash_service.matcher import Matcher, SnapshotError

logger = logging.getLogger(__name__)

MATCHER_FILE = "matcher"
LEGACY_MATCHER_FILE = "matcher.snapshot"  # v1
IDMAP_FILE = "idmap.json"


def _write_atomic(path: Path, data: bytes) -> None:
    part = path.with_name(path.name + ".part")
    try:
        with part.open("wb") as fh:
            fh.write(data)
            fh.flush()
            os.fsync(fh.fileno())
        part.replace(path)
    except BaseException:
        part.unlink(missing_ok=True)
        raise


def save(state_dir: Path, matcher: Matcher, ids: IdMap) -> None:
    """Writes the snapshot atomically (id map first, then the index). Not thread-safe."""
    state_dir.mkdir(parents=True, exist_ok=True)
    doc = {"revision": matcher.revision, "idmap": ids.to_dict()}
    _write_atomic(state_dir / IDMAP_FILE, json.dumps(doc).encode())
    matcher.save_snapshot(state_dir / MATCHER_FILE)
    (state_dir / LEGACY_MATCHER_FILE).unlink(missing_ok=True)
    with contextlib.suppress(OSError):  # make the renames durable
        fd = os.open(state_dir, os.O_RDONLY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)


def load(state_dir: Path, expected: IndexSpec | None = None) -> tuple[Matcher, IdMap] | None:
    """Returns the stored state, or `None` if it is missing, corrupt, outdated or inconsistent.

    With `expected`, a snapshot of another index type or parameters counts as unusable.
    """
    matcher_path = state_dir / MATCHER_FILE
    idmap_path = state_dir / IDMAP_FILE
    if not matcher_path.is_dir() or not idmap_path.exists():
        return None
    try:
        doc = json.loads(idmap_path.read_text("utf-8"))
        ids = IdMap.from_dict(doc["idmap"])
        matcher = Matcher.load_snapshot(matcher_path, expected)
        if matcher.revision != doc["revision"]:
            raise SnapshotError(
                f"revision mismatch: index {matcher.revision}, id map {doc['revision']}"
            )
        if not all(_known(ids, i) for i in matcher.video_ids()):
            raise SnapshotError("id map does not cover all indexed videos")
    except (SnapshotError, ValueError, KeyError, TypeError, OSError) as e:
        logger.warning("snapshot unusable, rebuilding from catalog", extra={"error": repr(e)})
        return None
    return matcher, ids


def _known(ids: IdMap, internal: int) -> bool:
    try:
        ids.ulid(internal)
    except KeyError:
        return False
    return True
