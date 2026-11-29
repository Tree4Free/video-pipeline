"""Integrationstests mit echtem FFmpeg und pdqhash (Marker `native`).

Ohne `ffmpeg`/`ffprobe` im PATH oder ohne das Extra `hashing` werden sie übersprungen.
Die Testvideos erzeugt FFmpeg selbst (`testsrc2`, Standbild, Schwarzbild).
"""

import logging
import shutil
import subprocess
from pathlib import Path

import pytest

from hash_service.hashing import HashingConfig, HwAccel, ProbeError
from hash_service.hashing import compute_frame_hashes as _compute
from hash_service.reference import compare_hashes

pytestmark = [
    pytest.mark.native,
    pytest.mark.skipif(
        shutil.which("ffmpeg") is None or shutil.which("ffprobe") is None,
        reason="ffmpeg/ffprobe nicht installiert",
    ),
]
pytest.importorskip("pdqhash")

UNFILTERED = HashingConfig(quality_tolerance=0, frame_dedupe_distance=0)
DISTANCE_TOLERANCE = 31  # Design-Doc 5.5, Startwert des Matchers


def compute_frame_hashes(*args, **kwargs):
    """Frames only; the tuple form is covered in test_hashing.py."""
    return _compute(*args, **kwargs)[0]


def ffmpeg(*args: str) -> None:
    subprocess.run(["ffmpeg", "-nostdin", "-loglevel", "error", "-y", *args], check=True)


@pytest.fixture(scope="module")
def videos(tmp_path_factory: pytest.TempPathFactory) -> dict[str, Path]:
    d = tmp_path_factory.mktemp("videos")
    v = {
        "testsrc": d / "testsrc.mp4",
        "testsrc_small_vp9": d / "testsrc_small.webm",
        "testsrc_large_mpeg4": d / "testsrc_large.mkv",
        "still": d / "still.mp4",
        "black": d / "black.mp4",
        "mixed": d / "mixed.mp4",
    }
    h264 = ["-c:v", "libx264", "-pix_fmt", "yuv420p"]
    ffmpeg(
        "-f", "lavfi", "-i", "testsrc2=size=640x480:rate=25:duration=8", *h264, str(v["testsrc"])
    )
    # Dasselbe Video in anderer Auflösung und mit anderem Codec.
    src = str(v["testsrc"])
    ffmpeg(
        "-i",
        src,
        "-vf",
        "scale=320:240",
        "-c:v",
        "libvpx-vp9",
        "-b:v",
        "300k",
        str(v["testsrc_small_vp9"]),
    )
    ffmpeg(
        "-i",
        src,
        "-vf",
        "scale=1280:720",
        "-c:v",
        "mpeg4",
        "-q:v",
        "8",
        str(v["testsrc_large_mpeg4"]),
    )
    # Standbild: erster testsrc2-Frame, 10 s lang wiederholt.
    still = "testsrc2=size=320x240:rate=25,loop=loop=-1:size=1:start=0"
    ffmpeg("-f", "lavfi", "-i", still, "-t", "10", *h264, str(v["still"]))
    ffmpeg(
        "-f", "lavfi", "-i", "color=c=black:size=320x240:rate=25:duration=5", *h264, str(v["black"])
    )
    # 4 s Bewegung, 4 s Schwarz, 4 s Bewegung.
    ffmpeg(
        "-f", "lavfi", "-i", "testsrc2=size=320x240:rate=25:duration=4",
        "-f", "lavfi", "-i", "color=c=black:size=320x240:rate=25:duration=4",
        "-f", "lavfi", "-i", "testsrc2=size=320x240:rate=25:duration=4",
        "-filter_complex", "[0:v][1:v][2:v]concat=n=3:v=1[v]", "-map", "[v]",
        *h264, str(v["mixed"]),
    )  # fmt: skip
    return v


def test_testsrc_one_hash_per_second(videos: dict[str, Path]) -> None:
    frames = compute_frame_hashes(videos["testsrc"], UNFILTERED, HwAccel.NONE)
    assert [f.frame_number for f in frames] == [n * 25 for n in range(8)]
    assert [f.timestamp_s for f in frames] == [float(n) for n in range(8)]
    assert all(f.quality >= 50 for f in frames)
    # Default-Filter verwerfen bei bewegtem Inhalt nichts.
    assert len(compute_frame_hashes(videos["testsrc"], HashingConfig(), HwAccel.NONE)) == 8


