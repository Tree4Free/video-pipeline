"""Measurement tool for the Quick Sync comparison (issue #26, design doc 5.3 / 11.1).

For every video in a folder it measures, per decoding method (`qsv`, `none`, ...), the deviation
of the worker hashes from `vpdq.computeHash` and the decoding throughput. It also records the
environment (`vainfo`, ffmpeg, driver, CPU). Output is a Markdown report matching
`docs/measurements/hashing.md` plus raw JSON.

A method that fails (e.g. `qsv` without a device) is reported as failed; there is **no** silent
fallback to software decoding (`compute_frame_hashes(..., fallback=False)`).

Usage::

    python -m hash_service.measure VIDEOS_DIR --methods qsv,none --out report.md --json report.json

The exit code is 0 even when deviations are found: this is a measurement tool, unlike
`hash_service.reference`.
"""

from __future__ import annotations

import argparse
import json
import logging
import platform
import re
import statistics
import subprocess
import sys
import time
from collections.abc import Callable, Sequence
from dataclasses import asdict, dataclass, field
from importlib import metadata
from pathlib import Path
from typing import Any

from hash_service.hashing import (
    FFmpegFrameSource,
    FrameHasher,
    FrameSource,
    HashingConfig,
    HashingError,
    HwAccel,
    compute_frame_hashes,
    parse_frame_rate,
    pdq_hash_rgb,
)
from hash_service.reference import (
    DEFAULT_DISTANCE_TOLERANCE,
    HashDeviation,
    compare_hashes,
    compute_reference_hashes,
)
from hash_service.types import FrameHash

log = logging.getLogger(__name__)

# Report strings are long Markdown lines (ruff: E501 is ignored for this file in pyproject).
# Same list as the default of `analyzer.inbox.extensions` (schemas/config/analyzer.schema.json).
DEFAULT_EXTENSIONS = "mp4 m4v mkv mov avi webm wmv flv mpg mpeg ts m2ts mts 3gp ogv vob".split()

REFERENCE_METHOD = "vpdq"
RENDER_DEVICE = Path("/sys/class/drm/renderD128")
CPUINFO = Path("/proc/cpuinfo")

CLASS_IDENTICAL = "bitgleich"
CLASS_UNDER = "unter Toleranz"
CLASS_OVER = "über Toleranz"
CLASS_FRAMES = "Frame-Menge abweichend"

Runner = Callable[[Sequence[str]], str | None]
ReferenceFn = Callable[[Path, HashingConfig], list[FrameHash]]


@dataclass(frozen=True, slots=True)
class VideoInfo:
    """Duration and frame rate from ffprobe; `None` where unknown."""

    duration_s: float | None = None
    fps: float | None = None

    @property
    def estimated_frames(self) -> int | None:
        if self.duration_s is None or self.fps is None:
            return None
        return round(self.duration_s * self.fps)


@dataclass(slots=True)
class MethodResult:
    method: str
    status: str = "ok"  # "ok" | "failed"
    error: str | None = None
    wall_s: float | None = None
    sampled_frames: int = 0
    """Hashes computed (unfiltered, one per sampled frame)."""
    decoded_frames: int | None = None
    """Estimated decoded frames (duration x frame rate) -> fps is approximate (`≈`)."""
    fps: float | None = None
    realtime_factor: float | None = None
    deviation: HashDeviation | None = None
    classification: str | None = None


@dataclass(slots=True)
class VideoResult:
    path: str
    info: VideoInfo
    reference: MethodResult
    methods: list[MethodResult] = field(default_factory=list)


def classify(deviation: HashDeviation, tolerance: int = DEFAULT_DISTANCE_TOLERANCE) -> str:
    if deviation.bit_identical:
        return CLASS_IDENTICAL
    if deviation.only_ours or deviation.only_reference:
        return CLASS_FRAMES
    return CLASS_UNDER if deviation.max_distance <= tolerance else CLASS_OVER


def overall_classification(classes: Sequence[str]) -> str | None:
    """Worst class across videos (order: identical < under < over < frames differ)."""
    order = [CLASS_IDENTICAL, CLASS_UNDER, CLASS_OVER, CLASS_FRAMES]
    known = [c for c in classes if c in order]
    return max(known, key=order.index) if known else None


