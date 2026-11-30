"""Tests für den Matcher-Kern mit synthetischen PDQ-Hashes (ohne FFmpeg)."""

from __future__ import annotations

import json
from dataclasses import dataclass
from pathlib import Path

import numpy as np
import pytest

from hash_service.index import IndexSpec
from hash_service.matcher import (
    HASH_BYTES,
    SNAPSHOT_VERSION,
    Match,
    Matcher,
    MatcherError,
    SnapshotError,
    Thresholds,
    hash_to_bytes,
    sample_indices,
)

# TODO(#21): durch hash_service.types.FrameHash ersetzen, sobald gemergt.
# Gleiche Felder wie dort: (frame_number, timestamp_s, quality, hash).


@dataclass(frozen=True)
class FrameHash:
    frame_number: int
    timestamp_s: float
    quality: int
    hash: bytes


T = Thresholds()


@pytest.fixture(autouse=True, params=["multihash:16x16", "hash:20"])
def _index_spec(request: pytest.FixtureRequest, monkeypatch: pytest.MonkeyPatch) -> IndexSpec:
    """Runs every test of this module once per index type (`Matcher()` uses the default spec)."""
    spec = IndexSpec.parse(request.param)
    monkeypatch.setattr(IndexSpec, "default", classmethod(lambda cls: spec))
    return spec


def random_video(rng: np.random.Generator, n: int, quality: int = 100) -> list[FrameHash]:
    codes = rng.integers(0, 256, size=(n, HASH_BYTES), dtype=np.uint8)
    return [FrameHash(i, float(i), quality, codes[i].tobytes()) for i in range(n)]


def flip_bits(rng: np.random.Generator, frame: FrameHash, bits: int) -> FrameHash:
    """Simuliert Re-Encoding: genau ``bits`` zufällige Bits kippen."""
    arr = np.unpackbits(np.frombuffer(frame.hash, dtype=np.uint8))
    positions = rng.choice(arr.size, size=bits, replace=False)
    arr[positions] ^= 1
    return FrameHash(
        frame.frame_number, frame.timestamp_s, frame.quality, np.packbits(arr).tobytes()
    )


def reencode(rng: np.random.Generator, frames: list[FrameHash], bits: int = 8) -> list[FrameHash]:
    return [flip_bits(rng, f, bits) for f in frames]


def sha(n: int) -> str:
    return f"{n:064x}"


@pytest.fixture
def rng() -> np.random.Generator:
    return np.random.default_rng(1234)


def test_identical_video_reencoded_is_perceptual(rng: np.random.Generator) -> None:
    matcher = Matcher()
    original = random_video(rng, 300)
    matcher.add(1, original, sha(1))
    matcher.add(2, random_video(rng, 300), sha(2))

    matches = matcher.query(reencode(rng, original), sha(99), T, video_id=3)

    assert len(matches) == 1
    match = matches[0]
    assert (match.existing_id, match.match_type) == (1, "perceptual")
    assert match.query_match_pct == pytest.approx(100.0)
    assert match.target_match_pct == pytest.approx(100.0)
    assert match.candidate_hits >= T.candidate_min_hits


def test_same_sha256_is_exact(rng: np.random.Generator) -> None:
    matcher = Matcher()
    frames = random_video(rng, 50)
    matcher.add(1, frames, sha(1))

    assert matcher.query(frames, sha(1).upper(), T, video_id=2) == [
        Match(1, "exact", 100.0, 100.0, 0)
    ]


def test_clip_of_existing_video_is_partial(rng: np.random.Generator) -> None:
    matcher = Matcher()
    full = random_video(rng, 600)
    matcher.add(1, full, sha(1))

    clip = reencode(rng, full[200:290])
    matches = matcher.query(clip, sha(2), T, video_id=2)

    assert len(matches) == 1
    match = matches[0]
    assert (match.existing_id, match.match_type) == (1, "partial")
    assert match.query_match_pct == pytest.approx(100.0)
    assert match.target_match_pct == pytest.approx(15.0)


