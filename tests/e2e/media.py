"""Test video generation with ffmpeg (runs on the host)."""

from __future__ import annotations

import shutil
import subprocess
from pathlib import Path

FFMPEG = shutil.which("ffmpeg")
FFPROBE = shutil.which("ffprobe")


def ffmpeg_usable() -> bool:
    return FFMPEG is not None and FFPROBE is not None


def make_video(
    path: Path, *, seconds: int = 6, size: str = "320x240", seed: int = 1
) -> Path:
    """Create a small H.264 video whose content depends on ``seed``.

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
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-pix_fmt",
        "yuv420p",
        "-c:a",
        "aac",
        "-shortest",
        "-movflags",
        "+faststart",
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
