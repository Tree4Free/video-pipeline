from dataclasses import replace

import pytest

from hash_service.runtime.consumer import ConsumerSpec


def test_default_specs_valid() -> None:
    ConsumerSpec.durable("matcher", "vp.match.requested")
    ConsumerSpec.work_queue("hash-worker", "vp.hash.requested")


def test_max_deliver_not_above_backoff_rejected() -> None:
    spec = ConsumerSpec.durable("matcher", "vp.match.requested")
    with pytest.raises(ValueError):
        replace(spec, max_deliver=len(spec.backoff))


def test_unlimited_and_empty_backoff_valid() -> None:
    spec = ConsumerSpec.durable("matcher", "vp.match.requested")
    replace(spec, max_deliver=-1)
    replace(spec, max_deliver=1, backoff=())
    with pytest.raises(ValueError):
        replace(spec, max_deliver=0, backoff=())
