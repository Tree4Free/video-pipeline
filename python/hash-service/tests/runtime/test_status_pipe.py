"""`VP_STATUS_PIPE`: line format, 16 KiB rule, non-blocking behaviour (#303)."""

from __future__ import annotations

import json
import os
import time
from pathlib import Path

import pytest

from hash_service.runtime.status_pipe import (
    STATUS_LINE_MAX_BYTES,
    StatusMirror,
    encode_line,
    status_pipe_from_env,
)

VECTORS = (
    Path(__file__).resolve().parents[4]
    / "crates"
    / "common"
    / "tests"
    / "fixtures"
    / "status_pipe"
    / "vectors.json"
)
_doc = json.loads(VECTORS.read_text(encoding="utf-8"))

pytestmark = pytest.mark.skipif(not hasattr(os, "mkfifo"), reason="needs FIFOs")


def test_vectors_file_matches_limit():
    assert _doc["max_bytes"] == STATUS_LINE_MAX_BYTES


@pytest.mark.parametrize("vector", _doc["vectors"], ids=lambda v: v["name"])
def test_shared_vectors(vector):
    event = json.loads(json.dumps(vector["envelope"]))
    if (n := vector.get("data_filler_chars")) is not None:
        event["data"]["filler"] = vector.get("data_filler_char", "x") * n
    if (n := vector.get("subject_filler_chars")) is not None:
        event["subject"] = "video/" + "a" * n
    body = json.dumps(event, ensure_ascii=False, separators=(",", ":")).encode()
    line = encode_line(vector["subject"], body)
    expect = vector["expect"]
    if expect == "dropped":
        assert line is None
        return
    assert line is not None
    assert len(line) <= STATUS_LINE_MAX_BYTES
    assert line.endswith(b"\n")
    assert line.count(b"\n") == 1
    if expect == "full":
        expected = {"subject": vector["subject"], "event": event}
    else:
        assert expect == "data_omitted"
        expected = {
            "subject": vector["subject"],
            "event": {**event, "data": None},
            "data_omitted": True,
        }
    assert json.loads(line) == expected


def _fifo(tmp_path: Path, name: str = "status") -> Path:
    path = tmp_path / name
    os.mkfifo(path)
    return path


def _read_line(fd: int, timeout: float = 5.0) -> bytes:
    deadline = time.monotonic() + timeout
    buf = b""
    while not buf.endswith(b"\n"):
        assert time.monotonic() < deadline, f"no line, got {buf!r}"
        try:
            chunk = os.read(fd, 4096)
        except BlockingIOError:
            time.sleep(0.01)
            continue
        buf += chunk
    return buf


def _envelope(filler: int = 0) -> bytes:
    event = {
        "id": "01JD7W0000000000000000000A",
        "source": "hash-worker@nas",
        "time": "2026-01-01T00:00:00.000Z",
        "type": "service.heartbeat",
        "version": 1,
        "data": {"service": "hash-worker", "filler": "y" * filler},
    }
    return json.dumps(event, separators=(",", ":")).encode()


def test_mirrors_line_in_order(tmp_path):
    fifo = _fifo(tmp_path)
    reader = os.open(fifo, os.O_RDONLY | os.O_NONBLOCK)
    try:
        mirror = StatusMirror.open(fifo)
        assert mirror is not None
        mirror.mirror("vp.service.heartbeat", _envelope())
        parsed = json.loads(_read_line(reader))
        assert parsed["subject"] == "vp.service.heartbeat"
        assert parsed["event"]["id"] == "01JD7W0000000000000000000A"
    finally:
        os.close(reader)


def test_open_failures_give_none(tmp_path):
    assert StatusMirror.open(tmp_path / "missing") is None
    regular = tmp_path / "regular"
    regular.write_bytes(b"")
    assert StatusMirror.open(regular) is None
    # FIFO without a reader: ENXIO, must not hang.
    start = time.monotonic()
    assert StatusMirror.open(_fifo(tmp_path, "noreader")) is None
    assert time.monotonic() - start < 2


def test_open_rejects_relative_path():
    with pytest.raises(ValueError):
        StatusMirror.open(Path("relative/pipe"))


