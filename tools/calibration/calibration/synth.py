"""Synthetic source videos for the CI smoke run (ffmpeg ``lavfi`` generators)."""

from __future__ import annotations

import logging
import subprocess
from collections.abc import Callable
from pathlib import Path

log = logging.getLogger(__name__)

SIZE = "320x240"
RATE = 25


def _gradients(seed: int) -> str:
    return f"gradients=s={SIZE}:r={RATE}:seed={seed}:speed=0.1:nb_colors=6"


def _life(seed: int) -> str:
    return f"life=s={SIZE}:r={RATE}:random_seed={seed}:ratio=0.2:mold=12:life_color=#00ff00"


def _cellauto(seed: int) -> str:
    return f"cellauto=s={SIZE}:r={RATE}:random_seed={seed}:ratio=0.3:rule=110"


def _circular(seed: int) -> str:
    return f"gradients=s={SIZE}:r={RATE}:seed={seed}:speed=0.1:nb_colors=8:type=circular"


GENERATORS: list[Callable[[int], str]] = [_gradients, _circular, _life, _cellauto]


class SynthError(RuntimeError):
    """ffmpeg could not generate a synthetic video."""


def make_video(lavfi: str, dst: Path, seconds: int, *, timeout_s: float = 120) -> Path:
    """Renders one ``lavfi`` expression to an H.264 MP4."""
    dst.parent.mkdir(parents=True, exist_ok=True)
    cmd = [
        "ffmpeg", "-y", "-nostdin", "-loglevel", "error",
        "-f", "lavfi", "-i", lavfi, "-t", str(seconds),
        "-c:v", "libx264", "-preset", "ultrafast", "-crf", "20", "-pix_fmt", "yuv420p",
        str(dst),
    ]  # fmt: skip
    try:
        result = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout_s, check=False)
    except (OSError, subprocess.TimeoutExpired) as err:
        raise SynthError(f"ffmpeg failed for {dst.name}: {err}") from err
    if result.returncode != 0:
        raise SynthError(f"ffmpeg failed for {dst.name}: {result.stderr.strip()}")
    return dst


def make_sources(out_dir: Path, n: int, seconds: int, seed: int = 1) -> list[Path]:
    """Creates ``n`` different source videos, cycling through the generators."""
    return [
        make_video(
            GENERATORS[i % len(GENERATORS)](seed + i * 7), out_dir / f"src{i:02d}.mp4", seconds
        )
        for i in range(n)
    ]


def make_hard_negatives(
    out_dir: Path, sources: list[Path], seconds: int, seed: int = 1000
) -> list[Path]:
    """Per source: same generator, other parameters (similar-looking but different video)."""
    return [
        make_video(
            GENERATORS[i % len(GENERATORS)](seed + i * 13), out_dir / f"neg{i:02d}.mp4", seconds
        )
        for i in range(len(sources))
    ]
