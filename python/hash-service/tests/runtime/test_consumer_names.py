import pytest

from hash_service.runtime import ConsumerSpec, consumer_name


@pytest.mark.parametrize(
    ("service", "subject", "expected"),
    [
        ("analyzer", "vp.match.completed", "analyzer-match-completed"),
        (
            "encoder",
            "vp.encode.requested.av1_svt_essential",
            "encoder-encode-requested-av1-svt-essential",
        ),
        ("hash-worker", "vp.hash.requested", "hash-worker-hash-requested"),
        ("sorter", "vp.job.>", "sorter-job-all"),
        ("encoder", "vp.encode.requested.*", "encoder-encode-requested-any"),
        ("matcher", "vp.video.hashed", "matcher-video-hashed"),
    ],
)
def test_consumer_name_matches_rust(service, subject, expected):
    assert consumer_name(service, subject) == expected


def test_spec_constructors():
    d = ConsumerSpec.durable("matcher", "vp.video.hashed")
    assert (d.stream, d.name) == ("VP_EVENTS", "matcher-video-hashed")
    assert d.max_deliver > len(d.backoff)
    w = ConsumerSpec.work_queue("hash-worker", "vp.hash.requested")
    assert w.stream == "VP_HASH"
    cfg = d.to_config()
    assert cfg.name == cfg.durable_name == d.name
    assert cfg.backoff == [1.0, 5.0, 30.0, 120.0, 600.0]
