"""Rechte in `nats.conf` ohne laufenden Server prüfen (#76).

- Drift: die generierten Blöcke entsprechen `schemas/catalog.json` plus Namensregel.
- Die Rechte in der Datei lassen nur feste Consumer-Namen zu (Auswertung der erlaubten
  Subjects mit NATS-Wildcard-Regeln), `STREAM.UPDATE` nur für den Catalog.

Die Tests mit echtem Server stehen in `test_permissions.py`.
"""

from __future__ import annotations

import re
import uuid

import gen_permissions as gen
import pytest
from catalog import (
    CATALOG,
    CATALOG_SUBJECTS,
    SERVICE_USERS,
    STREAMS,
    consumer_name_for,
    may_core_subscribe,
    subject_matches,
)

CONF = gen.NATS_CONF.read_text(encoding="utf-8")


def parse_permissions(conf: str) -> dict[str, dict[str, list[str]]]:
    """`{user: {"publish": [...], "subscribe": [...]}}` (nur `allow`-Listen, ohne Kommentare)."""
    text = "\n".join(
        line for line in conf.splitlines() if not line.strip().startswith("#")
    )
    result = {}
    for block in re.split(r"(?=^\s*user:\s)", text, flags=re.MULTILINE)[1:]:
        user = re.match(r"\s*user:\s*(\S+)", block).group(1)
        perms = {}
        for kind in ("publish", "subscribe"):
            m = re.search(rf"{kind}:\s*\{{\s*allow:\s*\[(.*?)\]", block, re.DOTALL)
            perms[kind] = re.findall(r'"([^"]+)"', m.group(1)) if m else []
        result[user] = perms
    return result


PERMS = parse_permissions(CONF)


def may_publish(user: str, subject: str) -> bool:
    return any(subject_matches(p, subject) for p in PERMS[user]["publish"])


def may_subscribe(user: str, subject: str) -> bool:
    return any(subject_matches(p, subject) for p in PERMS[user]["subscribe"])


def test_generated_blocks_match_catalog():
    """Driftschutz: `python3 deploy/nats/gen_permissions.py` ausführen, wenn das fehlschlägt."""
    assert gen.render(CONF) == CONF


@pytest.mark.parametrize(
    ("service", "subject", "expected"),
    [  # dieselben Beispiele wie in Rust (`consumer_name_examples`) und Python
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
def test_consumer_name_rule_matches_rust_and_python(service, subject, expected):
    assert gen.consumer_name(service, subject) == expected


def test_all_users_have_generated_blocks():
    for user in SERVICE_USERS:
        assert f"# BEGIN generated consumers {user} " in CONF, user


@pytest.mark.parametrize("user", SERVICE_USERS)
def test_own_consumers_allowed_foreign_denied(user):
    own = gen.consumers_of(user)
    own_names = {(stream, name) for stream, name, _ in own}
    for stream, name, filt in own:
        concrete = filt.replace("*", "av1-svt-essential")
        concrete_name = name.replace("*", "encoder-encode-requested-av1-svt-essential")
        assert may_publish(
            user, f"$JS.API.CONSUMER.CREATE.{stream}.{concrete_name}.{concrete}"
        )
        assert may_publish(user, f"$JS.API.CONSUMER.INFO.{stream}.{concrete_name}")
        assert may_publish(user, f"$JS.API.CONSUMER.MSG.NEXT.{stream}.{concrete_name}")
        assert may_publish(user, f"$JS.ACK.{stream}.{concrete_name}.1.2.3.4.0")
    # fremde Namen (auch mit erlaubtem Filter) und zufällige Namen
    for other in SERVICE_USERS:
        for stream, name, filt in gen.consumers_of(other):
            if (stream, name) in own_names or "*" in name:
                continue
            assert not may_publish(user, f"$JS.API.CONSUMER.INFO.{stream}.{name}"), (
                user,
                name,
            )
            assert not may_publish(
                user, f"$JS.API.CONSUMER.MSG.NEXT.{stream}.{name}"
            ), (user, name)
            assert not may_publish(user, f"$JS.ACK.{stream}.{name}.1.2.3.4.0"), (
                user,
                name,
            )
            for _, _, own_filter in own:
                if "*" in own_filter:
                    continue
                assert not may_publish(
                    user, f"$JS.API.CONSUMER.CREATE.{stream}.{name}.{own_filter}"
                ), (user, name, own_filter)
    rnd = f"{user}-{uuid.uuid4().hex[:8]}"
    for stream, _, filt in own:
        if stream == "VP_ENCODE":  # Profilname = Name, nur der Encoder hat dort Rechte
            continue
        assert not may_publish(
            user, f"$JS.API.CONSUMER.CREATE.{stream}.{rnd}.{filt}"
        ), user
        assert not may_publish(user, f"$JS.API.CONSUMER.MSG.NEXT.{stream}.{rnd}")


@pytest.mark.parametrize("user", SERVICE_USERS)
def test_no_wildcard_consumer_names_except_encode_profiles(user):
    for rule in PERMS[user]["publish"]:
        m = re.match(
            r"\$JS\.(?:API\.CONSUMER\.[A-Z.]+|ACK)\.(VP_[A-Z]+)\.([^.]+)", rule
        )
        if not m:
            continue
        stream, name = m.groups()
        if name in ("*", ">"):
            assert stream == "VP_ENCODE" and user == "encoder", (user, rule)


@pytest.mark.parametrize("user", SERVICE_USERS)
def test_only_catalog_may_update_streams(user):
    for stream in (*STREAMS, "KV_vp-config"):
        assert may_publish(user, f"$JS.API.STREAM.UPDATE.{stream}") == (
            user == CATALOG and stream != "OTHER"
        ), (user, stream)
    assert may_publish(user, "$JS.API.STREAM.INFO.VP_EVENTS")
    assert not may_publish(user, "$JS.API.STREAM.DELETE.VP_EVENTS")
    assert not may_publish(user, "$JS.API.STREAM.PURGE.VP_EVENTS")


@pytest.mark.parametrize("user", SERVICE_USERS)
def test_every_catalog_consumer_is_covered(user):
    """Jedes Subject, das der Service laut Katalog verbraucht, ist lesbar: per festem
    Consumer oder (Broadcast, nicht persistent) per Core-Abo."""
    for s in CATALOG_SUBJECTS:
        name = consumer_name_for(user, s)
        if name is not None:
            assert may_publish(
                user, f"$JS.API.CONSUMER.CREATE.{s.stream}.{name}.{s.name}"
            ) or (
                user == CATALOG
                and may_publish(user, f"$JS.API.CONSUMER.CREATE.{s.stream}.{name}.vp.>")
            ), (user, s.name)
        assert may_subscribe(user, s.name) == may_core_subscribe(user, s), (
            user,
            s.name,
        )
