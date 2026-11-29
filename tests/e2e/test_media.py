"""make_video produces playable, seed-dependent files (needs ffmpeg, no docker)."""

from __future__ import annotations

import hashlib
from pathlib import Path

import pytest

from media import ffmpeg_usable, make_video, probe_duration

pytestmark = pytest.mark.skipif(
    not ffmpeg_usable(), reason="ffmpeg/ffprobe not available"
)


def test_make_video_is_playable(tmp_path: Path) -> None:
    video = make_video(tmp_path / "a.mp4", seconds=3, seed=1)
    assert video.stat().st_size > 0
    assert probe_duration(video) == pytest.approx(3, abs=0.5)


def test_seeds_give_different_files(tmp_path: Path) -> None:
    a = make_video(tmp_path / "a.mp4", seconds=2, seed=1)
    b = make_video(tmp_path / "b.mp4", seconds=2, seed=2)
    assert (
        hashlib.sha256(a.read_bytes()).digest()
        != hashlib.sha256(b.read_bytes()).digest()
    )
