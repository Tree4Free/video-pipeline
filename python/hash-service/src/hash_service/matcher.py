"""Matcher-Kern: FAISS-Index, Kandidatensuche, vPDQ-Vergleich, Snapshot (Design-Doc 5.4-5.8).

Dieses Modul kennt kein NATS. Es hält alle Frame-Hashes der Bestandsvideos in einem binären
FAISS-Index für Hamming-Distanzen und beantwortet Abfragen in zwei Stufen:

1. **Kandidatensuche:** Eine gleichmäßig verteilte Stichprobe der Frames des neuen Videos
   (mindestens ``sample_size``, Standard 64; bei langen Videos jeder 4. Frame, höchstens 1024,
   siehe :func:`sample_indices`) wird per Bereichssuche mit Radius ``distance_tolerance``
   abgefragt. Jeder Treffer liefert über das ID-Array eine Video-ID. Videos, die von mindestens
   ``candidate_min_hits`` Stichproben-Frames getroffen werden, sind Kandidaten.
2. **Vollständiger vPDQ-Vergleich** nur gegen die Kandidaten: Anteil der Frames des neuen Videos,
   die im Bestandsvideo vorkommen (``query_match_pct``), und umgekehrt (``target_match_pct``).

Der Radius ist ein reiner Abfrageparameter; geänderte Schwellwerte wirken ohne Neuaufbau.

**Index-Typ:** austauschbar über :class:`~hash_service.index.IndexSpec` (``multihash`` oder
``hash``, siehe ``hash_service.index``). Standard ist ``IndexBinaryMultiHash`` (``nhash``
Teil-Hashes zu je ``b`` Bit). Ein Frame wird gefunden, wenn mindestens ein Teil-Hash exakt
übereinstimmt. Bis zur Distanz ``nhash - 1`` ist das
nach dem Schubfachprinzip garantiert, darüber nur wahrscheinlich. Für die Kandidatensuche genügt
das, weil nur ``candidate_min_hits`` der Stichproben-Frames treffen müssen; der vollständige
Vergleich ist danach exakt (``IndexBinaryFlat``).

**Entfernen über Tombstones:** FAISS-Binärindizes unterstützen ``remove_ids`` nicht. Beim
Entfernen eines Videos wird sein Abschnitt im ID-Array auf ``-1`` gesetzt; Treffer darauf werden
ignoriert. Übersteigt der Anteil toter Einträge ``compact_ratio``, baut :meth:`Matcher.compact`
den Index aus den lebenden Einträgen neu auf (auch manuell bzw. periodisch aufrufbar).

**Nebenläufigkeit:** Der Matcher ist nicht threadsicher und für einen einzelnen Worker gedacht,
der Videos der Reihe nach mit :meth:`Matcher.query_and_add` prüft und aufnimmt. So werden auch
zwei direkt nacheinander eingelieferte Kopien als Duplikat erkannt.
"""

from __future__ import annotations

import json
import os
import shutil
import tempfile
from collections.abc import Callable, Iterable, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Literal, Protocol

import faiss
import numpy as np

from hash_service import index as index_mod
from hash_service.index import HASH_BITS, HASH_BYTES, CandidateIndex, IndexSpec

#: Format-Version des Snapshots. Bei inkompatiblen Änderungen erhöhen; ältere Snapshots werden
#: dann mit :class:`SnapshotError` abgelehnt und der Index aus ``catalog.db`` neu aufgebaut.
#: v2: Verzeichnis mit ``meta.json`` und einzelnen ``.npy``-Dateien statt npz mit FAISS-Index.
SNAPSHOT_VERSION = 2

#: Number of frames added to the index per block when loading a snapshot.
LOAD_BLOCK = 1_000_000

MatchType = Literal["exact", "perceptual", "partial"]


class FrameHashLike(Protocol):
    """Struktur eines Frame-Hashes wie ``FrameHash`` aus ``hash_service.types`` (Issue #21).

    ``hash`` ist der 256-Bit-PDQ-Hash als 32 Byte, als Hex-String (64 Zeichen) oder als
    ``uint8``-Array der Länge 32.
    """

    frame_number: int
    timestamp_s: float
    quality: int
    hash: bytes | str | np.ndarray


