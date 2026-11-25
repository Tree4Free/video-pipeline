import json

import pytest

from hash_service.models import HashRequestedV1, VideoHashedV1
from hash_service.runtime import (
    EventContext,
    InvalidEnvelope,
    InvalidPayload,
    Source,
    UnsupportedVersion,
    WrongType,
    build_envelope,
    decode,
    envelope_to_json,
)

from .test_envelope import SCHEMAS

DATA = json.loads((SCHEMAS / "examples/hash.requested.v1.json").read_text(encoding="utf-8"))["data"]


def _msg(**override) -> bytes:
    env = build_envelope(
        HashRequestedV1.model_validate(DATA), Source("hash-worker", "h"), EventContext()
    )
    obj = json.loads(envelope_to_json(env))
    obj.update(override)
    return json.dumps(obj).encode()


def test_roundtrip():
    incoming = decode(_msg(), HashRequestedV1)
    assert incoming.payload.video_id.root.root == DATA["video_id"]
    assert incoming.envelope.type == "hash.requested"


def test_invalid_envelope():
    with pytest.raises(InvalidEnvelope):
        decode(b"not json", HashRequestedV1)
    with pytest.raises(InvalidEnvelope):
        decode(_msg(id="bad"), HashRequestedV1)


def test_wrong_type():
    with pytest.raises(WrongType):
        decode(_msg(), VideoHashedV1)


def test_unsupported_version():
    with pytest.raises(UnsupportedVersion):
        decode(_msg(version=2), HashRequestedV1)


def test_invalid_payload():
    with pytest.raises(InvalidPayload):
        decode(_msg(data={"video_id": "x"}), HashRequestedV1)


def test_upgrade_previous_version(monkeypatch):
    # Es gibt nur v1; simuliert „aktuell = v2“ über einen Katalogeintrag mit höherer Version.
    import importlib
    from dataclasses import replace

    decode_mod = importlib.import_module("hash_service.runtime.decode")

    entry = decode_mod.entry_for(HashRequestedV1)
    monkeypatch.setattr(decode_mod, "entry_for", lambda _m: replace(entry, version=2))
    old = {k: v for k, v in DATA.items() if k != "path"} | {"old_path": DATA["path"]}
    upgrades = {
        1: lambda d: {**{k: v for k, v in d.items() if k != "old_path"}, "path": d["old_path"]}
    }
    incoming = decode(_msg(version=1, data=old), HashRequestedV1, upgrades)
    assert incoming.payload.path.root == DATA["path"]
    with pytest.raises(UnsupportedVersion):
        decode(_msg(version=1, data=old), HashRequestedV1)
