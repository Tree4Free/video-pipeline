"""Gemeinsame Datentypen des Hash-Service (Worker und Matcher).

Bewusst ohne native Abhängigkeiten (kein numpy, kein pdqhash), damit jedes Modul
den Typ importieren kann.
"""

from __future__ import annotations

from dataclasses import dataclass

PDQ_HASH_BYTES = 32
"""Ein PDQ-Hash hat 256 Bit = 32 Byte (Design-Doc 8.2, `vpdq_frames.pdq_hash`)."""

PDQ_HASH_BITS = PDQ_HASH_BYTES * 8


@dataclass(frozen=True, slots=True)
class FrameHash:
    """PDQ-Hash eines abgetasteten Video-Frames.

    `hash` ist big-endian kodiert und entspricht damit genau `VpdqFeature.hex` aus dem
    `vpdq`-Paket bzw. `toHexString()` der PDQ-Referenzimplementierung: Bit 255 des
    Hashes ist das höchstwertige Bit des ersten Bytes.
    """

    frame_number: int
    """Index des Frames im Quellvideo (0-basiert, wie bei `vpdq`)."""
    timestamp_s: float
    """Zeitpunkt des Frames in Sekunden ab Videobeginn."""
    quality: int
    """PDQ-Qualität 0–100; niedrig bei strukturarmen Frames (z. B. Schwarzbild)."""
    hash: bytes
    """256-Bit-PDQ-Hash, 32 Byte."""

    def __post_init__(self) -> None:
        if len(self.hash) != PDQ_HASH_BYTES:
            raise ValueError(
                f"PDQ-Hash muss {PDQ_HASH_BYTES} Byte lang sein, nicht {len(self.hash)}"
            )
        if not 0 <= self.quality <= 100:
            raise ValueError(f"PDQ-Qualität muss zwischen 0 und 100 liegen, nicht {self.quality}")

    @property
    def hex(self) -> str:
        """Hash als 64-stelliger Hex-String (kompatibel zu `VpdqFeature.hex`)."""
        return self.hash.hex()

    @classmethod
    def from_hex(
        cls, frame_number: int, timestamp_s: float, quality: int, hex_hash: str
    ) -> FrameHash:
        return cls(frame_number, timestamp_s, quality, bytes.fromhex(hex_hash))

    def distance(self, other: FrameHash) -> int:
        """Hamming-Distanz zu einem anderen Frame-Hash."""
        return hamming_distance(self.hash, other.hash)


def hamming_distance(a: bytes, b: bytes) -> int:
    """Anzahl unterschiedlicher Bits zweier gleich langer Hashes."""
    if len(a) != len(b):
        raise ValueError("Hashes unterschiedlicher Länge")
    return (int.from_bytes(a, "big") ^ int.from_bytes(b, "big")).bit_count()
