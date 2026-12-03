"""Log forwarding: buffer, record conversion, handler, forwarder (without NATS)."""

from __future__ import annotations

import asyncio
import json
import logging
import time
from pathlib import Path

import jsonschema
import pytest
from referencing import Registry, Resource

from hash_service.models import LogBatchV1
from hash_service.runtime import logs
from hash_service.runtime.envelope import EventContext
from hash_service.runtime.logging import init_logging
from hash_service.runtime.logs import (
    BUFFER_CAPACITY,
    MAX_BATCH_BYTES,
    MAX_BATCH_RECORDS,
    ForwardHandler,
    LogBuffer,
    LogForwarder,
    LogRecord,
    parse_forward_level,
    record_from,
)
from hash_service.runtime.ulid import new_ulid

SCHEMAS = Path(__file__).resolve().parents[4] / "schemas"
TS = "2026-12-03T10:00:00.000Z"


def batch_validator() -> jsonschema.Draft202012Validator:
    registry = Registry()
    for path in SCHEMAS.rglob("*.schema.json"):
        doc = json.loads(path.read_text(encoding="utf-8"))
        registry = registry.with_resource(path.resolve().as_uri(), Resource.from_contents(doc))
    p = SCHEMAS / "events/log.batch.v1.schema.json"
    schema = json.loads(p.read_text(encoding="utf-8"))
    schema["$id"] = p.resolve().as_uri()
    return jsonschema.Draft202012Validator(schema, registry=registry)


def rec(message: str = "m", **kwargs) -> LogRecord:
    return LogRecord.build(TS, "INFO", "t", message, kwargs)


def make_log_record(
    level=logging.INFO, msg="hello", extra=None, exc_info=None
) -> logging.LogRecord:
    r = logging.getLogger("hash_service.test").makeRecord(
        "hash_service.test", level, "f.py", 1, msg, (), exc_info, extra=extra
    )
    return r


@pytest.fixture(autouse=True)
def clean_logging():
    root = logging.getLogger()
    saved, level = root.handlers[:], root.level
    yield
    root.handlers[:] = saved
    root.setLevel(level)
    logs.install_forwarding(None)


# --- buffer ---


def test_logging_does_not_block_without_forwarder():
    handler = logs.install_forwarding(logging.INFO)
    assert handler is not None
    lg = logging.getLogger("burst")
    lg.addHandler(handler)
    lg.propagate = False
    lg.setLevel(logging.INFO)
    try:
        start = time.monotonic()
        for i in range(20_000):
            lg.info("burst", extra={"i": i})
        assert time.monotonic() - start < 1.0
    finally:
        lg.removeHandler(handler)
    assert len(handler.buffer) == BUFFER_CAPACITY
    assert handler.buffer.dropped == 10_000
    # The oldest records were dropped.
    first = handler.buffer.take_batch(1, MAX_BATCH_BYTES)
    assert first is not None and first.records[0].fields["i"] == 10_000


def test_take_batch_limits_records_and_bytes():
    buf = LogBuffer(10_000)
    for _ in range(1200):
        buf.push(rec("x"))
    batch = buf.take_batch(MAX_BATCH_RECORDS, MAX_BATCH_BYTES)
    assert batch is not None and len(batch.records) == 500
    assert len(buf) == 700

    big = LogBuffer(100)
    for _ in range(10):
        big.push(rec("y" * 8000))
    one = big_len = big.take_batch(1, 10**9).records[0].encoded_len
    assert one == big_len
    batch = big.take_batch(500, 3 * big_len + 1)
    assert batch is not None and len(batch.records) == 3
    # The first record is always taken, even when it alone exceeds the limit.
    batch = big.take_batch(500, 10)
    assert batch is not None and len(batch.records) == 1


