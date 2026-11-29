from hash_service.chunks import ChunkAssembler
from hash_service.models import VideoHashedV1

VID = "01JD7W3K5Q8Z9X2M4N6P8R0T1V"
SHA = "a" * 64


def part(index: int | None, count: int = 3, sha: str = SHA, frames: int = 2, video: str = VID):
    base = index or 0
    data = {
        "video_id": video,
        "sha256": sha,
        "hash_method": "m/1",
        "sample_interval_s": 1.0,
        "frames": [
            {"frame_number": base * 10 + i, "pdq_hash": "0" * 64, "quality": 90, "timestamp_s": 0}
            for i in range(frames)
        ],
    }
    if index is not None:
        data["chunk"] = {"index": index, "count": count}
    return VideoHashedV1.model_validate(data)


def numbers(frames) -> list[int]:
    return [f.frame_number for f in frames]


def test_single_event_is_complete() -> None:
    assert numbers(ChunkAssembler().add(part(None))) == [0, 1]


def test_complete_only_after_all_parts_in_any_order() -> None:
    a = ChunkAssembler()
    assert a.add(part(2)) is None
    assert a.add(part(0)) is None
    assert numbers(a.add(part(1))) == [0, 1, 10, 11, 20, 21]
    assert len(a) == 0


def test_duplicate_part_is_ignored() -> None:
    a = ChunkAssembler()
    assert a.add(part(0, 2)) is None
    assert a.add(part(0, 2)) is None
    assert numbers(a.add(part(1, 2))) == [0, 1, 10, 11]


def test_different_count_or_sha_restarts() -> None:
    a = ChunkAssembler()
    a.add(part(0, 3))
    assert a.add(part(1, 2)) is None  # count changed: restart with this part
    assert numbers(a.add(part(0, 2))) == [0, 1, 10, 11]
    a.add(part(0, 2))
    assert a.add(part(1, 2, sha="b" * 64)) is None  # sha changed
    assert numbers(a.add(part(0, 2, sha="b" * 64))) == [0, 1, 10, 11]


def test_videos_are_independent() -> None:
    a = ChunkAssembler()
    other = "01J9QH2B4C6D8E0F1G3H5J7K9M"
    a.add(part(0, 2))
    assert a.add(part(0, 2, video=other)) is None
    assert a.add(part(1, 2)) is not None
    assert a.add(part(1, 2, video=other)) is not None


def test_incomplete_collection_expires() -> None:
    now = [0.0]
    a = ChunkAssembler(ttl_s=10, clock=lambda: now[0])
    a.add(part(0, 2))
    now[0] = 11.0
    assert a.add(part(1, 2)) is None  # part 0 expired, collection restarted
    assert len(a) == 1