def test_existing_clip_inside_new_video_is_partial(rng: np.random.Generator) -> None:
    matcher = Matcher()
    full = random_video(rng, 200)
    matcher.add(1, full[50:150], sha(1))

    matches = matcher.query(reencode(rng, full), sha(2), T, video_id=2)

    assert [(m.existing_id, m.match_type) for m in matches] == [(1, "partial")]
    assert matches[0].query_match_pct == pytest.approx(50.0)
    assert matches[0].target_match_pct == pytest.approx(100.0)


def test_short_existing_video_in_long_new_video_is_partial(rng: np.random.Generator) -> None:
    matcher = Matcher()
    short = random_video(rng, 300)
    matcher.add(1, short, sha(1))
    for video_id in range(2, 6):
        matcher.add(video_id, random_video(rng, 300), sha(video_id))

    # 300 of 3600 frames (8.3 %): the old fixed sample of 64 gave only about 5 hits (< 8).
    new = random_video(rng, 1500) + reencode(rng, short) + random_video(rng, 1800)
    matches = matcher.query(new, sha(99), T, video_id=99)

    assert [(m.existing_id, m.match_type) for m in matches] == [(1, "partial")]
    assert matches[0].target_match_pct == pytest.approx(100.0)
    assert matches[0].query_match_pct == pytest.approx(300 / 3600 * 100)


def test_long_unrelated_video_finds_nothing(rng: np.random.Generator) -> None:
    matcher = Matcher()
    for video_id in range(1, 11):
        matcher.add(video_id, random_video(rng, 300), sha(video_id))

    assert matcher.query(random_video(rng, 3600), sha(99), T, video_id=99) == []


def test_sample_indices() -> None:
    assert sample_indices(0, 64).tolist() == []
    assert sample_indices(50, 64).tolist() == list(range(50))
    assert len(sample_indices(200, 64)) == 64  # ceil(200 / 4) = 50 < sample_size
    assert len(sample_indices(1000, 64)) == 250
    assert len(sample_indices(100_000, 64)) == 1024
    assert len(sample_indices(100_000, 2000)) == 2000  # explicit larger sample_size wins
    for n, k in [(1000, 64), (100_000, 64), (7, 3), (5000, 64)]:
        idx = sample_indices(n, k)
        assert idx.tolist() == sorted(set(idx.tolist()))
        assert idx.min() >= 0 and idx.max() < n


def test_unrelated_videos_do_not_match(rng: np.random.Generator) -> None:
    matcher = Matcher()
    for video_id in range(1, 21):
        matcher.add(video_id, random_video(rng, 120), sha(video_id))

    assert matcher.query(random_video(rng, 120), sha(99), T, video_id=99) == []


def test_low_quality_frames_are_ignored(rng: np.random.Generator) -> None:
    black = random_video(rng, 1, quality=0)[0]
    blacks = [black] * 40
    matcher = Matcher()
    matcher.add(1, blacks + random_video(rng, 60), sha(1))

    # Gleiche Schwarzbilder, sonst unabhängiger Inhalt → kein Treffer.
    assert matcher.query(blacks + random_video(rng, 60), sha(2), T, video_id=2) == []
    # Nur Schwarzbilder → nichts abzufragen.
    assert matcher.query(blacks, sha(3), T, video_id=3) == []


def test_exception_pair_is_not_reported(rng: np.random.Generator) -> None:
    matcher = Matcher()
    frames = random_video(rng, 100)
    matcher.add(1, frames, sha(1))
    copy = reencode(rng, frames)

    matcher.add_exception(2, 1)
    assert matcher.is_exception(1, 2)
    assert matcher.query(copy, sha(2), T, video_id=2) == []
    assert matcher.query(frames, sha(1), T, video_id=2) == []  # auch nicht als exact
    # Andere Videos sind von der Ausnahme nicht betroffen.
    assert [m.existing_id for m in matcher.query(copy, sha(3), T, video_id=3)] == [1]

    matcher.remove_exception(1, 2)
    assert [m.existing_id for m in matcher.query(copy, sha(2), T, video_id=2)] == [1]


