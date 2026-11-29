from pathlib import Path

import pytest

from hash_service.__main__ import LOCK_EXIT_CODE, main
from hash_service.lock import InstanceLock, LockError


def test_second_lock_on_same_path_fails(tmp_path: Path) -> None:
    first = InstanceLock(tmp_path / "state" / "matcher.lock")
    first.acquire()
    try:
        with pytest.raises(LockError):
            InstanceLock(tmp_path / "state" / "matcher.lock").acquire()
    finally:
        first.release()
    with InstanceLock(tmp_path / "state" / "matcher.lock"):  # free again after release
        pass


def test_state_dir_from_env(tmp_path: Path) -> None:
    assert (
        InstanceLock.in_state_dir({"VP_STATE_DIR": str(tmp_path)}).path == tmp_path / "matcher.lock"
    )
    assert InstanceLock.in_state_dir({}).path == Path("/state/matcher.lock")


def test_second_matcher_process_exits_with_code_2(tmp_path: Path, monkeypatch) -> None:
    monkeypatch.setenv("VP_STATE_DIR", str(tmp_path))
    with InstanceLock.in_state_dir():
        assert main(["matcher"]) == LOCK_EXIT_CODE