def test_sample_interval(videos: dict[str, Path]) -> None:
    config = HashingConfig(sample_interval_s=0.5, quality_tolerance=0, frame_dedupe_distance=0)
    frames = compute_frame_hashes(videos["testsrc"], config, HwAccel.NONE)
    assert [f.frame_number for f in frames] == [n * 12 for n in range(17)]


def test_still_image_is_thinned_out(videos: dict[str, Path]) -> None:
    assert len(compute_frame_hashes(videos["still"], UNFILTERED, HwAccel.NONE)) == 10
    assert len(compute_frame_hashes(videos["still"], HashingConfig(), HwAccel.NONE)) == 1


def test_black_frames_are_removed_by_quality_filter(videos: dict[str, Path]) -> None:
    unfiltered = compute_frame_hashes(videos["black"], UNFILTERED, HwAccel.NONE)
    assert len(unfiltered) == 5
    assert all(f.quality < 50 for f in unfiltered)
    assert compute_frame_hashes(videos["black"], HashingConfig(), HwAccel.NONE) == []


def test_black_segment_removed_motion_kept(videos: dict[str, Path]) -> None:
    frames = compute_frame_hashes(videos["mixed"], HashingConfig(), HwAccel.NONE)
    seconds = [round(f.timestamp_s) for f in frames]
    assert not any(4 <= s < 8 for s in seconds)
    assert {0, 1, 2, 3}.issubset(seconds)
    assert any(s >= 8 for s in seconds)


@pytest.mark.parametrize("variant", ["testsrc_small_vp9", "testsrc_large_mpeg4"])
def test_other_resolution_and_codec_small_distance(videos: dict[str, Path], variant: str) -> None:
    original = compute_frame_hashes(videos["testsrc"], UNFILTERED, HwAccel.NONE)
    other = compute_frame_hashes(videos[variant], UNFILTERED, HwAccel.NONE)
    deviation = compare_hashes(original, other)
    assert deviation.paired == 8
    assert deviation.max_distance <= DISTANCE_TOLERANCE
    assert deviation.mean_distance < 16
    # Gegenprobe: verschiedene Sekunden desselben Videos sind weit voneinander entfernt.
    assert (
        min(a.distance(b) for a, b in zip(original, other[1:], strict=False)) > DISTANCE_TOLERANCE
    )


def test_unavailable_hwaccel_falls_back(
    videos: dict[str, Path], caplog: pytest.LogCaptureFixture
) -> None:
    """In CI gibt es kein QSV-Gerät: Rückfall auf Software mit identischem Ergebnis."""
    software = compute_frame_hashes(videos["testsrc"], UNFILTERED, HwAccel.NONE)
    with caplog.at_level(logging.WARNING, logger="hash_service.hashing"):
        hardware = compute_frame_hashes(videos["testsrc"], UNFILTERED, HwAccel.QSV)
    if "Software" not in caplog.text:
        pytest.skip("QSV ist auf diesem Rechner verfügbar – kein Rückfall")
    assert hardware == software


def test_missing_file_raises(tmp_path: Path) -> None:
    with pytest.raises(ProbeError):
        compute_frame_hashes(tmp_path / "fehlt.mp4", hwaccel=HwAccel.NONE)


def test_audio_only_file_raises(tmp_path: Path) -> None:
    audio = tmp_path / "audio.m4a"
    ffmpeg("-f", "lavfi", "-i", "sine=duration=1", str(audio))
    with pytest.raises(ProbeError):
        compute_frame_hashes(audio, hwaccel=HwAccel.NONE)


def test_matches_vpdq_reference(videos: dict[str, Path]) -> None:
    """Software-Dekodierung ist bitgleich zu `vpdq.computeHash`."""
    pytest.importorskip("vpdq")
    from hash_service.reference import measure_deviation

    for name in ("testsrc", "testsrc_small_vp9", "still", "black"):
        deviation = measure_deviation(videos[name], HashingConfig(), HwAccel.NONE)
        assert deviation.paired > 0, name
        assert deviation.only_ours == deviation.only_reference == 0, name
        assert deviation.max_distance <= 2, (name, deviation)