def test_dropped_is_reported_once():
    buf = LogBuffer(2)
    for i in range(5):
        buf.push(rec(str(i)))
    first = buf.take_batch()
    assert first is not None and first.dropped == 3
    buf.push(rec("again"))
    second = buf.take_batch()
    assert second is not None and second.dropped == 0
    assert buf.take_batch() is None


def test_batches_validate_against_schema():
    v = batch_validator()
    buf = LogBuffer()
    long_field = "é" * 5000
    buf.push(LogRecord.build(TS, "WARN", "t" * 400, "m" * 9000, {"k": long_field, "n": 1.5}))
    batch = buf.take_batch()
    assert batch is not None
    r = batch.records[0]
    assert r.message.endswith("…") and len(r.message) == 8192
    assert r.target.endswith("…") and len(r.target) == 256
    assert r.fields["k"].endswith("…") and len(r.fields["k"]) == 1024
    payload = {
        "service": "hash-worker",
        "instance": "hash-worker@h",
        "dropped": batch.dropped,
        "records": [x.to_json() for x in batch.records],
    }
    assert list(v.iter_errors(payload)) == []
    LogBatchV1.model_validate(payload)


# --- record conversion ---


@pytest.mark.parametrize(
    ("levelno", "expected"),
    [
        (logging.CRITICAL, "ERROR"),
        (logging.ERROR, "ERROR"),
        (logging.WARNING, "WARN"),
        (logging.INFO, "INFO"),
        (logging.DEBUG, "DEBUG"),
        (5, "TRACE"),
    ],
)
def test_level_mapping(levelno, expected):
    assert record_from(make_log_record(levelno)).level == expected


def test_extra_fields():
    ulid = new_ulid()
    r = record_from(
        make_log_record(
            extra={
                "video_id": ulid,
                "flag": True,
                "n": 3,
                "f": 1.5,
                "nan": float("nan"),
                "inf": float("inf"),
                "none": None,
                "obj": Path("/x"),
                "api_token": "abc",
                "url": "nats://u:pw@h:4222",
            }
        )
    )
    assert r.video_id == ulid
    assert r.fields["video_id"] == ulid
    assert r.fields["flag"] is True and r.fields["n"] == 3 and r.fields["f"] == 1.5
    assert r.fields["nan"] == "nan" and r.fields["inf"] == "inf"
    assert "none" not in r.fields
    assert r.fields["obj"] == "/x"
    assert r.fields["api_token"] == "[redacted]"
    assert r.fields["url"] == "nats://u:***@h:4222"
    assert r.ts.endswith("Z") and len(r.ts) == len("2026-12-03T10:00:00.000Z")


def test_at_most_32_fields():
    r = record_from(make_log_record(extra={f"k{i}": i for i in range(50)}))
    assert len(r.fields) == 32
    assert "k0" in r.fields and "k49" not in r.fields


@pytest.mark.parametrize("value", ["not-a-ulid", "8" + "0" * 25, new_ulid().lower(), 12])
def test_invalid_video_id_is_not_promoted(value):
    r = record_from(make_log_record(extra={"video_id": value}))
    assert r.video_id is None


def test_exception_is_appended_and_masked():
    try:
        raise ValueError("boom nats://u:secret@h")
    except ValueError:
        import sys

        r = record_from(make_log_record(msg="failed", exc_info=sys.exc_info()))
    assert r.message.startswith("failed\nTraceback")
    assert "ValueError: boom nats://u:***@h" in r.message
    assert "secret" not in r.message


def test_message_is_masked():
    r = record_from(make_log_record(msg="Authorization: Bearer abc123"))
    assert r.message == "Authorization: Bearer ***"


def test_emit_never_raises():
    handler = ForwardHandler(LogBuffer())
    bad = logging.LogRecord("x", logging.INFO, "f", 1, "%s %s", ("one",), None)
    logging.raiseExceptions = False
    try:
        handler.emit(bad)
    finally:
        logging.raiseExceptions = True
    assert len(handler.buffer) == 0


