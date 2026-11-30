"""Frame-Extraktion per FFmpeg und PDQ-Hashing (Design-Doc 5.3, 5.5).

Ablauf: `ffprobe` liefert die Bildrate, `ffmpeg` dekodiert (QSV, VideoToolbox oder
Software) und gibt nur die Abtast-Frames als PPM-Strom auf stdout aus. Jeder Frame
wird sofort gehasht und verworfen, der Speicherbedarf hängt also nur von der
Auflösung ab, nicht von der Länge des Videos.

Frame-Auswahl wie bei `vpdq.computeHash`: jeder `int(sample_interval_s * fps)`-te
dekodierte Frame (`fps` = `avg_frame_rate`, ersatzweise `r_frame_rate`). Damit
stimmen `frame_number` und `timestamp_s` mit dem Referenzverfahren überein; bei
Software-Dekodierung sind auch die Hashes bitgleich (siehe `hash_service.reference`).

Bewusste Abweichung von `vpdq`: FFmpeg dreht Videos mit Rotations-Metadaten
(Handy-Hochformat) automatisch, gehasht wird also das Bild, wie es angezeigt wird.

Dieses Modul kennt kein NATS; der Worker (`hash_service.worker`) ruft `compute_frame_hashes` auf.
"""

from __future__ import annotations

import json
import logging
import subprocess
import sys
import tempfile
from collections.abc import Callable, Iterable, Iterator
from dataclasses import dataclass
from enum import StrEnum
from fractions import Fraction
from pathlib import Path
from typing import IO, Protocol

import numpy as np

from hash_service.types import PDQ_HASH_BITS, FrameHash

log = logging.getLogger(__name__)

QSV_RENDER_DEVICE = Path("/dev/dri/renderD128")


class HashingError(Exception):
    """Video konnte nicht gehasht werden (führt zu `HASH_FAILED`)."""


class ProbeError(HashingError):
    """`ffprobe` konnte keine Video-Spur bzw. Bildrate ermitteln."""


class DecodeError(HashingError):
    """`ffmpeg` ist beim Dekodieren gescheitert."""


class HwAccel(StrEnum):
    """Dekodierverfahren. `AUTO` wählt anhand der Plattform."""

    NONE = "none"
    QSV = "qsv"
    VIDEOTOOLBOX = "videotoolbox"
    AUTO = "auto"


def resolve_hwaccel(
    hwaccel: HwAccel, *, platform: str | None = None, qsv_device: Path = QSV_RENDER_DEVICE
) -> HwAccel:
    """Löst `AUTO` auf: VideoToolbox auf macOS, QSV wenn ein DRI-Render-Gerät da ist."""
    if hwaccel is not HwAccel.AUTO:
        return hwaccel
    platform = sys.platform if platform is None else platform
    if platform == "darwin":
        return HwAccel.VIDEOTOOLBOX
    if platform.startswith("linux") and qsv_device.exists():
        return HwAccel.QSV
    return HwAccel.NONE


@dataclass(frozen=True, slots=True)
class HashingConfig:
    """Schwellwerte aus Design-Doc 5.5, die das Hashing betreffen."""

    sample_interval_s: float = 1.0
    """Abtastintervall; 0 = jeder Frame (wie bei `vpdq`)."""
    quality_tolerance: int = 50
    """Frames mit PDQ-Qualität kleiner als dieser Wert werden verworfen."""
    frame_dedupe_distance: int = 10
    """Frames mit Hamming-Distanz kleiner als dieser Wert zum zuletzt gespeicherten
    Frame werden verworfen; 0 schaltet die Ausdünnung ab."""

    def __post_init__(self) -> None:
        if not self.sample_interval_s >= 0:
            raise ValueError("sample_interval_s muss >= 0 sein")
        if not 0 <= self.quality_tolerance <= 100:
            raise ValueError("quality_tolerance muss zwischen 0 und 100 liegen")
        if not 0 <= self.frame_dedupe_distance <= PDQ_HASH_BITS:
            raise ValueError(f"frame_dedupe_distance muss zwischen 0 und {PDQ_HASH_BITS} liegen")


@dataclass(frozen=True, slots=True)
class DecodedFrame:
    """Ein abgetasteter Frame als RGB-Array (Höhe × Breite × 3, uint8)."""

    frame_number: int
    timestamp_s: float
    rgb: np.ndarray


class FrameSource(Protocol):
    """Liefert die Abtast-Frames eines Videos nacheinander (Streaming).

    Fehler beim Dekodieren werden als `DecodeError` gemeldet, Fehler beim Ermitteln
    der Video-Eigenschaften als `ProbeError`.
    """

    def frames(
        self, path: Path, sample_interval_s: float, hwaccel: HwAccel
    ) -> Iterator[DecodedFrame]: ...


FrameHasher = Callable[[np.ndarray], tuple[bytes, int]]
"""Berechnet aus einem RGB-Frame den PDQ-Hash (32 Byte, big-endian) und die Qualität."""