def test_changed_radius_takes_effect_without_rebuild(rng: np.random.Generator) -> None:
    matcher = Matcher()
    frames = random_video(rng, 200)
    matcher.add(1, frames, sha(1))
    copy = reencode(rng, frames, bits=20)
    revision = matcher.revision

    strict = Thresholds(distance_tolerance=10)
    assert matcher.query(copy, sha(2), strict, video_id=2) == []

    loose = Thresholds(distance_tolerance=31)
    matches = matcher.query(copy, sha(2), loose, video_id=2)
    assert [(m.existing_id, m.match_type) for m in matches] == [(1, "perceptual")]
    assert matcher.revision == revision  # Index unverändert


def test_changed_percent_thresholds_take_effect(rng: np.random.Generator) -> None:
    matcher = Matcher()
    full = random_video(rng, 600)
    matcher.add(1, full, sha(1))
    clip = reencode(rng, full[200:290])

    assert matcher.query(clip, sha(2), Thresholds(match_percent_partial=101), video_id=2) == []
    dup = Thresholds(match_percent_duplicate=10)
    assert [m.match_type for m in matcher.query(clip, sha(2), dup, video_id=2)] == ["perceptual"]


def test_candidate_min_hits(rng: np.random.Generator) -> None:
    matcher = Matcher()
    full = random_video(rng, 640)
    matcher.add(1, full[:20], sha(1))
    # Jeder 4. Frame (160 von 640) trifft den 20-Frame-Ausschnitt nur 5-mal (< 8).
    query = reencode(rng, full)
    assert matcher.query(query, sha(2), T, video_id=2) == []
    relaxed = Thresholds(candidate_min_hits=2, match_percent_partial=100)
    assert [m.existing_id for m in matcher.query(query, sha(2), relaxed, video_id=2)] == [1]


def test_two_copies_added_back_to_back_are_detected(rng: np.random.Generator) -> None:
    matcher = Matcher()
    frames = random_video(rng, 150)

    assert matcher.query_and_add(1, frames, sha(1), T) == []
    second = matcher.query_and_add(2, reencode(rng, frames), sha(2), T)
    assert [(m.existing_id, m.match_type) for m in second] == [(1, "perceptual")]
    third = matcher.query_and_add(3, frames, sha(1), T)
    assert [(m.existing_id, m.match_type) for m in third] == [(1, "exact")]


def test_query_excludes_itself(rng: np.random.Generator) -> None:
    matcher = Matcher()
    frames = random_video(rng, 80)
    matcher.add(1, frames, sha(1))
    assert matcher.query(frames, sha(1), T, video_id=1) == []


def test_add_is_idempotent_and_replaces_changed_entry(rng: np.random.Generator) -> None:
    matcher = Matcher()
    frames = random_video(rng, 80)
    assert matcher.add(1, frames, sha(1)) is True
    assert matcher.add(1, frames, sha(1)) is False
    assert matcher.total_frames == 80

    other = random_video(rng, 80)
    assert matcher.add(1, other, sha(5)) is True
    assert len(matcher) == 1
    assert matcher.query(reencode(rng, frames), sha(2), T, video_id=2) == []
    assert [m.existing_id for m in matcher.query(reencode(rng, other), sha(2), T, 2)] == [1]
    assert matcher.query(frames, sha(1), T, video_id=2) == []  # alte SHA ist weg


