import json

import pytest

from hash_service.runtime import STREAMS

from .conftest import NATS_DIR


@pytest.mark.parametrize("name", ["VP_EVENTS", "VP_HASH", "VP_ENCODE"])
def test_streams_match_reference_json(name):
    ref = json.loads((NATS_DIR / "jetstream" / f"{name}.json").read_text(encoding="utf-8"))
    cfg = STREAMS[name]
    assert cfg.name == ref["name"]
    assert cfg.description == ref["description"]
    assert cfg.subjects == ref["subjects"]
    assert cfg.retention.value == ref["retention"]
    assert cfg.storage.value == ref["storage"]
    assert cfg.discard.value == ref["discard"]
    assert cfg.num_replicas == ref["num_replicas"]
    assert cfg.max_consumers == ref["max_consumers"]
    assert cfg.max_msgs == ref["max_msgs"]
    assert cfg.max_bytes == ref["max_bytes"]
    assert cfg.max_msg_size == ref["max_msg_size"]
    assert cfg.max_msgs_per_subject == ref["max_msgs_per_subject"]
    assert cfg.max_age == ref["max_age"]
    assert cfg.duplicate_window == ref["duplicate_window"] / 1e9
    assert cfg.allow_direct == ref["allow_direct"]
    assert cfg.deny_delete == ref["deny_delete"]
    assert cfg.deny_purge == ref["deny_purge"]