@dataclass(frozen=True, slots=True)
class Thresholds:
    """Schwellwerte einer Abfrage (Design-Doc 5.5). Alle Werte wirken ohne Neuaufbau des Index."""

    distance_tolerance: int = 31
    quality_tolerance: int = 50
    match_percent_duplicate: float = 80.0
    match_percent_partial: float = 80.0
    candidate_min_hits: int = 8
    #: Minimum sample of the candidate search; long videos get a larger one (sample_indices).
    sample_size: int = 64

    def __post_init__(self) -> None:
        if not 0 <= self.distance_tolerance < HASH_BITS:
            raise ValueError("distance_tolerance muss in [0, 255] liegen")
        if self.candidate_min_hits < 1:
            raise ValueError("candidate_min_hits muss >= 1 sein")
        if self.sample_size < 1:
            raise ValueError("sample_size muss >= 1 sein")


@dataclass(frozen=True, slots=True)
class Match:
    """Ein gemeldeter Treffer gegen ein Bestandsvideo."""

    existing_id: int
    match_type: MatchType
    query_match_pct: float
    target_match_pct: float
    candidate_hits: int


class MatcherError(Exception):
    """Fehler im Matcher."""


class SnapshotError(MatcherError):
    """Snapshot fehlt, ist beschädigt oder hat eine andere Version."""


def hash_to_bytes(value: bytes | bytearray | memoryview | str | np.ndarray) -> bytes:
    """Normalisiert einen PDQ-Hash auf 32 Byte."""
    if isinstance(value, str):
        try:
            raw = bytes.fromhex(value)
        except ValueError as exc:
            raise MatcherError(f"ungültiger Hex-Hash: {value!r}") from exc
    elif isinstance(value, np.ndarray):
        raw = np.ascontiguousarray(value, dtype=np.uint8).tobytes()
    else:
        raw = bytes(value)
    if len(raw) != HASH_BYTES:
        raise MatcherError(f"PDQ-Hash muss {HASH_BYTES} Byte haben, nicht {len(raw)}")
    return raw


def _frames_to_arrays(frames: Iterable[FrameHashLike]) -> tuple[np.ndarray, np.ndarray]:
    frames = list(frames)
    codes = np.empty((len(frames), HASH_BYTES), dtype=np.uint8)
    qualities = np.empty(len(frames), dtype=np.uint8)
    for i, frame in enumerate(frames):
        codes[i] = np.frombuffer(hash_to_bytes(frame.hash), dtype=np.uint8)
        qualities[i] = max(0, min(255, int(frame.quality)))
    return codes, qualities


def _validated_arrays(codes: object, qualities: object) -> tuple[np.ndarray, np.ndarray]:
    """Checks bulk input of :meth:`Matcher.add_arrays` and normalizes it to ``uint8`` arrays."""
    codes_in = np.asarray(codes)
    if codes_in.ndim != 2 or codes_in.shape[1] != HASH_BYTES:
        raise ValueError(f"codes must have shape (n, {HASH_BYTES}), not {codes_in.shape}")
    if codes_in.dtype != np.uint8:
        if codes_in.dtype.kind not in "iub":
            raise ValueError(f"codes must be an integer array, not {codes_in.dtype}")
        if codes_in.size and (codes_in.min() < 0 or codes_in.max() > 255):
            raise ValueError("codes must be in 0..255 (lossless conversion to uint8)")
    quality_in = np.asarray(qualities)
    if quality_in.shape != (len(codes_in),):
        raise ValueError(f"qualities must have shape ({len(codes_in)},), not {quality_in.shape}")
    if quality_in.dtype.kind not in "iubf":
        raise ValueError(f"qualities must be numeric, not {quality_in.dtype}")
    return (
        np.ascontiguousarray(codes_in, dtype=np.uint8),
        np.clip(quality_in, 0, 255).astype(np.uint8),
    )


def _pair(a: int, b: int) -> tuple[int, int]:
    return (a, b) if a <= b else (b, a)