# --- probing ----------------------------------------------------------------------------


def probe_video(path: Path, ffprobe: str = "ffprobe") -> VideoInfo:
    """Duration and frame rate of the first video stream; empty info on any failure."""
    cmd = [
        ffprobe, "-v", "error", "-select_streams", "V:0",
        "-show_entries", "stream=avg_frame_rate,r_frame_rate:format=duration",
        "-of", "json", str(path),
    ]  # fmt: skip
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, check=False, timeout=60)
        if proc.returncode != 0:
            return VideoInfo()
        fps = parse_frame_rate(proc.stdout)
        duration = float(json.loads(proc.stdout).get("format", {}).get("duration"))
    except (OSError, subprocess.SubprocessError, HashingError, ValueError, TypeError):
        return VideoInfo()
    return VideoInfo(duration_s=duration, fps=fps)


# --- measurement ------------------------------------------------------------------------


def _timed_hashes(
    path: Path,
    config: HashingConfig,
    method: HwAccel,
    source: FrameSource | None,
    hasher: FrameHasher,
    clock: Callable[[], float],
) -> tuple[list[FrameHash], float]:
    start = clock()
    hashes, _ = compute_frame_hashes(
        path, config, method, source=source, hasher=hasher, fallback=False
    )
    return hashes, clock() - start


def measure_method(
    path: Path,
    method: HwAccel,
    config: HashingConfig,
    info: VideoInfo,
    reference: Sequence[FrameHash] | None,
    *,
    runs: int = 1,
    warmup: bool = False,
    tolerance: int = DEFAULT_DISTANCE_TOLERANCE,
    source: FrameSource | None = None,
    hasher: FrameHasher = pdq_hash_rgb,
    clock: Callable[[], float] = time.perf_counter,
) -> MethodResult:
    """One method on one video. Failures end up in `error`, they are never swallowed."""
    result = MethodResult(method=method.value)
    try:
        if warmup:
            _timed_hashes(path, config, method, source, hasher, clock)
        walls: list[float] = []
        hashes: list[FrameHash] = []
        for _ in range(max(1, runs)):
            hashes, wall = _timed_hashes(path, config, method, source, hasher, clock)
            walls.append(wall)
    except HashingError as err:
        result.status = "failed"
        result.error = str(err)
        return result

    result.wall_s = statistics.mean(walls)
    result.sampled_frames = len(hashes)
    result.decoded_frames = info.estimated_frames
    if result.wall_s > 0:
        if result.decoded_frames is not None:
            result.fps = result.decoded_frames / result.wall_s
        if info.duration_s is not None:
            result.realtime_factor = info.duration_s / result.wall_s
    if reference is not None:
        result.deviation = compare_hashes(hashes, reference, tolerance)
        result.classification = classify(result.deviation, tolerance)
    return result


def measure_video(
    path: Path,
    methods: Sequence[HwAccel],
    config: HashingConfig | None = None,
    *,
    runs: int = 1,
    warmup: bool = False,
    tolerance: int = DEFAULT_DISTANCE_TOLERANCE,
    source: FrameSource | None = None,
    hasher: FrameHasher = pdq_hash_rgb,
    reference_fn: ReferenceFn | None = None,
    probe: Callable[[Path], VideoInfo] = probe_video,
    clock: Callable[[], float] = time.perf_counter,
) -> VideoResult:
    """All methods on one video; the reference (`vpdq`) is computed once per video."""
    config = config or HashingConfig()
    unfiltered = HashingConfig(
        config.sample_interval_s, quality_tolerance=0, frame_dedupe_distance=0
    )
    info = probe(path)
    reference_fn = reference_fn or (
        lambda p, c: compute_reference_hashes(p, c, apply_filters=False)
    )

    ref_result = MethodResult(method=REFERENCE_METHOD)
    reference: list[FrameHash] | None = None
    start = clock()
    try:
        reference = reference_fn(path, unfiltered)
    except (HashingError, ImportError, RuntimeError, OSError) as err:
        ref_result.status = "failed"
        ref_result.error = f"{type(err).__name__}: {err}"
    else:
        ref_result.wall_s = clock() - start
        ref_result.sampled_frames = len(reference)
        ref_result.decoded_frames = info.estimated_frames
        if ref_result.wall_s > 0:
            if info.estimated_frames is not None:
                ref_result.fps = info.estimated_frames / ref_result.wall_s
            if info.duration_s is not None:
                ref_result.realtime_factor = info.duration_s / ref_result.wall_s

    result = VideoResult(path=str(path), info=info, reference=ref_result)
    for method in methods:
        result.methods.append(
            measure_method(
                path,
                method,
                unfiltered,
                info,
                reference,
                runs=runs,
                warmup=warmup,
                tolerance=tolerance,
                source=source,
                hasher=hasher,
                clock=clock,
            )  # fmt: skip
        )
    return result


