"""Video variants (re-encoded, scaled, cropped, ...) with their expected match type."""

from __future__ import annotations

import logging
import subprocess
import tomllib
from dataclasses import dataclass
from pathlib import Path
from typing import Literal

log = logging.getLogger(__name__)

Expected = Literal["perceptual", "partial", "none"]
EXPECTED_VALUES = ("perceptual", "partial", "none")


class VariantError(RuntimeError):
    """A variant could not be generated or configured."""


@dataclass(frozen=True, slots=True)
class Variant:
    name: str
    ffmpeg_args: tuple[str, ...]
    """Output options; ``{half}`` is replaced by half the source duration in seconds."""
    expected: Expected


_EVEN = "trunc(iw*0.8/2)*2:trunc(ih*0.8/2)*2"

DEFAULT_VARIANTS: tuple[Variant, ...] = (
    Variant("reencode", ("-crf", "32"), "perceptual"),
    Variant("scale50", ("-vf", "scale=trunc(iw/4)*2:-2"), "perceptual"),
    Variant("crop80", ("-vf", f"crop={_EVEN}"), "perceptual"),
    Variant(
        "logo",
        ("-vf", "drawbox=x=iw-iw/6-8:y=8:w=iw/6:h=ih/6:color=white@1:t=fill"),
        "perceptual",
    ),
    Variant("trim50", ("-t", "{half}"), "partial"),
    # vPDQ is not mirror invariant: expected "none"; measured and reported separately.
    Variant("hflip", ("-vf", "hflip"), "none"),
    Variant("fps15", ("-vf", "fps=15"), "perceptual"),
)


def load_variants(path: Path) -> tuple[Variant, ...]:
    """Reads ``[[variant]]`` tables (name, ffmpeg_args, expected) from a TOML file."""
    try:
        data = tomllib.loads(path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError) as err:
        raise VariantError(f"cannot read variants file {path}: {err}") from err
    result: list[Variant] = []
    for i, item in enumerate(data.get("variant", [])):
        name, args, expected = item.get("name"), item.get("ffmpeg_args"), item.get("expected")
        if not isinstance(name, str) or not name.isidentifier():
            raise VariantError(f"variant #{i}: 'name' must be an identifier")
        if not isinstance(args, list) or not all(isinstance(a, str) for a in args):
            raise VariantError(f"variant {name}: 'ffmpeg_args' must be a list of strings")
        if expected not in EXPECTED_VALUES:
            raise VariantError(f"variant {name}: 'expected' must be one of {EXPECTED_VALUES}")
        result.append(Variant(name, tuple(args), expected))
    if not result:
        raise VariantError(f"no [[variant]] tables in {path}")
    if len({v.name for v in result}) != len(result):
        raise VariantError("duplicate variant names")
    return tuple(result)


def probe_duration(path: Path, *, timeout_s: float = 30) -> float:
    cmd = [
        "ffprobe", "-v", "error", "-show_entries", "format=duration",
        "-of", "default=nw=1:nk=1", str(path),
    ]  # fmt: skip
    try:
        out = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout_s, check=True)
        return float(out.stdout.strip())
    except (OSError, subprocess.SubprocessError, ValueError) as err:
        raise VariantError(f"ffprobe failed for {path.name}: {err}") from err


def build_command(src: Path, dst: Path, variant: Variant, duration_s: float) -> list[str]:
    args = [a.replace("{half}", f"{duration_s / 2:.3f}") for a in variant.ffmpeg_args]
    if "-crf" not in args:
        args += ["-crf", "23"]
    return [
        "ffmpeg", "-y", "-nostdin", "-loglevel", "error", "-i", str(src), *args,
        "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-an", str(dst),
    ]  # fmt: skip


def make_variant(src: Path, dst: Path, variant: Variant, *, timeout_s: float = 600) -> Path:
    """Runs ffmpeg as a process to create one variant; raises `VariantError` on failure."""
    dst.parent.mkdir(parents=True, exist_ok=True)
    cmd = build_command(src, dst, variant, probe_duration(src))
    try:
        result = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout_s, check=False)
    except (OSError, subprocess.TimeoutExpired) as err:
        raise VariantError(f"{variant.name} for {src.name}: {err}") from err
    if result.returncode != 0:
        raise VariantError(f"{variant.name} for {src.name}: {result.stderr.strip()}")
    return dst
