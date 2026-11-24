"""Event-Katalog (Design-Doc 4.3) als erwartete Rechtematrix.

Diese Tabelle ist bewusst unabhängig von nats.conf geschrieben: Die Tests prüfen,
dass der laufende Server genau diese Rechte durchsetzt. Ändert sich der Katalog,
werden hier und in nats.conf die Rechte angepasst.

Die Web-UI spricht nie direkt mit NATS; ihre Commands setzt der Catalog ab
(„UI → Catalog“). Darum steht dort, wo im Katalog „UI“ als Erzeuger genannt ist,
hier `catalog`.
"""

from __future__ import annotations

from dataclasses import dataclass

ANALYZER = "analyzer"
HASH_WORKER = "hash-worker"
MATCHER = "matcher"
ENCODER = "encoder"
SORTER = "sorter"
CATALOG = "catalog"

SERVICE_USERS = (ANALYZER, HASH_WORKER, MATCHER, ENCODER, SORTER, CATALOG)
# Services, die nicht der Catalog sind (Verbraucher von „alle“/„betroffener Service“)
WORKERS = frozenset({ANALYZER, HASH_WORKER, MATCHER, ENCODER, SORTER})
ALL = frozenset(SERVICE_USERS)

# Beispiel-Profil für vp.encode.requested.<profil>
PROFILE = "av1-svt-essential"


@dataclass(frozen=True)
class Subject:
    name: str
    producers: frozenset[str]
    consumers: frozenset[str]
    # JetStream-Stream, in dem das Subject liegt; None = Core-NATS ohne
    # Persistenz (progress, heartbeat, Pause/Resume, Request/Reply)
    stream: str | None = "VP_EVENTS"


def _s(name, producers, consumers, stream="VP_EVENTS"):
    return Subject(name, frozenset(producers), frozenset(consumers), stream)


CATALOG_SUBJECTS: tuple[Subject, ...] = (
    _s("vp.file.available", {ANALYZER}, {ANALYZER}),
    _s("vp.video.ingested", {ANALYZER}, {CATALOG}),
    _s("vp.video.probed", {ANALYZER}, {CATALOG}),
    _s("vp.video.rejected", {ANALYZER, ENCODER}, {CATALOG}),
    _s("vp.hash.requested", {ANALYZER}, {HASH_WORKER}, "VP_HASH"),
    _s("vp.video.hashed", {HASH_WORKER}, {MATCHER, CATALOG}),
    _s("vp.match.completed", {MATCHER}, {ANALYZER, CATALOG}),
    _s("vp.video.unique", {ANALYZER}, {CATALOG}),
    _s("vp.video.duplicate_detected", {ANALYZER}, {CATALOG}),
    _s(f"vp.encode.requested.{PROFILE}", {ANALYZER, CATALOG}, {ENCODER}, "VP_ENCODE"),
    _s("vp.encode.started", {ENCODER}, {CATALOG}),
    _s("vp.encode.progress", {ENCODER}, {CATALOG}, None),
    _s("vp.encode.completed", {ENCODER}, {CATALOG}),
    _s("vp.encode.failed", {ENCODER}, {CATALOG}),
    _s("vp.verify.completed", {ENCODER}, {CATALOG, SORTER}),
    _s("vp.verify.failed", {ENCODER}, {CATALOG, SORTER}),
    _s("vp.sort.completed", {SORTER}, {CATALOG}),
    _s("vp.sort.unorganized", {SORTER}, {CATALOG}),
    _s("vp.sort.failed", {SORTER}, {CATALOG}),
    _s("vp.artist.added", {SORTER, CATALOG}, {SORTER, CATALOG}),
    _s("vp.artist.renamed", {SORTER, CATALOG}, {SORTER, CATALOG}),
    _s("vp.artist.merged", {SORTER, CATALOG}, {SORTER, CATALOG}),
    _s("vp.sort.assign", {CATALOG}, {SORTER}),
    _s("vp.trash.added", {SORTER, CATALOG}, {CATALOG}),
    _s("vp.trash.restored", {SORTER, CATALOG}, {CATALOG}),
    _s("vp.trash.purged", {SORTER, CATALOG}, {CATALOG}),
    _s("vp.trash.purge", {CATALOG}, {SORTER}),
    _s("vp.trash.restore", {CATALOG}, {SORTER}),
    _s("vp.duplicate.resolve", {CATALOG}, {CATALOG, ANALYZER, SORTER}),
    _s("vp.job.retry", {CATALOG}, ALL),
    _s("vp.job.cancel", {CATALOG}, ALL),
    _s("vp.config.changed", {CATALOG}, ALL),
    _s("vp.service.heartbeat", ALL, {CATALOG}, None),
    # Pause/Resume der Services über die UI (Issue #10)
    _s("vp.service.pause", {CATALOG}, WORKERS, None),
    _s("vp.service.resume", {CATALOG}, WORKERS, None),
    # Abfragen beim Catalog per Request/Reply (Issue #12); „Verbraucher“ =
    # Responder. Fragende Services nach Design-Doc 5.7, 7.3, 8.1.
    _s("vp.catalog.hashes.export", {MATCHER}, {CATALOG}, None),
    _s("vp.catalog.video.get", {ANALYZER, ENCODER, SORTER}, {CATALOG}, None),
    _s("vp.catalog.artists.list", {SORTER}, {CATALOG}, None),
)

STREAMS = ("VP_EVENTS", "VP_HASH", "VP_ENCODE")
KV_BUCKET = "vp-config"
KV_STREAM = f"KV_{KV_BUCKET}"
# Schlüssel im Bucket vp-config (Issue #2): je Service einer; Worker und
# Matcher teilen sich den Schlüssel des Hash-Service.
CONFIG_KEYS = {
    ANALYZER: "analyzer",
    HASH_WORKER: "hash-service",
    MATCHER: "hash-service",
    ENCODER: "encoder",
    SORTER: "sorter",
    CATALOG: "catalog",
}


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
