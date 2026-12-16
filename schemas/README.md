# Schemas

Single source of truth for all messages (design doc 3.4, 4.2, 4.3, 4.5).

```
schemas/
├── envelope.schema.json                 event envelope (design doc 4.2)
├── catalog.json                         machine-readable event catalog (subject → schema → producers/consumers → stream)
├── events/<type>.v<N>.schema.json       payload per event, e.g. video.ingested.v1.schema.json
├── commands/<type>.v<N>.schema.json     payload per command, e.g. duplicate.resolve.v1.schema.json
├── queries/<name>.{request,response}.v<N>.schema.json   request/reply queries (no envelope)
├── defs/<name>.schema.json              shared definitions (included via relative $ref)
├── examples/<type>.v<N>.json            at least one complete example message (envelope + data) per schema
├── examples/queries/<name>.{request,response}.v<N>.json   example per request and response (body only)
├── examples/config/<service>.json       example configuration per service with all defaults
├── tests/                               pytest: metaschema, $refs, examples, negative cases, README ↔ catalog.json consistency
└── config/<service>.schema.json         configuration per service (KV bucket vp-config)
```

## Rules

- JSON Schema Draft 2020-12; every object in payloads and `defs/` has `additionalProperties: false`.
  Deliberate exceptions (scalar values only): `encode-settings.params`, `service.heartbeat.capabilities.tools` and `log.batch.records[].fields`.
- Breaking changes only via a new version file (`.v2`); services accept the current and the previous version (design doc 11.1).
- `type` in the envelope = NATS subject without `vp.` and without routing suffix: `vp.video.hashed` → `video.hashed`,
  `vp.encode.requested.av1-svt-essential` → `encode.requested` (the profile is also in `data.profile`),
  `vp.log.batch.analyzer` → `log.batch` (the service is also in `data.service`).
- **Video ID** = ULID, assigned by the analyzer at ingest; also the `correlation_id` of all of the video's events,
  the folder name in `work/`, `staging/`, `duplicates/`, `rejected/`, `trash/` and the `subject` (`video/<id>`).
  The INTEGER ID of the catalog DB never appears in events.
- Paths in events are **logical** (`defs/logical-path`, relative to `storage_root`, design doc 3.3).
- Timestamps in UTC with `Z`; `requested_by` in commands = logged-in UI user.
- Rust types (`typify`) and Python models (`datamodel-code-generator`) are generated with `tools/codegen.sh` and checked in
  (`crates/common/src/generated/`, `python/hash-service/src/hash_service/models/`); the
  subject↔payload mapping comes from `catalog.json`. Run it after every schema change;
  the CI job `codegen` fails on outdated code.

## Configuration

Design doc 4.5: one key per service in the KV bucket `vp-config` (`analyzer`, `hash-service`, `encoder`, `sorter`, `catalog`).
All fields are optional and have a `default` (initial values from the design doc); `tests/test_config_schemas.py` checks
that `examples/config/` contains exactly these defaults. References that the schema cannot check are checked by the catalog on write:
`encoder.default_profile` and `analyzer.profile_rules[].profile` → profile in `encoder.profiles`.
Host-dependent settings such as `storage_root` do not belong in the bucket but in the local startup configuration.

## Event catalog

Checked against `catalog.json` by `tests/test_schemas.py` – update both when making changes.
"Persistent" names the JetStream stream; `no` = core NATS without persistence.
The catalog additionally writes all subjects from `VP_EVENTS` to the event log; the table lists only the domain consumers.

