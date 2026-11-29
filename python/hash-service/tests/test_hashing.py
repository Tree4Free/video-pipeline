"""Unit-Tests ohne FFmpeg/pdqhash: FFmpeg und PDQ sind durch Fakes ersetzt."""

import io
import logging
from collections.abc import Iterator
from pathlib import Path

import numpy as np
import pytest

from hash_service.hashing import (
    DecodedFrame,
    DecodeError,
    FFmpegFrameSource,
    HashingConfig,
    HwAccel,
    ProbeError,
    compute_frame_hashes,
    frame_step,
    parse_frame_rate,
    pdq_bits_to_bytes,
    read_ppm_frame,
    resolve_hwaccel,
    select_frames,
)
from hash_service.types import FrameHash


def frame(n: int, quality: int = 100, flipped_bits: int = 0) -> FrameHash:
    """Frame-Hash mit `flipped_bits` gesetzten Bits ab Bit 0."""
    value = (1 << flipped_bits) - 1
    return FrameHash(n, float(n), quality, value.to_bytes(32, "big"))


# --- Qualitätsfilter und Ausdünnung ---------------------------------------------------


def test_select_frames_drops_low_quality() -> None:
    config = HashingConfig(quality_tolerance=50, frame_dedupe_distance=0)
    frames = [frame(0, quality=0), frame(1, quality=49), frame(2, quality=50)]
    assert [f.frame_number for f in select_frames(frames, config)] == [2]


def test_select_frames_dedupes_against_last_kept_frame() -> None:
    config = HashingConfig(quality_tolerance=0, frame_dedupe_distance=10)
    # 0 → 6 → 12 → 13: jeder Schritt < 10, aber 12 ist ≥ 10 vom gespeicherten Frame 0.
    frames = [frame(0, flipped_bits=0), frame(1, flipped_bits=6), frame(2, flipped_bits=12)]
    frames.append(frame(3, flipped_bits=13))
    assert [f.frame_number for f in select_frames(frames, config)] == [0, 2]


def test_select_frames_distance_equal_to_threshold_is_kept() -> None:
    config = HashingConfig(quality_tolerance=0, frame_dedupe_distance=10)
    frames = [frame(0), frame(1, flipped_bits=10)]
    assert len(list(select_frames(frames, config))) == 2


def test_select_frames_dedupe_disabled() -> None:
    config = HashingConfig(quality_tolerance=0, frame_dedupe_distance=0)
    frames = [frame(n) for n in range(5)]
    assert list(select_frames(frames, config)) == frames


def test_low_quality_frame_does_not_become_dedupe_reference() -> None:
    config = HashingConfig(quality_tolerance=50, frame_dedupe_distance=10)
    frames = [frame(0, quality=0, flipped_bits=40), frame(1, flipped_bits=40)]
    assert [f.frame_number for f in select_frames(frames, config)] == [1]


@pytest.mark.parametrize(
    "kwargs",
    [
        {"sample_interval_s": -1},
        {"sample_interval_s": float("nan")},
        {"quality_tolerance": 101},
        {"frame_dedupe_distance": -1},
        {"frame_dedupe_distance": 257},
    ],
)
def test_config_validation(kwargs: dict) -> None:
    with pytest.raises(ValueError):
        HashingConfig(**kwargs)


# --- Frame-Auswahl wie vpdq -----------------------------------------------------------


@pytest.mark.parametrize(
    ("interval", "fps", "step"),
    [(1.0, 25.0, 25), (1.0, 29.97, 29), (0.5, 30.0, 15), (0.0, 25.0, 1), (1.0, 0.5, 1)],
)
def test_frame_step_matches_vpdq(interval: float, fps: float, step: int) -> None:
    assert frame_step(interval, fps) == step


def test_parse_frame_rate_prefers_avg() -> None:
    out = '{"streams": [{"avg_frame_rate": "30000/1001", "r_frame_rate": "60/1"}]}'
    assert parse_frame_rate(out) == pytest.approx(29.97, abs=0.01)


def test_parse_frame_rate_falls_back_to_r_frame_rate() -> None:
    out = '{"streams": [{"avg_frame_rate": "0/0", "r_frame_rate": "25/1"}]}'
    assert parse_frame_rate(out) == 25.0


@pytest.mark.parametrize(
    "out",
    ['{"streams": []}', "{}", "kaputt", '{"streams": [{"avg_frame_rate": "0/0"}]}'],
)
def test_parse_frame_rate_errors(out: str) -> None:
    with pytest.raises(ProbeError):
        parse_frame_rate(out)


