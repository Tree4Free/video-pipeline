import pytest

from hash_service.__main__ import SERVICE_BY_ROLE, build_parser


@pytest.mark.parametrize("role", ["worker", "matcher"])
def test_roles_parse(role: str) -> None:
    assert build_parser().parse_args([role]).role == role
    assert SERVICE_BY_ROLE[role] in ("hash-worker", "matcher")
