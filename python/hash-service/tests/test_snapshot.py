"""Snapshot roundtrip with id map; corrupt or inconsistent snapshots are rejected."""

from __future__ import annotations

from pathlib import Path

import numpy as np

from hash_service import snapshot
from hash_service.idmap import IdMap
from hash_service.index import IndexSpec
from hash_service.matcher import Matcher, Thresholds
from hash_service.types import FrameHash

A = "01JD7W3K5Q8Z9X2M4N6P8R0T1V"
B = "01J9QH2B4C6D8E0F1G3H5J7K9M"
T = Thresholds()


def frames(seed: int, n: int = 60) -> list[FrameHash]:
    codes = np.random.default_rng(seed).integers(0, 256, size=(n, 32), dtype=np.uint8)
    return [FrameHash(i, float(i), 90, c.tobytes()) for i, c in enumerate(codes)]


def build() -> tuple[Matcher, IdMap]:
    m, ids = Matcher(), IdMap()
    m.add(ids.intern(A), frames(1), "a" * 64)
    m.add(ids.intern(B), frames(2), "b" * 64)
    m.add_exception(ids.intern(A), ids.intern(B))
    return m, ids


def test_roundtrip_keeps_queries_and_ids(tmp_path: Path) -> None:
    m, ids = build()
    snapshot.save(tmp_path, m, ids)
    loaded = snapshot.load(tmp_path)
    assert loaded is not None
    m2, ids2 = loaded
    assert ids2.get(A) == ids.get(A) and ids2.ulid(ids.get(B)) == B  # type: ignore[arg-type]
    assert len(m2) == 2 and m2.is_exception(ids.get(A), ids.get(B))  # type: ignore[arg-type]
    probe = frames(1)
    before = m.query(probe, "c" * 64, T)
    after = m2.query(probe, "c" * 64, T)
    assert before == after and [x.existing_id for x in after] == [ids.get(A)]
    # new IDs continue after the restored ones
    assert ids2.intern("01JD80A2B4C6D8E0F1G3H5J7K9") == max(ids.get(A), ids.get(B)) + 1  # type: ignore[type-var]


def test_no_part_files_left(tmp_path: Path) -> None:
    m, ids = build()
    snapshot.save(tmp_path, m, ids)
    snapshot.save(tmp_path, m, ids)
    assert sorted(p.name for p in tmp_path.iterdir()) == ["idmap.json", "matcher"]


def test_missing_returns_none(tmp_path: Path) -> None:
    assert snapshot.load(tmp_path) is None
    m, ids = build()
    snapshot.save(tmp_path, m, ids)
    (tmp_path / "idmap.json").unlink()
    assert snapshot.load(tmp_path) is None


def test_corrupt_files_return_none(tmp_path: Path) -> None:
    m, ids = build()
    snapshot.save(tmp_path, m, ids)
    (tmp_path / "matcher" / "codes.npy").write_bytes(b"garbage")
    assert snapshot.load(tmp_path) is None
    snapshot.save(tmp_path, m, ids)
    (tmp_path / "idmap.json").write_text("{not json")
    assert snapshot.load(tmp_path) is None


def test_revision_mismatch_returns_none(tmp_path: Path) -> None:
    m, ids = build()
    snapshot.save(tmp_path, m, ids)
    m.add(ids.intern("01JD80A2B4C6D8E0F1G3H5J7K9"), frames(3), "c" * 64)
    # id map of the newer revision with the older index = crash between the two renames
    other = tmp_path / "other"
    snapshot.save(other, m, ids)
    (tmp_path / "idmap.json").write_bytes((other / "idmap.json").read_bytes())
    assert snapshot.load(tmp_path) is None


def test_idmap_missing_indexed_video_returns_none(tmp_path: Path) -> None:
    m, ids = build()
    snapshot.save(tmp_path, m, IdMap())
    assert snapshot.load(tmp_path) is None


def test_v1_snapshot_file_is_outdated_and_removed_on_save(tmp_path: Path) -> None:
    m, ids = build()
    (tmp_path / "matcher.snapshot").write_bytes(b"PK v1 npz")
    (tmp_path / "idmap.json").write_text("{}")
    assert snapshot.load(tmp_path) is None  # no matcher/ directory: rebuild
    snapshot.save(tmp_path, m, ids)
    assert not (tmp_path / "matcher.snapshot").exists()
    assert snapshot.load(tmp_path) is not None


def test_index_spec_mismatch_returns_none(tmp_path: Path) -> None:
    m, ids = build()
    snapshot.save(tmp_path, m, ids)
    assert snapshot.load(tmp_path, IndexSpec.default()) is not None
    assert snapshot.load(tmp_path, IndexSpec.parse("hash:20")) is None
    assert snapshot.load(tmp_path, IndexSpec.parse("multihash:8x24")) is None


def test_hash_index_snapshot_roundtrip(tmp_path: Path) -> None:
    spec = IndexSpec.parse("hash:20")
    m, ids = Matcher(spec), IdMap()
    m.add(ids.intern(A), frames(1), "a" * 64)
    snapshot.save(tmp_path, m, ids)
    loaded = snapshot.load(tmp_path, spec)
    assert loaded is not None
    assert loaded[0].spec == spec
    assert loaded[0].query(frames(1), "b" * 64, T)[0].existing_id == ids.get(A)
