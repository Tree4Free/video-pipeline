from hash_service.models import ServicePauseV1, ServiceResumeV1
from hash_service.runtime import command_applies


def pause(service="hash-worker", instance=None):
    return ServicePauseV1.model_validate(
        {"service": service, "instance": instance, "requested_by": "admin"}
    )


def test_command_applies_all_instances():
    assert command_applies(pause(), "hash-worker", "hash-worker@a")


def test_command_applies_specific_instance():
    assert command_applies(pause(instance="hash-worker@a"), "hash-worker", "hash-worker@a")
    assert not command_applies(pause(instance="hash-worker@b"), "hash-worker", "hash-worker@a")


def test_command_applies_other_service():
    assert not command_applies(pause(service="matcher"), "hash-worker", "hash-worker@a")
    resume = ServiceResumeV1.model_validate({"service": "matcher", "requested_by": "admin"})
    assert not command_applies(resume, "hash-worker", "hash-worker@a")
