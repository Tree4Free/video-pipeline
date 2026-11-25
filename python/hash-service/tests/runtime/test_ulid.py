import re

from hash_service.models import Ulid
from hash_service.runtime import new_ulid


def test_ulid_matches_schema_pattern():
    for _ in range(200):
        value = new_ulid()
        assert len(value) == 26
        Ulid.model_validate(value)


def test_ulid_is_time_sortable_and_unique():
    ids = [new_ulid(now_ms=1_700_000_000_000 + i) for i in range(50)]
    assert ids == sorted(ids)
    assert len({new_ulid() for _ in range(1000)}) == 1000


def test_ulid_encodes_timestamp():
    assert new_ulid(now_ms=0).startswith("0" * 10)
    assert re.fullmatch(r"[0-9A-HJKMNP-TV-Z]{26}", new_ulid())
