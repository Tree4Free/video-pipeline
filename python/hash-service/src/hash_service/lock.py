"""Single-instance guard for the matcher role (design doc 5.4): exclusive `flock` on a file."""

from __future__ import annotations

import fcntl
import os
from pathlib import Path
from types import TracebackType
from typing import Self

LOCK_NAME = "matcher.lock"
DEFAULT_STATE_DIR = "/state"


class LockError(Exception):
    """Another matcher instance holds the lock."""


class InstanceLock:
    """Non-blocking exclusive lock; released on `release()` or when the process ends."""

    def __init__(self, path: Path) -> None:
        self.path = path
        self._fd: int | None = None

    @classmethod
    def in_state_dir(cls, env: dict[str, str] | os._Environ[str] | None = None) -> InstanceLock:
        env = os.environ if env is None else env
        return cls(Path(env.get("VP_STATE_DIR") or DEFAULT_STATE_DIR) / LOCK_NAME)

    def acquire(self) -> None:
        self.path.parent.mkdir(parents=True, exist_ok=True)
        fd = os.open(self.path, os.O_RDWR | os.O_CREAT, 0o644)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as e:
            os.close(fd)
            raise LockError(f"matcher lock {self.path} is held by another instance") from e
        except BaseException:
            os.close(fd)
            raise
        self._fd = fd
        os.ftruncate(fd, 0)
        os.write(fd, f"{os.getpid()}\n".encode())

    def release(self) -> None:
        if self._fd is not None:
            os.close(self._fd)  # closing drops the flock
            self._fd = None

    def __enter__(self) -> Self:
        self.acquire()
        return self

    def __exit__(
        self,
        exc_type: type[BaseException] | None,
        exc: BaseException | None,
        tb: TracebackType | None,
    ) -> None:
        self.release()
