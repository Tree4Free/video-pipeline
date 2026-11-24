import pytest

from hash_service.__main__ import main


@pytest.mark.parametrize("role", ["worker", "matcher"])
def test_roles_start(role: str) -> None:
    assert main([role]) == 0