# --- PPM-Strom und PDQ-Bitreihenfolge -------------------------------------------------


def ppm(rgb: np.ndarray) -> bytes:
    h, w, _ = rgb.shape
    return f"P6\n{w} {h}\n255\n".encode() + rgb.tobytes()


def test_read_ppm_frames_with_changing_size() -> None:
    a = np.arange(2 * 3 * 3, dtype=np.uint8).reshape(2, 3, 3)
    b = np.full((4, 1, 3), 7, dtype=np.uint8)
    stream = io.BufferedReader(io.BytesIO(ppm(a) + ppm(b)))  # type: ignore[arg-type]
    np.testing.assert_array_equal(read_ppm_frame(stream), a)
    np.testing.assert_array_equal(read_ppm_frame(stream), b)
    assert read_ppm_frame(stream) is None


@pytest.mark.parametrize("data", [b"P6\n2 2\n", b"P6\n2 2\n255\n" + bytes(5), b"P5\n1 1\n255\n\0"])
def test_read_ppm_frame_truncated_or_invalid(data: bytes) -> None:
    with pytest.raises(DecodeError):
        read_ppm_frame(io.BytesIO(data))


def test_pdq_bits_to_bytes_is_big_endian() -> None:
    bits = np.zeros(256, dtype=np.int64)
    bits[0] = 1  # erstes Bit von pdqhash = höchstwertiges Bit des Hex-Strings
    bits[255] = 1
    assert pdq_bits_to_bytes(bits).hex() == "80" + "00" * 30 + "01"


def test_pdq_bits_to_bytes_rejects_wrong_length() -> None:
    with pytest.raises(ValueError):
        pdq_bits_to_bytes(np.zeros(64))


# --- FFmpeg-Kommando ------------------------------------------------------------------


@pytest.mark.parametrize(
    ("hwaccel", "expected"),
    [(HwAccel.NONE, None), (HwAccel.QSV, "qsv"), (HwAccel.VIDEOTOOLBOX, "videotoolbox")],
)
def test_build_command_hwaccel(hwaccel: HwAccel, expected: str | None) -> None:
    cmd = FFmpegFrameSource().build_command(Path("/data/x.mp4"), 25, hwaccel)
    if expected is None:
        assert "-hwaccel" not in cmd
    else:
        assert cmd[cmd.index("-hwaccel") + 1] == expected
        assert cmd.index("-hwaccel") < cmd.index("-i")
    assert cmd[cmd.index("-vf") + 1] == "select=not(mod(n\\,25))"
    assert cmd[-5:] == ["-c:v", "ppm", "-f", "image2pipe", "-"]


def test_build_command_every_frame_has_no_select() -> None:
    cmd = FFmpegFrameSource().build_command(Path("x.mp4"), 1, HwAccel.NONE)
    assert "-vf" not in cmd


def test_build_command_rejects_unresolved_auto() -> None:
    with pytest.raises(ValueError):
        FFmpegFrameSource().build_command(Path("x.mp4"), 1, HwAccel.AUTO)


@pytest.mark.parametrize(
    ("platform", "device_exists", "expected"),
    [
        ("darwin", False, HwAccel.VIDEOTOOLBOX),
        ("linux", True, HwAccel.QSV),
        ("linux", False, HwAccel.NONE),
        ("win32", True, HwAccel.NONE),
    ],
)
def test_resolve_hwaccel_auto(
    tmp_path: Path, platform: str, device_exists: bool, expected: HwAccel
) -> None:
    device = tmp_path / "renderD128"
    if device_exists:
        device.touch()
    assert resolve_hwaccel(HwAccel.AUTO, platform=platform, qsv_device=device) is expected


def test_resolve_hwaccel_explicit_is_kept() -> None:
    assert resolve_hwaccel(HwAccel.QSV, platform="darwin") is HwAccel.QSV


# --- compute_frame_hashes mit Fakes ---------------------------------------------------


class FakeSource:
    """Liefert Frames, deren Pixelwert den Hash bestimmt; Hardware kann scheitern."""

    def __init__(self, values: list[int], fail_hw_after: int | None = None) -> None:
        self.values = values
        self.fail_hw_after = fail_hw_after
        self.calls: list[HwAccel] = []

    def frames(
        self, path: Path, sample_interval_s: float, hwaccel: HwAccel
    ) -> Iterator[DecodedFrame]:
        self.calls.append(hwaccel)
        for i, value in enumerate(self.values):
            if hwaccel is not HwAccel.NONE and self.fail_hw_after == i:
                raise DecodeError("hw kaputt")
            yield DecodedFrame(i * 25, float(i), np.full((2, 2, 3), value, dtype=np.uint8))


