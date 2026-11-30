from hash_service.devfaults import fault_for, marker

NAME = f"E2E hash-fail {marker('hash')} - Titel.mp4"


def test_no_effect_without_env() -> None:
    assert not fault_for(NAME, "hash", {})
    assert not fault_for(NAME, "hash", {"VP_DEV_FAULTS": "0"})
    assert not fault_for(NAME, "hash", {"VP_DEV_FAULTS": "true"})


def test_fires_with_env_and_marker() -> None:
    assert fault_for(NAME, "hash", {"VP_DEV_FAULTS": "1"})


def test_requires_matching_marker() -> None:
    env = {"VP_DEV_FAULTS": "1"}
    assert not fault_for("E2E plain - Titel.mp4", "hash", env)
    assert not fault_for(NAME, "verify", env)
