from hash_service.models import ServicePauseV1
from hash_service.runtime import (
    EventContext,
    MemoryProcessedStore,
    Source,
    build_envelope,
    envelope_to_json,
)
from hash_service.runtime.broadcast import handle_message


def _pause_bytes() -> bytes:
    cmd = ServicePauseV1.model_validate({"service": "hash-worker", "requested_by": "admin"})
    env = build_envelope(cmd, Source("catalog", "h"), EventContext())
    return envelope_to_json(env)


async def test_handler_runs_once_per_event_id():
    store, calls = MemoryProcessedStore(10), []

    async def handler(incoming):
        calls.append(incoming.payload.service)

    data = _pause_bytes()
    assert await handle_message("vp.service.pause", data, ServicePauseV1, handler, store)
    assert not await handle_message("vp.service.pause", data, ServicePauseV1, handler, store)
    assert len(calls) == 1


async def test_failed_handler_is_not_marked_and_not_raised():
    store = MemoryProcessedStore(10)

    async def boom(_incoming):
        raise RuntimeError("x")

    async def ok(_incoming):
        return None

    data = _pause_bytes()
    assert not await handle_message("s", data, ServicePauseV1, boom, store)
    assert await handle_message("s", data, ServicePauseV1, ok, store)


async def test_undecodable_message_is_dropped():
    async def ok(_incoming):
        return None

    assert not await handle_message("s", b"not json", ServicePauseV1, ok, MemoryProcessedStore(1))
