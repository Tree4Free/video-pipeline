# NATS JetStream

The pipeline's broker: events, work queues and configuration (design doc 4.1, 4.3–4.5, 11.1).

| File | Contents |
|---|---|
| `nats.conf` | Server configuration: JetStream with storage limits, one user per service with minimal permissions |
| `nats-tls.conf` | like `nats.conf`, plus TLS (includes `nats.conf`) |
| `jetstream/*.json` | Reference definitions of the streams and the KV bucket (JetStream API format) |
| `gen_permissions.py` | generates the consumer and broadcast permissions in `nats.conf` from `schemas/catalog.json` (see below) |
| `tests/` | Integration tests against a real `nats-server`, plus serverless checks of the permissions file |
| `../dev/compose.yml` | local dev stack (NATS + prepared `/data`) |

## Server

- Ports: `4222` (clients), `8222` (monitoring, including `/healthz`). Make both reachable only on the local network; external access only via VPN (design doc 11.1).
- JetStream: `store_dir` `/var/lib/nats` (on TrueNAS in the dataset `apps/vp`), `max_memory_store` 64 MB, `max_file_store` 20 GB.
- Container limit 256 MB RAM (design doc 11.1), plus `GOMEMLIMIT=200MiB`.
- `max_payload` 4 MB, because `vp.video.hashed` carries the frame hashes of a video. Larger amounts of data are paginated (hash export, #12).
- Accounts: `VP` (all services, JetStream) and `SYS` (system account for `nats server …` commands).

## Users and permissions

One user per service. The permissions follow the event catalog (design doc 4.3, machine-readable in `schemas/catalog.json`): a service may publish only the subjects for which it is the **producer**; it may read only those for which it is a **consumer**. The web UI never talks to NATS directly – its commands are sent by the catalog.

| User | publishes | reads (JetStream consumer or core subscription) |
|---|---|---|
| `analyzer` | `vp.file.available`, `vp.video.{ingested,probed,rejected,unique,duplicate_detected}`, `vp.hash.requested`, `vp.encode.requested.*`; queries `vp.catalog.video.get` | `vp.file.available`, `vp.match.completed`, `vp.duplicate.resolve` |
| `hash-worker` | `vp.video.hashed`, `vp.video.rejected` (`HASH_FAILED`) | work queue `VP_HASH` (`vp.hash.requested`) |
| `matcher` | `vp.match.completed`; queries `vp.catalog.hashes.export` | `vp.video.hashed`, `vp.sort.{completed,unorganized}`, `vp.duplicate.resolve`; answers `vp.matcher.recheck` |
| `encoder` | `vp.encode.{started,progress,completed,failed,skipped}`, `vp.verify.{completed,failed}`; queries `vp.catalog.video.get` | work queue `VP_ENCODE` (`vp.encode.requested.<profil>`) |
| `sorter` | `vp.sort.{completed,unorganized,failed,suggested}`, `vp.video.rejected` (`SORT_NO_RULE`), `vp.artist.{added,renamed,merged,prerun_completed}`, `vp.trash.{added,restored,purged}`; queries `vp.catalog.{video.get,artists.list}` | `vp.verify.*`, `vp.artist.{added,renamed,merged,removed,alias_added,alias_removed,prerun,import}`, `vp.sort.assign`, `vp.trash.{purge,restore}`, `vp.duplicate.resolve` |
| `catalog` | `vp.encode.requested.*`, `vp.artist.{added,renamed,merged,removed,alias_added,alias_removed,prerun,import}`, `vp.sort.assign`, `vp.trash.*`, `vp.duplicate.resolve`, `vp.job.{retry,cancel}`, `vp.config.changed`, `vp.service.{pause,resume}`; queries `vp.matcher.recheck`; writes KV `vp-config` | entire stream `VP_EVENTS`; core: `vp.service.heartbeat`, `vp.encode.progress`; answers `vp.catalog.>` |
| `admin` | everything in account `VP` (nats CLI, backups #48, troubleshooting) | everything |
| `sys` | system account | – |

Additionally, for all services: publish `vp.service.heartbeat` and their own `vp.log.batch.<service>` (log forwarding, #366; the catalog reads `vp.log.batch.>`); read `vp.service.pause`/`resume` via core subscription (analyzer, encoder and sorter also `vp.job.retry`, the encoder `vp.job.cancel`, the sorter the artist events `vp.artist.{added,renamed,merged,removed,alias_added,alias_removed}`); read and watch KV `vp-config`; create missing pipeline streams (`INFO` → `CREATE`; do not delete or purge). Only `catalog` and `admin` may use `STREAM.UPDATE` (change limits).

Enable the download service (phase 2) as user `download` only together with the service (commented-out block in `nats.conf`).

### Fixed consumer names (#76)

Each service may create, read and acknowledge JetStream consumers only under **fixed names**: in `nats.conf`, `$JS.API.CONSUMER.{CREATE,INFO,MSG.NEXT}` and `$JS.ACK` are granted per name `<service>-<subject-slug>` (e.g. `analyzer-match-completed`). Other services' consumers can be neither read nor acknowledged, and `CREATE` (create-or-update) cannot change another service's filter. The catalog has exactly one consumer, `catalog-all` (filter `vp.>`).

The list of names is long and is therefore **generated**: `python3 deploy/nats/gen_permissions.py` writes the blocks between `# BEGIN generated …` and `# END generated …` in `nats.conf` from `schemas/catalog.json` plus the naming rule; `--check` reports differences. The drift test (`tests/test_gen_permissions.py`) fails if someone changes the catalog without running the script. The naming rule exists in three places (`consumer_name` in Rust and Python, `gen_permissions.py`); all three check the same examples.

**Residual risks:**
- `VP_ENCODE`: the consumer name contains the profile (`encoder-encode-requested-<profil>`); profiles are configuration and unknown at deploy time. There the name remains `*`; only the encoder has permissions on `VP_ENCODE`.
- KV watch (`KV_vp-config`): the name of the (ephemeral) watch consumers is generated by the KV client itself; the permissions are restricted to the bucket. A service could thus read another service's watch consumers – that is the same configuration, which is readable by everyone anyway.
- Broadcasts via core subscription are lost if they arrive exactly during a reconnect (no JetStream, no redelivery). Pause/resume and job commands are then repeated; the sorter reloads the artist list after every reconnect. If `vp.job.cancel` must reach the encoder more reliably, the alternative would be one durable per host via `VP_INSTANCE_ID` (follow-up issue, if needed in operation).

The tests derive the expected permission matrix from `schemas/catalog.json` (`tests/catalog.py`, extended by the request/reply queries `vp.catalog.*` and `vp.matcher.recheck` from the catalog key `queries`) and check it against the running server. **Whoever changes the catalog adjusts `nats.conf`** – otherwise CI fails.

### Requirements for the client libraries (#9, #23)

The permissions assume a few conventions:

- **Always create consumers with a name and exactly one `filter_subject`** (`name` = `durable_name`). The client then uses the API subject `$JS.API.CONSUMER.CREATE.<stream>.<name>.<filter>`; the permissions allow only the filters the service may consume, and the server checks that the filter in the body matches. The old `$JS.API.CONSUMER.DURABLE.CREATE.…` and unnamed consumers are blocked (except for the catalog). If a service needs several subjects, it creates several consumers.
  - nats-py: `js.add_consumer(stream, name=…, durable_name=…, filter_subject=…)`, then `js.pull_subscribe_bind(name, stream=…)`.
  - async-nats: `consumer::pull::Config { name: Some(…), durable_name: Some(…), filter_subject: …, .. }`.
- **Create streams idempotently = `STREAM.INFO`, then `CREATE` if the stream is missing.** A second `CREATE` on an existing stream reserves `max_bytes` again and fails on `max_file_store`. Only the catalog reconciles differing limits via `STREAM.UPDATE`; the other services log a warning (`StreamSetup::CreateOnly`).
- Replies (JetStream acks, request/reply) arrive on `_INBOX.>` – do not change the default inbox prefix.
- **Consumer naming convention** (`vp_common::nats::consumer_name`, also binding for Python, #23): `<service>-<subject without "vp.">`, where `.` and `_` become `-`, `>` becomes `all` and `*` becomes `any`, e.g. `analyzer-match-completed`, `hash-worker-hash-requested`, `sorter-job-all`. All instances of a service share this consumer (work-queue distribution). There are no other names: `nats.conf` allows only these.
- **Broadcasts** (pause/resume, job commands, artist events – every instance must see them) do **not** run through per-instance consumers (`nats.conf` does not know their names, and without `CONSUMER.DELETE` they would accumulate), but through a core subscription on the subject (`vp_common::nats::subscribe_broadcast`, Python `runtime.broadcast`): at most once, from the moment of subscribing; an in-memory store filters duplicates by event ID; a failed handler is only logged. Which services may subscribe to which broadcast subjects is defined in `BROADCAST` in `gen_permissions.py`.
- Encoder: one consumer per profile on `VP_ENCODE` with filter `vp.encode.requested.<profil>`, name `encoder-encode-requested-<profil>` (underscores → hyphens); all encoder instances share it, JetStream distributes the jobs.
- **`StreamSetup`:** workers call `ensure_streams(…, StreamSetup::CreateOnly)` (create missing streams, only log differences), the catalog `StreamSetup::CreateOrUpdate` (reconciles to the reference via `STREAM.UPDATE`). The target values are in `crates/common/src/nats/streams.rs`; the test `stream_configs_match_reference_json` keeps them in sync with `jetstream/*.json`.

## Streams and KV

The services create missing streams and their fixed consumers themselves, idempotently, at startup (`common`, #9; Python #23). The definitions under `jetstream/` are the reference for this; the tests check them against the event catalog. Only the catalog creates the KV bucket (#15).

| Name | Subjects | Retention | Limits |
|---|---|---|---|
| `VP_EVENTS` | all persistent events and commands: `vp.file.>`, `vp.video.>`, `vp.match.>`, `vp.encode.{started,completed,failed}`, `vp.verify.>`, `vp.sort.>`, `vp.artist.>`, `vp.library.>`, `vp.reject.>`, `vp.trash.>`, `vp.duplicate.>`, `vp.job.>`, `vp.config.>`, `vp.service.{pause,resume}` | `limits`, discard oldest, deleting individual messages blocked | 10 GiB, 4 MB per message |
| `VP_HASH` | `vp.hash.requested` | `workqueue` (message gone after ack) | 1 GiB |
| `VP_ENCODE` | `vp.encode.requested.*` (one subject per profile) | `workqueue` | 1 GiB |
| KV `vp-config` (stream `KV_vp-config`) | `$KV.vp-config.<service>` | 64 versions per key, `allow_direct` | 64 MiB |

- All streams: file storage, 1 replica, duplicate window 2 min. The services set `Nats-Msg-Id` = event ID (#9), so events sent twice are discarded.
- **Not persistent** (core NATS, in no stream): `vp.encode.progress`, `vp.service.heartbeat`, `vp.log.batch.<service>`, request/reply `vp.catalog.*` and `vp.matcher.recheck`.
- `vp.service.pause`/`resume` are persistent (catalog, end up in the event log); each instance reads them via core subscription (see broadcasts).
- KV keys: `analyzer`, `hash-service` (worker and matcher), `encoder`, `sorter`, `catalog` (#2). Configuration is not secret: every service may read the whole bucket; only the catalog may write.

## Credentials

Passwords are never in the configuration; they come from environment variables: `VP_NATS_SYS_PASSWORD`, `VP_NATS_ADMIN_PASSWORD`, `VP_NATS_ANALYZER_PASSWORD`, `VP_NATS_HASH_WORKER_PASSWORD`, `VP_NATS_MATCHER_PASSWORD`, `VP_NATS_ENCODER_PASSWORD`, `VP_NATS_SORTER_PASSWORD`, `VP_NATS_CATALOG_PASSWORD`. If one is missing, the server does not start.

- Development: example values in `deploy/dev/.env.example`.
- Production: generate random passwords (e.g. `openssl rand -base64 32`). The service gets the password in plain text; the server should preferably get the **bcrypt hash**:

  ```bash
  htpasswd -bnBC 11 "" 'GEHEIM' | tr -d ':\n'     # or: nats server passwd
  ```

  Put the hash in the environment variable **in double quotes**, otherwise NATS reads the `$` in the hash as a variable reference:

  ```bash
  VP_NATS_ANALYZER_PASSWORD='"$2a$11$…"'
  ```

  In a compose `.env` file accordingly `VP_NATS_ANALYZER_PASSWORD='"$2a$11$…"'` (the outer single quotes prevent substitution by Compose).

## TLS

TLS is optional and is enabled by starting with `nats-tls.conf` instead of `nats.conf`. Then only TLS connections are possible (at least TLS 1.2).

1. **Provide a certificate.** The easiest is your own small CA whose certificate the clients trust:

   ```bash
   # CA (once, keep ca-key.pem safe)
   openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
     -days 3650 -subj "/CN=video-pipeline CA" -keyout ca-key.pem -out ca.pem
   # Server certificate for the name/IP under which the clients reach the NAS
   openssl req -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
     -subj "/CN=nas.local" -keyout server-key.pem -out server.csr
   openssl x509 -req -in server.csr -CA ca.pem -CAkey ca-key.pem -CAcreateserial -days 825 \
     -extfile <(printf "subjectAltName=DNS:nas.local,IP:192.168.1.10") -out server.pem
   ```

2. **Switch the server.** Mount `server.pem` and `server-key.pem` into the container and set:
   - `VP_NATS_TLS_CERT` = path to the certificate in the container (e.g. `/etc/nats-tls/server.pem`)
   - `VP_NATS_TLS_KEY` = path to the key (e.g. `/etc/nats-tls/server-key.pem`)
   - Start the server with `-c /etc/nats/nats-tls.conf`.

   In the dev stack: put the files in `deploy/dev/tls/` and run `VP_NATS_CONFIG=nats-tls.conf docker compose -f deploy/dev/compose.yml up` (or set `VP_NATS_CONFIG` in `deploy/dev/.env`). On TrueNAS (#16) likewise in the NATS compose entry.

3. **Switch the clients.** URL `tls://<host>:4222` and `ca.pem` as trusted CA (Rust: `async_nats::ConnectOptions::add_root_certificates`, Python: `ssl.create_default_context(cafile=…)`). On the Mac it is sufficient to ship `ca.pem` with the encoder.

4. Verify: `nats --server tls://nas.local:4222 --tlsca ca.pem --user admin --password … server check connection`.

Without TLS the traffic remains unencrypted; this is acceptable only on a trusted local network.

## Dev stack

```bash
docker compose -f deploy/dev/compose.yml up            # NATS with JetStream
docker compose -f deploy/dev/compose.yml down -v       # remove everything incl. data
```

- NATS listens on `127.0.0.1:4222` (monitoring `127.0.0.1:8222`), credentials from `deploy/dev/.env.example`, your own values in `deploy/dev/.env`.
- `storage-init` creates the folders from design doc 3.2 under `deploy/dev/data` (changeable with `VP_DATA_DIR`); this directory is later mounted into the services as `/data`.
- Example: `nats --user admin --password dev-admin stream ls`

## Tests

```bash
pip install -r deploy/nats/tests/requirements.txt
# own nats-server (binary from PATH or NATS_SERVER_BIN)
pytest deploy/nats/tests
# against a fresh dev stack
VP_NATS_URL=nats://127.0.0.1:4222 pytest deploy/nats/tests
```

Checks include: validity of both configurations (`nats-server -t`), required variables, publishing/subscribing/consumer creation per user against the event catalog, work queues and deduplication, KV permissions, mandatory TLS and bcrypt passwords. CI (job `nats`) runs both variants.