def fake_hasher(rgb: np.ndarray) -> tuple[bytes, int]:
    """Hash = Pixelwert in allen Bytes; Pixelwert 0 = Schwarzbild mit Qualität 0."""
    value = int(rgb[0, 0, 0])
    return bytes([value]) * 32, 0 if value == 0 else 100


def test_compute_frame_hashes_filters() -> None:
    source = FakeSource([0, 0xFF, 0xFF, 0x0F, 0x00])
    result, used = compute_frame_hashes(
        "v.mp4", HashingConfig(), HwAccel.NONE, source=source, hasher=fake_hasher
    )
    assert [(f.frame_number, f.timestamp_s) for f in result] == [(25, 1.0), (75, 3.0)]
    assert source.calls == [HwAccel.NONE]
    assert used is HwAccel.NONE


def test_used_hwaccel_is_reported() -> None:
    _, used = compute_frame_hashes(
        "v.mp4", HashingConfig(), HwAccel.QSV, source=FakeSource([0xFF]), hasher=fake_hasher
    )
    assert used is HwAccel.QSV


@pytest.mark.parametrize("fail_after", [0, 2])
def test_hw_failure_falls_back_to_software(
    caplog: pytest.LogCaptureFixture, fail_after: int
) -> None:
    source = FakeSource([0x01, 0x0F, 0xFF], fail_hw_after=fail_after)
    with caplog.at_level(logging.WARNING, logger="hash_service.hashing"):
        result, used = compute_frame_hashes(
            "v.mp4",
            HashingConfig(quality_tolerance=0),
            HwAccel.QSV,
            source=source,
            hasher=fake_hasher,
        )
    assert source.calls == [HwAccel.QSV, HwAccel.NONE]
    assert [f.frame_number for f in result] == [0, 25, 50]
    assert "Software" in caplog.text
    assert used is HwAccel.NONE


def test_software_failure_is_raised() -> None:
    class Broken:
        def frames(
            self, path: Path, sample_interval_s: float, hwaccel: HwAccel
        ) -> Iterator[DecodedFrame]:
            raise DecodeError("kaputt")
            yield  # pragma: no cover

    with pytest.raises(DecodeError):
        compute_frame_hashes("v.mp4", hwaccel=HwAccel.NONE, source=Broken(), hasher=fake_hasher)


def test_probe_error_has_no_fallback() -> None:
    calls: list[HwAccel] = []

    class Unprobeable:
        def frames(
            self, path: Path, sample_interval_s: float, hwaccel: HwAccel
        ) -> Iterator[DecodedFrame]:
            calls.append(hwaccel)
            raise ProbeError("keine Video-Spur")
            yield  # pragma: no cover

    with pytest.raises(ProbeError):
        compute_frame_hashes("v.mp4", hwaccel=HwAccel.QSV, source=Unprobeable(), hasher=fake_hasher)
    assert calls == [HwAccel.QSV]


def test_frames_are_streamed_not_collected() -> None:
    """Jeder Frame ist gehasht, bevor der nächste dekodiert wird (konstanter Speicher)."""
    events: list[str] = []

    class Tracking:
        def frames(
            self, path: Path, sample_interval_s: float, hwaccel: HwAccel
        ) -> Iterator[DecodedFrame]:
            for i in range(3):
                events.append(f"decode {i}")
                yield DecodedFrame(i, float(i), np.full((1, 1, 3), i + 1, dtype=np.uint8))

    def tracking_hasher(rgb: np.ndarray) -> tuple[bytes, int]:
        events.append(f"hash {int(rgb[0, 0, 0]) - 1}")
        return fake_hasher(rgb)

    compute_frame_hashes("v.mp4", hwaccel=HwAccel.NONE, source=Tracking(), hasher=tracking_hasher)
    assert events == ["decode 0", "hash 0", "decode 1", "hash 1", "decode 2", "hash 2"]


def test_missing_ffprobe_is_probe_error() -> None:
    source = FFmpegFrameSource(ffprobe="/nonexistent/ffprobe")
    with pytest.raises(ProbeError):
        list(source.frames(Path("x.mp4"), 1.0, HwAccel.NONE))
