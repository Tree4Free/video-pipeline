"""make_video produces playable, seed-dependent files (needs ffmpeg, no docker)."""

from __future__ import annotations

import hashlib
import subprocess
from pathlib import Path

import pytest

from media import (
    FFPROBE,
    corrupt,
    ffmpeg_usable,
    make_video,
    probe_duration,
    reencode,
    trim,
    video_codec,
    with_extension,
)

pytestmark = pytest.mark.skipif(not ffmpeg_usable(), reason="ffmpeg/ffprobe not available")


def test_make_video_is_playable(tmp_path: Path) -> None:
    video = make_video(tmp_path / "a.mp4", seconds=3, seed=1)
    assert video.stat().st_size > 0
    assert probe_duration(video) == pytest.approx(3, abs=0.5)


def test_seeds_give_different_files(tmp_path: Path) -> None:
    a = make_video(tmp_path / "a.mp4", seconds=2, seed=1)
    b = make_video(tmp_path / "b.mp4", seconds=2, seed=2)
    assert hashlib.sha256(a.read_bytes()).digest() != hashlib.sha256(b.read_bytes()).digest()


def test_reencode_and_trim_differ_from_source(tmp_path: Path) -> None:
    src = make_video(tmp_path / "src.mp4", seconds=6, seed=3)
    again = reencode(src, tmp_path / "re.mp4")
    cut = trim(src, tmp_path / "cut.mp4", 0.5)
    digests = {hashlib.sha256(p.read_bytes()).digest() for p in (src, again, cut)}
    assert len(digests) == 3
    assert probe_duration(again) == pytest.approx(6, abs=0.5)
    assert probe_duration(cut) == pytest.approx(3, abs=0.5)


def test_corrupt_fails_ffprobe(tmp_path: Path) -> None:
    broken = corrupt(tmp_path / "broken.mp4")
    assert broken.read_bytes()[4:8] == b"ftyp"
    result = subprocess.run(
        [FFPROBE, "-v", "error", str(broken)], capture_output=True, text=True, check=False
    )
    assert result.returncode != 0 or result.stderr


def test_with_extension_copies(tmp_path: Path) -> None:
    src = make_video(tmp_path / "src.mp4", seconds=1, seed=4)
    txt = with_extension(src, ".txt")
    assert txt.suffix == ".txt" and txt.read_bytes() == src.read_bytes()


def test_default_codec_is_h264(tmp_path: Path) -> None:
    assert video_codec(make_video(tmp_path / "a.mp4", seconds=2, seed=5)) == "h264"


def test_mpeg4_video(tmp_path: Path) -> None:
    video = make_video(tmp_path / "m.mp4", seconds=2, seed=6, vcodec="mpeg4")
    assert video_codec(video) == "mpeg4"
    assert probe_duration(video) == pytest.approx(2, abs=0.5)


def test_mkv_output_has_no_movflags_error(tmp_path: Path) -> None:
    video = make_video(tmp_path / "a.mkv", seconds=2, seed=7)
    assert video_codec(video) == "h264"
    out = subprocess.run(
        [
            FFPROBE,
            "-v",
            "error",
            "-show_entries",
            "format=format_name",
            "-of",
            "csv=p=0",
            str(video),
        ],
        capture_output=True,
        text=True,
        check=True,
    ).stdout
    assert "matroska" in out


def test_unknown_vcodec_is_rejected(tmp_path: Path) -> None:
    with pytest.raises(ValueError):
        make_video(tmp_path / "x.mp4", vcodec="nope")
