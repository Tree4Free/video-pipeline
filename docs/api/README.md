# Catalog API

Contract between the catalog service and the web UI (design doc 8.1, 9).

| File | Contents |
|---|---|
| [`openapi.yaml`](openapi.yaml) | REST API, OpenAPI 3.1, base `/api/v1` |
| [`websocket.md`](websocket.md) | Live stream at `/api/v1/ws`: message format, subscription filters |
| [`tests/`](tests/) | Contract checks (pytest) |
| [`redocly.yaml`](redocly.yaml) | Lint configuration for `redocly lint` |

## Checks

```bash
pip install -r docs/api/requirements.txt
openapi-spec-validator docs/api/openapi.yaml
pytest docs/api
npx @redocly/cli@1.34.5 lint --config docs/api/redocly.yaml docs/api/openapi.yaml
```

CI runs the same steps in the `api` job.

## Extensions in `openapi.yaml`

| Extension | Meaning |
|---|---|
| `x-ui-area` | UI area from design doc 9 (or `Anmeldung`/`System`), also as a list |
| `x-nats-command` | `{subject, schema}` of the NATS command the endpoint triggers; response `202` with `CommandAccepted` |
| `x-nats-event` | `{subject, schema}` of the event the catalog publishes itself (synchronous response) |
| `x-nats-query` | Subject of the request/reply query (schemas under `schemas/queries/`) that the catalog answers or sends; synchronous response |
| `x-nats: none` | read-only or catalog-internal only |
| `x-nats-pending` | Subject is not yet in event catalog 4.3; the named issue adds it |

The payload types under `components/schemas` are provisionally defined locally and will be switched to `schemas/defs/` after #1 is merged.

## UI area coverage

`pytest docs/api` checks that this table and `openapi.yaml` match.

