"""Test video generation with ffmpeg (runs on the host)."""

from __future__ import annotations

import random
import shutil
import subprocess
from pathlib import Path

FFMPEG = shutil.which("ffmpeg")
FFPROBE = shutil.which("ffprobe")


def ffmpeg_usable() -> bool:
    return FFMPEG is not None and FFPROBE is not None


def make_video(
    path: Path,
    *,
    seconds: int = 6,
    size: str = "320x240",
    seed: int = 1,
    vcodec: str = "libx264",
) -> Path:
    """Create a small video whose content depends on ``seed``.

    ``vcodec`` is ``libx264`` (H.264, default) or ``mpeg4`` (MPEG-4 Part 2: the dev seed's
    ``encode_policy`` encodes it automatically, H.264 it does not). The container follows
    the extension of ``path`` (``.mp4`` or ``.mkv``).

    Two different seeds yield perceptually different videos (different pattern
    speed, colour and moving box), so the duplicate matcher treats them as unrelated.
    """
    if FFMPEG is None:
        raise RuntimeError("ffmpeg not found")
    width, height = (int(v) for v in size.split("x"))
    rate = 15
    color = f"0x{(seed * 2654435761) & 0xFFFFFF:06x}"
    box = max(width // 4, 8)
    # `color` background + moving box + seed-dependent test pattern: unique per seed.
    graph = (
        f"testsrc2=size={size}:rate={rate}:duration={seconds},"
        f"hue=h={(seed * 47) % 360},"
        f"drawbox=x='mod(t*{20 + seed * 13},{width - box})':y='mod(t*{15 + seed * 7},"
        f"{height - box})':w={box}:h={box}:color={color}@1:t=fill"
    )
    if vcodec == "libx264":
        video_args = ["-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p"]
    elif vcodec == "mpeg4":
        video_args = ["-c:v", "mpeg4", "-q:v", "5", "-pix_fmt", "yuv420p"]
    else:
        raise ValueError(f"unsupported vcodec {vcodec!r}")
    # `+faststart` is an MP4/MOV muxer option; the Matroska muxer rejects it.
    mux_args = ["-movflags", "+faststart"] if path.suffix.lower() in {".mp4", ".m4v"} else []
    path.parent.mkdir(parents=True, exist_ok=True)
    cmd = [
        FFMPEG,
        "-v",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        graph,
        "-f",
        "lavfi",
        "-i",
        f"sine=frequency={200 + seed * 37}:duration={seconds}",
        *video_args,
        "-c:a",
        "aac",
        "-shortest",
        *mux_args,
        str(path),
    ]
    subprocess.run(cmd, check=True, capture_output=True, text=True)
    return path


def probe_duration(path: Path) -> float:
    out = subprocess.run(
        [
            FFPROBE or "ffprobe",
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=nw=1:nk=1",
            str(path),
        ],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    return float(out.strip())


def video_codec(path: Path) -> str:
    """Codec name of the first video stream (``h264``, ``av1``, ``mpeg4``, ...)."""
    out = subprocess.run(
        [
            FFPROBE or "ffprobe",
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=codec_name",
            "-of",
            "default=nw=1:nk=1",
            str(path),
        ],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    return out.strip()


def decodes(path: Path) -> bool:
    """True if ffmpeg decodes the whole file without a single error message."""
    if FFMPEG is None:
        raise RuntimeError("ffmpeg not found")
    result = subprocess.run(
        [FFMPEG, "-v", "error", "-i", str(path), "-f", "null", "-"],
        capture_output=True,
        text=True,
    )
    return result.returncode == 0 and not result.stderr.strip()


def _run(args: list[str]) -> None:
    if FFMPEG is None:
        raise RuntimeError("ffmpeg not found")
    subprocess.run([FFMPEG, "-v", "error", "-y", *args], check=True, capture_output=True, text=True)


def reencode(src: Path, dst: Path, *, size: str = "256x192", crf: int = 30) -> Path:
    """Re-encode ``src`` at another resolution and quality (perceptual duplicate)."""
    dst.parent.mkdir(parents=True, exist_ok=True)
    width, height = size.split("x")
    _run(
        [
            *("-i", str(src)),
            *("-vf", f"scale={width}:{height}"),
            *("-c:v", "libx264", "-preset", "ultrafast", "-crf", str(crf)),
            *("-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "64k"),
            *("-movflags", "+faststart"),
            str(dst),
        ]
    )
    return dst


def trim(src: Path, dst: Path, fraction: float = 0.5) -> Path:
    """Cut a segment of ``fraction`` of the duration from the middle (partial duplicate)."""
    duration = probe_duration(src)
    length = duration * fraction
    start = (duration - length) / 2
    dst.parent.mkdir(parents=True, exist_ok=True)
    _run(
        [
            *("-ss", f"{start:.3f}", "-i", str(src), "-t", f"{length:.3f}"),
            *("-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p"),
            *("-c:a", "aac", "-movflags", "+faststart"),
            str(dst),
        ]
    )
    return dst


# `ftyp` box of an MP4 (isom): the file looks like a video for the first 24 bytes only.
_FTYP = bytes.fromhex("0000001866747970") + b"isom" + bytes.fromhex("00000200") + b"isom"


def corrupt(dst: Path, *, size: int = 64 * 1024, seed: int = 7) -> Path:
    """Write a file with a valid MP4 header followed by random bytes (ffprobe fails)."""
    dst.parent.mkdir(parents=True, exist_ok=True)
    rng = random.Random(seed)
    dst.write_bytes(_FTYP + rng.randbytes(size))
    return dst


def with_extension(src: Path, extension: str, dst_dir: Path | None = None) -> Path:
    """Copy ``src`` with another extension (e.g. ``.txt`` for UNSUPPORTED_EXTENSION)."""
    target = (dst_dir or src.parent) / (src.stem + extension)
    shutil.copyfile(src, target)
    return target
