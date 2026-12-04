# Schemas

Einzige Quelle der Wahrheit für alle Nachrichten (Design-Doc 3.4, 4.2, 4.3, 4.5).

```
schemas/
├── envelope.schema.json                 Event-Umschlag (Design-Doc 4.2)
├── catalog.json                         maschinenlesbarer Event-Katalog (Subject → Schema → Erzeuger/Verbraucher → Stream)
├── events/<type>.v<N>.schema.json       Payload je Event, z. B. video.ingested.v1.schema.json
├── commands/<type>.v<N>.schema.json     Payload je Command, z. B. duplicate.resolve.v1.schema.json
├── queries/<name>.{request,response}.v<N>.schema.json   Request/Reply-Abfragen (kein Umschlag)
├── defs/<name>.schema.json              gemeinsame Definitionen (per relativem $ref eingebunden)
├── examples/<type>.v<N>.json            mindestens eine vollständige Beispielnachricht (Umschlag + data) je Schema
├── examples/queries/<name>.{request,response}.v<N>.json   Beispiel je Request und Response (nur Body)
├── examples/config/<service>.json       Beispielkonfiguration je Service mit allen Defaults
├── tests/                               pytest: Metaschema, $refs, Beispiele, Negativfälle, Abgleich README ↔ catalog.json
└── config/<service>.schema.json         Konfiguration je Service (KV-Bucket vp-config)
```

## Regeln

- JSON Schema Draft 2020-12; jedes Objekt in Payloads und `defs/` hat `additionalProperties: false`.
  Bewusste Ausnahmen (nur skalare Werte): `encode-settings.params`, `service.heartbeat.capabilities.tools` und `log.batch.records[].fields`.
- Breaking Changes nur über eine neue Versionsdatei (`.v2`); Services akzeptieren aktuelle und vorherige Version (Design-Doc 11.1).
- `type` im Umschlag = NATS-Subject ohne `vp.` und ohne Routing-Suffix: `vp.video.hashed` → `video.hashed`,
  `vp.encode.requested.av1-svt-essential` → `encode.requested` (das Profil steht zusätzlich in `data.profile`),
  `vp.log.batch.analyzer` → `log.batch` (der Service steht zusätzlich in `data.service`).
- **Video-ID** = ULID, vom Analyzer beim Ingest vergeben; zugleich `correlation_id` aller Events des Videos,
  Ordnername in `work/`, `staging/`, `duplicates/`, `rejected/`, `trash/` und `subject` (`video/<id>`).
  Die INTEGER-ID der Catalog-DB taucht in Events nicht auf.
- Pfade in Events sind **logisch** (`defs/logical-path`, relativ zu `storage_root`, Design-Doc 3.3).
- Zeitstempel in UTC mit `Z`; `requested_by` in Commands = angemeldeter UI-Benutzer.
- Rust-Typen (`typify`) und Python-Modelle (`datamodel-code-generator`) werden mit `tools/codegen.sh` generiert und eingecheckt
  (`crates/common/src/generated/`, `python/hash-service/src/hash_service/models/`); die
  Subject↔Payload-Zuordnung kommt aus `catalog.json`. Nach jeder Schema-Änderung ausführen;
  der CI-Job `codegen` schlägt bei veraltetem Code fehl.

## Konfiguration

Design-Doc 4.5: je Service ein Schlüssel im KV-Bucket `vp-config` (`analyzer`, `hash-service`, `encoder`, `sorter`, `catalog`).
Alle Felder sind optional und haben einen `default` (Startwerte aus dem Design-Doc); `tests/test_config_schemas.py` prüft,
dass `examples/config/` genau diese Defaults enthält. Nicht im Schema prüfbare Bezüge prüft der Catalog beim Schreiben:
`encoder.default_profile` und `analyzer.profile_rules[].profile` → Profil in `encoder.profiles`.
Hostabhängige Einstellungen wie `storage_root` gehören nicht in den Bucket, sondern in die lokale Startkonfiguration.

## Event-Katalog

Wird von `tests/test_schemas.py` gegen `catalog.json` geprüft – bei Änderungen beide anpassen.
„Persistent“ nennt den JetStream-Stream; `nein` = Core-NATS ohne Persistenz.
Der Catalog schreibt zusätzlich alle Subjects aus `VP_EVENTS` ins Event-Log; die Tabelle nennt nur die fachlichen Verbraucher.