| Subject | Kind | Schema | Producers | Consumers | Persistent |
|---|---|---|---|---|---|
| `vp.file.available` | Event | [`events/file.available.v1.schema.json`](events/file.available.v1.schema.json) | analyzer, download | analyzer | yes (VP_EVENTS) |
| `vp.video.ingested` | Event | [`events/video.ingested.v1.schema.json`](events/video.ingested.v1.schema.json) | analyzer | catalog | yes (VP_EVENTS) |
| `vp.video.probed` | Event | [`events/video.probed.v1.schema.json`](events/video.probed.v1.schema.json) | analyzer | catalog | yes (VP_EVENTS) |
| `vp.video.rejected` | Event | [`events/video.rejected.v1.schema.json`](events/video.rejected.v1.schema.json) | analyzer, hash-worker, sorter | analyzer, catalog | yes (VP_EVENTS) |
| `vp.hash.requested` | Command | [`commands/hash.requested.v1.schema.json`](commands/hash.requested.v1.schema.json) | analyzer | hash-worker | yes (VP_HASH) |
| `vp.video.hashed` | Event | [`events/video.hashed.v1.schema.json`](events/video.hashed.v1.schema.json) | hash-worker | matcher, catalog | yes (VP_EVENTS) |
| `vp.match.completed` | Event | [`events/match.completed.v1.schema.json`](events/match.completed.v1.schema.json) | matcher | analyzer, catalog | yes (VP_EVENTS) |
| `vp.video.unique` | Event | [`events/video.unique.v1.schema.json`](events/video.unique.v1.schema.json) | analyzer | catalog | yes (VP_EVENTS) |
| `vp.video.duplicate_detected` | Event | [`events/video.duplicate_detected.v1.schema.json`](events/video.duplicate_detected.v1.schema.json) | analyzer | catalog | yes (VP_EVENTS) |
| `vp.duplicate.resolve` | Command | [`commands/duplicate.resolve.v1.schema.json`](commands/duplicate.resolve.v1.schema.json) | catalog | catalog, analyzer, sorter, matcher | yes (VP_EVENTS) |
| `vp.encode.select` | Command | [`commands/encode.select.v1.schema.json`](commands/encode.select.v1.schema.json) | catalog | analyzer | yes (VP_EVENTS) |
| `vp.encode.scheduled` | Event | [`events/encode.scheduled.v1.schema.json`](events/encode.scheduled.v1.schema.json) | analyzer | catalog | yes (VP_EVENTS) |
| `vp.encode.requested.<profil>` | Command | [`commands/encode.requested.v1.schema.json`](commands/encode.requested.v1.schema.json) | analyzer, catalog | encoder | yes (VP_ENCODE) |
| `vp.encode.started` | Event | [`events/encode.started.v1.schema.json`](events/encode.started.v1.schema.json) | encoder | catalog | yes (VP_EVENTS) |
| `vp.encode.progress` | Event | [`events/encode.progress.v1.schema.json`](events/encode.progress.v1.schema.json) | encoder | catalog | no |
| `vp.encode.completed` | Event | [`events/encode.completed.v1.schema.json`](events/encode.completed.v1.schema.json) | encoder | catalog | yes (VP_EVENTS) |
| `vp.encode.failed` | Event | [`events/encode.failed.v1.schema.json`](events/encode.failed.v1.schema.json) | encoder, analyzer | catalog | yes (VP_EVENTS) |
| `vp.encode.skipped` | Event | [`events/encode.skipped.v1.schema.json`](events/encode.skipped.v1.schema.json) | encoder | catalog | yes (VP_EVENTS) |
| `vp.verify.completed` | Event | [`events/verify.completed.v1.schema.json`](events/verify.completed.v1.schema.json) | encoder | catalog, sorter | yes (VP_EVENTS) |
| `vp.verify.failed` | Event | [`events/verify.failed.v1.schema.json`](events/verify.failed.v1.schema.json) | encoder | catalog, sorter | yes (VP_EVENTS) |
| `vp.sort.requested` | Command | [`commands/sort.requested.v1.schema.json`](commands/sort.requested.v1.schema.json) | analyzer | sorter, catalog | yes (VP_EVENTS) |
| `vp.sort.completed` | Event | [`events/sort.completed.v1.schema.json`](events/sort.completed.v1.schema.json) | sorter | catalog, matcher, analyzer | yes (VP_EVENTS) |
| `vp.sort.unorganized` | Event | [`events/sort.unorganized.v1.schema.json`](events/sort.unorganized.v1.schema.json) | sorter | catalog, matcher, analyzer | yes (VP_EVENTS) |
| `vp.sort.failed` | Event | [`events/sort.failed.v1.schema.json`](events/sort.failed.v1.schema.json) | sorter | catalog | yes (VP_EVENTS) |
| `vp.sort.suggested` | Event | [`events/sort.suggested.v1.schema.json`](events/sort.suggested.v1.schema.json) | sorter | catalog | yes (VP_EVENTS) |
| `vp.sort.assign` | Command | [`commands/sort.assign.v1.schema.json`](commands/sort.assign.v1.schema.json) | catalog | sorter | yes (VP_EVENTS) |
| `vp.artist.added` | Event | [`events/artist.added.v1.schema.json`](events/artist.added.v1.schema.json) | sorter, catalog | sorter, catalog | yes (VP_EVENTS) |
| `vp.artist.renamed` | Event | [`events/artist.renamed.v1.schema.json`](events/artist.renamed.v1.schema.json) | sorter, catalog | sorter, catalog | yes (VP_EVENTS) |
| `vp.artist.merged` | Event | [`events/artist.merged.v1.schema.json`](events/artist.merged.v1.schema.json) | sorter, catalog | sorter, catalog | yes (VP_EVENTS) |
| `vp.artist.removed` | Event | [`events/artist.removed.v1.schema.json`](events/artist.removed.v1.schema.json) | catalog | catalog, sorter | yes (VP_EVENTS) |
| `vp.artist.alias_added` | Event | [`events/artist.alias_added.v1.schema.json`](events/artist.alias_added.v1.schema.json) | catalog | catalog, sorter | yes (VP_EVENTS) |
| `vp.artist.alias_removed` | Event | [`events/artist.alias_removed.v1.schema.json`](events/artist.alias_removed.v1.schema.json) | catalog | catalog, sorter | yes (VP_EVENTS) |
| `vp.library.moved` | Event | [`events/library.moved.v1.schema.json`](events/library.moved.v1.schema.json) | sorter | catalog | yes (VP_EVENTS) |
| `vp.library.rename` | Command | [`commands/library.rename.v1.schema.json`](commands/library.rename.v1.schema.json) | catalog | sorter | yes (VP_EVENTS) |
| `vp.library.reencoded` | Event | [`events/library.reencoded.v1.schema.json`](events/library.reencoded.v1.schema.json) | sorter | catalog | yes (VP_EVENTS) |
| `vp.artist.prerun` | Command | [`commands/artist.prerun.v1.schema.json`](commands/artist.prerun.v1.schema.json) | catalog | sorter | yes (VP_EVENTS) |
| `vp.artist.prerun_completed` | Event | [`events/artist.prerun_completed.v1.schema.json`](events/artist.prerun_completed.v1.schema.json) | sorter | catalog | yes (VP_EVENTS) |
| `vp.artist.import` | Command | [`commands/artist.import.v1.schema.json`](commands/artist.import.v1.schema.json) | catalog | sorter | yes (VP_EVENTS) |
| `vp.trash.added` | Event | [`events/trash.added.v1.schema.json`](events/trash.added.v1.schema.json) | sorter, catalog | catalog, matcher | yes (VP_EVENTS) |
| `vp.trash.restored` | Event | [`events/trash.restored.v1.schema.json`](events/trash.restored.v1.schema.json) | sorter, catalog | catalog | yes (VP_EVENTS) |
| `vp.trash.purged` | Event | [`events/trash.purged.v1.schema.json`](events/trash.purged.v1.schema.json) | sorter, catalog | catalog | yes (VP_EVENTS) |
| `vp.trash.purge` | Command | [`commands/trash.purge.v1.schema.json`](commands/trash.purge.v1.schema.json) | catalog | sorter | yes (VP_EVENTS) |
| `vp.trash.restore` | Command | [`commands/trash.restore.v1.schema.json`](commands/trash.restore.v1.schema.json) | catalog | sorter | yes (VP_EVENTS) |
| `vp.reject.trash` | Command | [`commands/reject.trash.v1.schema.json`](commands/reject.trash.v1.schema.json) | catalog | sorter | yes (VP_EVENTS) |
| `vp.job.retry` | Command | [`commands/job.retry.v1.schema.json`](commands/job.retry.v1.schema.json) | catalog | analyzer, hash-worker, matcher, encoder, sorter | yes (VP_EVENTS) |
| `vp.job.cancel` | Command | [`commands/job.cancel.v1.schema.json`](commands/job.cancel.v1.schema.json) | catalog, analyzer | analyzer, hash-worker, matcher, encoder, sorter | yes (VP_EVENTS) |
| `vp.service.pause` | Command | [`commands/service.pause.v1.schema.json`](commands/service.pause.v1.schema.json) | catalog | analyzer, hash-worker, matcher, encoder, sorter | yes (VP_EVENTS) |
| `vp.service.resume` | Command | [`commands/service.resume.v1.schema.json`](commands/service.resume.v1.schema.json) | catalog | analyzer, hash-worker, matcher, encoder, sorter | yes (VP_EVENTS) |
| `vp.config.changed` | Event | [`events/config.changed.v1.schema.json`](events/config.changed.v1.schema.json) | catalog | analyzer, hash-worker, matcher, encoder, sorter, catalog | yes (VP_EVENTS) |
| `vp.service.heartbeat` | Event | [`events/service.heartbeat.v1.schema.json`](events/service.heartbeat.v1.schema.json) | analyzer, hash-worker, matcher, encoder, sorter, catalog | catalog | no |
| `vp.log.batch.<service>` | Event | [`events/log.batch.v1.schema.json`](events/log.batch.v1.schema.json) | analyzer, hash-worker, matcher, encoder, sorter, catalog | catalog | no |

