"""Log forwarding over NATS (#366/#369): counterpart of `vp_common::telemetry::{forward,redact}`.

A non-blocking `logging.Handler` masks records (same rules as `redact.rs`, shared test vector
`crates/common/tests/data/redact_cases.json`), buffers them in a ring buffer and a background task
sends them as `log.batch` on `vp.log.batch.<service>` (Core-NATS, not persistent).

Environment: `VP_LOG_FORWARD_LEVEL` (`off|error|warn|info|debug|trace`, default `info`),
independent of `VP_LOG_LEVEL` (stderr).
"""

from __future__ import annotations

import asyncio
import collections
import contextlib
import json
import logging
import math
import re
import threading
from collections.abc import Callable
from dataclasses import dataclass, field
from datetime import UTC, datetime
from typing import Any

from nats.aio.client import Client

from hash_service.models import LogBatchV1
from hash_service.runtime.envelope import EventContext, Source
from hash_service.runtime.publish import Publisher

logger = logging.getLogger(__name__)

BUFFER_CAPACITY = 10_000
MAX_BATCH_RECORDS = 500
MAX_BATCH_BYTES = 256 * 1024
FLUSH_INTERVAL_S = 1.0
MAX_BATCHES_PER_ROUND = 10
SEND_TIMEOUT_S = 10.0
FINAL_FLUSH_TIMEOUT_S = 2.0

MAX_TARGET_CHARS = 256
MAX_MESSAGE_CHARS = 8192
MAX_FIELD_VALUE_CHARS = 1024
MAX_FIELDS = 32

FORWARD_LEVEL_ENV = "VP_LOG_FORWARD_LEVEL"
TRACE = 5

REDACTED = "[redacted]"
SENSITIVE_KEY_PARTS = (
    "password",
    "passwd",
    "secret",
    "token",
    "api_key",
    "apikey",
    "authorization",
    "credential",
    "cookie",
)

# Loggers whose records are never forwarded (feedback loop: the client logs while sending).
EXCLUDED_LOGGERS = ("nats", __name__)

_ULID_RE = re.compile(r"[0-7][0-9A-HJKMNP-TV-Z]{25}")
_BEARER_QUICK = re.compile("bearer", re.IGNORECASE | re.ASCII)
# Rust `char::is_whitespace` (Unicode White_Space). Python's `str.isspace` additionally accepts
# U+001C..U+001F, which would make the masking differ from Rust.
_WHITESPACE = frozenset(
    "\t\n\v\f\r \u0085  " + "".join(chr(c) for c in range(0x2000, 0x200B)) + "    　"
)
_AUTHORITY_END = _WHITESPACE | frozenset("/?#\"'<>")
_TOKEN_END = _WHITESPACE | frozenset("\"',;")


# --- masking (redact.rs) ----------------------------------------------------------------------


def is_sensitive_key(name: str) -> bool:
    """Whether the value of a field with this name must be masked (ASCII case-insensitive)."""
    lower = "".join(c.lower() if c.isascii() else c for c in name)
    return any(part in lower for part in SENSITIVE_KEY_PARTS)


def _mask_url_credentials(text: str) -> str:
    out: list[str] = []
    rest = text
    while (pos := rest.find("://")) != -1:
        out.append(rest[: pos + 3])
        tail = rest[pos + 3 :]
        end = next((i for i, c in enumerate(tail) if c in _AUTHORITY_END), len(tail))
        authority, rest = tail[:end], tail[end:]
        at = authority.rfind("@")
        if at == -1:
            out.append(authority)
            continue
        user, sep, _password = authority[:at].partition(":")
        out.append(user + ":***" if sep else user)
        out.append(authority[at:])
    out.append(rest)
    return "".join(out)


def _is_ascii_alnum(c: str) -> bool:
    return c.isascii() and c.isalnum()


def _mask_bearer(text: str) -> str:
    keyword = "bearer"
    n = len(keyword)
    out: list[str] = []
    i = 0
    copied = 0
    while i + n < len(text):
        if (
            (i == 0 or not _is_ascii_alnum(text[i - 1]))
            and text[i : i + n].isascii()
            and text[i : i + n].lower() == keyword
            and text[i + n] == " "
        ):
            token_start = i + n + 1
            token_len = next(
                (k for k, c in enumerate(text[token_start:]) if c in _TOKEN_END),
                len(text) - token_start,
            )
            if token_len > 0:
                out.append(text[copied:i])
                out.append("Bearer ***")
                i = token_start + token_len
                copied = i
                continue
        i += 1
    out.append(text[copied:])
    return "".join(out)


def redact_text(text: str) -> str:
    """Masks URL credentials (`scheme://user:***@host`) and `Bearer ***` in free text."""
    if "://" not in text and not _BEARER_QUICK.search(text):
        return text
    return _mask_bearer(_mask_url_credentials(text))