def pdq_hash_rgb(rgb: np.ndarray) -> tuple[bytes, int]:
    """PDQ-Hash eines RGB-Frames über `pdqhash` (optionale Abhängigkeit `hashing`)."""
    import pdqhash

    bits, quality = pdqhash.compute(np.ascontiguousarray(rgb, dtype=np.uint8))
    return pdq_bits_to_bytes(bits), int(quality)


def pdq_bits_to_bytes(bits: np.ndarray) -> bytes:
    """Wandelt das Bit-Array von `pdqhash` in die big-endian-Bytes von `FrameHash`.

    `pdqhash` liefert die Bits in der Reihenfolge des Hex-Strings der
    Referenzimplementierung (höchstwertiges Bit zuerst).
    """
    if bits.shape != (PDQ_HASH_BITS,):
        raise ValueError(f"PDQ-Hash muss {PDQ_HASH_BITS} Bit haben, nicht {bits.shape}")
    return np.packbits(bits.astype(np.uint8)).tobytes()


def frame_step(sample_interval_s: float, fps: float) -> int:
    """Jeder wievielte Frame gehasht wird – exakt wie `vpdq` (Abschneiden, mindestens 1)."""
    return max(1, int(sample_interval_s * fps))


def select_frames(frames: Iterable[FrameHash], config: HashingConfig) -> Iterator[FrameHash]:
    """Qualitätsfilter und Frame-Ausdünnung, streamend.

    Ein Frame wird verworfen, wenn seine Qualität unter `quality_tolerance` liegt oder
    sein Hash weniger als `frame_dedupe_distance` Bit vom zuletzt *gespeicherten*
    Frame abweicht. Vergleich mit dem letzten gespeicherten (nicht dem direkt
    vorherigen) Frame verhindert, dass langsame Kamerafahrten ganz wegfallen.
    """
    last_kept: FrameHash | None = None
    for frame in frames:
        if frame.quality < config.quality_tolerance:
            continue
        if last_kept is not None and frame.distance(last_kept) < config.frame_dedupe_distance:
            continue
        last_kept = frame
        yield frame


def compute_frame_hashes(
    path: Path | str,
    config: HashingConfig | None = None,
    hwaccel: HwAccel = HwAccel.AUTO,
    *,
    source: FrameSource | None = None,
    hasher: FrameHasher = pdq_hash_rgb,
    fallback: bool = True,
) -> tuple[list[FrameHash], HwAccel]:
    """Berechnet die gefilterten PDQ-Frame-Hashes eines Videos.

    Gibt zusätzlich das tatsächlich genutzte Dekodierverfahren zurück (nach Auflösung von
    `AUTO` und nach einem etwaigen Fallback auf Software).

    Scheitert die Hardware-Dekodierung, wird automatisch auf Software zurückgefallen
    (mit Warnung im Log). Alle Videos werden mit demselben Verfahren gehasht; die
    Abweichung zwischen Hardware- und Software-Dekodierung liegt weit unter der
    Hamming-Toleranz des Matchers.

    Mit `fallback=False` (Messwerkzeug, `hash_service.measure`) gibt es keinen Rückfall:
    Scheitert das gewählte Verfahren, wird `DecodeError` geworfen, damit nie Software
    gemessen wird, wo Hardware verlangt war.
    """
    path = Path(path)
    config = config or HashingConfig()
    source = source or FFmpegFrameSource()
    resolved = resolve_hwaccel(hwaccel)

    if resolved is not HwAccel.NONE and not fallback:
        return _hash_video(path, config, resolved, source, hasher), resolved
    if resolved is not HwAccel.NONE:
        try:
            return _hash_video(path, config, resolved, source, hasher), resolved
        except DecodeError as err:
            log.warning(
                "Hardware-Dekodierung fehlgeschlagen, falle auf Software zurück",
                extra={"path": str(path), "hwaccel": resolved.value, "error": str(err)},
            )
    return _hash_video(path, config, HwAccel.NONE, source, hasher), HwAccel.NONE


def _hash_video(
    path: Path,
    config: HashingConfig,
    hwaccel: HwAccel,
    source: FrameSource,
    hasher: FrameHasher,
) -> list[FrameHash]:
    def hashed() -> Iterator[FrameHash]:
        for frame in source.frames(path, config.sample_interval_s, hwaccel):
            digest, quality = hasher(frame.rgb)
            yield FrameHash(frame.frame_number, frame.timestamp_s, quality, digest)

    result = list(select_frames(hashed(), config))
    log.debug(
        "Video gehasht",
        extra={"path": str(path), "hwaccel": hwaccel.value, "frames": len(result)},
    )
    return result