# --- environment ------------------------------------------------------------------------


def _run_text(cmd: Sequence[str]) -> str | None:
    """Run a command with a timeout; `None` if missing or failing."""
    try:
        proc = subprocess.run(list(cmd), capture_output=True, text=True, check=False, timeout=30)
    except (OSError, subprocess.SubprocessError):
        return None
    output = (proc.stdout + proc.stderr).strip()
    return output if proc.returncode == 0 and output else None


def _package_version(name: str) -> str | None:
    try:
        return metadata.version(name)
    except metadata.PackageNotFoundError:
        return None


def collect_environment(
    run: Runner = _run_text,
    *,
    cpuinfo: Path = CPUINFO,
    render_device: Path = RENDER_DEVICE,
) -> dict[str, Any]:
    """Environment for the report. Never raises; unknown values are `None`/empty."""
    env: dict[str, Any] = {}

    vainfo = _safe(lambda: run(["vainfo"]))
    env["vainfo"] = vainfo
    env["driver"] = None
    if vainfo:
        match = re.search(r"^.*Driver version:\s*(.+)$", vainfo, re.MULTILINE)
        env["driver"] = match.group(1).strip() if match else None

    ffmpeg = _safe(lambda: run(["ffmpeg", "-version"]))
    env["ffmpeg"] = ffmpeg.splitlines()[0] if ffmpeg else None

    env["render_device_present"] = bool(_safe(render_device.exists))
    env["cpu"] = _safe(lambda: _cpu_model(cpuinfo))
    env["kernel"] = _safe(platform.release)
    env["python"] = platform.python_version()
    env["packages"] = {
        name: _package_version(name) for name in ("vpdq", "pdqhash", "numpy", "vp-hash-service")
    }
    return env


def _safe(fn: Callable[[], Any]) -> Any:
    try:
        return fn()
    except Exception:  # noqa: BLE001 - environment collection must never abort a measurement
        return None


def _cpu_model(cpuinfo: Path) -> str | None:
    for line in cpuinfo.read_text(errors="replace").splitlines():
        if line.lower().startswith("model name"):
            return line.partition(":")[2].strip() or None
    return None


# --- report -----------------------------------------------------------------------------


def build_report(
    env: dict[str, Any],
    results: Sequence[VideoResult],
    args: dict[str, Any],
) -> dict[str, Any]:
    """JSON structure of the raw data (also the input for `render_markdown`)."""
    return {
        "environment": env,
        "arguments": args,
        "videos": [asdict(r) for r in results],
        "summary": summarize(results),
    }


def summarize(results: Sequence[VideoResult]) -> dict[str, Any]:
    """Per method: mean fps/realtime factor/distances and overall classification."""
    methods: dict[str, list[MethodResult]] = {REFERENCE_METHOD: []}
    for video in results:
        methods[REFERENCE_METHOD].append(video.reference)
        for m in video.methods:
            methods.setdefault(m.method, []).append(m)
    summary: dict[str, Any] = {}
    for name, items in methods.items():
        ok = [m for m in items if m.status == "ok"]
        devs = [m.deviation for m in ok if m.deviation is not None]
        paired = sum(d.paired for d in devs)
        summary[name] = {
            "videos": len(items),
            "failed": len(items) - len(ok),
            "mean_fps": _mean([m.fps for m in ok]),
            "mean_realtime_factor": _mean([m.realtime_factor for m in ok]),
            "mean_distance": (
                sum(d.mean_distance * d.paired for d in devs) / paired if paired else None
            ),
            "max_distance": max((d.max_distance for d in devs), default=None),
            "frames_over_tolerance": sum(d.distance_histogram.get("gt_tolerance", 0) for d in devs),
            "paired_frames": paired,
            "classification": overall_classification(
                [m.classification for m in ok if m.classification]
            ),
        }
    return summary