def truncate_chars(s: str, max_chars: int) -> str:
    """Cuts to `max_chars` code points, the last one being `…` (not bytes)."""
    if len(s) <= max_chars:
        return s
    return s[: max_chars - 1] + "…"


# --- records and buffer (forward.rs) ----------------------------------------------------------


def is_ulid(s: str) -> bool:
    return _ULID_RE.fullmatch(s) is not None


def map_level(levelno: int) -> str:
    if levelno >= logging.ERROR:
        return "ERROR"
    if levelno >= logging.WARNING:
        return "WARN"
    if levelno >= logging.INFO:
        return "INFO"
    if levelno >= logging.DEBUG:
        return "DEBUG"
    return "TRACE"


@dataclass(slots=True)
class LogRecord:
    ts: str
    level: str
    target: str
    message: str
    fields: dict[str, str | int | float | bool] = field(default_factory=dict)
    video_id: str | None = None
    encoded_len: int = 0

    def to_json(self) -> dict[str, Any]:
        v: dict[str, Any] = {
            "ts": self.ts,
            "level": self.level,
            "target": self.target,
            "message": self.message,
            "fields": self.fields,
        }
        if self.video_id is not None:
            v["video_id"] = self.video_id
        return v

    @classmethod
    def build(
        cls,
        ts: str,
        level: str,
        target: str,
        message: str,
        raw_fields: dict[str, object] | None = None,
    ) -> LogRecord:
        fields: dict[str, str | int | float | bool] = {}
        video_id = None
        for name, raw in (raw_fields or {}).items():
            if raw is None or (len(fields) >= MAX_FIELDS and name not in fields):
                continue
            if name == "video_id" and isinstance(raw, str) and is_ulid(raw):
                video_id = raw
            value: str | int | float | bool
            if isinstance(raw, bool | int | str):
                value = raw
            elif isinstance(raw, float) and math.isfinite(raw):
                value = raw
            else:
                value = str(raw)
            if is_sensitive_key(name):
                value = REDACTED
            elif isinstance(value, str):
                value = truncate_chars(redact_text(value), MAX_FIELD_VALUE_CHARS)
            fields[name] = value
        record = cls(
            ts=ts,
            level=level,
            target=truncate_chars(target, MAX_TARGET_CHARS),
            message=truncate_chars(redact_text(message), MAX_MESSAGE_CHARS),
            fields=fields,
            video_id=video_id,
        )
        record.encoded_len = len(_dumps(record.to_json()).encode()) + 1
        return record


def _dumps(obj: object) -> str:
    return json.dumps(obj, ensure_ascii=False, separators=(",", ":"))


_STANDARD = set(logging.LogRecord("", 0, "", 0, "", (), None).__dict__) | {"message", "asctime"}


def record_from(rec: logging.LogRecord) -> LogRecord:
    """Converts a `logging.LogRecord` (extras become fields, exceptions are appended)."""
    message = rec.getMessage()
    if rec.exc_info and rec.exc_info[0] is not None:
        message += "\n" + logging.Formatter().formatException(rec.exc_info)
    ts = datetime.fromtimestamp(rec.created, UTC).isoformat(timespec="milliseconds")
    ts = ts.removesuffix("+00:00") + "Z"
    extras = {k: v for k, v in rec.__dict__.items() if k not in _STANDARD}
    return LogRecord.build(ts, map_level(rec.levelno), rec.name, message, extras)


@dataclass
class Batch:
    records: list[LogRecord]
    dropped: int


class LogBuffer:
    """Ring buffer; thread-safe (handlers also run in `asyncio.to_thread` workers)."""

    def __init__(self, capacity: int = BUFFER_CAPACITY) -> None:
        self._queue: collections.deque[LogRecord] = collections.deque()
        self._dropped = 0
        self._capacity = max(1, capacity)
        self._lock = threading.Lock()

    def push(self, record: LogRecord) -> None:
        with self._lock:
            if len(self._queue) >= self._capacity:
                self._queue.popleft()
                self._dropped += 1
            self._queue.append(record)

    def __len__(self) -> int:
        with self._lock:
            return len(self._queue)

    @property
    def dropped(self) -> int:
        with self._lock:
            return self._dropped

    def add_dropped(self, n: int) -> None:
        with self._lock:
            self._dropped += n

    def take_batch(
        self, max_records: int = MAX_BATCH_RECORDS, max_bytes: int = MAX_BATCH_BYTES
    ) -> Batch | None:
        """Oldest entries first; the first one always, the rest only within `max_bytes`."""
        with self._lock:
            records: list[LogRecord] = []
            size = 0
            while self._queue and len(records) < max_records:
                nxt = self._queue[0]
                if records and size + nxt.encoded_len > max_bytes:
                    break
                size += nxt.encoded_len
                records.append(self._queue.popleft())
            if not records:
                return None
            dropped, self._dropped = self._dropped, 0
            return Batch(records, dropped)


