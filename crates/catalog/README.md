# vp-catalog

Design doc section 8: sole writer of `catalog.db` (SQLite, WAL), stores all events, projects them onto the domain tables (state machine, section 10), provides REST + WebSocket for the web UI, and serves the built UI (`axum`).

## Data access layer (`src/db/`)

- `db::open(path, readers)` opens `catalog.db` (WAL, `synchronous=NORMAL`, `foreign_keys=ON`, `busy_timeout` 5 s), runs the migrations and returns
  - a `Writer`: dedicated thread with the only write connection; jobs arrive via a channel (`call`, `transaction`, `call_blocking`),
  - a `Readers` pool with read-only connections (`read`, `read_blocking`).
- Migrations: `src/db/migrations/NNNN_*.sql`, version in `PRAGMA user_version`, each migration in its own transaction, idempotent. Migration 1 is verbatim the schema from design doc 8.2; a test compares the two.
- Repository functions per table (`events`, `videos`, `frames`, `duplicates`, `rejects`, `artists`, `sort_info`, `trash`) take `&Connection` and thus run in the writer, in a reader, in a transaction, or in tests against an in-memory DB.
- Paging/filters: `videos::list` and `events::list` (basis for search and the event log of the UI), also for duplicates, rejects, `sort_info` and trash. Time columns are RFC 3339 text in UTC with milliseconds (`db::now_rfc3339`), so that text comparisons are chronological.

### Measurement: 1 million `vpdq_frames` rows

Test `db::frames::tests::one_million_frames` (runs in CI): 1,000 videos × 1,000 frames, file DB with WAL, one transaction per video.

```bash
cargo test -p vp-catalog --release --lib -- --nocapture one_million_frames
```

| Build | Insert | Rows/s | File size | Full scan (`frames::for_each`) |
|---|---|---|---|---|
| Release | 1.2 s | ≈ 820,000 | 59.1 MiB (≈ 62 B/row) | 0.25 s |
| Debug | 3.0 s | ≈ 340,000 | 59.1 MiB | 0.65 s |

Measured in a cloud container with 4 vCPUs (not on the N95). Extrapolated: 9 million rows ≈ 530 MiB, 18 million ≈ 1.1 GiB.

## HTTP API and web UI (`src/api/`, `src/server/`)

Start: `vp-catalog` (configuration via flags or environment variables).

| Variable | Default | Meaning |
|---|---|---|
| `VP_CATALOG_BIND` | `127.0.0.1:8080` | Listen address. Deliberately loopback only as a safe default; in the container, the compose file (#16) explicitly exposes the port and LAN address of the NAS. |
| `VP_CATALOG_DB` | `/data/catalog/catalog.db` | SQLite file |
| `VP_CATALOG_WEB_DIR` | `web/dist` | built web UI (`index.html` + assets) |
| `VP_CATALOG_USER` | `admin` | user name of the single user |
| `VP_CATALOG_PASSWORD_HASH` | – (**required**) | argon2 PHC string; without a valid value the server does not start |
| `VP_CATALOG_SESSION_TTL_HOURS` | `12` | sliding session duration |
| `VP_CATALOG_SECURE_COOKIE` | off | `Secure` attribute on the cookie (only behind HTTPS; otherwise LAN/HTTP) |

Generate a password hash: `printf '%s\n' 'mein Passwort' | vp-catalog hash-password`.

- All paths are under `/api/v1` ([`docs/api/openapi.yaml`](../../docs/api/openapi.yaml)); only `POST /auth/login` and `GET /health` are public, everything else (including unknown paths) returns `401` without a session. Errors are `application/problem+json`.
- Sessions live **in memory** (only the SHA-256 of the token is kept) and are gone after a restart – deliberately so with a single user. Cookie `vp_session`: `HttpOnly; SameSite=Strict; Path=/`.
- Login rate limit: 5 failed attempts per client IP in 60 s, then `429` with `Retry-After`.
- The UI is served without login (the login page is part of the SPA); unknown non-`/api` paths return `index.html` (SPA fallback). If `web/dist` is missing, the server answers `503` for the UI; the API still works.
- New areas: `fn routes() -> Router<AppState>` in its own module, mounted in `api::router`. Contract tests use `tests/support` (`OpenApi::validate_response`).

## Logs (`src/logs/`, `src/db/logs.rs`, `src/api/logs.rs`)

The catalog subscribes to `vp.log.batch.>` (core NATS, #368) and stores the forwarded application logs of all services in the `logs` table (migration 7, no projection).

- **Ingest** (`logs::run`): batches whose subject suffix does not match `batch.service` are discarded; `dropped > 0` produces a synthetic WARN entry. Writes are batched (500 ms or 2,000 entries, one transaction via the writer, collection buffer at most 20,000). After that, each new entry (`StoredLog`, incl. INTEGER `video_id`) goes onto the `LogBus` (`AppState.logs`) for the live channel (#376).
- **No feedback loop:** The catalog's own logs travel back along the same path. The per-batch path therefore logs nothing below `warn`; warnings are throttled to one per minute per kind (test `storing_batches_emits_no_log_records_itself`).
- **Retention** (`logs::spawn_retention`): according to `CatalogConfig.logs` (`retention_days`, `max_rows`; changes take effect without a restart), at startup after 30 s, then every 10 min and after a burst of more than `max_rows / 10` entries; deletion happens in blocks of 5,000 rows, each in its own short transaction.
- **REST** `GET /api/v1/logs`: filters and keyset cursor (`ORDER BY ts DESC, id DESC`, no `total`), see OpenAPI. `LogFilter::matches` implements the same semantics in memory (for #376).

## NATS queries

The catalog answers three core NATS requests (request/reply without envelope, schemas in `schemas/queries/`) via queue group `catalog`, each on its own read connection (the writer is not blocked):

| Subject | Purpose |
|---|---|
| `vp.catalog.hashes.export` | Frame hashes of all active videos, paged |
| `vp.catalog.video.get` | Video row for a video ULID |
| `vp.catalog.artists.list` | Artist list with aliases |

- **Paging** (`hashes.export`): keyset over `(video_id, frame_number)`; `next_cursor` is opaque, `null` = last page. A page contains at most `max_frames` frames (default 20000, max. 40000). A video can be split across pages (`complete: false`). `exceptions` and `total_videos` come only on the first page. Without `include_inactive`, videos with status `REPLACED`, `DISCARDED` and `REJECTED` are omitted. Every reply stays below `MAX_REPLY_BYTES` (3.5 MB); otherwise the page is halved.
- **Consistency:** each page is its own read transaction; changes after the export are reported by `vp.video.hashed`.
- **Errors:** header `Nats-Service-Error` (text) and `Nats-Service-Error-Code` (`400` invalid request/cursor, `404` unknown video, `500` internal), empty body.
- Domain logic as pure functions on `&Connection` in `vp_catalog::queries` (`hashes_export`, `video_get`, `artists_list`, `dispatch`).