| Subject | Art | Schema | Erzeuger | Verbraucher | Persistent |
|---|---|---|---|---|---|
| `vp.file.available` | Event | [`events/file.available.v1.schema.json`](events/file.available.v1.schema.json) | analyzer, download | analyzer | ja (VP_EVENTS) |
| `vp.video.ingested` | Event | [`events/video.ingested.v1.schema.json`](events/video.ingested.v1.schema.json) | analyzer | catalog | ja (VP_EVENTS) |
| `vp.video.probed` | Event | [`events/video.probed.v1.schema.json`](events/video.probed.v1.schema.json) | analyzer | catalog | ja (VP_EVENTS) |
| `vp.video.rejected` | Event | [`events/video.rejected.v1.schema.json`](events/video.rejected.v1.schema.json) | analyzer, hash-worker, sorter | catalog | ja (VP_EVENTS) |
| `vp.hash.requested` | Command | [`commands/hash.requested.v1.schema.json`](commands/hash.requested.v1.schema.json) | analyzer | hash-worker | ja (VP_HASH) |
| `vp.video.hashed` | Event | [`events/video.hashed.v1.schema.json`](events/video.hashed.v1.schema.json) | hash-worker | matcher, catalog | ja (VP_EVENTS) |
| `vp.match.completed` | Event | [`events/match.completed.v1.schema.json`](events/match.completed.v1.schema.json) | matcher | analyzer, catalog | ja (VP_EVENTS) |
| `vp.video.unique` | Event | [`events/video.unique.v1.schema.json`](events/video.unique.v1.schema.json) | analyzer | catalog | ja (VP_EVENTS) |
| `vp.video.duplicate_detected` | Event | [`events/video.duplicate_detected.v1.schema.json`](events/video.duplicate_detected.v1.schema.json) | analyzer | catalog | ja (VP_EVENTS) |
| `vp.duplicate.resolve` | Command | [`commands/duplicate.resolve.v1.schema.json`](commands/duplicate.resolve.v1.schema.json) | catalog | catalog, analyzer, sorter, matcher | ja (VP_EVENTS) |
| `vp.encode.select` | Command | [`commands/encode.select.v1.schema.json`](commands/encode.select.v1.schema.json) | catalog | analyzer | ja (VP_EVENTS) |
| `vp.encode.scheduled` | Event | [`events/encode.scheduled.v1.schema.json`](events/encode.scheduled.v1.schema.json) | analyzer | catalog | ja (VP_EVENTS) |
| `vp.encode.requested.<profil>` | Command | [`commands/encode.requested.v1.schema.json`](commands/encode.requested.v1.schema.json) | analyzer, catalog | encoder | ja (VP_ENCODE) |
| `vp.encode.started` | Event | [`events/encode.started.v1.schema.json`](events/encode.started.v1.schema.json) | encoder | catalog | ja (VP_EVENTS) |
| `vp.encode.progress` | Event | [`events/encode.progress.v1.schema.json`](events/encode.progress.v1.schema.json) | encoder | catalog | nein |
| `vp.encode.completed` | Event | [`events/encode.completed.v1.schema.json`](events/encode.completed.v1.schema.json) | encoder | catalog | ja (VP_EVENTS) |
| `vp.encode.failed` | Event | [`events/encode.failed.v1.schema.json`](events/encode.failed.v1.schema.json) | encoder, analyzer | catalog | ja (VP_EVENTS) |
| `vp.encode.skipped` | Event | [`events/encode.skipped.v1.schema.json`](events/encode.skipped.v1.schema.json) | encoder | catalog | ja (VP_EVENTS) |
| `vp.verify.completed` | Event | [`events/verify.completed.v1.schema.json`](events/verify.completed.v1.schema.json) | encoder | catalog, sorter | ja (VP_EVENTS) |
| `vp.verify.failed` | Event | [`events/verify.failed.v1.schema.json`](events/verify.failed.v1.schema.json) | encoder | catalog, sorter | ja (VP_EVENTS) |
| `vp.sort.requested` | Command | [`commands/sort.requested.v1.schema.json`](commands/sort.requested.v1.schema.json) | analyzer | sorter, catalog | ja (VP_EVENTS) |
| `vp.sort.completed` | Event | [`events/sort.completed.v1.schema.json`](events/sort.completed.v1.schema.json) | sorter | catalog, matcher, analyzer | ja (VP_EVENTS) |
| `vp.sort.unorganized` | Event | [`events/sort.unorganized.v1.schema.json`](events/sort.unorganized.v1.schema.json) | sorter | catalog, matcher, analyzer | ja (VP_EVENTS) |
| `vp.sort.failed` | Event | [`events/sort.failed.v1.schema.json`](events/sort.failed.v1.schema.json) | sorter | catalog | ja (VP_EVENTS) |
| `vp.sort.suggested` | Event | [`events/sort.suggested.v1.schema.json`](events/sort.suggested.v1.schema.json) | sorter | catalog | ja (VP_EVENTS) |
| `vp.sort.assign` | Command | [`commands/sort.assign.v1.schema.json`](commands/sort.assign.v1.schema.json) | catalog | sorter | ja (VP_EVENTS) |
| `vp.artist.added` | Event | [`events/artist.added.v1.schema.json`](events/artist.added.v1.schema.json) | sorter, catalog | sorter, catalog | ja (VP_EVENTS) |
| `vp.artist.renamed` | Event | [`events/artist.renamed.v1.schema.json`](events/artist.renamed.v1.schema.json) | sorter, catalog | sorter, catalog | ja (VP_EVENTS) |
| `vp.artist.merged` | Event | [`events/artist.merged.v1.schema.json`](events/artist.merged.v1.schema.json) | sorter, catalog | sorter, catalog | ja (VP_EVENTS) |
| `vp.artist.removed` | Event | [`events/artist.removed.v1.schema.json`](events/artist.removed.v1.schema.json) | catalog | catalog, sorter | ja (VP_EVENTS) |
| `vp.artist.alias_added` | Event | [`events/artist.alias_added.v1.schema.json`](events/artist.alias_added.v1.schema.json) | catalog | catalog, sorter | ja (VP_EVENTS) |
| `vp.artist.alias_removed` | Event | [`events/artist.alias_removed.v1.schema.json`](events/artist.alias_removed.v1.schema.json) | catalog | catalog, sorter | ja (VP_EVENTS) |
| `vp.library.moved` | Event | [`events/library.moved.v1.schema.json`](events/library.moved.v1.schema.json) | sorter | catalog | ja (VP_EVENTS) |
| `vp.library.rename` | Command | [`commands/library.rename.v1.schema.json`](commands/library.rename.v1.schema.json) | catalog | sorter | ja (VP_EVENTS) |
| `vp.library.reencoded` | Event | [`events/library.reencoded.v1.schema.json`](events/library.reencoded.v1.schema.json) | sorter | catalog | ja (VP_EVENTS) |
| `vp.artist.prerun` | Command | [`commands/artist.prerun.v1.schema.json`](commands/artist.prerun.v1.schema.json) | catalog | sorter | ja (VP_EVENTS) |
| `vp.artist.prerun_completed` | Event | [`events/artist.prerun_completed.v1.schema.json`](events/artist.prerun_completed.v1.schema.json) | sorter | catalog | ja (VP_EVENTS) |
| `vp.artist.import` | Command | [`commands/artist.import.v1.schema.json`](commands/artist.import.v1.schema.json) | catalog | sorter | ja (VP_EVENTS) |