class FFmpegFrameSource:
    """`FrameSource` über die Programme `ffprobe` und `ffmpeg`."""

    def __init__(self, ffmpeg: str = "ffmpeg", ffprobe: str = "ffprobe") -> None:
        self.ffmpeg = ffmpeg
        self.ffprobe = ffprobe

    def probe_frame_rate(self, path: Path) -> float:
        """Bildrate der ersten echten Video-Spur (ohne Cover-Bilder), wie `vpdq` sie nutzt."""
        cmd = [
            self.ffprobe,
            "-v",
            "error",
            "-select_streams",
            "V:0",
            "-show_entries",
            "stream=avg_frame_rate,r_frame_rate",
            "-of",
            "json",
            str(path),
        ]
        try:
            proc = subprocess.run(cmd, capture_output=True, text=True, check=False)
        except OSError as err:
            raise ProbeError(f"ffprobe nicht ausführbar: {err}") from err
        if proc.returncode != 0:
            raise ProbeError(f"ffprobe fehlgeschlagen: {proc.stderr.strip()[-500:]}")
        return parse_frame_rate(proc.stdout)

    def build_command(self, path: Path, step: int, hwaccel: HwAccel) -> list[str]:
        cmd = [self.ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error"]
        if hwaccel is HwAccel.AUTO:
            raise ValueError("hwaccel muss vorher aufgelöst werden")
        if hwaccel is not HwAccel.NONE:
            cmd += ["-hwaccel", hwaccel.value]
        cmd += ["-i", str(path), "-map", "0:V:0", "-an", "-sn", "-dn"]
        if step > 1:
            cmd += ["-vf", f"select=not(mod(n\\,{step}))"]
        cmd += ["-fps_mode", "passthrough", "-pix_fmt", "rgb24"]
        cmd += ["-c:v", "ppm", "-f", "image2pipe", "-"]
        return cmd

    def frames(
        self, path: Path, sample_interval_s: float, hwaccel: HwAccel
    ) -> Iterator[DecodedFrame]:
        fps = self.probe_frame_rate(path)
        step = frame_step(sample_interval_s, fps)
        cmd = self.build_command(path, step, hwaccel)
        log.debug("Starte ffmpeg", extra={"cmd": cmd})

        # stderr in eine Datei, damit eine volle Pipe ffmpeg nicht blockiert.
        with tempfile.TemporaryFile() as stderr:
            try:
                proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=stderr)
            except OSError as err:
                raise DecodeError(f"ffmpeg nicht ausführbar: {err}") from err
            assert proc.stdout is not None
            try:
                index = 0
                while (rgb := read_ppm_frame(proc.stdout)) is not None:
                    frame_number = index * step
                    yield DecodedFrame(frame_number, frame_number / fps, rgb)
                    index += 1
                returncode = proc.wait()
            finally:
                # Bei vorzeitigem Abbruch (Exception, Generator geschlossen) aufräumen.
                if proc.poll() is None:
                    proc.kill()
                proc.wait()
                proc.stdout.close()
            if returncode != 0:
                stderr.seek(0)
                message = stderr.read().decode(errors="replace").strip()[-500:]
                raise DecodeError(f"ffmpeg beendet mit Code {returncode}: {message}")


def parse_frame_rate(ffprobe_json: str) -> float:
    """Liest `avg_frame_rate` (ersatzweise `r_frame_rate`) aus der ffprobe-JSON-Ausgabe."""
    try:
        streams = json.loads(ffprobe_json).get("streams", [])
    except json.JSONDecodeError as err:
        raise ProbeError(f"ffprobe-Ausgabe unlesbar: {err}") from err
    if not streams:
        raise ProbeError("keine Video-Spur gefunden")
    for key in ("avg_frame_rate", "r_frame_rate"):
        rate = _parse_rational(streams[0].get(key))
        if rate > 0:
            return float(rate)
    raise ProbeError("Bildrate der Video-Spur ist 0 oder unbekannt")


def _parse_rational(value: object) -> Fraction:
    if not isinstance(value, str):
        return Fraction(0)
    num, _, den = value.partition("/")
    try:
        n, d = int(num), int(den or 1)
    except ValueError:
        return Fraction(0)
    return Fraction(n, d) if d else Fraction(0)


def read_ppm_frame(stream: IO[bytes]) -> np.ndarray | None:
    """Liest einen binären PPM-Frame (P6, 8 Bit) aus einem Strom; `None` am Ende.

    Jeder Frame trägt seine eigene Größe im Kopf. Damit passen gedrehte Videos und
    Auflösungswechsel mitten im Video ohne vorheriges Abfragen der Abmessungen.
    """
    tokens: list[bytes] = []
    while len(tokens) < 4:
        line = stream.readline()
        if not line:
            if tokens:
                raise DecodeError("PPM-Strom endet mitten im Kopf")
            return None
        tokens += line.split(b"#", 1)[0].split()
    magic, width, height, maxval = tokens[:4]
    if magic != b"P6" or maxval != b"255" or len(tokens) != 4:
        raise DecodeError(f"unerwarteter PPM-Kopf: {b' '.join(tokens)!r}")
    w, h = int(width), int(height)
    size = w * h * 3
    data = _read_exact(stream, size)
    if data is None:
        raise DecodeError("PPM-Strom endet mitten im Frame")
    return np.frombuffer(data, dtype=np.uint8).reshape(h, w, 3)


def _read_exact(stream: IO[bytes], size: int) -> bytearray | None:
    buf = bytearray(size)
    view = memoryview(buf)
    pos = 0
    while pos < size:
        n = stream.readinto(view[pos:])  # type: ignore[attr-defined]
        if not n:
            return None
        pos += n
    return buf