Notes on renaming: `vp.sort.assign` has the optional field `strict_name` (`true` = `title` is used exactly as the file name, no sanitizing, no collision suffix). `vp.library.rename` renames a video filed into the library within the same folder and reports `vp.library.moved` with `reason: rename`. Without `artist`, `vp.sort.assign` files the video without an artist into the sorter's `no_artist_dir` and the sorter reports `vp.sort.completed` with `rule: no_artist` and no `artist` (`artist` is optional in both since this change). Rejections arrive as `vp.sort.failed` with the error codes `not_unorganized`, `already_assigned`, `assign_failed`, `not_in_library`, `invalid_name` and `target_exists`. The name check lives in `vp_common::naming::check_file_stem`.

## Queries (request/reply)

Read-only queries (to the catalog, „Erneut prüfen“ (recheck) to the matcher) are **core NATS request/reply without envelope** (no event, not persistent, not in the event log).
Request and response bodies are JSON according to the respective schema in `queries/`; the version is in the file name (`.v1`), not in the subject.
**Errors** are not in the body but in the NATS headers `Nats-Service-Error` (text) and `Nats-Service-Error-Code`
(`400` invalid request, `404` not found, `500` internal), as with NATS Micro. The hash export is paginated
(`cursor`/`next_cursor`, `max_frames` ≤ 40000) so that a response stays below the NATS `max_payload` of 4 MB.
Checked against `catalog.json` by `tests/test_schemas.py` (key `queries`).