| Area | Endpoints | NATS |
|---|---|---|
| **Anmeldung** | `POST /auth/login`, `POST /auth/logout`, `GET /auth/session` | – |
| **Dashboard** | `GET /dashboard` (incl. `encode_queues`); potential savings (`mögliche Einsparung`): `GET /encode/preview`; stuck jobs (`Hängende Jobs`): `POST /videos/{video_id}/jobs/retry`, `POST /videos/{video_id}/jobs/cancel`; live via `GET /ws` | `vp.job.retry`, `vp.job.cancel` |
| **Services** | `GET /services`, `GET /services/{instance}`, `POST /services/{instance}/pause`, `POST /services/{instance}/resume`; heartbeats live via `/ws` | `vp.service.pause`, `vp.service.resume` (#1) |
| **Videos** | `GET /videos` (filters include `encode_status`, size, codec, bits per pixel), `GET /videos/{video_id}`, `GET /videos/{video_id}/events` (timeline), `GET /videos/{video_id}/thumbnail`, `POST /videos/encode` (select/exclude for encoding), `POST /videos/{video_id}/rename` (rename a stored video); jobs see Dashboard | `vp.encode.select`, `vp.library.rename` |
| **Duplikate** | `GET /duplicates`, `GET /duplicates/{duplicate_id}`, `POST /duplicates/{duplicate_id}/resolve`, `POST /duplicates/recheck`; preview images via `/videos/{video_id}/thumbnail` | `vp.duplicate.resolve`, `vp.matcher.recheck` (query) |
| **Rejects** | `GET /rejects`, `GET /rejects/{reject_id}`, `POST /rejects/{reject_id}/retry`, `POST /rejects/{reject_id}/trash` | `vp.job.retry`, `vp.reject.trash` (#62) |
| **Unsortiert** | `GET /unsorted`, `GET /unsorted/suggestions`, `POST /unsorted/suggestions/confirm`, `POST /unsorted/{video_id}/assign` | `vp.sort.assign` |
| **Künstler** | `GET /artists`, `POST /artists`, `GET /artists/{artist_id}`, `PATCH /artists/{artist_id}`, `DELETE /artists/{artist_id}`, `POST /artists/{artist_id}/aliases`, `DELETE /artists/{artist_id}/aliases/{alias}`, `POST /artists/{artist_id}/merge`, `GET /artists/prerun`, `POST /artists/prerun`, `POST /artists/import` | Events `vp.artist.added`, `vp.artist.renamed`, `vp.artist.merged`, `vp.artist.removed` (#62), `vp.artist.alias_added` (#62), `vp.artist.alias_removed` (#62); commands `vp.artist.prerun`, `vp.artist.import` (#1) |
| **Papierkorb** | `GET /trash` (with total size), `GET /trash/summary`, `POST /trash/{trash_id}/restore`, `POST /trash/{trash_id}/purge`, `POST /trash/purge` | `vp.trash.restore`, `vp.trash.purge` |
| **Einstellungen** | `GET /settings`, `GET /settings/{key}`, `PUT /settings/{key}`, `GET /settings/{key}/history`, `GET /settings/{key}/history/{revision}`, `POST /settings/{key}/history/{revision}/restore`, `POST /settings/sorter/test` (live test), `GET /encode/preview` (rule preview on the existing library); „Regeln auf Bestand anwenden“ (apply rules to existing library): `POST /videos/encode` | Event `vp.config.changed`, command `vp.encode.select` |
| **Event-Log** | `GET /events`, `GET /events/{event_id}`; live via `/ws` | – |
| **Logs** | `GET /logs` (filters: service, instance, level, time range, text, video; keyset cursor); live via `/ws`, channel `logs` | – |
| **System** | `GET /health`, `GET /ws` | – |

## Commands and results

A command endpoint responds immediately with `202` and `command_id`. The UI recognizes the result in the live stream by the event whose `causation_id` equals `command_id` (see [`websocket.md`](websocket.md)).

| Endpoint | Command | Expected follow-up event |
|---|---|---|
| `POST /services/{instance}/pause` / `resume` | `vp.service.pause` / `vp.service.resume` | next heartbeat with `paused` |
| `POST /videos/{video_id}/jobs/retry`, `POST /rejects/{reject_id}/retry` | `vp.job.retry` | event of the retried stage |
| `POST /videos/{video_id}/jobs/cancel` | `vp.job.cancel` | `vp.encode.failed` or status change |
| `POST /videos/encode` | `vp.encode.select` (per video) | `queue`: the analyzer's `vp.encode.scheduled`; `exclude`/`include`: status change `EXCLUDED`/`NONE` (projected by the catalog) |
| `POST /duplicates/{duplicate_id}/resolve` | `vp.duplicate.resolve` | `vp.encode.requested.*`, `vp.trash.added` or similar |
| `POST /rejects/{reject_id}/trash` | `vp.reject.trash` | `vp.trash.added` |
| `POST /unsorted/{video_id}/assign`, `POST /unsorted/suggestions/confirm` | `vp.sort.assign` | `vp.sort.completed` |
| `POST /artists/prerun` | `vp.artist.prerun` | `vp.artist.prerun_completed` |
| `POST /artists/import` | `vp.artist.import` | `vp.artist.added` per artist |
| `POST /trash/{trash_id}/restore` | `vp.trash.restore` | `vp.trash.restored` |
| `POST /trash/{trash_id}/purge`, `POST /trash/purge` | `vp.trash.purge` | `vp.trash.purged` |

## Encode rules and selection

`GET /encode/preview` and the filters of `GET /videos` and `POST /videos/encode` replicate the `analyzer.encode_policy` rules (design doc 6.8) as an SQL query over the video table. The analyzer evaluates the same rules individually per file (`vp_analyzer::encode_policy::evaluate`); the semantics are identical:

| Rule | Evaluation |
|---|---|
| `mode: off` | matches nothing (preview: `count` 0, `filter` `null`) |
| `min_size_mb` | in MiB; inclusive bound (`size >= min`); `0` = no condition; size of the current file (result, otherwise source) |
| `skip_codecs` | case-insensitive; an unknown codec is not skipped; empty list = no condition |
| `min_bits_per_pixel` | video bitrate / (width × height × fps), inclusive bound; unknown values (bitrate or fps missing, width/height/fps 0) never match, except with bound `0` |

Only library videos (`STORED`, `UNORGANIZED`) with `encode_status` `NONE` count. **Deviation:** the analyzer measures bits per pixel on the probe of the stored file, the catalog on the source data (`src_*`); the video stream is remuxed losslessly when stored, so the difference is at most the container overhead of the total bitrate (below 1 %).

`POST /videos/encode` sends one `vp.encode.select` per eligible video (at most 10,000 per call) and reports skipped videos with a reason in `skipped`; with `Idempotency-Key`, a repeated call returns the same response without new commands. If NATS fails mid-call (`503`), the first commands have already been sent; retrying is harmless (`exclude`/`include` are idempotent, `queue` skips videos that are already queued).
