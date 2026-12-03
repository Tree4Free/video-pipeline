"""Status pipe (`VP_STATUS_PIPE`, #303); mirrors `vp_common::status_pipe`.

The Mac app creates a FIFO, opens its read end and passes the absolute path in
`VP_STATUS_PIPE`. Every event the `Publisher` published successfully (JetStream after the
PubAck, core NATS after the flush, heartbeats included) is written as one JSON line
`{"subject": "<nats subject>", "event": <envelope as published>}`.

* Lines are at most `STATUS_LINE_MAX_BYTES` including the `\\n`. If an envelope does not fit,
  `event.data` is replaced by `null` and `"data_omitted": true` is added; if the line is still
  too large it is dropped.
* The mirror never stalls or breaks the service: `mirror` only does a non-blocking enqueue into a
  bounded queue (a full queue drops the line); a daemon thread does the blocking writes. A write
  error (`EPIPE`, `EBADF`, ...) logs one warning and disables the mirror. On a regular stop
  `StatusMirror.close` writes the queued lines for up to `STATUS_CLOSE_TIMEOUT_S`; lines still
  queued after that (reader not reading) or at a hard exit are lost.
* A FIFO path instead of an inherited fd: an inherited fd would leak into `ffmpeg`. A fd opened
  here is non-inheritable (PEP 446).

The shared test vectors live in `crates/common/tests/fixtures/status_pipe/vectors.json`. The
limit equals the Swift `LineSplitter` default in the Mac app; change both together.
"""

from __future__ import annotations

import json
import logging
import os
import queue
import stat
import threading
import time
from collections.abc import Mapping
from pathlib import Path

logger = logging.getLogger(__name__)

ENV_VAR = "VP_STATUS_PIPE"
STATUS_LINE_MAX_BYTES = 16 * 1024
STATUS_QUEUE_CAPACITY = 256
STATUS_CLOSE_TIMEOUT_S = 1.0
_DROP_LOG_EVERY = 100


def status_pipe_from_env(env: Mapping[str, str]) -> Path | None:
    """Parses `VP_STATUS_PIPE`; unset/empty is off, a relative path raises `ValueError`."""
    value = env.get(ENV_VAR, "").strip()
    if not value:
        return None
    path = Path(value)
    if not path.is_absolute():
        raise ValueError(f"{ENV_VAR}: must be an absolute path, got {value!r}")
    return path


def _dumps(obj: object) -> bytes:
    return json.dumps(obj, ensure_ascii=False, separators=(",", ":")).encode()


def encode_line(subject: str, envelope_json: bytes) -> bytes | None:
    """Builds the line for `subject` and the published envelope; `None` = drop the line."""
    line = b'{"subject":' + _dumps(subject) + b',"event":' + envelope_json + b"}\n"
    if len(line) <= STATUS_LINE_MAX_BYTES:
        return line
    try:
        event = json.loads(envelope_json)
    except ValueError:
        return None
    if not isinstance(event, dict):
        return None
    event["data"] = None
    line = _dumps({"subject": subject, "event": event, "data_omitted": True}) + b"\n"
    return line if len(line) <= STATUS_LINE_MAX_BYTES else None


def _open_fifo(path: Path) -> int:
    # Non-blocking open: without a reader this fails with ENXIO instead of hanging.
    fd = os.open(path, os.O_WRONLY | os.O_NONBLOCK)
    try:
        if not stat.S_ISFIFO(os.fstat(fd).st_mode):
            raise OSError(f"{path} is not a FIFO")
        os.set_blocking(fd, True)
    except BaseException:
        os.close(fd)
        raise
    return fd


class StatusMirror:
    """Handle to the status pipe; create it with `StatusMirror.open`."""

    def __init__(self, fd: int) -> None:
        self._fd = fd
        self._queue: queue.Queue[bytes | None] = queue.Queue(maxsize=STATUS_QUEUE_CAPACITY)
        self._disabled = False
        self._closed = False
        self._dropped = 0
        self._thread = threading.Thread(target=self._writer, name="status-pipe", daemon=True)
        self._thread.start()

    @classmethod
    def open(cls, path: Path) -> StatusMirror | None:
        """Opens the FIFO for writing; `None` (after a warning) without reader, FIFO or path."""
        if not path.is_absolute():
            raise ValueError(f"{ENV_VAR}: must be an absolute path, got {str(path)!r}")
        try:
            fd = _open_fifo(path)
        except OSError as e:
            logger.warning(
                "status pipe unavailable, continuing without mirror",
                extra={"path": str(path), "error": str(e)},
            )
            return None
        return cls(fd)

    @property
    def dropped(self) -> int:
        return self._dropped

    @property
    def disabled(self) -> bool:
        return self._disabled

    def mirror(self, subject: str, envelope_json: bytes) -> None:
        """Mirrors a successfully published envelope; never blocks and never raises."""
        if self._disabled or self._closed:
            return
        try:
            line = encode_line(subject, envelope_json)
            if line is None:
                self._count_drop("line too large")
                return
            self._queue.put_nowait(line)
        except queue.Full:
            self._count_drop("queue full")
        except Exception:  # the mirror must never break publishing
            logger.debug("status pipe mirror failed", exc_info=True)

    def close(self, timeout: float = STATUS_CLOSE_TIMEOUT_S) -> None:
        """Writes queued lines (at most `timeout` seconds), then stops; idempotent, never raises."""
        if self._closed:
            return
        self._closed = True
        try:
            if not self._thread.is_alive():
                return
            deadline = time.monotonic() + timeout
            try:
                self._queue.put(None, timeout=timeout)
            except queue.Full:
                logger.debug("status pipe close: reader stalled, queued lines lost")
                return
            self._thread.join(max(0.0, deadline - time.monotonic()))
            if self._thread.is_alive():
                logger.debug("status pipe close: timed out, queued lines lost")
        except Exception:
            logger.debug("status pipe close failed", exc_info=True)

    def _count_drop(self, reason: str) -> None:
        self._dropped += 1
        if self._dropped % _DROP_LOG_EVERY == 1:
            logger.debug(
                "status pipe line dropped", extra={"dropped": self._dropped, "reason": reason}
            )

    def _writer(self) -> None:
        try:
            while True:
                line = self._queue.get()
                if line is None:
                    return
                view = memoryview(line)
                while view:
                    view = view[os.write(self._fd, view) :]
        except OSError as e:
            logger.warning("status pipe write failed, mirror disabled", extra={"error": str(e)})
        finally:
            self._disabled = True
            try:
                os.close(self._fd)
            except OSError:
                pass