def test_full_pipe_never_blocks(tmp_path):
    fifo = _fifo(tmp_path)
    reader = os.open(fifo, os.O_RDONLY | os.O_NONBLOCK)  # never read
    try:
        mirror = StatusMirror.open(fifo)
        assert mirror is not None
        body = _envelope(filler=2000)
        start = time.monotonic()
        for _ in range(10_000):
            mirror.mirror("vp.service.heartbeat", body)
        assert time.monotonic() - start < 1
        assert mirror.dropped > 0
    finally:
        os.close(reader)


def test_closed_reader_disables_mirror(tmp_path):
    fifo = _fifo(tmp_path)
    reader = os.open(fifo, os.O_RDONLY | os.O_NONBLOCK)
    mirror = StatusMirror.open(fifo)
    assert mirror is not None
    os.close(reader)
    deadline = time.monotonic() + 5
    while not mirror.disabled:
        assert time.monotonic() < deadline, "mirror not disabled"
        mirror.mirror("vp.service.heartbeat", _envelope())
        time.sleep(0.01)
    mirror.mirror("vp.service.heartbeat", _envelope())  # no-op, no exception


def test_fd_is_not_inherited(tmp_path):
    fifo = _fifo(tmp_path)
    reader = os.open(fifo, os.O_RDONLY | os.O_NONBLOCK)
    try:
        mirror = StatusMirror.open(fifo)
        assert mirror is not None
        assert not os.get_inheritable(mirror._fd)
    finally:
        os.close(reader)


def test_status_pipe_from_env():
    assert status_pipe_from_env({}) is None
    assert status_pipe_from_env({"VP_STATUS_PIPE": ""}) is None
    assert status_pipe_from_env({"VP_STATUS_PIPE": "  "}) is None
    assert status_pipe_from_env({"VP_STATUS_PIPE": "/tmp/x"}) == Path("/tmp/x")
    with pytest.raises(ValueError):
        status_pipe_from_env({"VP_STATUS_PIPE": "rel/path"})


def _drain(fd: int) -> bytes:
    buf = b""
    while True:
        try:
            chunk = os.read(fd, 65536)
        except BlockingIOError:
            return buf
        if not chunk:
            return buf
        buf += chunk


def test_close_flushes_queued_lines(tmp_path):
    fifo = _fifo(tmp_path)
    reader = os.open(fifo, os.O_RDONLY | os.O_NONBLOCK)
    try:
        mirror = StatusMirror.open(fifo)
        assert mirror is not None
        for i in range(100):
            envelope = json.loads(_envelope())
            envelope["data"]["n"] = i
            mirror.mirror("vp.service.heartbeat", json.dumps(envelope).encode())
        mirror.close()
        lines = _drain(reader).splitlines()
        assert [json.loads(x)["event"]["data"]["n"] for x in lines] == list(range(100))
    finally:
        os.close(reader)


def test_close_returns_within_timeout_when_reader_stalls(tmp_path):
    fifo = _fifo(tmp_path)
    reader = os.open(fifo, os.O_RDONLY | os.O_NONBLOCK)  # never read
    try:
        mirror = StatusMirror.open(fifo)
        assert mirror is not None
        body = _envelope(filler=2000)
        for _ in range(1000):
            mirror.mirror("vp.service.heartbeat", body)
        start = time.monotonic()
        mirror.close(timeout=0.3)
        assert time.monotonic() - start < 2
    finally:
        os.close(reader)


def test_close_is_idempotent_and_mirror_is_noop_afterwards(tmp_path):
    fifo = _fifo(tmp_path)
    reader = os.open(fifo, os.O_RDONLY | os.O_NONBLOCK)
    try:
        mirror = StatusMirror.open(fifo)
        assert mirror is not None
        mirror.close()
        mirror.close()
        mirror.mirror("vp.service.heartbeat", _envelope())
        assert mirror.dropped == 0
        assert _drain(reader) == b""
    finally:
        os.close(reader)


def test_close_after_write_error(tmp_path):
    fifo = _fifo(tmp_path)
    reader = os.open(fifo, os.O_RDONLY | os.O_NONBLOCK)
    mirror = StatusMirror.open(fifo)
    assert mirror is not None
    os.close(reader)
    deadline = time.monotonic() + 5
    while not mirror.disabled:
        assert time.monotonic() < deadline, "mirror not disabled"
        mirror.mirror("vp.service.heartbeat", _envelope())
        time.sleep(0.01)
    start = time.monotonic()
    mirror.close()
    assert time.monotonic() - start < 1
