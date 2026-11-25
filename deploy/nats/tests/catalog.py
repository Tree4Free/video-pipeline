"""Erwartete Rechtematrix aus dem Event-Katalog.

Quelle ist der maschinenlesbare Katalog `schemas/catalog.json` (Design-Doc 4.3):
Erzeuger, Verbraucher und Stream je Subject. Die Tests prüfen, dass der laufende
Server mit deploy/nats/nats.conf genau diese Rechte durchsetzt. Ändert sich der
Katalog, schlagen die Tests fehl, bis nats.conf angepasst ist.

Ergänzt werden nur Regeln, die nicht im Katalog stehen:

- Die Web-UI spricht nie direkt mit NATS; ihre Commands setzt der Catalog ab
  (im Katalog bereits als Erzeuger `catalog` eingetragen).
- Der Catalog liest den gesamten Stream VP_EVENTS (Event-Log, Design-Doc 8.1).
- Request/Reply-Abfragen beim Catalog (`vp.catalog.*`, Issue #12) sind noch
  nicht im Katalog; sie stehen unten in REQUEST_REPLY.
"""

from __future__ import annotations

import json
from dataclasses import dataclass
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[3]
CATALOG_JSON = REPO_ROOT / "schemas" / "catalog.json"

ANALYZER = "analyzer"
HASH_WORKER = "hash-worker"
MATCHER = "matcher"
ENCODER = "encoder"
SORTER = "sorter"
CATALOG = "catalog"

SERVICE_USERS = (ANALYZER, HASH_WORKER, MATCHER, ENCODER, SORTER, CATALOG)

# Beispiel-Profil für vp.encode.requested.<profil>
PROFILE = "av1-svt-essential"


@dataclass(frozen=True)
class Subject:
    name: str
    producers: frozenset[str]
    consumers: frozenset[str]
    # JetStream-Stream, in dem das Subject liegt; None = Core-NATS ohne
    # Persistenz (progress, heartbeat, Request/Reply)
    stream: str | None


def _load_catalog() -> tuple[Subject, ...]:
    entries = json.loads(CATALOG_JSON.read_text(encoding="utf-8"))["entries"]
    users = set(SERVICE_USERS)
    result = []
    for e in entries:
        result.append(
            Subject(
                e["subject"].replace("<profil>", PROFILE),
                # Benutzer, die es noch nicht gibt (download, Phase 2), fallen weg
                frozenset(e["producers"]) & users,
                frozenset(e["consumers"]) & users,
                e["stream"],
            )
        )
    return tuple(result)


# Abfragen beim Catalog per Request/Reply (Issue #12); „Verbraucher“ = Responder.
# Fragende Services nach Design-Doc 5.7, 7.3, 8.1.
REQUEST_REPLY: tuple[Subject, ...] = (
    Subject(
        "vp.catalog.hashes.export", frozenset({MATCHER}), frozenset({CATALOG}), None
    ),
    Subject(
        "vp.catalog.video.get",
        frozenset({ANALYZER, ENCODER, SORTER}),
        frozenset({CATALOG}),
        None,
    ),
    Subject("vp.catalog.artists.list", frozenset({SORTER}), frozenset({CATALOG}), None),
)

CATALOG_SUBJECTS: tuple[Subject, ...] = _load_catalog() + REQUEST_REPLY

STREAMS = ("VP_EVENTS", "VP_HASH", "VP_ENCODE")
KV_BUCKET = "vp-config"
# Schlüssel im Bucket vp-config (schemas/config, Issue #2): je Service einer;
# Worker und Matcher teilen sich den Schlüssel des Hash-Service.
CONFIG_KEYS = {
    ANALYZER: "analyzer",
    HASH_WORKER: "hash-service",
    MATCHER: "hash-service",
    ENCODER: "encoder",
    SORTER: "sorter",
    CATALOG: "catalog",
}


def may_consume(user: str, s: Subject) -> bool:
    """Darf `user` das Subject lesen (Consumer bzw. Core-Abo)?"""
    if user == CATALOG and s.stream == "VP_EVENTS":
        return True
    return user in s.consumers


def subjects_in(stream: str | None) -> list[Subject]:
    return [s for s in CATALOG_SUBJECTS if s.stream == stream]


def subject_matches(pattern: str, subject: str) -> bool:
    """NATS-Wildcard-Abgleich (`*` = ein Token, `>` = Rest)."""
    p_tokens = pattern.split(".")
    s_tokens = subject.split(".")
    for i, p in enumerate(p_tokens):
        if p == ">":
            return len(s_tokens) > i
        if i >= len(s_tokens):
            return False
        if p != "*" and p != s_tokens[i]:
            return False
    return len(p_tokens) == len(s_tokens)
