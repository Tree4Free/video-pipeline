"""Erzeugt die Consumer- und Broadcast-Rechte in `nats.conf` aus `schemas/catalog.json` (#76).

Warum generiert: Je Service gelten nur **feste Consumer-Namen** (`<service>-<subject-slug>`,
`consumer_name` in `crates/common/src/nats/consumer.rs` und
`python/hash-service/src/hash_service/runtime/consumer.py`). Die Namensliste ist lang und
fehleranfällig; sie wird deshalb aus dem Event-Katalog plus Namensregel abgeleitet.

In `nats.conf` stehen dafür Marker-Blöcke:

    # BEGIN generated consumers <service>   (in `publish.allow`)
    # BEGIN generated broadcast <service>   (in `subscribe.allow`)

Aufruf (aus dem Repo-Wurzelverzeichnis):

    python3 deploy/nats/gen_permissions.py           # schreibt nats.conf neu
    python3 deploy/nats/gen_permissions.py --check   # Exit 1 bei Abweichung (CI, Drift-Test)
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path

NATS_DIR = Path(__file__).resolve().parent
REPO_ROOT = NATS_DIR.parent.parent
CATALOG_JSON = REPO_ROOT / "schemas" / "catalog.json"
NATS_CONF = NATS_DIR / "nats.conf"

SERVICES = ("analyzer", "hash-worker", "matcher", "encoder", "sorter", "catalog")

# Core-NATS-Abos (Broadcast an jede Instanz, höchstens einmal) statt Consumer je Instanz.
# Nur Subjects, die der Service laut Katalog verbraucht UND tatsächlich so liest.
_ALL = ("analyzer", "hash-worker", "matcher", "encoder", "sorter")
BROADCAST: dict[str, tuple[str, ...]] = {
    "vp.service.pause": _ALL,
    "vp.service.resume": _ALL,
    "vp.job.retry": ("analyzer", "encoder", "sorter"),
    "vp.job.cancel": ("encoder",),
    "vp.artist.added": ("sorter",),
    "vp.artist.renamed": ("sorter",),
    "vp.artist.merged": ("sorter",),
    "vp.artist.removed": ("sorter",),
    "vp.artist.alias_added": ("sorter",),
    "vp.artist.alias_removed": ("sorter",),
}

# Der Catalog liest den gesamten Event-Stream mit genau einem Consumer
# (`crates/catalog/src/projection/consumer.rs`).
CATALOG_CONSUMER = ("VP_EVENTS", "catalog-all")

# Kurzlebiger Consumer von `vp-catalog replay` (`crates/catalog/src/replay.rs`, #175): liest
# die Historie in eine leere DB. Nur dieser Name, nur der Catalog; er darf ihn auch löschen
# (ein Rest eines abgebrochenen Laufs wird vor dem Start entfernt).
CATALOG_REPLAY_CONSUMER = ("VP_EVENTS", "catalog-replay")

# Profilnamen sind Konfiguration (Design-Doc 4.4): der Consumer-Name des Encoders je Profil ist
# zur Deploy-Zeit unbekannt. Auf VP_ENCODE darf nur der Encoder zugreifen, es bleibt `*`.
PROFILE_PLACEHOLDER = "<profil>"


def subject_slug(subject: str) -> str:
    tokens = subject.removeprefix("vp.").split(".")
    mapped = {">": "all", "*": "any"}
    return "-".join(mapped.get(t, t.replace("_", "-")) for t in tokens)


def consumer_name(service: str, subject: str) -> str:
    """`analyzer` + `vp.match.completed` → `analyzer-match-completed` (wie Rust und Python)."""
    return f"{service}-{subject_slug(subject)}"


def load_entries() -> list[dict]:
    return json.loads(CATALOG_JSON.read_text(encoding="utf-8"))["entries"]


def consumers_of(
    service: str, entries: list[dict] | None = None
) -> list[tuple[str, str, str]]:
    """(Stream, Name, Filter) der JetStream-Consumer, die `service` anlegen darf.

    Name `*` = Profilname (nur Encoder). Broadcast-Subjects entfallen (Core-Abo).
    """
    if service == "catalog":
        return [(*CATALOG_CONSUMER, "vp.>")]
    result = set()
    for e in entries if entries is not None else load_entries():
        subject, stream = e["subject"], e["stream"]
        if stream is None or service not in e["consumers"]:
            continue
        if service in BROADCAST.get(subject, ()):
            continue
        if PROFILE_PLACEHOLDER in subject:
            result.add((stream, "*", subject.replace(PROFILE_PLACEHOLDER, "*")))
        else:
            result.add((stream, consumer_name(service, subject), subject))
    return sorted(result)


def broadcast_subjects_of(service: str) -> list[str]:
    return sorted(s for s, users in BROADCAST.items() if service in users)


def consumer_rules(service: str, entries: list[dict] | None = None) -> list[str]:
    """Publish-Rechte (JetStream-API und Acks) für die festen Consumer-Namen."""
    rules: list[str] = []
    seen_names: set[tuple[str, str]] = set()
    for stream, name, filt in consumers_of(service, entries):
        if service == "catalog":
            rules.append(f"$JS.API.CONSUMER.CREATE.{stream}.{name}")
            rules.append(f"$JS.API.CONSUMER.CREATE.{stream}.{name}.>")
        else:
            rules.append(f"$JS.API.CONSUMER.CREATE.{stream}.{name}.{filt}")
        if (stream, name) in seen_names:
            continue
        seen_names.add((stream, name))
        rules.append(f"$JS.API.CONSUMER.INFO.{stream}.{name}")
        rules.append(f"$JS.API.CONSUMER.MSG.NEXT.{stream}.{name}")
        rules.append(f"$JS.ACK.{stream}.{name}.>")
    if service == "catalog":
        stream, name = CATALOG_REPLAY_CONSUMER
        rules += [
            f"$JS.API.CONSUMER.CREATE.{stream}.{name}",
            f"$JS.API.CONSUMER.CREATE.{stream}.{name}.>",
            f"$JS.API.CONSUMER.INFO.{stream}.{name}",
            f"$JS.API.CONSUMER.MSG.NEXT.{stream}.{name}",
            f"$JS.API.CONSUMER.DELETE.{stream}.{name}",
            f"$JS.ACK.{stream}.{name}.>",
        ]
    return rules


def _block(kind: str, service: str, rules: list[str], indent: str) -> str:
    lines = [
        f"{indent}# BEGIN generated {kind} {service} (deploy/nats/gen_permissions.py)"
    ]
    lines += [f'{indent}"{r}"' for r in rules]
    lines.append(f"{indent}# END generated {kind} {service}")
    return "\n".join(lines)


def render(conf: str, entries: list[dict] | None = None) -> str:
    """Ersetzt alle Marker-Blöcke in `conf`; fehlt ein Block, ist das ein Fehler."""
    entries = entries if entries is not None else load_entries()
    for kind, rules_of in (
        ("consumers", lambda s: consumer_rules(s, entries)),
        ("broadcast", broadcast_subjects_of),
    ):
        for service in SERVICES:
            if kind == "broadcast" and not broadcast_subjects_of(service):
                continue
            pattern = re.compile(
                rf"^([ \t]*)# BEGIN generated {kind} {re.escape(service)}\b.*?"
                rf"^[ \t]*# END generated {kind} {re.escape(service)}$",
                re.DOTALL | re.MULTILINE,
            )
            m = pattern.search(conf)
            if not m:
                raise SystemExit(f"nats.conf: Block 'generated {kind} {service}' fehlt")
            new = _block(kind, service, rules_of(service), m.group(1))
            conf = conf[: m.start()] + new + conf[m.end() :]
    return conf


def main(argv: list[str]) -> int:
    check = "--check" in argv
    current = NATS_CONF.read_text(encoding="utf-8")
    new = render(current)
    if new == current:
        return 0
    if check:
        print(
            "deploy/nats/nats.conf weicht vom Katalog ab: gen_permissions.py ausführen",
            file=sys.stderr,
        )
        return 1
    NATS_CONF.write_text(new, encoding="utf-8")
    print("deploy/nats/nats.conf aktualisiert")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
