from __future__ import annotations

from pathlib import Path

from hash_service.hashing import HashingConfig, HwAccel
from hash_service.types import FrameHash

from calibration.dataset import Entry, Manifest
from calibration.hashes import cache_path, config_key, hash_all


def _manifest() -> Manifest:
    return Manifest([Entry("a", "/x/a.mp4", "a", None, "ab" * 32)], [], [])


class FakeHasher:
    def __init__(self) -> None:
        self.calls = 0

    def __call__(self, path: Path, config: HashingConfig, hwaccel: HwAccel):
        self.calls += 1
        return [FrameHash(0, 0.0, 90, bytes(range(32)))], hwaccel


def test_cache_key_changes_with_config() -> None:
    assert config_key(HashingConfig()) == config_key(HashingConfig())
    assert config_key(HashingConfig()) != config_key(HashingConfig(sample_interval_s=0.5))
    e = _manifest().sources[0]
    assert cache_path(Path("c"), e, HashingConfig()) != cache_path(
        Path("c"), e, HashingConfig(quality_tolerance=40)
    )


def test_cache_hit_does_not_call_hasher(tmp_path) -> None:
    hasher = FakeHasher()
    first = hash_all(_manifest(), HashingConfig(), tmp_path, hasher=hasher)
    again = hash_all(_manifest(), HashingConfig(), tmp_path, hasher=hasher)
    assert (first.computed, first.cached) == (1, 0)
    assert (again.computed, again.cached) == (0, 1)
    assert hasher.calls == 1
    assert again.frames["a"] == first.frames["a"]
    hash_all(_manifest(), HashingConfig(sample_interval_s=2.0), tmp_path, hasher=hasher)
    assert hasher.calls == 2