#: The candidate search samples at least every ``SAMPLE_STRIDE``-th frame of the new video ...
SAMPLE_STRIDE = 4
#: ... but never more than ``SAMPLE_MAX`` frames (an explicit larger ``sample_size`` still wins).
#: Up to 4096 usable frames (about 68 min at 1 hash/s) every 4th frame is queried; above that the
#: sample stays at 1024. An excerpt is found if it covers about ``candidate_min_hits * n / 1024``
#: frames, i.e. about 56 s of a 2 h video (design doc 5.4).
SAMPLE_MAX = 1024


def sample_indices(n: int, sample_size: int) -> np.ndarray:
    """Indices of the candidate sample for ``n`` usable frames; sorted and unique.

    Size: ``max(sample_size, min(ceil(n / SAMPLE_STRIDE), SAMPLE_MAX))``, at most ``n``.
    """
    k = max(sample_size, min(-(-n // SAMPLE_STRIDE), SAMPLE_MAX))
    return _even_sample(n, k)


def _even_sample(n: int, k: int) -> np.ndarray:
    """Bis zu ``k`` gleichmäßig verteilte Indizes aus ``range(n)``."""
    if n <= k:
        return np.arange(n)
    return np.unique(np.linspace(0, n - 1, k).round().astype(np.int64))


def _coverage(query: np.ndarray, target: np.ndarray, tolerance: int) -> int:
    """Anzahl Frames aus ``query``, zu denen ``target`` einen Frame mit Distanz <= tolerance hat."""
    if len(query) == 0 or len(target) == 0:
        return 0
    flat = faiss.IndexBinaryFlat(HASH_BITS)
    flat.add(target)
    # FAISS-Bereichssuche liefert Distanzen strikt kleiner als der Radius.
    lims, _, _ = flat.range_search(query, tolerance + 1)
    return int(np.count_nonzero(np.diff(lims.astype(np.int64))))


class _GrowableArray:
    """Eindimensionales numpy-Array mit amortisiert konstantem Anhängen."""

    def __init__(self, dtype: type, data: np.ndarray | None = None) -> None:
        self._data = np.empty(1024, dtype=dtype) if data is None else data.astype(dtype)
        self._size = 0 if data is None else len(data)
        if data is not None and len(self._data) == 0:
            self._data = np.empty(1024, dtype=dtype)

    def extend(self, values: np.ndarray) -> None:
        needed = self._size + len(values)
        if needed > len(self._data):
            grown = np.empty(max(needed, 2 * len(self._data)), dtype=self._data.dtype)
            grown[: self._size] = self._data[: self._size]
            self._data = grown
        self._data[self._size : needed] = values
        self._size = needed

    @property
    def view(self) -> np.ndarray:
        return self._data[: self._size]

    def __len__(self) -> int:
        return self._size


class Matcher:
    """Hält den Frame-Hash-Index aller Bestandsvideos und beantwortet Duplikat-Abfragen."""

    def __init__(
        self,
        index: IndexSpec | None = None,
        compact_ratio: float = 0.25,
        *,
        nhash: int | None = None,
        bits_per_hash: int | None = None,
    ):
        """``nhash``/``bits_per_hash`` are deprecated; they select ``multihash`` like before."""
        if index is None:
            index = (
                IndexSpec("multihash", nhash=nhash or 16, bits_per_hash=bits_per_hash or 16)
                if nhash is not None or bits_per_hash is not None
                else IndexSpec.default()
            )
        elif nhash is not None or bits_per_hash is not None:
            raise ValueError("pass either index or nhash/bits_per_hash, not both")
        self.spec = index
        self.compact_ratio = compact_ratio
        self._index: CandidateIndex = index_mod.build(index)
        # ID-Array: Index-Eintrag (fortlaufend) -> Video-ID, -1 = Tombstone.
        self._labels = _GrowableArray(np.int64)
        self._qualities = _GrowableArray(np.uint8)
        # Video-ID -> (erster Index-Eintrag, Anzahl Frames, SHA-256)
        self._videos: dict[int, tuple[int, int, str]] = {}
        self._sha256: dict[str, set[int]] = {}
        self._exceptions: set[tuple[int, int]] = set()
        self._dead = 0
        #: Zählt jede Änderung; für die Prüfung, ob ein Snapshot veraltet ist.
        self.revision = 0

    # ------------------------------------------------------------------ Zustand

    def __len__(self) -> int:
        """Anzahl der Videos im Index."""
        return len(self._videos)

    def __contains__(self, video_id: object) -> bool:
        return video_id in self._videos

    def video_ids(self) -> list[int]:
        """Internal IDs of all indexed videos."""
        return list(self._videos)

    @property
    def total_frames(self) -> int:
        """Einträge im FAISS-Index einschließlich Tombstones."""
        return self._index.ntotal

    @property
    def tombstone_ratio(self) -> float:
        total = self.total_frames
        return self._dead / total if total else 0.0

    # ------------------------------------------------------------------ Änderungen

    def add(self, video_id: int, frames: Iterable[FrameHashLike], sha256: str) -> bool:
        """Nimmt ein Video in den Index auf.

        Idempotent: Ist das Video mit gleichem SHA-256 und gleicher Frame-Anzahl bereits
        enthalten, passiert nichts (Rückgabe ``False``). Andernfalls wird ein vorhandener Eintrag
        ersetzt. Delegiert an :meth:`add_arrays`.
        """
        codes, qualities = _frames_to_arrays(frames)
        return self.add_arrays(video_id, codes, qualities, sha256)

    def add_arrays(
        self, video_id: int, codes: np.ndarray, qualities: np.ndarray, sha256: str
    ) -> bool:
        """Bulk path of :meth:`add` for ready-made arrays (rebuild, benchmark); same semantics.

        ``codes`` is ``uint8[n, 32]`` (other integer dtypes only if all values are in 0..255),
        ``qualities`` is ``[n]`` and is clamped to 0..255. ``n == 0`` is allowed. Invalid shapes
        or dtypes raise ``ValueError``. The data is copied; later changes to the caller's arrays
        do not affect the index.
        """
        codes, qualities = _validated_arrays(codes, qualities)
        sha256 = sha256.lower()
        existing = self._videos.get(video_id)
        if existing is not None:
            if existing[1] == len(codes) and existing[2] == sha256:
                return False
            self.remove(video_id)
        start = self.total_frames
        if len(codes):
            self._index.add(codes)
            self._labels.extend(np.full(len(codes), video_id, dtype=np.int64))
            self._qualities.extend(qualities)
        self._videos[video_id] = (start, len(codes), sha256)
        self._sha256.setdefault(sha256, set()).add(video_id)
        self.revision += 1
        return True

    def remove(self, video_id: int) -> bool:
        """Entfernt ein Video (z. B. ein ersetztes Video, Design-Doc 5.8). Idempotent."""
        entry = self._videos.pop(video_id, None)
        if entry is None:
            return False
        start, count, sha256 = entry
        self._labels.view[start : start + count] = -1
        self._dead += count
        ids = self._sha256.get(sha256)
        if ids is not None:
            ids.discard(video_id)
            if not ids:
                del self._sha256[sha256]
        self.revision += 1
        if self.tombstone_ratio > self.compact_ratio:
            self.compact()
        return True

    def compact(self) -> None:
        """Baut den FAISS-Index ohne Tombstones neu auf. Abfrageergebnisse bleiben gleich."""
        if self._dead == 0:
            return
        old = self._index
        labels = self._labels.view
        qualities = self._qualities.view
        index = index_mod.build(self.spec)
        new_labels = _GrowableArray(np.int64)
        new_qualities = _GrowableArray(np.uint8)
        videos: dict[int, tuple[int, int, str]] = {}
        for video_id, (start, count, sha256) in sorted(self._videos.items(), key=lambda v: v[1]):
            new_start = index.ntotal
            if count:
                index.add(old.codes(start, count))
                new_labels.extend(labels[start : start + count])
                new_qualities.extend(qualities[start : start + count])
            videos[video_id] = (new_start, count, sha256)
        self._index = index
        self._labels = new_labels
        self._qualities = new_qualities
        self._videos = videos
        self._dead = 0
        self.revision += 1

    def add_exception(self, video_a: int, video_b: int) -> None:
        """Markiert ein Paar als „Kein Duplikat“; es wird nicht mehr gemeldet (Design-Doc 5.8)."""
        pair = _pair(video_a, video_b)
        if pair not in self._exceptions:
            self._exceptions.add(pair)
            self.revision += 1

    def remove_exception(self, video_a: int, video_b: int) -> None:
        pair = _pair(video_a, video_b)
        if pair in self._exceptions:
            self._exceptions.discard(pair)
            self.revision += 1

    def is_exception(self, video_a: int, video_b: int) -> bool:
        return _pair(video_a, video_b) in self._exceptions

    # ------------------------------------------------------------------ Abfrage

    def query(
        self,
        frames: Iterable[FrameHashLike],
        sha256: str,
        thresholds: Thresholds,
        video_id: int | None = None,
    ) -> list[Match]:
        """Sucht Duplikate eines Videos im Index, ohne es aufzunehmen.

        ``video_id`` ist die ID des abgefragten Videos; sie wird nicht als Treffer gemeldet und
        für die Ausnahmeliste gebraucht. Ergebnis sortiert nach Übereinstimmung (absteigend).

        Hinweis: Ist das neue Video deutlich länger als ein enthaltenes Bestandsvideo, treffen
        nur wenige Stichproben-Frames dessen Bereich. Die Stichprobe wächst mit der Länge
        (:func:`sample_indices`); fällt die Trefferzahl dennoch unter ``candidate_min_hits``,
        wird der Ausschnitt in dieser Richtung nicht gefunden (Design-Doc 5.4, Stichprobe).
        """
        codes, qualities = _frames_to_arrays(frames)
        query_codes = codes[qualities >= thresholds.quality_tolerance]
        return self._query_codes(query_codes, sha256, thresholds, video_id)

    def query_indexed(self, video_id: int, thresholds: Thresholds) -> list[Match] | None:
        """Recomputes the candidates of an already indexed video; read-only ("recheck").

        The frames come from the index itself, so the result equals :meth:`query` with the
        stored frames and the same thresholds. The video does not match itself and the exception
        list applies. Returns ``None`` if the video is not indexed. Does not change the index
        or :attr:`revision`.
        """
        entry = self._videos.get(video_id)
        if entry is None:
            return None
        query_codes = self._target_codes(video_id, thresholds.quality_tolerance)
        return self._query_codes(query_codes, entry[2], thresholds, video_id)

    def _query_codes(
        self,
        query_codes: np.ndarray,
        sha256: str,
        thresholds: Thresholds,
        video_id: int | None,
    ) -> list[Match]:
        """Core of :meth:`query`; ``query_codes`` are already filtered by quality."""
        allowed = self._allowed(video_id)

        exact = sorted(i for i in self._sha256.get(sha256.lower(), ()) if allowed(i))
        if exact:
            return [Match(i, "exact", 100.0, 100.0, 0) for i in exact]

        if len(query_codes) == 0 or self.total_frames == 0:
            return []

        sample = query_codes[sample_indices(len(query_codes), thresholds.sample_size)]
        hits = self._candidate_hits(sample, thresholds.distance_tolerance)
        # Sehr kurze Videos haben weniger Stichproben-Frames als candidate_min_hits.
        needed = min(thresholds.candidate_min_hits, len(sample))

        matches: list[Match] = []
        for candidate, count in hits.items():
            if count < needed or not allowed(candidate):
                continue
            target_codes = self._target_codes(candidate, thresholds.quality_tolerance)
            if len(target_codes) == 0:
                continue
            tol = thresholds.distance_tolerance
            query_pct = 100.0 * _coverage(query_codes, target_codes, tol) / len(query_codes)
            target_pct = 100.0 * _coverage(target_codes, query_codes, tol) / len(target_codes)
            match_type = self._classify(query_pct, target_pct, thresholds)
            if match_type is not None:
                matches.append(Match(candidate, match_type, query_pct, target_pct, count))
        matches.sort(key=lambda m: (-max(m.query_match_pct, m.target_match_pct), m.existing_id))
        return matches

    def query_and_add(
        self,
        video_id: int,
        frames: Sequence[FrameHashLike],
        sha256: str,
        thresholds: Thresholds,
    ) -> list[Match]:
        """Prüft ein Video und nimmt es danach in den Index auf (sequenzieller Matcher-Schritt)."""
        matches = self.query(frames, sha256, thresholds, video_id=video_id)
        self.add(video_id, frames, sha256)
        return matches

    def _allowed(self, video_id: int | None) -> Callable[[int], bool]:
        def allowed(other: int) -> bool:
            if video_id is None:
                return True
            return other != video_id and _pair(video_id, other) not in self._exceptions

        return allowed

    def _candidate_hits(self, sample: np.ndarray, tolerance: int) -> dict[int, int]:
        """Pro Bestandsvideo: Anzahl Stichproben-Frames mit mindestens einem Treffer."""
        lims, ids = self._index.range_search(sample, tolerance + 1)
        lims = lims.astype(np.int64)
        labels = self._labels.view
        hits: dict[int, int] = {}
        for i in range(len(sample)):
            found = labels[ids[lims[i] : lims[i + 1]]]
            for video in np.unique(found[found >= 0]).tolist():
                hits[video] = hits.get(video, 0) + 1
        return hits

    def _target_codes(self, video_id: int, quality_tolerance: int) -> np.ndarray:
        start, count, _ = self._videos[video_id]
        if count == 0:
            return np.empty((0, HASH_BYTES), dtype=np.uint8)
        codes = self._index.codes(start, count)
        keep = self._qualities.view[start : start + count] >= quality_tolerance
        return np.ascontiguousarray(codes[keep])

    @staticmethod
    def _classify(query_pct: float, target_pct: float, t: Thresholds) -> MatchType | None:
        if query_pct >= t.match_percent_duplicate and target_pct >= t.match_percent_duplicate:
            return "perceptual"
        if query_pct >= t.match_percent_partial or target_pct >= t.match_percent_partial:
            return "partial"
        return None

    # ------------------------------------------------------------------ Snapshot

    def save_snapshot(self, path: str | os.PathLike[str]) -> None:
        """Writes the snapshot (v2) as a directory with ``meta.json`` and one ``.npy`` per array.

        The directory is written next to ``path`` under a temporary name and then moved into
        place, so a crash never leaves a half-written snapshot at ``path``. The codes are written
        in blocks, so saving needs no second full copy of them in RAM.
        """
        path = Path(path)
        meta = {
            "version": SNAPSHOT_VERSION,
            "revision": self.revision,
            "index": self.spec.to_dict(),
            "compact_ratio": self.compact_ratio,
            "dead": self._dead,
            "videos": [[v, s, c, h] for v, (s, c, h) in self._videos.items()],
            "exceptions": sorted([a, b] for a, b in self._exceptions),
        }
        path.parent.mkdir(parents=True, exist_ok=True)
        tmp = Path(tempfile.mkdtemp(prefix=path.name + ".", suffix=".tmp", dir=path.parent))
        try:
            total = self.total_frames
            if total:
                out = np.lib.format.open_memmap(
                    tmp / "codes.npy", mode="w+", dtype=np.uint8, shape=(total, HASH_BYTES)
                )
                for start in range(0, total, LOAD_BLOCK):
                    count = min(LOAD_BLOCK, total - start)
                    out[start : start + count] = self._index.codes(start, count)
                out.flush()
                del out
            else:
                np.save(tmp / "codes.npy", np.empty((0, HASH_BYTES), dtype=np.uint8))
            np.save(tmp / "labels.npy", self._labels.view)
            np.save(tmp / "qualities.npy", self._qualities.view)
            (tmp / "meta.json").write_text(json.dumps(meta))
            for part in tmp.iterdir():
                fd = os.open(part, os.O_RDONLY)
                try:
                    os.fsync(fd)
                finally:
                    os.close(fd)
            old = path.with_name(path.name + ".old")
            shutil.rmtree(old, ignore_errors=True)
            if path.exists():
                path.rename(old)
            tmp.rename(path)
            shutil.rmtree(old, ignore_errors=True)
        except BaseException:
            shutil.rmtree(tmp, ignore_errors=True)
            raise

    @classmethod
    def load_snapshot(
        cls, path: str | os.PathLike[str], expected: IndexSpec | None = None
    ) -> Matcher:
        """Loads a snapshot directory. :class:`SnapshotError` if missing, corrupt or outdated.

        With ``expected``, a snapshot of another index type or parameters is also rejected
        (the caller then rebuilds from ``catalog.db``). Every read or build error is translated
        into :class:`SnapshotError` on purpose, so the caller can rebuild reliably.

        ``codes.npy`` is read and added to the new index in blocks of :data:`LOAD_BLOCK` frames,
        so there is never a second full copy of the codes in RAM. (Blocks are read, not
        memory-mapped, because mapped pages would count towards the RSS peak.)
        """
        path = Path(path)
        try:
            meta = json.loads((path / "meta.json").read_text("utf-8"))
            if not isinstance(meta, dict) or meta.get("version") != SNAPSHOT_VERSION:
                version = meta.get("version") if isinstance(meta, dict) else None
                raise SnapshotError(f"Snapshot-Version {version} statt {SNAPSHOT_VERSION}")
            spec = IndexSpec.from_dict(meta["index"])
            if expected is not None and spec != expected:
                raise SnapshotError(f"Snapshot index {spec} differs from configured {expected}")
            labels = np.load(path / "labels.npy", allow_pickle=False)
            qualities = np.load(path / "qualities.npy", allow_pickle=False)
            return cls._from_snapshot(meta, spec, path / "codes.npy", labels, qualities)
        except SnapshotError:
            raise
        except Exception as exc:  # bewusst breit: jeder Defekt führt zum Neuaufbau
            raise SnapshotError(f"Snapshot {path} nicht lesbar: {exc!r}") from exc

    @classmethod
    def _from_snapshot(
        cls,
        meta: dict,
        spec: IndexSpec,
        codes_path: Path,
        labels: np.ndarray,
        qualities: np.ndarray,
    ) -> Matcher:
        matcher = cls(spec, float(meta["compact_ratio"]))
        with codes_path.open("rb") as fh:
            version = np.lib.format.read_magic(fh)
            if version == (1, 0):
                shape, fortran, dtype = np.lib.format.read_array_header_1_0(fh)
            else:
                shape, fortran, dtype = np.lib.format.read_array_header_2_0(fh)
            if dtype != np.uint8 or fortran or len(shape) != 2 or shape[1] != HASH_BYTES:
                raise SnapshotError("Snapshot inkonsistent: codes haben falsche Form")
            total = shape[0]
            if total != len(labels) or len(labels) != len(qualities):
                raise SnapshotError(
                    "Snapshot inkonsistent: Codes und ID-Array passen nicht zusammen"
                )
            reserve = getattr(matcher._index, "reserve", None)
            if reserve is not None:
                reserve(total)
            for start in range(0, total, LOAD_BLOCK):
                count = min(LOAD_BLOCK, total - start)
                block = np.fromfile(fh, dtype=np.uint8, count=count * HASH_BYTES)
                if block.size != count * HASH_BYTES:
                    raise SnapshotError("Snapshot inkonsistent: codes.npy ist abgeschnitten")
                matcher._index.add(block.reshape(count, HASH_BYTES))
        matcher._labels = _GrowableArray(np.int64, labels)
        matcher._qualities = _GrowableArray(np.uint8, qualities)
        matcher._videos = {int(v): (int(s), int(c), str(h)) for v, s, c, h in meta["videos"]}
        for video_id, (_, _, sha256) in matcher._videos.items():
            matcher._sha256.setdefault(sha256, set()).add(video_id)
        matcher._exceptions = {_pair(int(a), int(b)) for a, b in meta["exceptions"]}
        matcher._dead = int(meta["dead"])
        matcher.revision = int(meta["revision"])
        return matcher
