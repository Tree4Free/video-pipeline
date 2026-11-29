import pytest

from hash_service.idmap import IdMap

A = "01JD7W3K5Q8Z9X2M4N6P8R0T1V"
B = "01J9QH2B4C6D8E0F1G3H5J7K9M"


def test_intern_is_stable_and_sequential() -> None:
    m = IdMap()
    assert (m.intern(A), m.intern(B), m.intern(A)) == (1, 2, 1)
    assert (m.ulid(1), m.ulid(2), m.get(B), m.get("x")) == (A, B, 2, None)
    assert len(m) == 2
    with pytest.raises(KeyError):
        m.ulid(9)


def test_roundtrip_keeps_assignment_and_counter() -> None:
    m = IdMap()
    m.intern(A)
    m.intern(B)
    restored = IdMap.from_dict(m.to_dict())
    assert restored.get(A) == 1 and restored.ulid(2) == B
    assert restored.intern("01JD7W3K5Q8Z9X2M4N6P8R0T1W") == 3
