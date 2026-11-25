from hash_service.reference import compare_hashes
from hash_service.types import FrameHash


def fh(n: int, value: int, quality: int = 100) -> FrameHash:
    return FrameHash(n, float(n), quality, value.to_bytes(32, "big"))


def test_compare_identical() -> None:
    frames = [fh(0, 1), fh(25, 2)]
    deviation = compare_hashes(frames, list(frames))
    assert deviation.bit_identical
    assert deviation.paired == 2
    assert deviation.mean_distance == 0


def test_compare_deviation() -> None:
    ours = [fh(0, 0b111), fh(25, 0), fh(50, 0, quality=90)]
    reference = [fh(0, 0), fh(25, 0), fh(75, 0)]
    deviation = compare_hashes(ours, reference)
    assert not deviation.bit_identical
    assert deviation.paired == 2
    assert deviation.identical == 1
    assert deviation.only_ours == 1
    assert deviation.only_reference == 1
    assert deviation.max_distance == 3
    assert deviation.mean_distance == 1.5


def test_compare_empty() -> None:
    deviation = compare_hashes([], [])
    assert deviation.bit_identical
    assert deviation.max_distance == 0
