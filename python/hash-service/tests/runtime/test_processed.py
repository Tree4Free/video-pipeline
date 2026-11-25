from hash_service.runtime import MemoryProcessedStore


async def test_lru_evicts_oldest():
    store = MemoryProcessedStore(capacity=2)
    await store.mark_processed("a")
    await store.mark_processed("b")
    assert await store.is_processed("a")  # a ist jetzt zuletzt benutzt
    await store.mark_processed("c")  # verdrängt b
    assert await store.is_processed("a")
    assert not await store.is_processed("b")
    assert await store.is_processed("c")