def _mean(values: Sequence[float | None]) -> float | None:
    real = [v for v in values if v is not None]
    return statistics.mean(real) if real else None


def _num(value: float | None, digits: int = 1, prefix: str = "") -> str:
    return "–" if value is None else f"{prefix}{value:.{digits}f}"


def render_markdown(report: dict[str, Any]) -> str:
    env = report["environment"]
    args = report["arguments"]
    tolerance = args["tolerance"]
    pkgs = env.get("packages", {})
    lines = ["# Messbericht: Hashing (Quick Sync gegen vpdq)", ""]

    lines += ["## Umgebung", "", "| | |", "|---|---|"]
    lines += [
        f"| CPU | {env.get('cpu') or 'unbekannt'} |",
        f"| Kernel / Python | {env.get('kernel') or '?'} / {env.get('python') or '?'} |",
        f"| ffmpeg | {env.get('ffmpeg') or 'nicht gefunden'} |",
        f"| `/sys/class/drm/renderD128` | {'vorhanden' if env.get('render_device_present') else 'fehlt'} |",
        f"| VA-API-Treiber | {env.get('driver') or 'unbekannt (kein `vainfo`)'} |",
        "| Pakete | " + ", ".join(f"{k} {v or '–'}" for k, v in pkgs.items()) + " |",
        "",
        "`vainfo`:",
        "",
        "```text",
        env.get("vainfo") or "(keine Ausgabe: `vainfo` fehlt oder ist fehlgeschlagen)",
        "```",
        "",
    ]

    lines += ["## Aufruf", "", "```text", args["command"], "```", ""]
    lines += [
        f"Verfahren: {', '.join(args['methods'])}; Intervall {args['interval']} s; "
        f"Toleranz {tolerance}; Läufe {args['runs']}; Warmlauf {'ja' if args['warmup'] else 'nein'}.",
        "Frames/fps mit `≈` sind aus Dauer × Bildrate geschätzt (ffprobe), nicht gezählt.",
        "",
    ]

    lines += [
        "## Rohergebnisse",
        "",
        f"Distanzen in Bit (Hamming); „> Tol.“ = Anteil gepaarter Frames mit Distanz > {tolerance}.",
        "",
        "| Video | Verfahren | Frames (gehasht) | Wandzeit [s] | ≈ fps | × Echtzeit "
        "| Ø Distanz | max. Distanz | > Tol. | Status |",
        "|---|---|---|---|---|---|---|---|---|---|",
    ]
    for video in report["videos"]:
        for m in [video["reference"], *video["methods"]]:
            lines.append(_result_row(video["path"], m))
    lines.append("")

    lines += [
        "## Zusammenfassung",
        "",
        "| Verfahren | Videos | fehlgeschlagen | Ø ≈ fps | Ø × Echtzeit | Ø Distanz "
        "| max. Distanz | Frames > Tol. | Einstufung |",
        "|---|---|---|---|---|---|---|---|---|",
    ]
    for name, s in report["summary"].items():
        over = (
            f"{s['frames_over_tolerance']} von {s['paired_frames']}" if s["paired_frames"] else "–"
        )
        lines.append(
            f"| {name} | {s['videos']} | {s['failed']} | {_num(s['mean_fps'], prefix='≈ ')} "
            f"| {_num(s['mean_realtime_factor'])} | {_num(s['mean_distance'], 2)} "
            f"| {'–' if s['max_distance'] is None else s['max_distance']} | {over} "
            f"| {s['classification'] or '–'} |"
        )
    lines += [
        "",
        "Einstufung: „bitgleich“ = alle Hashes identisch; „unter Toleranz“ = max. Distanz ≤ Toleranz; "
        "„über Toleranz“ sonst; „Frame-Menge abweichend“ = die Verfahren liefern unterschiedliche "
        "Frame-Nummern. Die Zeile `vpdq` ist die Referenz (Software, `vpdq.computeHash`).",
        "",
        "## Entscheidung",
        "",
        "| Punkt | Wert | Begründung |",
        "|---|---|---|",
        "| Verfahren für alle Videos (Design-Doc 5.3) | (vom Nutzer nach der Messung) | |",
        "| Hardware-Dekodierung nutzbar (HEVC/AV1)? | (vom Nutzer nach der Messung) | |",
        "",
    ]
    return "\n".join(lines)


