import pytest

from hash_service.types import FrameHash, hamming_distance


def test_hex_roundtrip() -> None:
    hex_hash = "3f118151d606857a50bddee63b51d6a654bc6a1deaa6211980f601597f78dee6"
    frame = FrameHash.from_hex(25, 1.0, 100, hex_hash)
    assert frame.hex == hex_hash
    assert frame.hash == bytes.fromhex(hex_hash)


def test_distance() -> None:
    a = FrameHash(0, 0.0, 100, bytes(32))
    b = FrameHash(1, 1.0, 100, bytes([0xFF, 0x01]) + bytes(30))
    assert a.distance(b) == 9
    assert hamming_distance(b.hash, b.hash) == 0


@pytest.mark.parametrize("length", [0, 31, 33])
def test_rejects_wrong_hash_length(length: int) -> None:
    with pytest.raises(ValueError):
        FrameHash(0, 0.0, 100, bytes(length))


@pytest.mark.parametrize("quality", [-1, 101])
def test_rejects_invalid_quality(quality: int) -> None:
    with pytest.raises(ValueError):
        FrameHash(0, 0.0, quality, bytes(32))


def test_hamming_distance_requires_same_length() -> None:
    with pytest.raises(ValueError):
        hamming_distance(bytes(32), bytes(16))
