"""Referenzmodus über `vpdq.computeHash` und Messung der Abweichung (Design-Doc 5.3).

Der Worker hasht mit eigener FFmpeg-Pipeline (Hardware-Dekodierung). Dieses Modul
berechnet zum Vergleich die Hashes mit dem `vpdq`-Paket und misst die Abweichung
Frame für Frame.

Aufruf::

    python -m hash_service.reference VIDEO [VIDEO ...] [--hwaccel qsv] [--interval 1.0]
"""

from __future__ import annotations

import argparse
import json
import sys
from collections.abc import Sequence
from dataclasses import asdict, dataclass, field
from pathlib import Path

from hash_service.hashing import HashingConfig, HwAccel, compute_frame_hashes, select_frames
from hash_service.types import FrameHash


def compute_reference_hashes(
    path: Path | str, config: HashingConfig | None = None, *, apply_filters: bool = True
) -> list[FrameHash]:
    """Frame-Hashes über `vpdq.computeHash` (Software-Dekodierung über libav).

    Mit `apply_filters` werden Qualitätsfilter und Ausdünnung wie im Worker angewandt.
    """
    import vpdq

    config = config or HashingConfig()
    features = vpdq.computeHash(str(path), seconds_per_hash=config.sample_interval_s)
    frames = [
        FrameHash.from_hex(f.frame_number, float(f.timestamp), int(f.quality), f.hex)
        for f in features
    ]
    return list(select_frames(frames, config)) if apply_filters else frames


@dataclass(frozen=True, slots=True)
class HashDeviation:
    """Abweichung zwischen eigenen Hashes und Referenz, gepaart über `frame_number`."""

    paired: int
    only_ours: int
    only_reference: int
    identical: int
    mean_distance: float
    max_distance: int
    max_quality_delta: int
    distance_histogram: dict[str, int] = field(default_factory=dict)
    """Gepaarte Frames mit Distanz > 0, > 8, > Toleranz (`gt0`, `gt8`, `gt_tolerance`)."""

    @property
    def bit_identical(self) -> bool:
        return self.only_ours == 0 and self.only_reference == 0 and self.identical == self.paired


DEFAULT_DISTANCE_TOLERANCE = 31
"""Hamming-Toleranz des Matchers (Design-Doc 5.5, Startwert)."""


def compare_hashes(
    ours: Sequence[FrameHash],
    reference: Sequence[FrameHash],
    tolerance: int = DEFAULT_DISTANCE_TOLERANCE,
) -> HashDeviation:
    ours_by_frame = {f.frame_number: f for f in ours}
    ref_by_frame = {f.frame_number: f for f in reference}
    common = sorted(ours_by_frame.keys() & ref_by_frame.keys())
    distances = [ours_by_frame[n].distance(ref_by_frame[n]) for n in common]
    quality_deltas = [abs(ours_by_frame[n].quality - ref_by_frame[n].quality) for n in common]
    return HashDeviation(
        paired=len(common),
        only_ours=len(ours_by_frame.keys() - ref_by_frame.keys()),
        only_reference=len(ref_by_frame.keys() - ours_by_frame.keys()),
        identical=sum(1 for d in distances if d == 0),
        mean_distance=sum(distances) / len(distances) if distances else 0.0,
        max_distance=max(distances, default=0),
        max_quality_delta=max(quality_deltas, default=0),
        distance_histogram={
            "gt0": sum(1 for d in distances if d > 0),
            "gt8": sum(1 for d in distances if d > 8),
            "gt_tolerance": sum(1 for d in distances if d > tolerance),
        },
    )


def measure_deviation(
    path: Path | str, config: HashingConfig | None = None, hwaccel: HwAccel = HwAccel.NONE
) -> HashDeviation:
    """Vergleicht ungefilterte Hashes beider Verfahren für ein Video."""
    config = config or HashingConfig()
    unfiltered = HashingConfig(
        config.sample_interval_s, quality_tolerance=0, frame_dedupe_distance=0
    )
    ours, _ = compute_frame_hashes(path, unfiltered, hwaccel)
    reference = compute_reference_hashes(path, unfiltered, apply_filters=False)
    return compare_hashes(ours, reference)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="python -m hash_service.reference",
        description="Misst die Abweichung der Worker-Hashes zu vpdq.computeHash.",
    )
    parser.add_argument("videos", nargs="+", type=Path)
    parser.add_argument("--hwaccel", type=HwAccel, choices=list(HwAccel), default=HwAccel.NONE)
    parser.add_argument("--interval", type=float, default=1.0, help="sample_interval_s")
    args = parser.parse_args(argv)

    config = HashingConfig(sample_interval_s=args.interval)
    all_identical = True
    for video in args.videos:
        deviation = measure_deviation(video, config, args.hwaccel)
        all_identical &= deviation.bit_identical
        print(json.dumps({"video": str(video), **asdict(deviation)}))
    return 0 if all_identical else 1


if __name__ == "__main__":
    sys.exit(main())