class _ExcludeOwn(logging.Filter):
    def filter(self, record: logging.LogRecord) -> bool:
        name = record.name
        return not any(name == p or name.startswith(p + ".") for p in EXCLUDED_LOGGERS)


class ForwardHandler(logging.Handler):
    """Pushes masked records into the buffer. No I/O, never blocks, never raises."""

    def __init__(self, buffer: LogBuffer, level: int = logging.INFO) -> None:
        super().__init__(level)
        self.buffer = buffer
        self.addFilter(_ExcludeOwn())

    def emit(self, record: logging.LogRecord) -> None:
        try:
            self.buffer.push(record_from(record))
        except Exception:
            self.handleError(record)


def parse_forward_level(value: str | None) -> tuple[int | None, str | None]:
    """`(level, warning)`; level `None` = off. Invalid values fall back to `info`."""
    raw = (value or "").strip()
    if not raw:
        return logging.INFO, None
    levels = {
        "off": None,
        "error": logging.ERROR,
        "warn": logging.WARNING,
        "info": logging.INFO,
        "debug": logging.DEBUG,
        "trace": TRACE,
    }
    key = raw.lower()
    if key in levels:
        return levels[key], None
    return (
        logging.INFO,
        f"invalid {FORWARD_LEVEL_ENV} {raw!r} (expected off|error|warn|info|debug|trace), "
        "using info",
    )


# --- global buffer ----------------------------------------------------------------------------

_state_lock = threading.Lock()
_handler: ForwardHandler | None = None


def install_forwarding(level: int | None) -> ForwardHandler | None:
    """Creates buffer and handler on first use (idempotent); `None` switches forwarding off."""
    global _handler
    with _state_lock:
        if level is None:
            _handler = None
            return None
        if _handler is None:
            _handler = ForwardHandler(LogBuffer(BUFFER_CAPACITY), level)
        else:
            _handler.setLevel(level)
        return _handler


def global_buffer() -> LogBuffer | None:
    handler = _handler
    return handler.buffer if handler is not None else None


# --- forwarder (forward.rs `Forwarder`) -------------------------------------------------------


class LogForwarder:
    def __init__(
        self,
        buffer: LogBuffer,
        publisher: Publisher,
        service: str,
        instance: str,
        *,
        interval_s: float = FLUSH_INTERVAL_S,
        is_connected: Callable[[], bool] = lambda: True,
    ) -> None:
        self._buffer = buffer
        self._publisher = publisher
        self._service = service
        self._instance = instance
        self._interval_s = interval_s
        self._is_connected = is_connected
        self._ctx = EventContext(subject=f"service/{instance}")
        self._failing = False

    async def run(self, stop: asyncio.Event) -> None:
        while not stop.is_set():
            await self.send_round()
            with contextlib.suppress(TimeoutError):
                await asyncio.wait_for(stop.wait(), self._interval_s)
        # Without a connection the final flush would only hang until its timeout.
        if self._is_connected():
            try:
                await asyncio.wait_for(self.send_round(), FINAL_FLUSH_TIMEOUT_S)
            except TimeoutError:
                logger.warning(
                    "final log flush skipped: NATS not reachable",
                    extra={"timeout_ms": int(FINAL_FLUSH_TIMEOUT_S * 1000)},
                )

    async def send_round(self) -> None:
        for _ in range(MAX_BATCHES_PER_ROUND):
            if not self._is_connected():
                # Keep the records (ring buffer); nothing is queued inside the NATS client.
                return
            batch = self._buffer.take_batch()
            if batch is None or not await self.send(batch):
                return

    async def send(self, batch: Batch) -> bool:
        lost = len(batch.records) + batch.dropped
        try:
            payload = LogBatchV1.model_validate(
                {
                    "service": self._service,
                    "instance": self._instance,
                    "dropped": batch.dropped,
                    "records": [r.to_json() for r in batch.records],
                }
            )
            await asyncio.wait_for(
                self._publisher.publish_to(self._service, payload, self._ctx), SEND_TIMEOUT_S
            )
        except Exception as e:  # any failure drops the batch, never the worker
            self._buffer.add_dropped(lost)
            if not self._failing:
                self._failing = True
                logger.warning(
                    "log forwarding failed, dropping batches until NATS is reachable",
                    extra={"error": repr(e) or type(e).__name__},
                )
            return False
        if self._failing:
            self._failing = False
            logger.info("log forwarding resumed")
        return True


def start_forwarder(
    nc: Client, source: Source, service: str
) -> tuple[asyncio.Event, asyncio.Task[None]] | None:
    """Starts the sender; `None` when forwarding is off. Own publisher, no status pipe."""
    buffer = global_buffer()
    if buffer is None:
        return None
    forwarder = LogForwarder(
        buffer, Publisher(nc, source), service, str(source), is_connected=lambda: nc.is_connected
    )
    stop = asyncio.Event()
    return stop, asyncio.create_task(forwarder.run(stop), name="log-forwarder")
