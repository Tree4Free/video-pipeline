"""Test set: manifest of sources, hard negatives and variants, plus the ground truth."""

from __future__ import annotations

import hashlib
import json
import logging
from collections.abc import Iterable
from dataclasses import asdict, dataclass
from pathlib import Path

from .variants import Variant, VariantError, make_variant

log = logging.getLogger(__name__)

VIDEO_SUFFIXES = {".mp4", ".mkv", ".mov", ".avi", ".webm", ".m4v", ".wmv", ".flv", ".ts"}


class DatasetError(RuntimeError):
    pass


@dataclass(frozen=True, slots=True)
class Entry:
    id: str
    path: str
    source_id: str
    """Own id for sources and hard negatives; the original's id for variants."""
    variant: str | None
    """``None`` for sources and hard negatives."""
    sha256: str
    expected: str | None = None
    """Expected match type of a variant against its source (perceptual/partial/none)."""


@dataclass(slots=True)
class Manifest:
    sources: list[Entry]
    negatives: list[Entry]
    variants: list[Entry]

    @property
    def indexed(self) -> list[Entry]:
        """Entries that make up the matcher index: sources and hard negatives."""
        return [*self.sources, *self.negatives]

    @property
    def all_entries(self) -> list[Entry]:
        return [*self.sources, *self.negatives, *self.variants]

    def truth(self) -> dict[tuple[str, str], str]:
        """Positive pairs (variant id, source id) -> expected match type.

        Everything else is negative: variants of other sources, hard negatives and variants
        with expectation ``none`` (e.g. mirrored).
        """
        return {
            (v.id, v.source_id): v.expected
            for v in self.variants
            if v.expected in ("perceptual", "partial")
        }

    def to_json(self) -> str:
        return json.dumps(
            {
                k: [asdict(e) for e in getattr(self, k)]
                for k in ("sources", "negatives", "variants")
            },
            indent=2,
        )

    @classmethod
    def from_json(cls, text: str) -> Manifest:
        try:
            data = json.loads(text)
            return cls(
                *([Entry(**e) for e in data[k]] for k in ("sources", "negatives", "variants"))
            )
        except (ValueError, KeyError, TypeError) as err:
            raise DatasetError(f"invalid manifest: {err}") from err

    def save(self, path: Path) -> None:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(self.to_json(), encoding="utf-8")

    @classmethod
    def load(cls, path: Path) -> Manifest:
        try:
            return cls.from_json(path.read_text(encoding="utf-8"))
        except OSError as err:
            raise DatasetError(f"cannot read manifest {path}: {err}") from err


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def list_videos(directory: Path) -> list[Path]:
    if not directory.is_dir():
        raise DatasetError(f"not a directory: {directory}")
    return sorted(p for p in directory.rglob("*") if p.suffix.lower() in VIDEO_SUFFIXES)


def _entries(paths: Iterable[Path], seen: set[str]) -> list[Entry]:
    result = []
    for path in paths:
        if path.stem in seen:
            raise DatasetError(f"duplicate file name (stem) {path.stem!r}; names must be unique")
        seen.add(path.stem)
        result.append(Entry(path.stem, str(path.resolve()), path.stem, None, sha256_file(path)))
    return result


def generate(
    sources_dir: Path,
    out_dir: Path,
    variants: Iterable[Variant],
    negatives_dir: Path | None = None,
) -> Manifest:
    """Creates the variants of all sources in ``out_dir/variants`` and returns the manifest.

    Variants that ffmpeg cannot produce are skipped with a warning. Hard negatives count as
    sources of their own (they are indexed, but no variants are made from them).
    """
    variants = list(variants)
    seen: set[str] = set()
    sources = _entries(list_videos(sources_dir), seen)
    if not sources:
        raise DatasetError(f"no videos in {sources_dir}")
    negatives = _entries(list_videos(negatives_dir), seen) if negatives_dir else []
    made: list[Entry] = []
    for src in sources:
        for variant in variants:
            dst = out_dir / "variants" / f"{src.id}__{variant.name}.mp4"
            try:
                make_variant(Path(src.path), dst, variant)
            except VariantError as err:
                log.warning("skipping variant: %s", err)
                continue
            made.append(
                Entry(dst.stem, str(dst.resolve()), src.id, variant.name, sha256_file(dst),
                      variant.expected)
            )  # fmt: skip
    manifest = Manifest(sources, negatives, made)
    manifest.save(out_dir / "manifest.json")
    return manifest
