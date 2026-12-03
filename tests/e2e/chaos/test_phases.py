"""Phase decisions without docker: reached / keep waiting / missed."""

from __future__ import annotations

import pytest

from chaos.phases import PhaseMissed, encode_phase, event_phase, status_phase


def test_status_phase() -> None:
    assert status_phase("PROBED", ["PROBED", "HASH_QUEUED"])
    assert not status_phase("INGESTED", ["PROBED"])
    with pytest.raises(PhaseMissed):
        status_phase("HASHED", ["PROBED"])
    with pytest.raises(PhaseMissed):
        status_phase("STORED", ["SORT_QUEUED"])
    with pytest.raises(PhaseMissed):
        status_phase("DUPLICATE", ["HASHED"])


def enc(status: str, encode_status: str) -> dict:
    return {"status": status, "encode_status": encode_status}


def test_encode_phase() -> None:
    assert not encode_phase(enc("SORT_QUEUED", "NONE"), ["QUEUED"])  # not stored yet
    assert not encode_phase(enc("STORED", "NONE"), ["QUEUED"])  # stored, encode follows
    assert encode_phase(enc("STORED", "QUEUED"), ["QUEUED"])
    assert encode_phase(enc("STORED", "ENCODING"), ["ENCODING"])
    assert not encode_phase(enc("STORED", "QUEUED"), ["ENCODING"])
    for status in ("DONE", "FAILED", "SKIPPED", "EXCLUDED"):
        with pytest.raises(PhaseMissed):
            encode_phase(enc("STORED", status), ["ENCODING"])
    with pytest.raises(PhaseMissed):
        encode_phase(enc("STORED", "ENCODING"), ["QUEUED"])
    with pytest.raises(PhaseMissed):
        encode_phase(enc("REJECTED", "NONE"), ["QUEUED"])


def test_event_phase() -> None:
    assert not event_phase({"sort.completed"}, "verify.completed")
    assert event_phase({"encode.scheduled", "verify.completed"}, "verify.completed")
    with pytest.raises(PhaseMissed):
        event_phase({"verify.completed", "library.reencoded"}, "verify.completed")