def _result_row(path: str, m: dict[str, Any]) -> str:
    name = Path(path).name
    if m["status"] != "ok":
        return f"| {name} | {m['method']} | – | – | – | – | – | – | – | fehlgeschlagen ({_cell(m['error'])}) |"
    dev = m["deviation"]
    approx = "≈ " if m["decoded_frames"] is not None else ""
    over = "–"
    if dev is not None and dev["paired"]:
        over = f"{dev['distance_histogram'].get('gt_tolerance', 0)} von {dev['paired']}"
    return (
        f"| {name} | {m['method']} | {m['sampled_frames']} | {_num(m['wall_s'], 2)} "
        f"| {_num(m['fps'], prefix=approx)} | {_num(m['realtime_factor'])} "
        f"| {_num(dev['mean_distance'], 2) if dev else '–'} "
        f"| {dev['max_distance'] if dev else '–'} | {over} | {m['classification'] or 'Referenz'} |"
    )


def _cell(text: str | None) -> str:
    return (text or "").replace("|", "\\|").replace("\n", " ")[:200]


# --- CLI --------------------------------------------------------------------------------


def find_videos(
    paths: Sequence[Path], extensions: Sequence[str] = DEFAULT_EXTENSIONS
) -> list[Path]:
    """Folders are searched recursively; explicit files are kept as given."""
    wanted = {f".{e.lower().lstrip('.')}" for e in extensions}
    found: list[Path] = []
    for path in paths:
        if path.is_dir():
            found += sorted(
                p for p in path.rglob("*") if p.is_file() and p.suffix.lower() in wanted
            )
        else:
            found.append(path)
    return found


def parse_methods(text: str) -> list[HwAccel]:
    return [HwAccel(part.strip()) for part in text.split(",") if part.strip()]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="python -m hash_service.measure",
        description="Misst Abweichung zu vpdq.computeHash und Durchsatz je Dekodierverfahren.",
    )
    parser.add_argument("videos", nargs="+", type=Path, help="Ordner (rekursiv) oder Dateien")
    parser.add_argument(
        "--methods", default="qsv,none", help="kommagetrennt: qsv,none,videotoolbox"
    )
    parser.add_argument("--interval", type=float, default=1.0, help="sample_interval_s")
    parser.add_argument("--tolerance", type=int, default=DEFAULT_DISTANCE_TOLERANCE)
    parser.add_argument("--runs", type=int, default=1, help="Wiederholungen je Verfahren (Mittel)")
    parser.add_argument("--warmup", action="store_true", help="einen Lauf je Verfahren verwerfen")
    parser.add_argument("--out", type=Path, help="Markdown-Bericht (sonst stdout)")
    parser.add_argument("--json", type=Path, dest="json_out", help="Rohdaten als JSON")
    args = parser.parse_args(argv)

    try:
        methods = parse_methods(args.methods)
    except ValueError as err:
        parser.error(f"--methods: {err}")
    if not methods:
        parser.error("--methods ist leer")
    videos = find_videos(args.videos)
    if not videos:
        parser.error("keine Videos gefunden")

    config = HashingConfig(sample_interval_s=args.interval)
    results = []
    for video in videos:
        print(f"messe {video} …", file=sys.stderr)
        results.append(
            measure_video(
                video,
                methods,
                config,
                runs=args.runs,
                warmup=args.warmup,
                tolerance=args.tolerance,
                source=FFmpegFrameSource(),
            )  # fmt: skip
        )

    report = build_report(
        collect_environment(),
        results,
        {
            "command": " ".join(["python -m hash_service.measure", *(argv or sys.argv[1:])]),
            "methods": [m.value for m in methods],
            "interval": args.interval,
            "tolerance": args.tolerance,
            "runs": args.runs,
            "warmup": args.warmup,
        },
    )
    markdown = render_markdown(report)
    if args.out:
        args.out.write_text(markdown, encoding="utf-8")
    else:
        print(markdown)
    if args.json_out:
        args.json_out.write_text(json.dumps(report, indent=2, ensure_ascii=False), encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