def test_remove_uses_tombstones_and_compacts(rng: np.random.Generator) -> None:
    matcher = Matcher(compact_ratio=0.5)
    videos = {i: random_video(rng, 100) for i in range(1, 5)}
    for video_id, frames in videos.items():
        matcher.add(video_id, frames, sha(video_id))

    assert matcher.remove(2) is True
    assert matcher.remove(2) is False
    assert 2 not in matcher
    assert matcher.total_frames == 400  # Tombstone, noch nicht kompaktiert
    assert matcher.tombstone_ratio == pytest.approx(0.25)
    assert matcher.query(reencode(rng, videos[2]), sha(9), T, video_id=9) == []
    assert matcher.query(videos[2], sha(2), T, video_id=9) == []

    assert matcher.remove(3) is True  # 50 % → noch nicht über compact_ratio
    assert matcher.remove(1) is True  # 75 % → Neuaufbau
    assert matcher.total_frames == 100
    assert matcher.tombstone_ratio == 0.0
    assert [m.existing_id for m in matcher.query(reencode(rng, videos[4]), sha(9), T, 9)] == [4]

    # Erneut aufnehmen nach dem Entfernen funktioniert.
    matcher.add(2, videos[2], sha(2))
    assert [m.existing_id for m in matcher.query(reencode(rng, videos[2]), sha(9), T, 9)] == [2]


def test_compact_keeps_query_results(rng: np.random.Generator) -> None:
    matcher = Matcher(compact_ratio=1.0)
    videos = {i: random_video(rng, 60) for i in range(1, 6)}
    for video_id, frames in videos.items():
        matcher.add(video_id, frames, sha(video_id))
    matcher.remove(1)
    matcher.remove(3)
    queries = [reencode(rng, videos[i]) for i in range(1, 6)]
    before = [matcher.query(q, sha(99), T, video_id=99) for q in queries]
    matcher.compact()
    assert matcher.total_frames == 180
    assert [matcher.query(q, sha(99), T, video_id=99) for q in queries] == before


def test_snapshot_roundtrip_gives_identical_results(
    rng: np.random.Generator, tmp_path: Path
) -> None:
    matcher = Matcher(compact_ratio=0.9)
    full = random_video(rng, 400)
    videos = {
        1: full,
        2: random_video(rng, 120),
        3: random_video(rng, 120),
        4: full[100:180],
    }
    for video_id, frames in videos.items():
        matcher.add(video_id, frames, sha(video_id))
    matcher.remove(3)  # Tombstone muss den Snapshot überleben
    matcher.add_exception(4, 7)

    queries = [
        (reencode(rng, full), sha(7), 7),
        (reencode(rng, full[120:160]), sha(8), 8),
        (videos[2], sha(2), 9),
        (reencode(rng, videos[3]), sha(10), 10),
        (random_video(rng, 100), sha(11), 11),
    ]
    before = [matcher.query(f, s, T, video_id=v) for f, s, v in queries]
    assert any(before)

    path = tmp_path / "state" / "matcher"
    matcher.save_snapshot(path)
    loaded = Matcher.load_snapshot(path)

    assert [loaded.query(f, s, T, video_id=v) for f, s, v in queries] == before
    assert len(loaded) == len(matcher)
    assert loaded.total_frames == matcher.total_frames
    assert loaded.revision == matcher.revision
    assert loaded.is_exception(7, 4)
    assert list(tmp_path.joinpath("state").iterdir()) == [path]  # kein Temp-Verzeichnis übrig

    # Nach dem Laden weiter inkrementell nutzbar.
    new = random_video(rng, 90)
    loaded.add(5, new, sha(5))
    assert [m.existing_id for m in loaded.query(reencode(rng, new), sha(12), T, 12)] == [5]


def test_snapshot_of_empty_matcher(tmp_path: Path) -> None:
    path = tmp_path / "empty"
    Matcher().save_snapshot(path)
    loaded = Matcher.load_snapshot(path)
    assert len(loaded) == 0
    assert loaded.query(random_video(np.random.default_rng(0), 10), sha(1), T) == []