Hinweise zum Umbenennen: `vp.sort.assign` kennt das optionale Feld `strict_name` (`true` = `title` wird exakt als Dateiname verwendet, keine Bereinigung, kein Kollisions-Suffix). `vp.library.rename` benennt ein einsortiertes Video im gleichen Ordner um und meldet `vp.library.moved` mit `reason: rename`. Ablehnungen kommen als `vp.sort.failed` mit den Fehlercodes `not_unorganized`, `already_assigned`, `assign_failed`, `not_in_library`, `invalid_name` und `target_exists`. Die Namensprüfung steckt in `vp_common::naming::check_file_stem`.
| `vp.trash.added` | Event | [`events/trash.added.v1.schema.json`](events/trash.added.v1.schema.json) | sorter, catalog | catalog, matcher | ja (VP_EVENTS) |
| `vp.trash.restored` | Event | [`events/trash.restored.v1.schema.json`](events/trash.restored.v1.schema.json) | sorter, catalog | catalog | ja (VP_EVENTS) |
| `vp.trash.purged` | Event | [`events/trash.purged.v1.schema.json`](events/trash.purged.v1.schema.json) | sorter, catalog | catalog | ja (VP_EVENTS) |
| `vp.trash.purge` | Command | [`commands/trash.purge.v1.schema.json`](commands/trash.purge.v1.schema.json) | catalog | sorter | ja (VP_EVENTS) |
| `vp.trash.restore` | Command | [`commands/trash.restore.v1.schema.json`](commands/trash.restore.v1.schema.json) | catalog | sorter | ja (VP_EVENTS) |
| `vp.reject.trash` | Command | [`commands/reject.trash.v1.schema.json`](commands/reject.trash.v1.schema.json) | catalog | sorter | ja (VP_EVENTS) |
| `vp.job.retry` | Command | [`commands/job.retry.v1.schema.json`](commands/job.retry.v1.schema.json) | catalog | analyzer, hash-worker, matcher, encoder, sorter | ja (VP_EVENTS) |
| `vp.job.cancel` | Command | [`commands/job.cancel.v1.schema.json`](commands/job.cancel.v1.schema.json) | catalog, analyzer | analyzer, hash-worker, matcher, encoder, sorter | ja (VP_EVENTS) |
| `vp.service.pause` | Command | [`commands/service.pause.v1.schema.json`](commands/service.pause.v1.schema.json) | catalog | analyzer, hash-worker, matcher, encoder, sorter | ja (VP_EVENTS) |
| `vp.service.resume` | Command | [`commands/service.resume.v1.schema.json`](commands/service.resume.v1.schema.json) | catalog | analyzer, hash-worker, matcher, encoder, sorter | ja (VP_EVENTS) |
| `vp.config.changed` | Event | [`events/config.changed.v1.schema.json`](events/config.changed.v1.schema.json) | catalog | analyzer, hash-worker, matcher, encoder, sorter, catalog | ja (VP_EVENTS) |
| `vp.service.heartbeat` | Event | [`events/service.heartbeat.v1.schema.json`](events/service.heartbeat.v1.schema.json) | analyzer, hash-worker, matcher, encoder, sorter, catalog | catalog | nein |
| `vp.log.batch.<service>` | Event | [`events/log.batch.v1.schema.json`](events/log.batch.v1.schema.json) | analyzer, hash-worker, matcher, encoder, sorter, catalog | catalog | nein |

