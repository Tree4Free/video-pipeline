"""Hashing of the test set with the real hashing path, with an on-disk cache."""

from __future__ import annotations

import hashlib
import json
import logging
from collections.abc import Callable
from dataclasses import asdict, dataclass, field
from pathlib import Path

from hash_service.hashing import HashingConfig, HwAccel, compute_frame_hashes
from hash_service.types import FrameHash

from .dataset import Entry, Manifest

log = logging.getLogger(__name__)

Hasher = Callable[[Path, HashingConfig, HwAccel], tuple[list[FrameHash], HwAccel]]


def config_key(config: HashingConfig) -> str:
    return hashlib.sha256(json.dumps(asdict(config), sort_keys=True).encode()).hexdigest()[:16]


def cache_path(cache_dir: Path, entry: Entry, config: HashingConfig) -> Path:
    return cache_dir / f"{entry.sha256}-{config_key(config)}.json"


@dataclass(slots=True)
class HashResult:
    frames: dict[str, list[FrameHash]] = field(default_factory=dict)
    computed: int = 0
    cached: int = 0


def _load(path: Path) -> list[FrameHash] | None:
    try:
        rows = json.loads(path.read_text(encoding="utf-8"))
        return [FrameHash.from_hex(*row) for row in rows]
    except (OSError, ValueError, TypeError):
        return None


def _store(path: Path, frames: list[FrameHash]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps([[f.frame_number, f.timestamp_s, f.quality, f.hex] for f in frames]))
    tmp.replace(path)


def hash_all(
    manifest: Manifest,
    config: HashingConfig,
    cache_dir: Path,
    hwaccel: HwAccel = HwAccel.NONE,
    hasher: Hasher = compute_frame_hashes,
) -> HashResult:
    """Frame hashes for every manifest entry; the cache key is file SHA-256 + config."""
    result = HashResult()
    for entry in manifest.all_entries:
        path = cache_path(cache_dir, entry, config)
        frames = _load(path)
        if frames is None:
            frames, _ = hasher(Path(entry.path), config, hwaccel)
            _store(path, frames)
            result.computed += 1
        else:
            result.cached += 1
        if not frames:
            log.warning("no frame hashes for %s (too few distinct frames?)", entry.id)
        result.frames[entry.id] = frames
    return result
