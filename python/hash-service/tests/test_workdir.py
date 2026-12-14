from __future__ import annotations

import pytest

from hash_service.workdir import rejected_path


@pytest.mark.parametrize(
    ("logical", "expected"),
    [
        ("work/01ABC/original.mkv", "rejected/01ABC/original.mkv"),
        ("work/01ABC/original", "rejected/01ABC/original"),
        # not in work/: unchanged
        ("library/a/b.mkv", "library/a/b.mkv"),
        ("workshop/x.mkv", "workshop/x.mkv"),
    ],
)
def test_rejected_path(logical: str, expected: str) -> None:
    assert rejected_path(logical) == expected
