import pytest

from hash_service.runtime import ConfigError, parse_config


def test_none_gives_defaults():
    cfg = parse_config(None)
    assert cfg.hashing.sample_interval_s == 1.0
    assert cfg.matching.distance_tolerance == 31


def test_partial_override_keeps_other_defaults():
    cfg = parse_config(b'{"matching": {"distance_tolerance": 20}}')
    assert cfg.matching.distance_tolerance == 20
    assert cfg.matching.quality_tolerance == 50
    assert cfg.hashing.sample_interval_s == 1.0


@pytest.mark.parametrize(
    "raw", [b"nope", b"[]", b'{"matching": {"distance_tolerance": "x"}}', b'{"unknown": 1}']
)
def test_invalid_raises(raw):
    with pytest.raises(ConfigError):
        parse_config(raw)
