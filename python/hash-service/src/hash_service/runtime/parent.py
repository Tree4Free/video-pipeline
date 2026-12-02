"""Optional parent-process watch (`VP_EXIT_WITH_PARENT`, #277); mirrors `vp_common::parent`.

The Mac app starts the worker as a child process. If the app crashes or is killed with
`kill -9`, the child gets no SIGTERM. With the watch enabled, the process records its parent PID
at startup and polls it; POSIX reparents orphans (to `launchd`/`init`, PID 1, or a subreaper), so
a changed PID means the parent is gone and the graceful shutdown starts.

The parent must spawn the service directly (or via `exec`), not through a lingering shell.
"""

from __future__ import annotations

import asyncio
import contextlib
import logging
import os
from collections.abc import Callable, Mapping

logger = logging.getLogger(__name__)

PARENT_POLL_INTERVAL_S = 1.0
ENV_VAR = "VP_EXIT_WITH_PARENT"

_TRUE = frozenset({"1", "true", "yes", "on", "y", "t"})
_FALSE = frozenset({"", "0", "false", "no", "off", "n", "f"})


def exit_with_parent_from_env(env: Mapping[str, str]) -> bool:
    """Parses `VP_EXIT_WITH_PARENT`; unset/empty is off, invalid values raise `ValueError`."""
    value = env.get(ENV_VAR, "").strip().lower()
    if value in _TRUE:
        return True
    if value in _FALSE:
        return False
    raise ValueError(f"{ENV_VAR}: invalid boolean value {value!r}")


async def watch_parent(
    stop: asyncio.Event,
    *,
    interval_s: float = PARENT_POLL_INTERVAL_S,
    getppid: Callable[[], int] = os.getppid,
    initial: int | None = None,
) -> None:
    """Sets `stop` as soon as the parent PID changes; ends when `stop` is set by anyone.

    Pass `initial` (read synchronously before creating the task) to avoid a start-up race.
    """
    initial_ppid = getppid() if initial is None else initial
    if initial_ppid == 1:
        logger.warning("parent process exited, shutting down", extra={"initial_ppid": initial_ppid})
        stop.set()
        return
    while not stop.is_set():
        with contextlib.suppress(TimeoutError):
            await asyncio.wait_for(stop.wait(), interval_s)
            return
        current = getppid()
        if current != initial_ppid:
            logger.warning(
                "parent process exited, shutting down",
                extra={"initial_ppid": initial_ppid, "current_ppid": current},
            )
            stop.set()
            return