def test_snapshot_errors(tmp_path: Path) -> None:
    with pytest.raises(SnapshotError):
        Matcher.load_snapshot(tmp_path / "missing")

    broken = tmp_path / "broken"
    broken.write_bytes(b"not a snapshot")
    with pytest.raises(SnapshotError):
        Matcher.load_snapshot(broken)

    old = tmp_path / "old"
    Matcher().save_snapshot(old)
    _rewrite_meta(old, version=SNAPSHOT_VERSION + 1)
    with pytest.raises(SnapshotError, match="Version"):
        Matcher.load_snapshot(old)
    _rewrite_meta(old, version=1)  # v1 snapshots are outdated, too
    with pytest.raises(SnapshotError, match="Version"):
        Matcher.load_snapshot(old)


def test_snapshot_with_other_index_spec_is_rejected(tmp_path: Path, _index_spec: IndexSpec) -> None:
    path = tmp_path / "matcher"
    matcher = Matcher()
    matcher.add(1, random_video(np.random.default_rng(5), 50), sha(1))
    matcher.save_snapshot(path)
    assert Matcher.load_snapshot(path, _index_spec).spec == _index_spec
    assert Matcher.load_snapshot(path).spec == _index_spec
    other = IndexSpec.parse("hash:20" if _index_spec.kind == "multihash" else "multihash:16x16")
    with pytest.raises(SnapshotError, match="differs"):
        Matcher.load_snapshot(path, other)


def test_snapshot_overwrite_replaces_directory_atomically(tmp_path: Path) -> None:
    path = tmp_path / "state" / "matcher"
    matcher = Matcher()
    matcher.add(1, random_video(np.random.default_rng(5), 30), sha(1))
    matcher.save_snapshot(path)
    matcher.add(2, random_video(np.random.default_rng(6), 30), sha(2))
    matcher.save_snapshot(path)
    assert [p.name for p in path.parent.iterdir()] == ["matcher"]
    assert len(Matcher.load_snapshot(path)) == 2


def test_load_adds_codes_in_blocks(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, rng: np.random.Generator
) -> None:
    import hash_service.matcher as matcher_mod

    matcher = Matcher()
    videos = {i: random_video(rng, 50) for i in range(1, 5)}
    for i, frames in videos.items():
        matcher.add(i, frames, sha(i))
    matcher.save_snapshot(tmp_path / "m")
    monkeypatch.setattr(matcher_mod, "LOAD_BLOCK", 64)
    loaded = Matcher.load_snapshot(tmp_path / "m")
    assert loaded.total_frames == 200
    query = reencode(rng, videos[3])
    assert [m.existing_id for m in loaded.query(query, sha(9), T)] == [3]


def _rewrite_meta(path: Path, **changes: object) -> None:
    meta = json.loads((path / "meta.json").read_text())
    for key, value in changes.items():
        if value is None:
            meta.pop(key)
        else:
            meta[key] = value
    (path / "meta.json").write_text(json.dumps(meta))


def _filled_snapshot(path: Path) -> None:
    matcher = Matcher()
    matcher.add(1, random_video(np.random.default_rng(5), 50), sha(1))
    matcher.save_snapshot(path)