def test_own_and_client_loggers_are_excluded():
    handler = ForwardHandler(LogBuffer())
    lg = logging.getLogger("probe")
    lg.propagate = False
    lg.addHandler(handler)
    try:
        for name in ("nats.aio.client", "nats", "hash_service.runtime.logs", "natsfoo"):
            logging.getLogger(name).addHandler(handler)
            logging.getLogger(name).warning("x")
            logging.getLogger(name).removeHandler(handler)
    finally:
        lg.removeHandler(handler)
    assert [r.target for r in handler.buffer.take_batch().records] == ["natsfoo"]


# --- level / init_logging ---


def test_parse_forward_level():
    assert parse_forward_level(None) == (logging.INFO, None)
    assert parse_forward_level("") == (logging.INFO, None)
    assert parse_forward_level("OFF") == (None, None)
    assert parse_forward_level("warn") == (logging.WARNING, None)
    assert parse_forward_level(" Debug ") == (logging.DEBUG, None)
    assert parse_forward_level("trace") == (5, None)
    level, warning = parse_forward_level("loud")
    assert level == logging.INFO and warning and "VP_LOG_FORWARD_LEVEL" in warning


def test_init_logging_twice_keeps_one_handler_and_buffer():
    init_logging("hash-worker", {})
    init_logging("hash-worker", {})
    handlers = [h for h in logging.getLogger().handlers if isinstance(h, ForwardHandler)]
    assert len(handlers) == 1
    assert logs.global_buffer() is handlers[0].buffer
    first = logs.global_buffer()
    init_logging("hash-worker", {})
    assert logs.global_buffer() is first


def test_forward_level_warn_drops_info_and_stderr_keeps_its_level(capsys):
    init_logging("hash-worker", {"VP_LOG_FORWARD_LEVEL": "warn", "VP_LOG_LEVEL": "INFO"})
    lg = logging.getLogger("lvl")
    lg.info("an info")
    lg.warning("a warning")
    batch = logs.global_buffer().take_batch()
    assert [r.message for r in batch.records] == ["a warning"]
    err = capsys.readouterr().err
    assert "an info" in err and "a warning" in err


def test_forward_level_debug_is_independent_of_stderr_level(capsys):
    init_logging("hash-worker", {"VP_LOG_FORWARD_LEVEL": "debug", "VP_LOG_LEVEL": "INFO"})
    lg = logging.getLogger("lvl")
    lg.debug("a debug")
    batch = logs.global_buffer().take_batch()
    assert [r.message for r in batch.records] == ["a debug"]
    assert "a debug" not in capsys.readouterr().err


def test_forward_off_installs_no_handler():
    init_logging("hash-worker", {"VP_LOG_FORWARD_LEVEL": "off"})
    assert not any(isinstance(h, ForwardHandler) for h in logging.getLogger().handlers)
    assert logs.global_buffer() is None
    assert logs.start_forwarder(None, None, "hash-worker") is None  # type: ignore[arg-type]


def test_invalid_forward_level_falls_back_to_info_with_warning(capsys):
    init_logging("hash-worker", {"VP_LOG_FORWARD_LEVEL": "loud"})
    assert "invalid VP_LOG_FORWARD_LEVEL" in capsys.readouterr().err
    logging.getLogger("lvl").info("kept")
    messages = [r.message for r in logs.global_buffer().take_batch().records]
    assert messages[-1] == "kept"


# --- forwarder ---


class FakePublisher:
    def __init__(self) -> None:
        self.fail = False
        self.hang = False
        self.sent: list[tuple[str, LogBatchV1, EventContext]] = []

    async def publish_to(self, suffix, payload, ctx):
        if self.hang:
            await asyncio.sleep(3600)
        if self.fail:
            raise ConnectionError("nats down")
        self.sent.append((suffix, payload, ctx))


def forwarder(buf, pub, **kw) -> LogForwarder:
    return LogForwarder(buf, pub, "hash-worker", "hash-worker@h", interval_s=0.01, **kw)


