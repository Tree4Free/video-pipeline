"""Erwartete Rechtematrix aus dem Event-Katalog.

Quelle ist der maschinenlesbare Katalog `schemas/catalog.json` (Design-Doc 4.3):
Erzeuger, Verbraucher und Stream je Subject. Die Tests prüfen, dass der laufende
Server mit deploy/nats/nats.conf genau diese Rechte durchsetzt. Ändert sich der
Katalog, schlagen die Tests fehl, bis nats.conf angepasst ist.

Ergänzt werden nur Regeln, die nicht im Katalog stehen:

- Die Web-UI spricht nie direkt mit NATS; ihre Commands setzt der Catalog ab
  (im Katalog bereits als Erzeuger `catalog` eingetragen).
- Der Catalog liest den gesamten Stream VP_EVENTS (Event-Log, Design-Doc 8.1).
- Request/Reply-Abfragen (`vp.catalog.*` beim Catalog, `vp.matcher.recheck` beim Matcher) stehen im Katalog unter
  `queries` (Issue #103) und landen hier in REQUEST_REPLY.
"""

from __future__ import annotations

import importlib
import json
import sys
from dataclasses import dataclass
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(REPO_ROOT / "deploy" / "nats"))

# Imported after the sys.path entry above.
gen_permissions = importlib.import_module("gen_permissions")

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


SERVICE_PLACEHOLDER = "<service>"


def _load_catalog() -> tuple[Subject, ...]:
    entries = json.loads(CATALOG_JSON.read_text(encoding="utf-8"))["entries"]
    users = set(SERVICE_USERS)
    result = []
    for e in entries:
        producers = frozenset(e["producers"]) & users
        consumers = frozenset(e["consumers"]) & users
        if SERVICE_PLACEHOLDER in e["subject"]:
            # vp.log.batch.<service>: jeder Service darf nur sein eigenes Subject senden (#366)
            for service in sorted(producers):
                result.append(
                    Subject(
                        e["subject"].replace(SERVICE_PLACEHOLDER, service),
                        frozenset({service}),
                        consumers,
                        e["stream"],
                    )
                )
            continue
        result.append(
            Subject(
                e["subject"].replace("<profil>", PROFILE),
                # Benutzer, die es noch nicht gibt (download, Phase 2), fallen weg
                producers,
                consumers,
                e["stream"],
            )
        )
    return tuple(result)


# Abfragen per Request/Reply (Issue #103, Schlüssel `queries` im Katalog);
# „Verbraucher“ = Responder, „Erzeuger“ = Fragende.
def _load_queries() -> tuple[Subject, ...]:
    queries = json.loads(CATALOG_JSON.read_text(encoding="utf-8"))["queries"]
    return tuple(
        Subject(
            q["subject"], frozenset(q["requesters"]), frozenset({q["responder"]}), None
        )
        for q in queries
    )


REQUEST_REPLY: tuple[Subject, ...] = _load_queries()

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


def is_broadcast(user: str, subject: str) -> bool:
    """Liest `user` das Subject per Core-Abo (an jede Instanz), nicht per Consumer?"""
    return user in gen_permissions.BROADCAST.get(subject, ())


def may_core_subscribe(user: str, s: Subject) -> bool:
    """Core-Abo: nicht persistente Subjects, die der Service verbraucht, plus Broadcasts."""
    return (s.stream is None and user in s.consumers) or is_broadcast(user, s.name)


def consumer_name_for(user: str, s: Subject) -> str | None:
    """Fester Consumer-Name, unter dem `user` das Subject lesen darf; sonst None.

    Der Catalog liest den ganzen Event-Stream mit genau einem Consumer (`catalog-all`).
    """
    if s.stream is None:
        return None
    if user == CATALOG:
        return gen_permissions.CATALOG_CONSUMER[1] if s.stream == "VP_EVENTS" else None
    if user not in s.consumers or is_broadcast(user, s.name):
        return None
    return gen_permissions.consumer_name(user, s.name)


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