| Subject | Request | Response | Requesters | Responder |
|---|---|---|---|---|
| `vp.catalog.hashes.export` | [`queries/catalog.hashes.export.request.v1.schema.json`](queries/catalog.hashes.export.request.v1.schema.json) | [`queries/catalog.hashes.export.response.v1.schema.json`](queries/catalog.hashes.export.response.v1.schema.json) | matcher | catalog |
| `vp.catalog.video.get` | [`queries/catalog.video.get.request.v1.schema.json`](queries/catalog.video.get.request.v1.schema.json) | [`queries/catalog.video.get.response.v1.schema.json`](queries/catalog.video.get.response.v1.schema.json) | analyzer, encoder, sorter | catalog |
| `vp.catalog.artists.list` | [`queries/catalog.artists.list.request.v1.schema.json`](queries/catalog.artists.list.request.v1.schema.json) | [`queries/catalog.artists.list.response.v1.schema.json`](queries/catalog.artists.list.response.v1.schema.json) | sorter | catalog |
| `vp.matcher.recheck` | [`queries/matcher.recheck.request.v1.schema.json`](queries/matcher.recheck.request.v1.schema.json) | [`queries/matcher.recheck.response.v1.schema.json`](queries/matcher.recheck.response.v1.schema.json) | catalog | matcher |

## Checks

```bash
pip install -r schemas/tests/requirements.txt
pytest schemas/tests
```