async def test_send_round_sends_batches_to_service_suffix():
    buf, pub = LogBuffer(), FakePublisher()
    for i in range(1200):
        buf.push(rec(str(i)))
    await forwarder(buf, pub).send_round()
    assert [len(p.records) for _, p, _ in pub.sent] == [500, 500, 200]
    suffix, payload, ctx = pub.sent[0]
    assert suffix == "hash-worker" and payload.instance == "hash-worker@h"
    assert ctx.subject == "service/hash-worker@h"


async def test_round_is_limited_to_ten_batches():
    buf, pub = LogBuffer(100_000), FakePublisher()
    for _ in range(6000):
        buf.push(rec("x"))
    await forwarder(buf, pub).send_round()
    assert len(pub.sent) == 10 and len(buf) == 1000


async def test_failure_warns_once_per_outage_without_feedback(caplog):
    # Mimic production: the handler is attached to the root logger.
    handler = logs.install_forwarding(logging.INFO)
    logging.getLogger().addHandler(handler)
    logging.getLogger().setLevel(logging.INFO)
    buf = handler.buffer
    pub = FakePublisher()
    fw = forwarder(buf, pub)
    pub.fail = True
    with caplog.at_level(logging.INFO, logger="hash_service.runtime.logs"):
        for _ in range(3):
            buf.push(rec("lost"))
            await fw.send_round()
        warnings = [r for r in caplog.records if r.levelno == logging.WARNING]
        assert len(warnings) == 1
        # Neither the warning nor anything else of the forwarder ends up in the buffer.
        assert len(buf) == 0
        pub.fail = False
        buf.push(rec("after"))
        await fw.send_round()
        assert any(r.getMessage() == "log forwarding resumed" for r in caplog.records)
    assert len(buf) == 0
    batch = pub.sent[0][1]
    assert batch.dropped == 3
    assert [r.message for r in batch.records] == ["after"]


async def test_send_timeout_drops_batch(monkeypatch):
    monkeypatch.setattr(logs, "SEND_TIMEOUT_S", 0.05)
    buf, pub = LogBuffer(), FakePublisher()
    pub.hang = True
    buf.push(rec("x"))
    fw = forwarder(buf, pub)
    await fw.send_round()
    assert buf.dropped == 1


async def test_disconnected_keeps_records():
    buf, pub = LogBuffer(), FakePublisher()
    buf.push(rec("x"))
    await forwarder(buf, pub, is_connected=lambda: False).send_round()
    assert len(buf) == 1 and pub.sent == []


async def test_run_flushes_on_stop():
    buf, pub = LogBuffer(), FakePublisher()
    stop = asyncio.Event()
    task = asyncio.create_task(forwarder(buf, pub).run(stop))
    buf.push(rec("one"))
    for _ in range(100):
        if pub.sent:
            break
        await asyncio.sleep(0.02)
    assert len(pub.sent) == 1
    buf.push(rec("last"))
    stop.set()
    await asyncio.wait_for(task, 2)
    assert [r.message for _, p, _ in pub.sent for r in p.records] == ["one", "last"]


async def test_final_flush_skipped_when_disconnected():
    buf, pub = LogBuffer(), FakePublisher()
    pub.hang = True
    stop = asyncio.Event()
    stop.set()
    buf.push(rec("x"))
    await asyncio.wait_for(forwarder(buf, pub, is_connected=lambda: False).run(stop), 1)


async def test_final_flush_is_bounded(monkeypatch):
    monkeypatch.setattr(logs, "FINAL_FLUSH_TIMEOUT_S", 0.05)
    buf, pub = LogBuffer(), FakePublisher()
    pub.hang = True
    stop = asyncio.Event()
    stop.set()
    buf.push(rec("x"))
    await asyncio.wait_for(forwarder(buf, pub).run(stop), 1)