## Abfragen (Request/Reply)

Lesende Abfragen (beim Catalog, „Erneut prüfen“ beim Matcher) sind **Core-NATS-Request/Reply ohne Umschlag** (kein Event, nicht persistent, nicht im Event-Log).
Request- und Response-Body sind JSON nach dem jeweiligen Schema in `queries/`; die Version steht im Dateinamen (`.v1`), nicht im Subject.
**Fehler** stehen nicht im Body, sondern in den NATS-Headern `Nats-Service-Error` (Text) und `Nats-Service-Error-Code`
(`400` ungültige Anfrage, `404` nicht gefunden, `500` intern), wie bei NATS-Micro. Der Hash-Export ist seitenweise
(`cursor`/`next_cursor`, `max_frames` ≤ 40000), damit eine Antwort unter dem NATS-`max_payload` von 4 MB bleibt.
Geprüft von `tests/test_schemas.py` gegen `catalog.json` (Schlüssel `queries`).

| Subject | Request | Response | Anfragende | Antwortender |
|---|---|---|---|---|
| `vp.catalog.hashes.export` | [`queries/catalog.hashes.export.request.v1.schema.json`](queries/catalog.hashes.export.request.v1.schema.json) | [`queries/catalog.hashes.export.response.v1.schema.json`](queries/catalog.hashes.export.response.v1.schema.json) | matcher | catalog |
| `vp.catalog.video.get` | [`queries/catalog.video.get.request.v1.schema.json`](queries/catalog.video.get.request.v1.schema.json) | [`queries/catalog.video.get.response.v1.schema.json`](queries/catalog.video.get.response.v1.schema.json) | analyzer, encoder, sorter | catalog |
| `vp.catalog.artists.list` | [`queries/catalog.artists.list.request.v1.schema.json`](queries/catalog.artists.list.request.v1.schema.json) | [`queries/catalog.artists.list.response.v1.schema.json`](queries/catalog.artists.list.response.v1.schema.json) | sorter | catalog |
| `vp.matcher.recheck` | [`queries/matcher.recheck.request.v1.schema.json`](queries/matcher.recheck.request.v1.schema.json) | [`queries/matcher.recheck.response.v1.schema.json`](queries/matcher.recheck.response.v1.schema.json) | catalog | matcher |

## Prüfen

```bash
pip install -r schemas/tests/requirements.txt
pytest schemas/tests
```