@pytest.mark.parametrize(
    "part",
    ["meta.json", "codes.npy", "labels.npy", "qualities.npy"],
)
@pytest.mark.parametrize("damage", ["truncated", "empty", "missing"])
def test_damaged_snapshot_part_raises_snapshot_error(
    tmp_path: Path, part: str, damage: str
) -> None:
    path = tmp_path / "matcher"
    _filled_snapshot(path)
    target = path / part
    if damage == "missing":
        target.unlink()
    elif damage == "empty":
        target.write_bytes(b"")
    else:
        target.write_bytes(target.read_bytes()[: target.stat().st_size // 2])
    with pytest.raises(SnapshotError):
        Matcher.load_snapshot(path)


def test_snapshot_with_inconsistent_arrays_raises_snapshot_error(tmp_path: Path) -> None:
    path = tmp_path / "matcher"
    _filled_snapshot(path)
    np.save(path / "labels.npy", np.zeros(3, dtype=np.int64))
    with pytest.raises(SnapshotError, match="inkonsistent"):
        Matcher.load_snapshot(path)


@pytest.mark.parametrize(
    "changes",
    [
        pytest.param({"videos": None}, id="missing-key"),
        pytest.param({"index": None}, id="missing-index"),
        pytest.param({"index": {"kind": "bogus"}}, id="bad-index"),
        pytest.param({"videos": 5}, id="wrong-type"),
        pytest.param({"exceptions": [[1]]}, id="bad-pair"),
    ],
)
def test_snapshot_with_bad_metadata_raises_snapshot_error(tmp_path: Path, changes) -> None:
    path = tmp_path / "matcher"
    _filled_snapshot(path)
    _rewrite_meta(path, **changes)
    with pytest.raises(SnapshotError):
        Matcher.load_snapshot(path)


def test_hash_formats() -> None:
    raw = bytes(range(32))
    assert hash_to_bytes(raw) == raw
    assert hash_to_bytes(raw.hex()) == raw
    assert hash_to_bytes(np.arange(32, dtype=np.uint8)) == raw
    with pytest.raises(MatcherError):
        hash_to_bytes(b"\x00" * 31)
    with pytest.raises(MatcherError):
        hash_to_bytes("zz" * 32)


def test_threshold_validation() -> None:
    assert Thresholds(distance_tolerance=255).distance_tolerance == 255
    with pytest.raises(ValueError):
        Thresholds(distance_tolerance=256)
    with pytest.raises(ValueError):
        Thresholds(candidate_min_hits=0)
    with pytest.raises(ValueError):
        Matcher(nhash=17, bits_per_hash=16)  # deprecated kwargs still validated


def test_query_indexed_equals_query_at_ingest_and_is_read_only(rng: np.random.Generator) -> None:
    matcher = Matcher()
    original = random_video(rng, 300)
    matcher.add(1, original, sha(1))
    matcher.add(2, random_video(rng, 300), sha(2))
    new = reencode(rng, original)
    at_ingest = matcher.query_and_add(3, new, sha(3), T)
    assert [m.existing_id for m in at_ingest] == [1]
    size, revision, total = len(matcher), matcher.revision, matcher.total_frames

    recheck = matcher.query_indexed(3, T)

    assert recheck == at_ingest
    assert (len(matcher), matcher.revision, matcher.total_frames) == (size, revision, total)


def test_query_indexed_unknown_video_is_none(rng: np.random.Generator) -> None:
    matcher = Matcher()
    matcher.add(1, random_video(rng, 50), sha(1))
    assert matcher.query_indexed(42, T) is None


def test_query_indexed_respects_exceptions_and_thresholds(rng: np.random.Generator) -> None:
    matcher = Matcher()
    original = random_video(rng, 300)
    matcher.add(1, original, sha(1))
    matcher.query_and_add(2, reencode(rng, original), sha(2), T)
    assert [m.existing_id for m in matcher.query_indexed(2, T) or []] == [1]

    strict = Thresholds(distance_tolerance=0)
    assert matcher.query_indexed(2, strict) == []

    matcher.add_exception(1, 2)
    assert matcher.query_indexed(2, T) == []


def test_query_indexed_exact_match_by_sha(rng: np.random.Generator) -> None:
    matcher = Matcher()
    frames = random_video(rng, 50)
    matcher.add(1, frames, sha(1))
    matcher.add(2, frames, sha(1))
    assert matcher.query_indexed(2, T) == [Match(1, "exact", 100.0, 100.0, 0)]


def _arrays(frames: list[FrameHash]) -> tuple[np.ndarray, np.ndarray]:
    codes = np.stack([np.frombuffer(f.hash, dtype=np.uint8) for f in frames])
    return codes, np.array([f.quality for f in frames], dtype=np.uint8)


def test_add_arrays_equals_add(rng: np.random.Generator, tmp_path: Path) -> None:
    videos = {i: random_video(rng, 90, quality=40 + 10 * i) for i in (1, 2, 3)}
    a, b = Matcher(), Matcher()
    for vid, frames in videos.items():
        assert a.add(vid, frames, sha(vid)) is True
        assert b.add_arrays(vid, *_arrays(frames), sha(vid)) is True
        assert a.revision == b.revision
    probe = reencode(rng, videos[2])
    assert a.query(probe, sha(9), T) == b.query(probe, sha(9), T)
    a.save_snapshot(tmp_path / "a")
    b.save_snapshot(tmp_path / "b")
    for part in ("meta.json", "codes.npy", "labels.npy", "qualities.npy"):
        assert (tmp_path / "a" / part).read_bytes() == (tmp_path / "b" / part).read_bytes()


def test_add_arrays_idempotent_and_replaces(rng: np.random.Generator) -> None:
    matcher = Matcher()
    frames, other = random_video(rng, 80), random_video(rng, 80)
    assert matcher.add_arrays(1, *_arrays(frames), sha(1)) is True
    revision = matcher.revision
    assert matcher.add_arrays(1, *_arrays(frames), sha(1)) is False
    assert matcher.revision == revision
    assert matcher.add_arrays(1, *_arrays(other), sha(5)) is True
    assert len(matcher) == 1
    assert matcher.query(frames, sha(2), T, video_id=2) == []
    assert [m.existing_id for m in matcher.query(reencode(rng, other), sha(2), T, 2)] == [1]


def test_add_arrays_empty_video() -> None:
    matcher = Matcher()
    assert matcher.add_arrays(1, np.empty((0, 32), np.uint8), np.empty(0, np.uint8), sha(1))
    assert 1 in matcher
    assert matcher.total_frames == 0


@pytest.mark.parametrize(
    ("codes", "qualities"),
    [
        (np.zeros((3, 31), np.uint8), np.zeros(3, np.uint8)),
        (np.zeros(32, np.uint8), np.zeros(1, np.uint8)),
        (np.zeros((3, 32), np.float32), np.zeros(3, np.uint8)),
        (np.full((3, 32), 256, np.int32), np.zeros(3, np.uint8)),
        (np.full((3, 32), -1, np.int16), np.zeros(3, np.uint8)),
        (np.zeros((3, 32), np.uint8), np.zeros(2, np.uint8)),
        (np.zeros((3, 32), np.uint8), np.zeros((3, 1), np.uint8)),
        (np.zeros((3, 32), np.uint8), np.array(["a", "b", "c"])),
    ],
)
def test_add_arrays_rejects_invalid_input(codes: np.ndarray, qualities: np.ndarray) -> None:
    matcher = Matcher()
    with pytest.raises(ValueError):
        matcher.add_arrays(1, codes, qualities, sha(1))
    assert len(matcher) == 0
    assert matcher.revision == 0


def test_add_arrays_clamps_qualities_and_accepts_lossless_dtype(rng: np.random.Generator) -> None:
    frames = random_video(rng, 40)
    codes, _ = _arrays(frames)
    matcher = Matcher()
    matcher.add_arrays(1, codes.astype(np.int64), np.array([-5, 300] * 20), sha(1))
    assert matcher._qualities.view.tolist() == [0, 255] * 20  # noqa: SLF001


def test_add_arrays_copies_input(rng: np.random.Generator) -> None:
    frames = random_video(rng, 80)
    codes, qualities = _arrays(frames)
    matcher = Matcher()
    matcher.add_arrays(1, codes, qualities, sha(1))
    codes[:] = 0
    qualities[:] = 0
    assert matcher._qualities.view.min() == 100  # noqa: SLF001
    assert [m.existing_id for m in matcher.query(reencode(rng, frames), sha(2), T, 2)] == [1]
