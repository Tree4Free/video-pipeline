# Design doc: Video ingest and processing pipeline

| | |
|---|---|
| **Status** | Draft v0.7 |
| **Author** | _[Name]_ |
| **Date** | 03.12.2026 |
| **Reviewers** | _[Names]_ |

**Changes since v0.6:** Re-encoding is an **optional step at the end**: after hashing and the duplicate check, a new video is filed into the library directly (losslessly repackaged to MP4 where possible, otherwise in its original container). Only afterwards is it encoded – automatically according to configurable rules (size, bitrate, codec) or manually from the UI; the encoded version replaces the library file in place, and the previous one goes to the trash. Affected: 1, 2, 3, 4.3, 5.6–5.8, 6.1, 6.6–6.8 (new), 7.2–7.6 (7.5, 7.6 new), 8.2, 9, 10, 13–15. Implementation: tracked in #53, section "Umbau v0.7" (v0.7 rework).

**Changes since v0.5:** Mac app (menu bar) replaces the launchd services on the Mac Mini (section 11.2); launchd services remain only as a deprecated fallback (#284).

**Changes since v0.4:** Letter groups follow the phone keypad (`abc` … `pqrs`, `tuv`, `wxyz`) plus `0-9`; the folder for videos that cannot be assigned is called `_Unsortiert` and sits next to the groups; Rust confirmed. No open questions left.

**Changes since v0.3:** Implementation languages fixed: hashing and matching in Python, all other services in Rust (section 3.4); to that end the analyzer is split into a Rust part (ingest, probe, decision) and a Python hash service. Library with letter groups (`/abc/<Artist>/<Title>.mp4`), artist list starts empty. Import also from subfolders of the inbox. TrueNAS Scale as the NAS platform: deployment as a custom app, Quick Sync in the container, ZFS datasets and RAM requirements of the ZFS cache.

**Changes since v0.2:** Incorporated concrete hardware (NAS with Intel N95 and 8 GB RAM, Mac Mini M6 with 32 GB RAM); hash computation separated from matching so the Mac can help hash the initial backlog; sizing (10,000+ videos, typically 15 minutes, HD) with index and throughput calculations; xav re-evaluated as a tool for parallelized encoding; sorting rules for the three naming schemes with artist list and folder "Unorganisiert" (unorganized); originals go to the trash after successful processing, deletion only via the web UI; AV1 as the default, since all playback devices support AV1.

**Changes since v0.1:** Modular service architecture with individual containers and distribution across several machines, event-driven communication with a complete event log, web UI as a project goal, scalable hash index for more than 10,000 videos, thresholds configurable in the UI, duplicate workflow with manual replacement, rejects with reasons in the DB, evaluation of SVT-AV1-Essential and xav, hardware options for Intel and Mac Mini, MP4 as the default container, decode check after encoding firmly planned, download service planned as a later extension, Mac Mini storage access via SMB (section 3.3).

---

## 1. Summary

We are building a modular, event-driven pipeline that processes videos automatically. Videos arrive by being dropped manually into an inbox folder or, later, via a dedicated download service. The pipeline:

1. reads the technical metadata and detects duplicates using perceptual hashes (vPDQ from Meta's ThreatExchange/HMA suite),
2. files new videos into a folder structure based on the file name (losslessly repackaged to MP4 where that is possible without loss),
3. **optionally** encodes individual videos afterwards to AV1 or H.265 to save space – automatically according to configurable rules (e.g. only large files) or selected manually –, checks the result with a decode pass and uses it to replace the file in the library.

A video is thus in the library within a few minutes; the lengthy encoding no longer holds anything up and pays off mainly for large files.

Each step is a separate service in its own container. The services can run on different machines, for example the encoder on a Mac Mini and everything else on an Intel NAS. They communicate exclusively via events. A web UI monitors and configures all services and is used to decide on duplicates manually.

## 2. Goals and non-goals

### Goals (phase 1)
- Process videos from the inbox folder without manual intervention.
- Detect duplicates even if they are encoded differently, scaled or slightly modified; designed for **10,000+ videos**.
- Reduce storage requirements through **optional** re-encoding to AV1 or H.265 after the video has already been filed into the library; selection by rules (size, bitrate, codec) or manually in the UI; codec, encoder and quality configurable; **MP4 as the default container** (videos that are not encoded are losslessly repackaged where possible).
- A full decode pass after every encode to detect errors.
- Rule-based sorting into the library based on the file name, independent of encoding.
- Metadata, hashes, duplicates and rejects including reasons in SQLite.
- **Modular services**, each runnable as a container on its own and distributable across several machines.
- **Event-driven:** every state change is an event; the entire history of each video can be traced without gaps.
- **Web UI:** change settings (including the duplicate detection thresholds), monitor running processes, review and resolve duplicates.
- Duplicates are never deleted automatically.

### Phase 2 (planned, not part of the first step)
- Download service that hooks in via the same events.
- Optional encoder backend with target quality (xav), see 6.3.

### Non-goals
- Media library or playback frontend.
- Matching against external hash lists (ThreatExchange feeds).
- High availability, i.e. multiple instances of the broker or catalog.

## 3. Architecture overview

```
                         ┌──────────────────────────────┐
                         │            Web UI            │
                         └──────────────┬───────────────┘
                                        │ REST + WebSocket
                         ┌──────────────▼───────────────┐
                         │      Catalog service         │  sole writer
                         │  (SQLite, event log, API)    │  of catalog.db
                         └──────────────┬───────────────┘
                                        │
  ═══════════════════════════════ NATS JetStream (events, commands, config KV) ═══════════════════════════════
        │                     │                       │                         │                      │
 ┌──────▼─────────┐  ┌────────▼─────────┐  ┌──────────▼──────────┐  ┌───────────▼───────┐  ┌───────────▼───────┐
 │ Download       │  │ Analyzer  [Rust] │  │ Hash service [Py]   │  │ Encoder   [Rust]  │  │ Sorter    [Rust]  │
 │ (phase 2)      │  │ Ingest · Probe · │  │ Hash worker (n×) ·  │  │ AV1 / H.265,      │  │ Rules →           │
 │                │  │ Decision         │  │ Matcher (1×, FAISS) │  │ Decode check      │  │ Library           │
 └────────────────┘  └──────────────────┘  └─────────────────────┘  └───────────────────┘  └───────────────────┘

           NAS (TrueNAS Scale, Intel N95, 4 cores, 8 GB):
               Broker, Catalog, Web UI, Analyzer, Hash worker, Matcher, Sorter
               (+ optional encoder with QSV for the fast H.265 profile)
           Mac Mini (M6, 12 cores, 32 GB):  Encoder (native), plus hash worker for the initial backlog
           Shared storage: all videos on the NAS; Mac Mini accesses them via SMB
```

### 3.1 Services and responsibilities

| Service | Language | Task | State | Runs on |
|---|---|---|---|---|
| **Analyzer** | Rust | Watch the inbox (incl. subfolders), take over files, `ffprobe`, SHA-256, rejects; after matching, duplicate decision and moving the file; after storing, encode decision (rules from 6.8, manual requests) | none | NAS (exactly one instance) |
| **Hash service: hash worker** | Python | Compute vPDQ hashes; stateless and can be started any number of times | none | NAS; additionally Mac for the initial backlog |
| **Hash service: matcher** | Python | Hold the FAISS index, query and add new hashes, compute match values (same image as the worker, different role) | Index in memory plus snapshot | NAS (exactly one instance) |
| **Encoder** | Rust | Optional encoding of library videos per profile (calls FFmpeg, SvtAv1EncApp or xav as a process), decode check, result probe | stateless (local working directory) | Mac Mini (native); optionally NAS |
| **Sorter** | Rust | Derive artist and title from the file name, losslessly repackage to MP4 (7.5), store, collisions, put the encoded version in place (7.6), trash | none | NAS |
| **Catalog** | Rust | Sole writer of the SQLite DB; builds the current state from events; stores all events; REST/WebSocket API for the UI | `catalog.db` | NAS |
| **Web UI** | TypeScript (SPA) | Monitoring, configuration, duplicate workflow; served by the catalog | none | NAS |
| **NATS JetStream** | (off-the-shelf program) | Event broker, work queues, config store | Streams on disk | NAS |
| **Download** (phase 2) | any | Download videos and report them as "available" | own | any |

**Why a separate catalog service?** SQLite must not be written by several machines over a network share, because locking over NFS/SMB is unreliable. That is why there is exactly one process that writes `catalog.db` on the local disk of the NAS. All other services report results as events. Anyone who wants fewer containers can merge catalog and analyzer, but then loses the clean separation between business logic and data storage.

### 3.2 Shared storage

All video files live on the NAS. The containers mount the same share at the same path (`/data`), so paths in events are valid everywhere.

```
/data
├── inbox/            manual drop (also in subfolders), later target of the download service
├── work/<video-id>/  originals taken over by the analyzer, until the sorter stores them
├── staging/<id>/     remux before storing (7.5) and finished encodes that the sorter puts in place (7.6)
├── library/          final folder structure (see 7.1)
│   ├── abc/<Artist>/<Title>.mp4    (.mkv/.avi/…, if no lossless remux is possible, 7.5)
│   ├── def/ … jkl/ … mno/ pqrs/ tuv/ wxyz/
│   ├── 0-9/<Artist>/<Title>.mp4
│   ├── _Ohne Künstler/<title>.mp4  (filed manually without an artist, 7.3)
│   └── _Unsortiert/<original name>.mp4
├── duplicates/<id>/  detected duplicates, waiting for a decision in the UI
├── rejected/<id>/    rejected files
└── trash/<id>/       originals after remux or re-encoding and replaced existing files;
                      final deletion only via the web UI
```

- `inbox`, `work`, `staging`, `library`, `duplicates`, `rejected` and `trash` live on **the same file system**. Moves between them are therefore atomic `rename` operations. On TrueNAS this means: **a single ZFS dataset** for all of these folders. If they live in different datasets, every "move" becomes a copy and delete, which is slow and not atomic (see 11.1).
- The encoder on the Mac reads the library file via SMB, encodes to the **local SSD** and copies the result to `staging/<id>/` only at the end (first as `.part`, then renamed). That way the network does not slow down encoding, and aborted copies remain invisible. Only the sorter changes the library file itself (7.6).

### 3.3 Mac Mini access via SMB

All videos live on the NAS; the Mac accesses them via an SMB share. Consequences:

- **Paths in events are logical, not physical.** Events contain paths relative to the root (`work/4711/original.mkv`). Each service has a `storage_root` setting: `/data` on the NAS, e.g. `/Volumes/videos` on the Mac (native) or the mount point in the container. This keeps an event valid on both machines.
- **Keep the mount stable:** The user mounts the share themselves (recommended: `autofs`, see `deploy/macos/README.md`) so that it is still available after sleep; the Mac app only checks reachability (#282) and shows the state. The app requires a logged-in session. Before each job the encoder checks whether the share is reachable; if not, it accepts no jobs and reports this to the UI via heartbeat.
- **The encoder writes only via `rename` within the share** (`staging/<id>/out.mp4.part` → `out.mp4`). This is atomic over SMB as well.
- **No file system events over SMB:** The Mac does not watch any folders; it receives its work only via the work queue. The inbox watcher runs on the NAS (see 5.1).
- **Unicode:** macOS can deliver file names over SMB in decomposed form (NFD). The encoder only writes names it generates itself (`out.mp4`); original names come from the event and are normalized to NFC in the sorter on the NAS.
- **Performance:** The original is read once sequentially, and only the finished result is written. Gigabit Ethernet is sufficient for AV1 software encoding, because encoding is far slower than the link. With SMB, packet signing (SMB signing) is often active on macOS and slows things down noticeably; it can be disabled via `/etc/nsmb.conf` (`signing_required=no`) if the NAS allows it.
- **Encoder in a container on the Mac:** Docker Desktop passes `/Volumes/…` through via the VM file sharing, which slows things down further. It is better to mount the SMB share directly as a Docker volume with the CIFS driver. This, too, argues for running the encoder natively on the Mac.

### 3.4 Implementation: languages and libraries

**Principle:** Python only where the hash libraries require it (vPDQ, PDQ, FAISS). Everything else in **Rust**.

**Why Rust and not Kotlin/Java?**

| Criterion | Rust | Kotlin/Java (JVM) |
|---|---|---|
| RAM per service | typically 10–50 MB | typically 150–400 MB per JVM |
| With 4–5 services on a NAS with 8 GB | not critical | noticeable; competes with the ZFS cache and the index |
| Encoder native on the Mac | a single binary for `aarch64-apple-darwin`, bundled as a child process of the Mac app | requires an installed JVM |
| Container images | very small (statically linked, distroless) | larger |
| NATS client | `async-nats` (official, with JetStream and key-value) | `jnats` (official, mature) |
| Development speed | slower at the start | faster if Kotlin is familiar |

The deciding factors are the NAS's 8 GB of RAM and the native encoder on the Mac. If Kotlin is chosen anyway, nothing changes in the architecture: the services only talk to each other via events. Switching individual services later is also possible.

**Building blocks (Rust):**
- `tokio` (async runtime), `async-nats` (events, work queues, key-value)
- `notify` (file system events, recursive) for the inbox
- `rusqlite` or `sqlx` (SQLite) in the catalog
- `axum` (REST and WebSocket) in the catalog; also serves the built web UI
- `serde`/`serde_json`, `ulid`, `tracing` (structured logs)
- FFmpeg, `ffprobe`, `SvtAv1EncApp` and xav are called as **external processes**, not linked as libraries. This keeps the build simple and allows the tools to be updated independently.

**Building blocks (Python, hash service):** `vpdq`, `pdqhash`, `faiss-cpu`, `numpy`, `nats-py`, `pydantic`.

**Shared event definitions:** All event and command schemas live centrally in the repository as **JSON Schema**. The Rust types (e.g. with `typify`) and the Python models (`datamodel-code-generator` for pydantic) are generated from them. A CI step checks that both sides match the schema.

**Repository layout (monorepo):**

```
/schemas            JSON schemas for events, commands, configuration
/crates/common      Rust: event envelope, NATS connection, config watch, heartbeat, path mapping
/crates/analyzer
/crates/encoder
/crates/sorter
/crates/catalog
/python/hash-service
/web                Web UI (TypeScript)
/deploy             Compose file for TrueNAS, macOS build scripts
/macos-app          Menu bar app (Swift)
```

## 4. Event-driven design

### 4.1 Broker: NATS JetStream

| Option | Assessment |
|---|---|
| **NATS JetStream** (recommended) | A single small program, runs on x86 and ARM. Offers persistent streams with replay, work queues for distributing to several encoders and a key-value store for the configuration including change history. |
| Redis Streams | Also lightweight, but persistence and consumer groups are less convenient; no built-in config store with watch. |
| RabbitMQ | Mature, but heavier to operate; replay only with the streams plugin. |
| MQTT | No replay of history; unsuitable as an event log. |

**Permissions and consumers (#76):** Each service may only create, read and acknowledge JetStream consumers under fixed names `<service>-<subject>` (permissions in `deploy/nats/nats.conf`, generated from the event catalog); only the catalog may use `STREAM.UPDATE`. Messages that **every instance** must see (`vp.service.pause/resume` – only for the processing services, not for the catalog (#254) –, `vp.job.retry/cancel`, artist events at the sorter; `vp.job.retry` also at the sorter) are read by the services via a core NATS subscription instead of via per-instance consumers: at most once, without redelivery after a reconnect (the sorter then reloads the artist list). Details: `deploy/nats/README.md`.

### 4.2 Event format

A uniform envelope modeled on CloudEvents:

```json
{
  "id": "01JD7X…",               // ULID, unique, sortable by time
  "type": "video.hashed",
  "version": 1,                  // schema version of the payload
  "source": "analyzer@nas-01",
  "time": "2026-11-23T19:44:12.381Z",
  "subject": "video/4711",       // affected object
  "correlation_id": "01JD7W…",   // same for all events of a video
  "causation_id": "01JD7X…",     // event that triggered this one
  "data": { … }
}
```

`correlation_id` and `causation_id` make it possible to show a timeline and a cause-and-effect chain for each video in the UI.

### 4.3 Event catalog

**Events** (facts, past tense) and **commands** (requests, mostly from the UI) are kept separate.

| Subject | Kind | Producer | Consumer |
|---|---|---|---|
| `vp.file.available` | Event | Analyzer (inbox watcher), Download | Analyzer |
| `vp.video.ingested` | Event | Analyzer | Catalog |
| `vp.video.probed` | Event | Analyzer | Catalog |
| `vp.video.rejected` | Event | Analyzer, hash worker (`HASH_FAILED`), Sorter (`SORT_NO_RULE`); the catalog still processes encoder events `ENCODE_FAILED`/`VERIFY_FAILED` from v0.6 in the event log (rebuild) | Catalog, Analyzer (hash-worker rejects only, #428) |
| `vp.hash.requested` | Command (work queue) | Analyzer | Hash worker |
| `vp.video.hashed` | Event | Hash worker | Matcher, Catalog |
| `vp.match.completed` | Event | Matcher | Analyzer, Catalog |
| `vp.video.unique` | Event | Analyzer | Catalog |
| `vp.video.duplicate_detected` | Event | Analyzer | Catalog, UI |
| `vp.sort.requested` | Command (v0.7) | Analyzer | Sorter, Catalog (`SORT_QUEUED`) |
| `vp.sort.completed` / `.unorganized` / `.failed` | Event | Sorter | Catalog; Analyzer (encode decision, 6.8); Matcher (remove replaced videos from the index) |
| `vp.library.moved` | Event | Sorter | Catalog (update `videos.stored_path` and `sort_info`) |
| `vp.library.rename` | Command | UI → Catalog | Sorter |
| `vp.encode.select` | Command (v0.7) | UI → Catalog | Analyzer (encode manually, exclude, allow again; 6.8) |
| `vp.encode.scheduled` | Event (v0.7) | Analyzer | Catalog (`encode_status` `QUEUED`), UI |
| `vp.encode.requested.<profil>` | Command (work queue) | Analyzer | Encoder |
| `vp.encode.started` / `.progress` / `.completed` / `.failed` | Event | Encoder | Catalog, UI; `.failed` also Analyzer (counting retries) |
| `vp.encode.skipped` | Event (v0.7) | Encoder | Catalog, UI |
| `vp.verify.completed` / `.failed` | Event | Encoder | Catalog, Sorter |
| `vp.library.reencoded` | Event (v0.7) | Sorter | Catalog, UI |
| `vp.sort.suggested` | Event | Sorter | Catalog, UI |
| `vp.artist.added` / `.renamed` / `.merged` | Event | Sorter, Catalog | Sorter, Catalog |
| `vp.artist.removed` / `.alias_added` / `.alias_removed` | Event | Catalog | Catalog, Sorter |
| `vp.sort.assign` | Command | UI | Sorter |
| `vp.artist.prerun` / `vp.artist.import` | Command | UI | Sorter |
| `vp.artist.prerun_completed` | Event | Sorter | Catalog, UI |
| `vp.trash.added` / `.restored` / `.purged` | Event | Sorter, Catalog | Catalog, UI; `.added` also Matcher (removes hashes of discarded duplicates, #136) |
| `vp.trash.purge` / `vp.trash.restore` | Command | UI | Sorter |
| `vp.reject.trash` | Command | UI → Catalog | Sorter |
| `vp.duplicate.resolve` | Command | UI → Catalog | Catalog, Analyzer, Sorter, Matcher (exception list) |
| `vp.job.retry` / `vp.job.cancel` | Command | UI; `vp.job.cancel` also Analyzer (on `exclude`, 6.8) | affected service |
| `vp.service.pause` / `vp.service.resume` | Command | UI | affected service |
| `vp.config.changed` | Event | Catalog | all |
| `vp.service.heartbeat` | Event (not persistent) | all | Catalog, UI |
| `vp.log.batch.<service>` | Event (not persistent) | all Rust and Python services | Catalog |

- **`vp.job.retry` with `orphaned: true` (#269):** The optional flag (default `false`, only with `stage: encode`) means that the sender (catalog API or watchdog) has verified that no encoder is working on the job. The analyzer may then re-queue the video even if its `encode_status` is `ENCODING`; the catalog sets it to `QUEUED` in that case (up to v0.6: status `ENCODE_QUEUED`). Without the flag the previous behavior applies (encoder aborts the local job, NATS redelivers). The catalog's watchdog sends this command itself with `requested_by: watchdog`; the catalog therefore is still not a producer of `video.rejected`. The schema has existed since #268.
- The heartbeat optionally contains `commit` (build commit, 12 characters, `-dirty` if applicable, otherwise `unknown`; #367). Rust services set it at build time (`vp-build-info`, env `VP_GIT_COMMIT`), the hash service reads `hash_service/BUILD_COMMIT`; older senders omit the field.
- `*.progress` and `heartbeat` go over plain NATS without persistence so that the event log does not overflow. The work queues live in their own streams (`VP_HASH` for `vp.hash.requested`, `VP_ENCODE` for `vp.encode.requested.>`), all other subjects in the JetStream stream `VP_EVENTS`. The catalog does not read `VP_HASH`/`VP_ENCODE` (an additional consumer would consume jobs); it only learns about requests through the follow-up events. From v0.7 on, the analyzer additionally reports every encode decision as `vp.encode.scheduled` in `VP_EVENTS`; from this the catalog sets `encode_status` `QUEUED` (10). `vp.sort.requested` lives in `VP_EVENTS` so that the catalog sees `SORT_QUEUED`; the sorter reads it via a durable consumer. Up to v0.6 the catalog derived `ENCODE_QUEUED` from `vp.video.unique`, `vp.duplicate.resolve` (`replace`/`not_duplicate`) and `vp.job.retry` (`stage: encode`); for rebuilding old event sequences this now applies only to `vp.job.retry`. `vp.video.unique` and `vp.duplicate.resolve` no longer change the status (indistinguishable from v0.7): when an old sequence is rebuilt, a video stays in `HASHED`/`DUPLICATE` until `vp.encode.started` moves it to `ENCODING`; the final status and `encode_status` are then still correct.
- **Log forwarding (#366):** Each service sends its application logs in batches as `vp.log.batch.<service>` (core NATS, not persistent, payload schema `log.batch`; the catalog reads `vp.log.batch.>`, each service may only publish on its own subject). A batch contains 1 to 500 entries (`ts`, `level`, `target`, `message`, `fields`, optionally `video_id` if a field `video_id` is a valid ULID), at most about 256 KiB, and `dropped` (entries discarded since the last batch sent). In `vp_common::telemetry` a `tracing` layer puts the entries into a ring buffer (10,000 entries; when it is full, the oldest is dropped and counted); a task sends at most once per second as soon as NATS is connected, with its own publisher without a status pipe. A send error discards the batch (no retry backlog), increments `dropped` and produces exactly one warning per outage. Logging never blocks. Entries at or above `VP_LOG_FORWARD_LEVEL` (`off|error|warn|info|debug|trace`, default `info`) are forwarded, independently of `RUST_LOG` for stdout; entries from `async_nats*` and `vp_common::telemetry*` are never forwarded. **Redaction:** fields whose name contains `password`, `passwd`, `secret`, `token`, `api_key`, `apikey`, `authorization`, `credential` or `cookie` get the value `[redacted]`; in the message and field values, `scheme://user:pass@` becomes `scheme://user:***@` and `Bearer <x>` becomes `Bearer ***`. The rules are in `crates/common/src/telemetry/redact.rs`, the shared test vector in `crates/common/tests/data/redact_cases.json` (Rust and Python both check it). The Python services (hash worker, matcher) forward via a `logging.Handler` in `hash_service.runtime.logs` according to the same rules (buffer, batches, `VP_LOG_FORWARD_LEVEL`; the loggers `nats*` and `hash_service.runtime.logs` are excluded). The catalog stores the batches (see 8.2 `logs`, 8.3), the REST query `GET /logs` is described in 9; the WebSocket channel `logs` delivers newly stored entries live (filters as for `GET /logs` without time range, no catch-up; on backlog `logs_dropped` with the number of skipped entries instead of dropping the connection), and the UI shows them in the "Logs" area (section 9).
- **Schemas:** One payload schema per subject under `schemas/events/` or `schemas/commands/`, mapping and streams in `schemas/catalog.json`, overview in `schemas/README.md`. `type` in the envelope is the subject without `vp.` and without the profile suffix (`encode.requested`).
- **Video ID:** a ULID that the analyzer assigns at ingest – also for files that are rejected before ingest. It is the `correlation_id` of all events of the video and the folder name in `work/`, `staging/`, `duplicates/`, `rejected/` and `trash/`. The DB's INTEGER ID (8.2) does not appear in events; the mapping goes via `videos.correlation_id`.
- **Contents that follow from the flow:**
  - `vp.video.ingested` contains the SHA-256 of the original; `vp.hash.requested` contains the logical path and SHA-256, and the hash worker passes it on to the matcher in `vp.video.hashed`.
  - `vp.match.completed` contains all candidates with `match_type` (`exact` via SHA-256, `perceptual`, `partial`), both percentages (`query_match_pct`, `target_match_pct`) and the thresholds used (5.5). The matcher filters out pairs from the exception list itself; an empty candidate list = no duplicate.
  - `vp.sort.requested` contains the logical path in `work/<id>/`, the original name, `inbox_relpath`, the source probe and optionally `replaces_video_id` (replace flow 5.8); `vp.sort.completed` reports it as `replaced_video_id` (up to v0.6 the field went via `vp.encode.requested` and `vp.verify.completed`).
  - `vp.encode.requested.<profil>` (from v0.7) contains the current library path and the `source_sha256` of the library file; the encoder passes `source_sha256` through via `vp.verify.completed`, and the sorter uses it before putting the result in place to check that the library file is unchanged (7.6).
  - Re-sorting (7.3): `vp.sort.suggested` per matching video in `_Unsortiert`; confirmation is via `vp.sort.assign`.
  - Pre-run (7.2): `vp.artist.prerun` → `vp.artist.prerun_completed` (candidate list with frequency, examples and forecast for `_Unsortiert`) → `vp.artist.import` (confirmed list) → `vp.artist.added` with `source: import`.
  - Service control (UI area "Services"): `vp.service.pause` / `vp.service.resume` for a service or a single instance (not for the catalog, #254).
- **Queries (request/reply):** Read-only queries go over core NATS request/reply without envelope and without the event log: `vp.catalog.*` at the catalog (hash export, video row, artist list) and `vp.matcher.recheck` at the matcher („Erneut prüfen“ (recheck), 5.5; the requester is the catalog). Schemas under `schemas/queries/`, mapping in `schemas/catalog.json` (`queries`), details in `schemas/README.md`.
- **"At least once" delivery:** Every handler is idempotent and remembers event IDs it has already processed.
- **Flow as choreography:** Each service reacts to the previous event. There is no central orchestrator. The catalog holds the overall state of a video by condensing the events into a state machine (see 10).

### 4.4 Distribution of encoding jobs

- Each encoder profile has its own work queue subject, e.g. `vp.encode.requested.av1-svt-essential` or `vp.encode.requested.hevc-videotoolbox`.
- At startup each encoder instance reports its capabilities via heartbeat: platform, available encoders, hardware acceleration, number of parallel jobs. It only subscribes to the profiles it supports.
- If several instances are running (Mac and NAS), JetStream distributes the jobs automatically. A job that is not acknowledged (crash) is redelivered after a timeout. Long encodes therefore regularly send an "in progress" signal.
- The default profile can be selected in the UI, optionally with rules such as "above 2160p → profile X". **Whether** a video is encoded at all is decided by the encode rules or the manual selection (6.8).

### 4.5 Configuration

- The configuration lives in the **NATS key-value bucket `vp-config`**, one key per service. The bucket is versioned so that older states can be restored.
- The UI writes via the catalog API; the catalog validates against a JSON schema and then writes to the bucket.
- Services watch their key and apply changes at runtime. Running jobs keep the settings they were started with.
- Every change produces `vp.config.changed` and thus also ends up in the event log (who changed what and when).
- **Catalog key `stuck_jobs.watchdog` (in progress, #269):** Settings for automatically retrying orphaned encodes (videos with `encode_status` `ENCODING`; settings `enabled`, `encoding_liveness_s` ≥ 300, `max_auto_retries`, `interval_s`; defaults `true`/900/2/60). The schema has existed since #268, the logic follows with #269.
- **Catalog key `logs` (#366):** Retention of the forwarded application logs (`retention_days`, default 14, minimum 1; `max_rows`, default 200000, minimum 1000): the catalog deletes older entries or the oldest ones above the limit (implementation in #370: every 10 minutes, at startup after 30 s and after a burst of more than `max_rows / 10` new entries; changes take effect at the next run without a restart).
- **Retired keys (#340):** Services and the catalog ignore removed configuration keys (currently `encoder.skip_if_already_efficient` and `encoder.already_efficient`) with a warning when loading a stored state. The catalog no longer returns or stores them; "restoring" old revisions remains possible. The schemas themselves no longer know these keys.

## 5. Analyzer (Rust) and hash service (Python): ingest, probe, duplicate detection

### 5.1 Ingest

- File system events on `/data/inbox` **recursively including all subfolders**, plus a periodic recursive full scan as a safeguard. Newly created subfolders are watched automatically. File system events over NFS/SMB are unreliable; the watcher therefore runs on the NAS itself.
- **Stability check:** size and modification time unchanged over a configurable period. Files with `.part`/`.tmp` are ignored.
- **Ignore system files:** Copying from the Mac via SMB creates companion files that are not videos: `._*` (AppleDouble), `.DS_Store`, as well as `Thumbs.db`, `desktop.ini` and all hidden files. They are skipped and not reported as rejects.
- **Subfolders:** The relative path in the inbox (e.g. `Konzerte/2024/Lena Muster - Sommerlied.mp4`) is stored as `inbox_relpath`. By default only the file name counts for sorting. Optionally (default: off) the direct parent folder can serve as an artist hint if the file name contains no artist.
- **Cleanup:** Subfolders that are empty after takeover (apart from ignored system files) are removed after a waiting period. The inbox itself remains. Only pure system files (`._*`, `.DS_Store`, `Thumbs.db`, `desktop.ini`) are removed along with them; incomplete copies (`.part`/`.tmp`), other hidden files and hidden folders could be user data and prevent the cleanup. **Protected folders** are never removed, even when empty (e.g. fixed target folders of a downloader): glob patterns relative to the inbox (`*`/`?` within one level, `**` across levels) from `analyzer.inbox.protected_dirs` (live) plus `VP_INBOX_PROTECTED_DIRS` (deployment, comma separated); their parent folders stay as well.
- Takeover via atomic `rename` to `work/<video-id>/` and event `vp.video.ingested`.
- The download service (phase 2) also drops files into `inbox` or sends `vp.file.available` with the path and source metadata (URL, time). The analyzer treats both paths the same way.

### 5.2 Probe and rejects

`ffprobe` provides container, codecs, duration, resolution, frame rate, bitrate, color depth/HDR, audio and subtitle tracks.

Every rejected file is moved to `rejected/<id>/` **and** recorded with its reason in the `rejects` table:

| Reason code | Meaning |
|---|---|
| `UNSUPPORTED_EXTENSION` | file extension not on the allow list |
| `PROBE_FAILED` | `ffprobe` cannot read the file |
| `NO_VIDEO_STREAM` | contains no video stream |
| `TOO_SHORT` | shorter than the configured minimum duration |
| `HASH_FAILED` | vPDQ computation failed |
| `ENCODE_FAILED` | only up to v0.6: encoding failed after all retries; from v0.7 not a reject, but `encode_status` `FAILED` (6.6) |
| `VERIFY_FAILED` | only up to v0.6: the decode check found errors; from v0.7 not a reject, but `encode_status` `FAILED` (6.6) |
| `SORT_NO_RULE` | no sorting rule matches and no fallback wanted (`sorter.unorganized_fallback: false`, see 7.3) |
| `MANUAL` | rejected manually in the UI |

Additionally stored are the detail message (e.g. stderr excerpt), the service and the triggering event. The UI has a dedicated view for this with „Erneut versuchen“ (retry) and „Endgültig löschen“ (delete permanently).

- **Hash rejects (#428):** The hash worker mounts `/data` read-only. Its `vp.video.rejected` (`HASH_FAILED`) already names the target path `rejected/<id>/<file>` and the original name from the analyzer's ingest marker; the analyzer, which owns `work/<id>/`, moves the file there when it receives the event (durable consumer on `vp.video.rejected`, only `service: hash-worker`) and records the reject in its marker. It sends no event of its own.
- **Retrying probe and hash rejects (#427):** „Erneut versuchen“ sends `vp.job.retry` with `stage: probe` (analyzer reject) or `stage: hash` (hash-worker reject). The analyzer moves the file from `rejected/<id>/` back to `work/<id>/` (crash-safe via the marker stage `restoring`) and continues the ingest: a probe retry probes again with the **current** rules (`vp.video.probed` + `vp.hash.requested`, or a new `vp.video.rejected` if the rule still applies), a hash retry queues `vp.hash.requested` again. The catalog marks the open rejects `RETRIED` on `vp.job.retry` and moves the video from `REJECTED` to `INGESTED` (probe) or `PROBED` (hash). If the file is missing in both places, the analyzer answers with a new `vp.video.rejected`. A redelivered command (same ID) changes nothing.

### 5.3 Hashing

- **SHA-256** over the original file: detects bit-identical copies immediately, without decoding the video.
- **vPDQ** (Python package `vpdq`, requires FFmpeg): one PDQ hash per sampled frame (default 1 frame/s, configurable). Unlike TMK+PDQF, vPDQ also detects excerpts within longer videos.
- **The original is hashed before encoding**, so that duplicates cost no encoding time. vPDQ is robust against re-encoding, so the original later also matches against existing videos that have already been encoded.
- **Frame thinning:** Consecutive frames whose PDQ hash barely differs from the previous one (Hamming distance < configurable value, e.g. 10) are not stored. For static scenes this reduces the amount of data considerably without degrading detection.
- Note: According to the project, the `vpdq` Python bindings do not run natively on Windows. This does not matter in the Linux container on the NAS.

**Hash computation and matching separated:** For vPDQ the whole video has to be decoded, even if only 1 frame/s is hashed. On the N95 (4 weak efficiency cores) this is the bottleneck for an initial backlog of 10,000+ videos. Therefore:

- Hash computation runs in stateless **hash workers** that fetch jobs from the work queue `vp.hash.requested` and report back `vp.video.hashed` with the frame hashes. Matching is handled by a single **matcher** instance in the hash service. It reports `vp.match.completed`; the analyzer (Rust) then decides between "new" and "duplicate" and moves the file. This keeps all file operations in Rust, and Python only computes.
- **On the NAS** the hash worker decodes via Quick Sync. The N95 decodes H.264, HEVC, VP9 and AV1 in hardware. To do so, the worker generates the frames itself with `ffmpeg -hwaccel qsv … -vf fps=1` and hashes them with PDQ (`pdqhash`). This corresponds to the vPDQ method but offloads the CPU. Whether the results are bit-identical to `vpdq.computeHash` is checked in M3. Small deviations are not critical thanks to the Hamming tolerance, but all videos must be hashed with the same method.
- **For the initial backlog** an additional hash worker runs on the Mac. It has considerably more CPU power, reads via SMB and hashes with hardware decoding via VideoToolbox. In ongoing operation with individual new videos, the NAS alone is sufficient.

### 5.4 Scalable index for 10,000+ videos

**Sizing:** 10,000 videos, 5–60 minutes, typically 15 minutes, mostly HD.

| | 10,000 videos | 20,000 videos (headroom) |
|---|---|---|
| Frame hashes at 1 hash/s, avg. 15 min | 9 M | 18 M |
| raw hash data (32 bytes) | ≈ 290 MB | ≈ 580 MB |
| after frame thinning (assumption: −40 %) | ≈ 5.4 M / 175 MB | ≈ 10.8 M / 350 MB |

A brute-force comparison of every new frame against millions of hashes is too slow on the N95; an index is required.

**RAM budget on the NAS (8 GB):** TrueNAS and the ZFS cache (ARC) need their share (see 11.1). The Rust services, NATS and the web UI together use a few hundred MB. **1.5 GB** is planned as the upper limit for the matcher (Docker memory limit), so that the index fits even with 20,000 videos; a hash worker on the NAS gets 512 MB. The actual size is measured in M3; the measurements so far are in [`docs/measurements/index.md`](measurements/index.md). With the default parameters of `IndexBinaryMultiHash` (16 × 16 bits) the budget is exceeded, `IndexBinaryHash` (20 bits) stays within it; #29 decides which index becomes the default based on the N95 figures.

**Two-stage search:**

1. **Candidate search via FAISS:** All frame hashes live in a binary FAISS index for Hamming distances (`IndexBinaryMultiHash` or `IndexBinaryHash`, both built for range search with a small radius). The index type is interchangeable and is selected via the matcher's environment variable `VP_MATCHER_INDEX` (`multihash:16x16`, default, or `hash:20`); this is a deployment decision tied to the snapshot: changing the type triggers a rebuild from `catalog.db`. For the new video, an evenly distributed sample of frames is queried: at least `candidate_sample_frames` (default 64), otherwise every 4th frame, at most 1024. This allows a short existing excerpt to be found even in a long new video: it needs about `candidate_min_hits × n / 1024` frames (≈ 56 s for a 2 h video), instead of about 12.5 % of the length with a fixed sample of 64. Every hit within `distance_tolerance` yields a video ID; videos with enough hits become candidates.
2. **Full vPDQ comparison** only against these few candidates. It yields the percentages of how much of the new video is contained in the old one and vice versa.

**Further properties:**
- The radius is a query parameter. Thresholds can therefore be **changed in the UI without rebuilding the index**.
- New videos are added incrementally. The index is saved as a snapshot periodically and on shutdown, and loaded at startup, or rebuilt from `catalog.db` if the snapshot is missing, stale or belongs to a different index type. The snapshot format (v2) consists of individual `.npy` files; when loading, `codes.npy` is read in blocks and inserted into the index so that no memory spike from a second full copy occurs.
- For mapping index entry → video there is an array of sequential IDs.
- **Concurrency:** Matching runs sequentially in a single worker. A video is added to the index before the next one is checked. This way, even two copies delivered at the same time are detected as duplicates.
- **Memory requirements:** The index needs a multiple of the raw hash data; with 10,000 videos and `IndexBinaryMultiHash` (16 × 16), however, measurements (#28) show ≈ 1.2 GB instead of the originally assumed less than 1 GB; `IndexBinaryHash` (20 bits) is at ≈ 0.4 GB (details and caveats in `docs/measurements/index.md`, decision in #29). If the budget gets tight, a lower sampling rate (e.g. 1 hash every 2 s) or stronger frame thinning helps. Both can only be changed by re-hashing all videos; they are therefore fixed before the initial backlog.

### 5.5 Thresholds (configurable in the UI)

| Parameter | Meaning | Initial value |
|---|---|---|
| `distance_tolerance` | max. Hamming distance between two frame hashes | 31 |
| `quality_tolerance` | ignore frames with lower PDQ quality (e.g. black frames) | 50 |
| `match_percent_duplicate` | match in both directions ≥ value → duplicate | 80 % |
| `match_percent_partial` | match in only one direction ≥ value → excerpt | 80 % |
| `candidate_min_hits` | minimum hits in the sample for a candidate | 8 |
| `sample_interval_s` | sampling interval for vPDQ | 1.0 |
| `frame_dedupe_distance` | thinning of similar consecutive frames | 10 |

The initial values are starting points; the real values are calibrated with a test set (see 13). Using the „Erneut prüfen“ (recheck) function, the UI can show how changed values affect existing pairs: the UI calls `POST /duplicates/recheck`, and the catalog asks the matcher via `vp.matcher.recheck` (4.3). Only values that do not require re-hashing can be changed; `sample_interval_s` and `frame_dedupe_distance` are not among them (5.4).

### 5.6 Result

- **No duplicate:** `vp.video.unique` and `vp.sort.requested`; the sorter stores the video directly in the library (7.2). Whether it will be encoded later is decided only after storing (6.8).
- **Duplicate or excerpt:** Move the file to `duplicates/<id>/` and send `vp.video.duplicate_detected` with a reference to the existing video, the match types (`exact`, `perceptual`, `partial`), the percentages and the quality comparison (5.7). **Nothing is deleted, filed into the library or encoded** until a decision has been made in the UI.

### 5.7 Quality comparison for duplicates

A comparison is computed for the new and the existing video and shown side by side in the UI. Each criterion yields +1 (new video better), −1 (worse) or 0 (equal or unknown, e.g. if source metadata is missing). The **sum of sign × weight** decides: if the sum is greater than 0, the new video is considered **better**.

The default weights 16/8/4/2/1 produce the following ranking strictly, because each weight is greater than the sum of all following ones. The ranking is configured via the **weights**; criteria can be disabled individually. A weight of 0 keeps a criterion out of the sum, but it is still evaluated and displayed. The order of the list only determines the display.

1. higher resolution (16),
2. longer duration, i.e. more complete (decisive for excerpts) (8),
3. higher color depth or HDR (4),
4. higher effective quality, estimated from bits per pixel and frame, weighted by codec efficiency (2),
5. more audio channels or higher audio bitrate (1).

Important: the existing video may already have been re-encoded (6.8). The comparison is therefore always made against the **source metadata of the existing video** from the DB (`src_*` fields, including `src_audio_channels`, `src_audio_bitrate` and `src_video_bitrate`, see 8.2), not against the encoded file. The effective quality (item 4) uses the video bitrate if it is known for both videos, otherwise the total bitrate. The audio criterion (item 5) is only 0 (unknown) if the audio values of one of the two videos are missing. Implementation: #234 (catalog) and #235 (analyzer).

### 5.8 Duplicate workflow in the UI

| Action | Effect |
|---|---|
| **Neue Datei übernehmen** (accept new file) | The new file is filed into the library (`vp.sort.requested` with `replaces_video_id`); after that the encode rules apply to it as to any new video. Only once it has been stored successfully is the old file moved to `trash/`, where it can be deleted permanently. The old DB entry is marked as `REPLACED` and points to the new one. Old hashes are removed from the index. |
| **Neue Datei verwerfen** (discard new file) | The file in `duplicates/` is moved to `trash/`; the entry is kept as `DISCARDED`. |
| **Kein Duplikat** (not a duplicate) | False alarm: the file continues normally (sorting, then encode rules). The pair is put on an exception list and is not reported again. |
| **Später entscheiden** (decide later) | No change. |

Each action is a `vp.duplicate.resolve` command with user and timestamp and appears in the event log. If the analyzer cannot carry out „Neue Datei übernehmen“ or „Kein Duplikat“, it reports `vp.video.rejected` (see 10). The pipeline never deletes files itself; at most it moves them to `trash/` (see 7.4).

## 6. Encoder service

### 6.1 Job flow

From v0.7 the encoder only encodes videos that **are already in the library** and have been selected according to 6.8. Until the job is finished, the library file remains unchanged and playable.

1. Fetch the job from the work queue, send `vp.encode.started`.
2. Read the library file (path from `vp.encode.requested`; if it differs, the current `stored_path` via `vp.catalog.video.get`) and encode it into the local working directory; progress as `vp.encode.progress`.
3. **Decode pass** over the result (6.6).
4. Check the result via `ffprobe` and record the metadata. If it is not smaller than the library file (or smaller by less than `min_saving_percent`, 6.8), it is discarded: `vp.encode.skipped` (`NOT_SMALLER`), the library file stays.
5. Copy the result as `.part` to `/data/staging/<id>/` and rename it.
6. Send `vp.verify.completed` with all metadata of the result and `source_sha256`, or `failed` with a reason. Putting it in place in the library is handled by the sorter (7.6).

**Liveness signal (#274):** From `vp.encode.started` until the end of the job the encoder sends a `vp.encode.progress`
at least every 30 s – also during the decode pass, verification and staging copy
(there with `percent: 100`, without `fps`/`eta`). This way the watchdog for orphaned encodes (#269) never considers a
healthy job orphaned. A cancellation (cancel) also interrupts verification and staging
(the copy after at most one 1 MiB block; `.part` is removed).

**No getting stuck in `ENCODING` (#267):** If the *last* JetStream delivery of a job
(`max_deliver`) ends without a result – infrastructure error, shutdown abort or unreachable
storage –, the encoder sends `vp.encode.failed` (`will_retry: false`) and acknowledges the message instead of
silently discarding it (up to v0.6 additionally `vp.video.rejected` with `ENCODE_FAILED`). The
library file remains unchanged, the video stays `STORED`/`UNORGANIZED` with `encode_status`
`FAILED` (10) and can be re-queued via `vp.job.retry` (`stage: encode`). For crashes during the last delivery
the encoder creates a local lease file per running job under `<VP_WORKDIR>/.leases/<video_id>.json`.
At startup (before the consumers) it cleans up its own instance's leases: it removes the local
working directory and sends the completion events only if no delivery is
left. Leases of other instances remain untouched; nothing under `/data` is changed.

### 6.2 Hardware: what is possible where

| | NAS: Intel N95 (Alder Lake-N, 4 E-cores, 8 GB) | Mac Mini: Apple M6 (12 CPU cores, 32 GB) |
|---|---|---|
| **AV1 software** (SVT-AV1 / -Essential) | technically yes, but far too slow for 10,000 videos | ✔ **main encoder** |
| **AV1 hardware encoding** | ✘ (only from Arc or Meteor Lake) | ✘ M6 decodes AV1 in hardware but does not encode it |
| **AV1 hardware decoding** | ✔ Quick Sync | ✔ VideoToolbox |
| **H.265 software** (x265) | too slow | ✔ technically; not in the app bundle (LGPL FFmpeg without libx265, 11.2) |
| **H.265 hardware** | ✔ Quick Sync (`hevc_qsv`) | ✔ VideoToolbox (`hevc_videotoolbox`) |
| **Container note** | QSV in the container needs `/dev/dri` | Docker on macOS runs in a Linux VM without access to VideoToolbox → run the encoder **natively** (child process of the Mac app, 11.2) |

**Conclusions:**
- Since all playback devices support AV1, **AV1 is the default**. It is encoded in software on the **Mac Mini**; it is the only sensible AV1 encoder in this setup.
- The **NAS does not encode** in normal operation. Its Quick Sync unit is used for hardware decoding during hashing (5.3). An H.265 QSV encoder on the NAS remains as an optional profile, e.g. if the Mac is unavailable for a longer period.
- Hardware H.265 produces considerably larger files than software AV1 at the same quality. It remains only as a "fast" profile.

**Mac Mini as encoder:** Two modes of operation, same code:
- **Native** (recommended): Mac app with bundled `vp-encoder`, `SvtAv1EncApp`, LGPL FFmpeg and embedded Python (11.2). Full CPU performance, VideoToolbox available.
- **Container** (ARM64 Linux image): meets the "runs as a container" requirement, but only software encoding and some overhead from the VM.

### 6.3 Evaluation: SVT-AV1-Essential and xav

**SVT-AV1-Essential**
- Fork of SVT-AV1 with sensible defaults and convenience features, intended for good results without parameter tuning.
- Simple presets `--speed` (slower … faster) and `--quality` (higher … lower) that adapt automatically to the resolution. Preset and CRF can still be set directly.
- Enforces 10-bit encoding and adopts psychovisual optimizations from SVT-AV1-PSY/-HDR. These defaults are slower than mainline; this can be compensated with a faster `--speed`.
- Built-in scene change detection (`--scd`) for keyframes at cuts, i.e. better seeking in the video.
- Supports HDR10+ and Dolby Vision.
- Same license as mainline (BSD-3-Clause-Clear plus AOM patent license); build script for Linux and macOS.
- Limitation: the FFmpeg integration is not documented, and it is unclear whether `--speed`/`--quality` take effect via FFmpeg.

**→ Assessment: sensible and recommended as the default AV1 encoder.** Used via the standalone program `SvtAv1EncApp` in a pipe:

```
ffmpeg -i original -map 0:v:0 -pix_fmt yuv420p10le -f yuv4mpegpipe -strict -1 - \
  | SvtAv1EncApp -i stdin --speed slow --quality medium --scd 1 -b video.ivf
ffmpeg -i video.ivf -i original -map 0:v -map 1:a? -c copy -movflags +faststart out.mp4
```

Color and HDR10 metadata (`--color-primaries`, `--transfer-characteristics`, `--matrix-coefficients`, `--color-range`, `--mastering-display`, `--content-light`) are passed from the probe as arguments to `SvtAv1EncApp`, because y4m does not carry them. Sources with a variable frame rate are converted to a constant frame rate in the decoding `ffmpeg` via `-fps_mode cfr -r <avg>` (duration and audio sync are preserved, warning `VFR_CONVERTED_TO_CFR`). Dynamic HDR metadata (HDR10+, Dolby Vision) is dropped with the warning `HDR_DYNAMIC_METADATA_DROPPED`; if mastering display or content light level is missing for HDR10, the plan reports `HDR_METADATA_INCOMPLETE`.

Audio and, where MP4-compatible, subtitles are taken from the original during muxing (6.5). Mainline `libsvtav1` directly in FFmpeg remains as a fallback profile.

**xav**

xav is primarily a tool for **parallelizing** AV1 encoding:

- It splits a video into pieces (chunks) at scene changes, encodes several chunks **simultaneously**, each with its own encoder instance, and then joins them back together. It handles scene detection, cutting, decoding, encoding and joining in one program, with low RAM usage. Internally it uses FFMS2 instead of FFmpeg calls.
- **Optionally** it can encode to a target quality (CVVDP, Butteraugli, SSIMULACRA2). This runs via vship on the GPU and is an add-on, not the core.
- Optional Opus audio with loudness normalization.

**What does parallelization bring here?** There are two ways to keep the M6's 12 cores busy:

| | Parallel *within* a video (xav) | Several videos at once (`parallel_jobs`) |
|---|---|---|
| Utilization | very good, even for a single long video | very good, as long as enough videos are in the queue |
| Time until a *single* video is done | short | long (each video runs with fewer cores) |
| Total throughput for the initial backlog | similar | similar |
| Effort | additional tool, build with Rust nightly, NASM, Clang; macOS support not documented; output container not documented (remux to MP4 required) | just one setting in the encoder service |
| Failure case | chunk boundaries and joining as an additional source of errors (covered by the decode check) | one job = one file |

With an initial backlog of 10,000 videos the queue is full for weeks. Splitting within a video then yields hardly any more throughput than several videos at once. In ongoing operation, when individual videos should finish quickly, xav has a clear advantage.

**→ Assessment:** For phase 1, `parallel_jobs` is sufficient (initial value 3 on the M6, determined by benchmark). xav is tested in benchmark M4 as a **separate profile `av1-xav`** on the Mac. Questions to answer there: Can it be built on macOS/ARM? (Status of the check and build scripts: [`docs/encoder/xav.md`](encoder/xav.md); problems are to be expected based on the source code, still open on the device.) Which SVT-AV1 variant does it use internally? Does it deliver more throughput or better file sizes than SvtAv1EncApp with `parallel_jobs`? If so, it becomes the default. The encoder interface is designed for this from the start, so nothing but the profile selection has to change.

### 6.4 Encoder profiles

```yaml
encoder:
  default_profile: av1-svt-essential
  container: mp4                  # default; mkv optional
  parallel_jobs: 3                # M6: initial value, determine by benchmark
  workdir: /var/lib/vp/encoder    # local SSD
  keep_original_if_larger: true
  min_saving_percent: 10          # only put the encoded version in place if it is at least this much smaller (6.8)

profiles:
  av1-svt-essential:              # default, Mac (software)
    tool: svtav1-essential
    speed: slow
    quality: medium
    scd: true
  av1-xav:                        # candidate from benchmark M4, Mac
    tool: xav
    parallel_jobs: 1              # xav parallelizes itself via chunks
    workers: auto
    target_quality: null          # optional, only with a supported GPU
  av1-svt-mainline:               # fallback profile via ffmpeg/libsvtav1
    tool: ffmpeg
    vcodec: libsvtav1
    crf: 32
    preset: 6
    pix_fmt: yuv420p10le
  hevc-x265:                      # CPU (container/Intel; not in the Mac app bundle)
    tool: ffmpeg
    vcodec: libx265
    crf: 24
    preset: medium
    tag: hvc1                     # required for Apple playback devices in MP4
  hevc-videotoolbox:              # fast, Mac native only
    tool: ffmpeg
    vcodec: hevc_videotoolbox
    quality: 60
    tag: hvc1
  hevc-qsv:                       # fast, Intel with /dev/dri
    tool: ffmpeg
    vcodec: hevc_qsv
    global_quality: 24
    tag: hvc1
```

All numeric values are initial values for the benchmark in milestone M4. There is no AV1 QSV profile, because the N95 cannot encode AV1 in hardware.

### 6.5 MP4 as the default container

- **Scope:** These rules apply to the encoder's output. The sorter losslessly repackages videos that are not encoded to MP4 before storing them (7.5); if that is not possible, the original container is kept and the video gets the warning `REMUX_SKIPPED` or `REMUX_FAILED`.
- Always with `-movflags +faststart` (metadata at the start of the file, fast playback start).
- H.265 with `-tag:v hvc1`, otherwise Apple devices will not play the file.
- **Audio:** AAC and Opus are copied; other formats (e.g. DTS, TrueHD, PCM) are converted to AAC or Opus (configurable).
- **Subtitles:** Text subtitles are converted to `mov_text`. Image subtitles (PGS, VobSub) do not fit into MP4; depending on the setting they are discarded or stored as a companion file. In both cases a warning is recorded in the DB.
- **Cover, extra video, attachments:** The probe (`probe-info`) optionally reports `cover_art`, `extra_video_streams` and `attachment_count`. Only the main video (`0:V:0`) is mapped; in MP4, a cover image and attachments (e.g. fonts) produce a warning, and additional video streams do so in every container. If the fields are missing (older events), there is no warning.
- **Color and HDR metadata, VFR:** The probe optionally reports `color` (`primaries`, `transfer`, `matrix`, `range`; `unknown` is omitted), `mastering_display` (only if complete), `content_light` and `vfr` (`r_frame_rate` and `avg_frame_rate` differ by more than 1 %). The encoder passes them on to encoder tools that do not receive them via the pipe format (y4m knows neither color space nor HDR data; IVF only a fixed frame rate). If the fields are missing (older events), "unknown" applies.
- If a video can only be represented losslessly in MKV, an encoder rule can automatically fall back to MKV (configurable, default: off). This only affects re-encoding; when the sorter repackages, the original container is kept instead (`REMUX_SKIPPED`, 7.5).

### 6.6 Verification after encoding

Mandatory step after every encode:

1. **Full decode pass:** `ffmpeg -v error -xerror -i out.mp4 -map 0 -f null -`. Any error message and any non-zero exit code leads to `VERIFY_FAILED`.
2. **Structural check via `ffprobe`:** target codec correct, video stream present, duration deviates ≤ 1 s from the original, number of audio tracks as expected.
3. **Size check:** If the result is not smaller than the library file and `keep_original_if_larger` is set, the library file remains unchanged (`vp.encode.skipped`, `NOT_SMALLER`). From v0.7, repackaging to MP4 is the sorter's job before storing (7.5).
4. **Optional:** sample quality measurement (e.g. VMAF on a few excerpts) to check the profiles.

Failures are retried up to N times (configurable), after that finally `vp.encode.failed` or `vp.verify.failed` (`will_retry: false`, reason `ENCODE_FAILED`/`VERIFY_FAILED` in `detail`). From v0.7 this is **no longer a reject**: the video is already in the library, the file remains unchanged, only `encode_status` becomes `FAILED` (10). The UI shows failed encodes in the video list (filter) with „Erneut versuchen“ (retry).

### 6.7 Throughput and duration of the initial backlog

From v0.7 the initial backlog only encodes what the encode rules select (6.8); the library is fully usable right after hashing and sorting, encoding runs afterwards in the background and can be paused at any time. The following calculation is the upper bound if everything is encoded.

10,000 videos × avg. 15 minutes = **2,500 hours of video material**. The total duration depends solely on how much faster than real time the Mac encodes in total (all parallel jobs combined):

| Total speed of the Mac (all jobs) | Duration for 2,500 h of material (continuous operation) |
|---|---|
| 1× real time (≈ 25–30 fps for HD) | ≈ 104 days |
| 2× real time | ≈ 52 days |
| 4× real time | ≈ 26 days |
| 8× real time | ≈ 13 days |

The actual speed of the M6 with SVT-AV1-Essential has not been measured yet; the benchmark in M4 determines it. The table shows what matters: the choice between `--speed slow` and `--speed medium` or `fast` can shorten the initial backlog by weeks, at the cost of somewhat larger files. That is why M4 measures **speed and file size** for each level on 10–20 typical videos, and the decision is made based on these numbers. It is also conceivable to encode the initial backlog with a faster level and use the slower one for new videos.

### 6.8 Selection: which videos are encoded (from v0.7)

Encoding is optional and only runs once a video is in the library. For small files it saves little space but costs a lot of computing time; that is why videos are selected deliberately.

**Automatically by rules (analyzer):** After `vp.sort.completed` or `vp.sort.unorganized`, the analyzer checks the encode rules against the video's source probe. If **all** rules are met, it selects the profile as before (4.4), sends `vp.encode.scheduled` (`reason: rule`) and `vp.encode.requested.<profil>`. Otherwise the video remains unencoded (`encode_status` `NONE`). Later moves (`vp.library.moved`, re-sorting) do not trigger a new check. The analyzer records the decision in the marker `work/<id>/ingest.json` (the directory remains with the marker), so that a redelivery of `sort.completed` does not create a second job.

```yaml
analyzer:
  encode_policy:
    mode: rules              # off = manual only; rules = rules plus manual
    min_size_mb: 1024        # do not encode smaller files automatically
    min_bits_per_pixel: 0.05 # video bitrate / (width × height × fps); below this the file is considered already efficient
    skip_codecs: [av1]       # codecs that are never encoded automatically (e.g. also hevc)
encoder:
  min_saving_percent: 10     # only put the encoded version in place if it is at least this much smaller (6.1)
```

All numbers are initial values; the measurement in #167 (file size per profile) determines them. `encode_policy` replaces the encoder option `skip_if_already_efficient` (6.4), which is dropped with the switch. `skip_if_already_efficient` (up to v0.6) and `already_efficient` have been removed since #340 (4.5).

**Manually (UI):** In the video list, individual videos or videos selected by filter (e.g. "larger than 500 MB, codec H.264") can be encoded or excluded. The UI calls the catalog API for this; the catalog sends a `vp.encode.select` command to the analyzer **per video**:

| `action` | Effect |
|---|---|
| `queue` | Encode, regardless of the rules and of an exclusion; optionally with `profile`. Videos that have already been encoded only after confirmation in the UI (another lossy encode). |
| `exclude` | Never encode automatically; a job that has not yet started is cancelled (`vp.job.cancel`). |
| `include` | Lift the exclusion; the rules are re-checked immediately. |

- **Applying rules to existing videos:** Changed rules only apply to newly stored videos. For existing videos the UI shows a preview (number, total size of the matches under `encode_status` `NONE`) and queues the matches as `queue` upon confirmation.
- **What happens with the result:** The sorter puts the encoded version in place (7.6); the previous library file goes to the trash.
- **Status:** `encode_status` per video (`NONE`, `QUEUED`, `ENCODING`, `DONE`, `SKIPPED`, `FAILED`, `EXCLUDED`) runs alongside the video status (10).

## 7. Sorter service

### 7.1 Folder structure and naming schemes

The library has three levels: **letter group → artist → video**.

```
library/
├── abc/
│   └── Anna Beispiel/
│       └── Erstes Video.mp4
├── def/
├── ghi/
├── jkl/
│   └── Lena Muster/
│       ├── Sommerlied.mp4
│       └── Winterlied.mp4
├── mno/  pqrs/  tuv/  wxyz/
├── 0-9/
└── _Unsortiert/
```

**Letter group:** It is derived from the first letter of the artist name:
- Umlauts and accents count as their base letter (Ä → a, Ö → o, Ü → u, É → e), ß as s.
- The groups follow the **phone keypad**: `abc`, `def`, `ghi`, `jkl`, `mno`, `pqrs`, `tuv`, `wxyz`. They are configurable.
- Artists starting with a digit or a special character go into their own group `0-9`. The same applies to letters without a Latin base letter (e.g. Ø, Æ, Cyrillic) and letters that do not occur in any configured group. Group names are compared case-insensitively.
- The folder `_Unsortiert` sits next to the groups. The underscore makes it appear before the letter groups when sorted. In Finder and Windows Explorer it is usually at the very top; programs that sort strictly by character code show it between `0-9` and `abc`.
- Optionally (default: off) a leading article is ignored ("The Beispiels" → group `abc` instead of `tuv`). `ignore_leading_articles: true` uses the default list `The`, `Die`, `Der`, `Das`; alternatively a custom list can be specified. The article must be a whole word in front of another word; the artist name itself remains unchanged.

The sorter creates the folders for groups and artists as needed; the artist list **starts empty**.

**Naming schemes:** File names come in three forms:

| Form | Example | Result |
|---|---|---|
| `Artist - Title` | `Lena Muster - Sommerlied.mp4` | `jkl/Lena Muster/Sommerlied.mp4` |
| `Artist Title` | `Lena Muster Sommerlied.mp4` | `jkl/Lena Muster/Sommerlied.mp4`, **only if the artist is known** |
| `Title` | `Sommerlied.mp4` | `_Unsortiert/Sommerlied.mp4` |

**The core problem is the second form:** Without a separator it is impossible to tell where the artist ends and the title begins ("Lena Muster Sommerlied" could also be artist "Lena" with title "Muster Sommerlied"). A rule alone cannot solve this. That is why the sorter works with an **artist list**.

### 7.2 Flow

1. **Normalize:** remove the extension, clean up underscores and multiple spaces, Unicode to NFC.
2. **Separator rule:** If the name contains ` - ` (also ` – ` or ` — `), it is split at the **first** occurrence: artist on the left, title on the right. Further hyphens belong to the title ("Artist - Title - Live" → title "Title - Live"). If the artist is a known alias, it is mapped to the main name. A **new artist found via this rule is automatically added to the artist list**.
3. **Artist list rule:** No separator → the name is compared with all known artists (including aliases), ignoring case and accents. The search looks for the **longest** artist name with which the file name begins at a word boundary. The rest is the title; punctuation and whitespace between artist and title (`, ; : . - – —`) are trimmed ("Lena Muster, Sommerlied" → title "Sommerlied"). This way "Lena Muster Band" wins over "Lena Muster" if both are known. The longest match alone decides: if no title remains after it (the name is just "Lena Muster"), there is no fallback to a shorter artist ("Lena" with title "Muster"); instead step 4 applies.
   - **Parent folder hint** (optional, `inbox_parent_folder_as_artist_hint`, default: off): If steps 2 and 3 do not apply and the file was in an inbox subfolder whose name is a known artist or alias (same comparison as in step 3, underscores as spaces), that artist is used; the whole normalized file name becomes the title. Unknown folder names are ignored. Applied rule: `parent_folder`.
4. **No match** (unknown artist without separator, or only a title): `_Unsortiert/<original name>.mp4`, status `UNORGANIZED`.
5. **Build the target path:** `<group>/<artist>/<title>.mp4` (or with the original extension if no lossless remux is possible, 7.5). Characters that are not allowed in file or folder names (`/ \ : * ? " < > |`) are replaced; names are truncated to a safe length: at most **200 bytes (UTF-8) per path component**, for files including the extension, truncated at a character boundary; the margin to 255 bytes covers the collision suffix and `.part`. For the Mac and SMB, leading and trailing dots and spaces are also removed, control characters replaced and reserved Windows device names (`CON`, `NUL`, `COM1` …) prefixed with `_`. If nothing remains, `_` is used.
6. **Collision** at the target: suffix ` (2)`, ` (3)` …; never overwrite. Exception: with `vp.sort.assign` with `strict_name` and with `vp.library.rename` (7.3) there is neither cleanup nor suffix, but a rejection.
7. Storing (from v0.7, triggered by `vp.sort.requested`): lossless remux to MP4 in `staging/<id>/` (7.5) and `rename` into the library, the original from `work/<id>/` goes to the trash; if no remux is possible, `rename` of the original directly from `work/<id>/`. Then `vp.sort.completed` with artist, title, applied rule and final path. (Up to v0.6, `vp.verify.completed` triggered storing the encoded file from `staging/<id>/`.)

**Order for the initial backlog:** Since the artist list starts empty, a video of the form "Artist Title" may end up in `_Unsortiert` even though the same artist becomes known shortly afterwards through a video with a separator. Re-sorting (7.3) catches this. In addition there is a **pre-run**: before the initial backlog, the sorter reads all file names in the inbox, collects the artists from names with separators and shows the list in the UI for review. Only then does processing start. This way fewer videos end up in `_Unsortiert` from the start.

### 7.3 Artist list and _Unsortiert folder

- The artist list lives in the DB (table `artists` with aliases) and fills up automatically from step 2. It can be maintained in the UI: create, rename, assign aliases, merge artists.
- It starts empty and is filled via the pre-run (7.2) before the initial backlog.
- **Re-sorting:** When a new artist is added (`vp.artist.added`), the sorter re-checks all videos in `_Unsortiert`. Matching videos are **not moved automatically**, but shown in the UI as a suggestion ("3 videos match Lena Muster") and confirmed with one click.
- Option `unorganized_fallback` (default `true`): with `false`, videos without a recognized artist do not end up in `_Unsortiert`; instead the sorter rejects them with `vp.video.rejected` (`SORT_NO_RULE`, 5.2). The default remains `_Unsortiert`. With `false` the sorter moves the original via atomic `rename` from `work/<id>/` to `rejected/<id>/` (without a prior remux) and sends only `vp.video.rejected` (`service: sorter`), neither `vp.sort.unorganized` nor `vp.trash.added`; a library file to be replaced remains untouched, nothing goes to the trash. The decision is recorded in the sort marker and no longer changes if the option is switched later. The reject appears in the reject list; **retry (#212):** the sorter answers `vp.job.retry` with `stage: sort`: it moves the file back to `work/<id>/` via `rename`, archives the marker as `sort.<command_id>.rejected.json` and stores the video again using the command ID as idempotency key (current configuration and artist list); for this, the sort marker records the `vp.sort.requested` payload. The result is `sort.completed`, `sort.unorganized` or `vp.video.rejected` again; the catalog sets the open rejects to `RETRIED` in the process. „In den Papierkorb“ (move to trash) moves the file out of `rejected/<id>/` (kind `reject`). Up to v0.6, `rejected/<id>/` contained the encoded file and the original was additionally in `work/<id>/` (separate trash entry, kind `original`); the sorter continues to handle such legacy cases this way.
- In the UI, each video in `_Unsortiert` can be assigned to an artist manually and its title corrected. If the artist is new, it is created in the process. With `strict_name: true` in `vp.sort.assign` the entered title is used exactly as the file name: an invalid name (check `vp_common::naming::check_file_stem`, rules 7.2 step 5) is rejected with `vp.sort.failed` `invalid_name`, a target occupied by another file with `target_exists`; confirming suggestions keeps the previous behavior.
- **Without an artist:** a video in `_Unsortiert` can also be filed explicitly without an artist ("Ohne Künstler" in the UI, `no_artist: true` in the REST API, `vp.sort.assign` without `artist`). The sorter moves it to `<library_root>/<no_artist_dir>/<title>.<ext>` (default `_Ohne Künstler`, next to the groups and `_Unsortiert`; collisions as in 7.2 step 6) and sends `vp.sort.completed` with `rule: no_artist` and no `artist`. The video becomes `STORED`, leaves the Unsorted list and gets no more suggestions; `sort_info.artist_id` stays `NULL` with `rule = 'no_artist'`. It can be renamed like any library file (folder stays). A video already filed under an artist cannot be moved back to "no artist" (`vp.sort.failed` `assign_failed`).
- **Renaming:** `vp.library.rename` (UI → catalog → sorter) renames a video that has been filed into the library (not in `_Unsortiert`): the folder, artist and extension stay the same, the new title is converted to NFC and checked strictly (no cleanup, no suffix). If **another** file occupies the target name, it is rejected with `vp.sort.failed` `target_exists`; a change only in upper/lower case is allowed. Nothing is ever overwritten; moving is done via atomic `rename`. The sorter reports the result as `vp.library.moved` (`reason: rename`, new `title`); rejections as `vp.sort.failed` with `not_in_library`, `invalid_name` or `target_exists`.
- Renaming and merging artists moves the affected folders; the sorter reports every move of a file as `vp.library.moved` (`video_id`, `from`, `to`, `reason`, optionally `artist`/`title`); the catalog uses it to update `stored_path` and `sort_info`. `moves` in `vp.artist.renamed`/`vp.artist.merged` remains empty when the catalog publishes the event.

```yaml
sorter:
  library_root: library
  letter_groups: [abc, def, ghi, jkl, mno, pqrs, tuv, wxyz]   # phone keypad
  other_group: "0-9"
  ignore_leading_articles: false      # true = ["The", "Die", "Der", "Das"] or a custom list
  separators: [" - ", " – ", " — "]
  unorganized_dir: _Unsortiert
  no_artist_dir: _Ohne Künstler       # videos filed manually without an artist (7.3)
  remux_to_mp4: true                  # false = always keep the original container (7.5)
  unorganized_fallback: true          # false = reject with SORT_NO_RULE (vp.video.rejected) if no artist is recognized, instead of moving to unorganized_dir
  inbox_parent_folder_as_artist_hint: false
  match: { case_insensitive: true, ignore_accents: true, word_boundary: true }
  auto_add_artists_from_separator: true
  suggest_on_new_artist: true
  collision: suffix
```

### 7.4 Originals and trash

- If the video was repackaged before storing (7.5), the sorter moves the original from `work/<id>/` to `trash/<id>/` after `vp.sort.completed` and reports `vp.trash.added` (kind `original`). Without a remux the original **is** the library file; then nothing goes to the trash.
- After an encoded version has been put in place (7.6), the previous library file goes to the trash (kind `original`).
- Also moved to the trash: replaced existing files and discarded duplicates (5.8) as well as rejects that are marked for deletion in the UI.
- **Final deletion happens only via the web UI** (command `vp.trash.purge` for individual entries or all). Restoring is possible as long as the file is in the trash. A `vp.trash.purge` for an entry that has already been deleted deletes nothing but sends `vp.trash.purged` again with the original event ID (makes up for a missed confirmation in the catalog; with `all` only for entries not yet deleted). A restored or unknown entry is skipped with `warn`; if the sorter consumer fails, the sorter immediately reports itself as `degraded`. The UI shows „Löschen angefordert“ (deletion requested) until `vp.trash.purged` arrives, and after 30 s without confirmation a hint pointing to services and logs.
- Automatic emptying after N days is planned but **off** by default.
- With „Neue Datei übernehmen“ (accept new file, 5.8), the sorter moves the old file to `trash/` after the new file has been stored successfully.

### 7.5 Lossless remux to MP4 before storing (from v0.7)

Videos that are never encoded should still be in the library as MP4 wherever possible (6.5). The sorter therefore repackages them before storing **without re-encoding** – but only if nothing is lost in the process:

- **No remux needed:** The source is already MP4 (container `mov,mp4,…`, extension `.mp4`/`.m4v`) → the original is stored directly via `rename` (extension `.mp4`).
- **Remux possible** if, according to the source probe, all streams fit into MP4 without re-encoding: video H.264, HEVC (with `-tag:v hvc1`), AV1, VP9; audio AAC, MP3, AC-3, E-AC-3, Opus, ALAC; text subtitles only SubRip/`mov_text` (→ `mov_text`).
- **Keep the original container** as soon as something would be lost or would have to be converted: other codecs (e.g. VC-1/WMV, MPEG-2, DTS, TrueHD, PCM), ASS/SSA or image subtitles (PGS, VobSub), cover, attachments, additional video streams. The video is then stored with its original extension and gets a warning (`REMUX_SKIPPED` with reason). A later re-encode (6.8) produces MP4 anyway.
- **Flow:** `ffmpeg -nostdin -v error -y -i <work> -map 0 -c copy [-c:s mov_text] [-tag:v hvc1] -movflags +faststart -f mp4 staging/<id>/remux.mp4.part`, then a structural check via `ffprobe` (MP4 container, same video codec, same audio codecs in the same order, same number of subtitles, duration deviates ≤ 1 s; extra video, attachments and cover the same, as far as the source probe knows them) and a packet pass without decoding (`ffmpeg -v error -i remux.mp4.part -map 0 -c copy -f null -`; any output on stderr counts as an error). Only then is the file moved from `staging/<id>/remux.mp4.part` **directly** into the library via `rename` (extension `.mp4`, collision rule 7.2 step 6); the original then goes to the trash (7.4). A `.part` file never reaches the library. The sort marker records whether the remux is done; after a crash in the middle of it, the remux is repeated and replaces its own `.part` (the only file the sorter deletes). If the remux or the check fails, the original is stored unchanged (warning `REMUX_FAILED`, cause in `message`), **not** a reject. If `ffmpeg`/`ffprobe` cannot be started at all (not installed, no permissions), that is no finding about the video: storing is redelivered until the tools are available.
- **Rationale for the `.part` deviation:** A preceding `rename` to `out.mp4` is deliberately omitted. If storing aborts after a finished `out.mp4`, the retry would not be allowed to replace the file under "the pipeline never deletes files"; it may remove its own `.part`. In addition, `remux.mp4.part` does not collide with the encoder's `staging/<id>/out.*` and the companion files that the sorter collects when putting encoded versions in place (7.6).
- **Unknown fields:** If optional fields of the source probe are missing (`cover_art`, `extra_video_streams`, `attachment_count`, older events), they are considered unknown and do not prevent the remux; any problem is then shown by the structural check or by `ffmpeg` itself (`REMUX_FAILED`).
- **Warnings:** `REMUX_SKIPPED` lists all reasons in `message` (e.g. "Audio dts; Untertitel ass"), `REMUX_FAILED` the cause. The sort events carry them in `warnings`; `remuxed` is `true` only for a successful remux. A sort reject (`unorganized_fallback: false`, 7.3) is not repackaged.
- The remux is pure I/O and runs on the NAS (for this the sorter runs in the `runtime-ffmpeg` image, paths via `VP_FFMPEG`/`VP_FFPROBE`); `ffmpeg`/`ffprobe` are called as a process behind a trait. The sorter holds the serialization lock during the remux; the time limit is 60 s plus the file size at 20 MB/s. `vp.sort.completed` additionally reports `remuxed` and the SHA-256 of the stored file (→ `videos.sha256_stored`).
- Configuration: `sorter.remux_to_mp4: true` (block in 7.3; with `false` always the original container).

### 7.6 Putting the encoded version in place (from v0.7)

The sorter is the only service that moves library files; that is why it also puts the result of a re-encode in place. The trigger is `vp.verify.completed` (file in `staging/<id>/`, `source_sha256`, library path at the time of the request). The steps run per video under the same lock as storing and re-sorting:

1. **Check the current state:** current library path according to the sort marker (takes `vp.library.moved` into account). If the video has been replaced in the meantime, is in the trash, or the file differs from `source_sha256` (checked via the SHA-256 stored in the marker plus size and modification time), it is not put in place: the result goes to the trash (kind `reject`) and `vp.library.reencoded` reports `outcome: discarded` with a reason.
2. **Target name:** same folder, same file name with extension `.mp4`. If **another** file occupies this name (previously `.mkv`), the collision rule from 7.2 step 6 applies.
3. **Swap:** first move the previous library file via `rename` to `trash/<id>/`, then move the encoded version via `rename` from `staging/<id>/` to the target path. Each step is recorded in the marker beforehand, so that a redelivery after a crash continues from there. Companion files (e.g. extracted subtitles, 6.5) are placed next to the file.
4. **Report:** `vp.trash.added` (kind `original`) and `vp.library.reencoded` (`outcome: applied`, new and previous path, size before/after, SHA-256, profile). The catalog uses this to update `stored_path`, `sha256_stored`, the result columns and `encode_status` `DONE`.

## 8. Catalog service and data model (SQLite)

### 8.1 Role

- Sole writer of `catalog.db`; WAL mode; local disk of the NAS.
- Subscribes to all persistent events, writes them **unchanged to `events`** and updates the domain tables from them (projection).
- Because the events are retained in the JetStream stream, the database can be rebuilt completely from the events if needed (retention in the stream is configurable; the `events` table is the long-term archive).
- Provides a REST API (reading, triggering commands; specification in [`docs/api/openapi.yaml`](api/openapi.yaml)) and a WebSocket (live events) for the UI with `axum`, and serves the web UI.
- Supplies the analyzer with the hashes for building the index at startup.

### 8.2 Schema

```sql
-- Complete event log: basis for traceability
CREATE TABLE events (
    id              TEXT PRIMARY KEY,        -- ULID
    type            TEXT NOT NULL,
    version         INTEGER NOT NULL,
    source          TEXT NOT NULL,
    time            TEXT NOT NULL,
    subject         TEXT,
    correlation_id  TEXT,
    causation_id    TEXT,
    data            TEXT NOT NULL            -- JSON
);
CREATE INDEX idx_events_corr ON events(correlation_id, time);
CREATE INDEX idx_events_type ON events(type, time);

CREATE TABLE videos (
    id                INTEGER PRIMARY KEY,
    correlation_id    TEXT UNIQUE NOT NULL,
    original_name     TEXT NOT NULL,
    origin            TEXT NOT NULL,         -- manual | download
    origin_ref        TEXT,                  -- e.g. URL (phase 2)
    status            TEXT NOT NULL,         -- see section 10
    status_event_id   TEXT,                  -- ID of the event/command that last changed status (NULL for legacy rows until rebuild)
    stored_path       TEXT UNIQUE,
    replaced_by       INTEGER REFERENCES videos(id),
    sha256_original   TEXT NOT NULL,
    sha256_stored     TEXT,
    -- Source
    src_container TEXT, src_video_codec TEXT, src_audio_codecs TEXT,
    src_size_bytes INTEGER, src_bitrate INTEGER,  -- src_bitrate = total bitrate
    src_video_bitrate INTEGER,               -- total bitrate minus known audio bitrates; NULL if unknown or <= 0
    src_audio_channels INTEGER,              -- best audio track: most channels, then highest bitrate
    src_audio_bitrate INTEGER,               -- bitrate of the same audio track
    src_width INTEGER, src_height INTEGER, src_fps REAL,
    src_bit_depth INTEGER, src_hdr TEXT,
    -- Result
    container TEXT, video_codec TEXT, audio_codecs TEXT,
    size_bytes INTEGER, bitrate INTEGER,
    width INTEGER, height INTEGER, fps REAL, bit_depth INTEGER,
    duration_s        REAL,
    encode_profile    TEXT,
    encode_settings   TEXT,                  -- JSON incl. encoder version and host
    encoded_on        TEXT,                  -- e.g. encoder@macmini
    encode_seconds    REAL,
    encode_status     TEXT NOT NULL DEFAULT 'NONE', -- NONE | QUEUED | ENCODING | DONE | SKIPPED | FAILED | EXCLUDED (section 10)
    encode_status_event_id TEXT,             -- ID of the event/command that last changed encode_status
    encode_detail     TEXT,                  -- reason for SKIPPED/FAILED
    warnings          TEXT,                  -- JSON, e.g. discarded subtitles
    created_at        TEXT NOT NULL,
    updated_at        TEXT NOT NULL
);
CREATE INDEX idx_videos_sha256 ON videos(sha256_original);
CREATE INDEX idx_videos_status ON videos(status);
CREATE INDEX idx_videos_encode_status ON videos(encode_status);

CREATE TABLE vpdq_frames (
    video_id      INTEGER NOT NULL REFERENCES videos(id) ON DELETE CASCADE,
    frame_number  INTEGER NOT NULL,
    timestamp_s   REAL    NOT NULL,
    quality       INTEGER NOT NULL,
    pdq_hash      BLOB    NOT NULL,          -- 32 bytes
    PRIMARY KEY (video_id, frame_number)
) WITHOUT ROWID;

CREATE TABLE duplicates (
    id                INTEGER PRIMARY KEY,
    video_id          INTEGER NOT NULL REFERENCES videos(id),  -- new file
    existing_id       INTEGER NOT NULL REFERENCES videos(id),  -- existing video
    match_type        TEXT NOT NULL,         -- exact | perceptual | partial
    query_match_pct   REAL,
    target_match_pct  REAL,
    new_is_better     INTEGER,               -- 0/1 according to quality comparison
    comparison        TEXT,                  -- JSON with individual criteria
    thresholds        TEXT,                  -- JSON: thresholds used
    status            TEXT NOT NULL,         -- OPEN | REPLACED | DISCARDED | NOT_DUPLICATE
    resolved_by       TEXT,
    resolved_at       TEXT
);

CREATE TABLE duplicate_exceptions (          -- pairs marked as "not a duplicate"
    video_a  INTEGER NOT NULL REFERENCES videos(id),
    video_b  INTEGER NOT NULL REFERENCES videos(id),
    PRIMARY KEY (video_a, video_b)
);

CREATE TABLE rejects (
    id            INTEGER PRIMARY KEY,
    video_id      INTEGER REFERENCES videos(id),  -- NULL if never ingested
    file_path     TEXT NOT NULL,
    reason_code   TEXT NOT NULL,
    reason_detail TEXT,
    service       TEXT NOT NULL,
    event_id      TEXT REFERENCES events(id),
    created_at    TEXT NOT NULL,
    resolved      TEXT                       -- NULL | RETRIED | DELETED
);

CREATE TABLE artists (
    id          INTEGER PRIMARY KEY,
    name        TEXT NOT NULL UNIQUE,        -- display and folder name
    match_key   TEXT NOT NULL UNIQUE,        -- normalized: lowercase, no accents, NFC
    source      TEXT NOT NULL,               -- separator | import | manual
    created_at  TEXT NOT NULL
);

CREATE TABLE artist_aliases (
    alias_key   TEXT PRIMARY KEY,            -- normalized like match_key
    artist_id   INTEGER NOT NULL REFERENCES artists(id) ON DELETE CASCADE
);

CREATE TABLE sort_info (
    video_id    INTEGER PRIMARY KEY REFERENCES videos(id) ON DELETE CASCADE,
    artist_id   INTEGER REFERENCES artists(id),   -- NULL for _Unsortiert and rule 'no_artist'
    title       TEXT NOT NULL,
    rule        TEXT NOT NULL,               -- separator | artist_list | parent_folder | manual | no_artist | unorganized
    suggested_artist_id INTEGER REFERENCES artists(id)  -- suggestion from re-sorting
);

CREATE TABLE trash (
    id            INTEGER PRIMARY KEY,
    video_id      INTEGER REFERENCES videos(id),
    path          TEXT NOT NULL,             -- relative to storage_root
    kind          TEXT NOT NULL,             -- original | replaced | discarded_duplicate | reject
    size_bytes    INTEGER NOT NULL,
    added_at      TEXT NOT NULL,
    purged_at     TEXT,                      -- NULL = still in the trash
    restored_at   TEXT,
    trash_ulid    TEXT                       -- the sorter's ULID; commands vp.trash.restore/purge address entries by it (migration 2)
);
CREATE UNIQUE INDEX idx_trash_ulid ON trash(trash_ulid);

-- Configuration history via the settings API (#15); NATS KV only keeps 64 revisions
-- without user and comment. `revision` is the KV revision (global stream sequence).
CREATE TABLE config_revisions (
    key           TEXT    NOT NULL,
    revision      INTEGER NOT NULL CHECK (revision >= 1),
    value         TEXT    NOT NULL,
    updated_at    TEXT    NOT NULL,
    updated_by    TEXT,
    comment       TEXT,
    operation     TEXT    NOT NULL CHECK (operation IN ('put', 'restore')),
    restored_from INTEGER,
    PRIMARY KEY (key, revision)
);

-- Forwarded application logs (v0.8, migration 7); not a projection, `rebuild` leaves them untouched
CREATE TABLE logs (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    ts         TEXT    NOT NULL,         -- sender's time, RFC 3339 UTC, milliseconds
    received   TEXT    NOT NULL,         -- time stored in the catalog
    service    TEXT    NOT NULL,
    instance   TEXT    NOT NULL,         -- '<service>@<host>'
    level      INTEGER NOT NULL,         -- 1=ERROR 2=WARN 3=INFO 4=DEBUG 5=TRACE
    target     TEXT    NOT NULL,
    message    TEXT    NOT NULL,
    fields     TEXT    NOT NULL,         -- JSON object with scalar values
    video_ulid TEXT                      -- video ULID (= videos.correlation_id), otherwise NULL
);
CREATE INDEX idx_logs_ts ON logs(ts);
CREATE INDEX idx_logs_service ON logs(service, ts);
CREATE INDEX idx_logs_instance ON logs(instance, ts);
CREATE INDEX idx_logs_video ON logs(video_ulid, ts) WHERE video_ulid IS NOT NULL;
```

The block describes the final schema after all migrations; the individual steps are in `crates/catalog/src/db/migrations/`, and the test `schema_matches_design_doc` compares the two.

**Optional encoding (v0.7, 6.8):** Migration 6 added the following columns (included in the block above).

- `videos.encode_status TEXT NOT NULL DEFAULT 'NONE'` – `NONE | QUEUED | ENCODING | DONE | SKIPPED | FAILED | EXCLUDED` (10); the index `idx_videos_encode_status` serves the UI filters.
- `videos.encode_status_event_id TEXT` – event/command that last changed `encode_status` (counterpart to `status_event_id`, for retry and watchdog).
- `videos.encode_detail TEXT` – reason for `SKIPPED`/`FAILED`.
- From v0.7, the columns `container` … `bit_depth` and `size_bytes` always describe the **current library file** (after the remux or after the encoded version has been put in place); `encode_*` remain `NULL` as long as the video has not been encoded. The space saved is `src_size_bytes − size_bytes`.
- Migration: existing rows with `encode_profile` get `DONE`, all others `NONE`.

The `src_*` values of the `videos` table come from `vp.video.probed`. The calculation rules for the best audio track and the video bitrate live together in `vp_common::probe` (see #234), so that analyzer, encoder and catalog compute the same way. Older rows remain `NULL` until a rebuild runs (`vp-catalog rebuild`). A separate JSON column with the full probe was deliberately not chosen: individual columns fit the other `src_*` fields and are filterable, and the full probe is in the event log anyway.

### 8.3 Data volume

`vpdq_frames` is the largest table (5–9 M rows for 10,000 videos, depending on frame thinning). With 32-byte BLOBs and `WITHOUT ROWID` the file stays in the range of a few GB and is unproblematic for SQLite. `events` grows by about 10–15 entries per video (without progress events), i.e. around 150,000 rows for 10,000 videos.

**Measurement (issue #5):** 1 M `vpdq_frames` rows take up 59 MiB (≈ 62 bytes per row incl. B-tree), inserted in ≈ 1.2 s (release build, 4 vCPUs, one transaction per video). Extrapolated, 9 M rows ≈ 530 MiB, 18 M ≈ 1.1 GiB. Details in `crates/catalog/README.md`.

**Logs (#370):** `logs` holds at most `logs.max_rows` entries (default 200,000) from the last `logs.retention_days` days (default 14). An entry including indexes takes up roughly 0.5 KB, so the table is about 100 MB with the default values; it lives in `catalog.db` and is therefore also included in the daily backup. The catalog writes the received batches in bulk (at most one transaction every 500 ms, at the latest at 2,000 entries) via the single writer. Its own logs, like those of all services, flow back to it via `vp.log.batch.catalog`; to avoid a feedback loop, the path logs nothing below `warn` per batch, and warnings are throttled to one per error type and minute. Logs are not a projection: `vp-catalog rebuild` and `replay` leave the table untouched."

## 9. Web UI

| Area | Content |
|---|---|
| **Dashboard** | Queues per stage (sorting and encoding separately), running encodes with progress and remaining time, throughput, storage saved, potential savings (unencoded videos that match the rules), error rate |
| **Services** | all instances with heartbeat, host, version, build commit (link to GitHub; deviations from the catalog's commit are highlighted, #367), capabilities, load; pause and resume per service |
| **Videos** | Search and filter across all metadata (including size, codec, bitrate, `encode_status`); the default view hides discarded, rejected and replaced videos (`DISCARDED`, `REJECTED`, `REPLACED`; their files are in the trash or deleted), a toggle and the status filter show them again, the rows remain in the catalog; detail page with a **timeline of all events** for this video; individually or for the selection „Kodieren“ (encode), „Nicht kodieren“ (do not encode), „Wieder zulassen“ (allow again), „Erneut versuchen“ (retry) (6.8) |
| **Duplikate** | open cases, preview images of both videos (thumbnails at the matching positions), quality comparison, match values, actions from 5.8 |
| **Rejects** | list with reason and detail, „Erneut versuchen“ (retry), „In den Papierkorb“ (move to trash) |
| **Unsortiert** | videos without a recognized artist; assign manually, correct titles, confirm suggestions from re-sorting |
| **Künstler** | artist list with aliases and letter group; create artists; a settings page per artist (`/artists/<id>`) to rename, manage aliases, merge and delete; review the pre-run before the initial backlog (7.2) |
| **Papierkorb** | all entries with kind, size and date; total size; restore; delete permanently individually or all (with confirmation) |
| **Einstellungen** | duplicate detection thresholds, encode rules with a preview on existing videos (6.8), encoder profiles, sorting rules with a live test on sample names, remux, folders; version history with restore |
| **Event-Log** | searchable by type, service, time range, video |
| **Logs** | application logs of all services; filters for service, instance, minimum level, time range, text, video; pausable live mode, at most 1000 lines in the browser; video IDs linked; reachable from services and video detail |

- Technology: SPA in TypeScript (e.g. SvelteKit or React) against the catalog API; live updates via WebSocket. The built UI consists of static files that the catalog (Rust/axum) serves as well; a separate container is not needed.
- **Logs (#370):** `GET /logs` returns the forwarded application logs (4.3), newest first, with the filters `service` (multiple), `instance`, `level` (minimum severity), `from`/`to`, `q` (text in message and fields), `video_id`, `correlation_id`. The cursor is a keyset over time and ID instead of an offset, because entries are continuously added and cleaned up; there is therefore no `total`. In addition to the video ULID (`correlation_id`), each entry carries the video's INTEGER ID `video_id` (for the link `/videos/{id}`) if it is known. The WebSocket channel `logs` (#376) delivers new entries live: the same filters without `from`/`to`, no catch-up (use `GET /logs` for that), on backlog a `logs_dropped` message with the number of skipped entries. The UI shows them in the "Logs" area (#371).
- **API contract:** REST endpoints in [`docs/api/openapi.yaml`](api/openapi.yaml), live stream in [`docs/api/websocket.md`](api/websocket.md); the mapping UI area → endpoints is in [`docs/api/README.md`](api/README.md).
- **Single user:** one local account with a password; the UI can delete files permanently, so a login is still mandatory. Actions are recorded with this user in the event log.
- **Access:** The application only listens on the local network. Later access from outside goes through a VPN at the network level; the application needs nothing of its own for this and is never exposed directly to the internet.

## 10. State machine of a video

From v0.7 each video has two states: the **video status** (where the video is in the pipeline) and the **encode status** (optional encoding, only from `STORED`/`UNORGANIZED`).

```
Video status:
DISCOVERED → INGESTED → PROBED → HASH_QUEUED → HASHED ─┬─→ SORT_QUEUED ─┬─→ STORED
                                                       │                └─→ UNORGANIZED
                                                       └─→ DUPLICATE ─┬─ (accept)     → SORT_QUEUED
                                                                      ├─ (discard)    → DISCARDED
                                                                      └─ (not dup.)   → SORT_QUEUED
         every stage before storing ──error──→ REJECTED     UNORGANIZED ──(assigned)──→ STORED     STORED → REPLACED

Encode status (only for STORED/UNORGANIZED):
NONE ──(rule or „Kodieren“: encode.scheduled)──→ QUEUED → ENCODING ─┬─→ DONE      (library.reencoded applied)
  │                                                                 ├─→ SKIPPED   (encode.skipped, library.reencoded discarded)
  └──(„Nicht kodieren“)──→ EXCLUDED ──(„Wieder zulassen“)──→ NONE   └─→ FAILED    (encode/verify.failed, will_retry: false)
                                                       FAILED, SKIPPED, DONE ──(„Kodieren“/retry)──→ QUEUED
```

- **Old event sequences (up to v0.6):** `HASHED → ENCODE_QUEUED → ENCODING → VERIFIED → STORED/UNORGANIZED` remains valid in the catalog for the rebuild; videos stored this way get `encode_status` `DONE`. New videos no longer pass through `ENCODE_QUEUED`/`ENCODING`/`VERIFIED`. Before switching over, the pipeline is drained (14, Umbau v0.7 (v0.7 rework)).
- **`SORT_QUEUED`:** set by `vp.sort.requested` (lives in `VP_EVENTS`). If a video gets stuck there, stuck detection applies as for other intermediate states.
- **Encoding errors** no longer make a video `REJECTED` from v0.7; the library file remains valid, only `encode_status` becomes `FAILED`. The following paragraphs describe the flow from v0.7; the flow up to v0.6 is noted briefly alongside for the rebuild.

- The catalog derives the status exclusively from events.
- **`HASH_QUEUED` in operation:** `vp.hash.requested` lives in `VP_HASH` and does not reach the catalog. `HASH_QUEUED` is therefore not reached; `vp.video.hashed` leads from `PROBED` (or `HASH_QUEUED`) to `HASHED`. The analyzer sends `hash.requested` immediately after `video.probed`, so in operation `PROBED` means "in the hash queue"; for stuck detection `PROBED` takes over the settings of `HASH_QUEUED`. 
- **Encode status in operation:** `vp.encode.requested.<profil>` lives in `VP_ENCODE` and does not reach the catalog. Instead, the catalog sets `encode_status` `QUEUED` on `vp.encode.scheduled` (trigger see 6.8) and on `vp.job.retry` with `stage: encode` (from `FAILED`, or with `orphaned: true` also from `ENCODING`/`QUEUED`); the analyzer sends `encode.requested` immediately afterwards in each case. `vp.encode.started` is only valid from `QUEUED`/`ENCODING`; genuinely invalid transitions still produce warnings. Other `vp.job.retry` cases do not change the status and do not warn. Up to v0.6 the catalog set `ENCODE_QUEUED` on `vp.video.unique`, `vp.duplicate.resolve` (`replace`/`not_duplicate`) and `vp.job.retry` (from `REJECTED`); for the rebuild (`vp-catalog rebuild`) only `vp.job.retry` of these still applies (see 4.3).
- **Stuck jobs:** If a video remains in an intermediate state (`PROBED`, `HASH_QUEUED`, `SORT_QUEUED` etc.) without an event for longer than a configurable time, the UI highlights it; a click triggers `vp.job.retry`. Orphaned encodes (`encode_status` `ENCODING`) are retried automatically by a watchdog in the catalog (#269), settings under `stuck_jobs.watchdog` (`enabled`, `encoding_liveness_s`, `max_auto_retries`, `interval_s`; for details see "Orphaned encodes" below).
- **Orphaned encodes (#269):** The cause is an encoder that drops out between `encode.started` and the completion event (crash, expired lease, host switched off): `encode_status` remains `ENCODING`, and no event ever resolves it. The watchdog in the catalog checks only `encode_status` `ENCODING` every `interval_s` seconds (not `QUEUED`: queues, paused or switched-off encoders are normal there). A video is considered orphaned if (1) its last event is older than `encoding_liveness_s`, (2) no `vp.encode.progress` has been received for it for `encoding_liveness_s` and (3) the catalog itself has been running at least that long (progress is held only in memory). It then sends `vp.job.retry` (`stage: encode`, `orphaned: true`, `requested_by: watchdog`) and repeats this no earlier than after `encoding_liveness_s`. The same criterion sets `orphaned` for a manual retry via `POST /videos/{id}/jobs/retry`. The analyzer carries out the retry (plan in the marker, idempotent per command ID) and counts the automatic retries since the last manual retry; after `max_auto_retries` it reports `vp.encode.failed` (`will_retry: false`, `service: analyzer`, cause in `detail`; up to v0.6 `vp.video.rejected` with `ENCODE_FAILED`), `encode_status` becomes `FAILED`, and the video can then be retried via the UI and gets a new quota. **Protection against double encodes:** Before starting, the encoder checks `last_event_id` in the marker `work/<id>/ingest.json` (which remains according to 6.8); if it is greater than the ID of the request (ULID), a newer request supersedes this one, and the encoder acknowledges it without events. A missing or unreadable marker means "continue". If the job is in fact running locally (false alarm), an `orphaned` retry ends it like a user cancellation (`encode.failed` `CANCELLED`, no redelivery), so that only the new request runs. `encoding_liveness_s` (default 900) must be greater than the encoder's longest phase without a progress report.
- **Retrying failed encodes:** The analyzer answers `vp.job.retry` with `stage: encode` for a video with `encode_status` `FAILED`: it sends `vp.encode.scheduled` (`reason: retry`) and `vp.encode.requested.<profil>` (optionally with `profile` from the command) with the current library path and `source_sha256`; on `vp.job.retry` the catalog sets `encode_status` to `QUEUED`. For this, the analyzer accepts `FAILED` or `QUEUED` with `encode_status_event_id` = ID of the retry command (field from `vp.catalog.video.get`, regardless of whether the catalog projection or the status query ran first); videos waiting without this command (`QUEUED`/`ENCODING`) remain the encoder's business. The encoder remains stateless; it aborts running jobs as before (redelivery). If the analyzer rejects the retry permanently (no library path, original missing, unknown profile), it reports `vp.encode.failed` (`will_retry: false`, `service: analyzer`, cause in `detail`); `encode_status` stays or becomes `FAILED` instead of `QUEUED` without a job. If the analyzer cannot carry out a `replace`/`not_duplicate`, it still reports `vp.video.rejected` (the video has not been stored yet). A second `duplicate.resolve` (`AlreadyResolved`) as well as `discard`/`defer` produce no event. Up to v0.6 the analyzer responded this way to `REJECTED` videos (reject by the encoder) and set them to `ENCODE_QUEUED`; the open rejects became `RETRIED`.
- **Restart:** Services resume where they left off via their durable JetStream consumers. Every step is idempotent; working files are discarded and recreated on retry.

## 11. Deployment

- **Build commit (#365, #367):** All images (and `macos-app/scripts/build-app.sh` for the Mac app) get the commit via the build arg or the environment variable `VP_GIT_COMMIT`; it appears in the heartbeat (`commit`), in the image label `org.opencontainers.image.revision` and, for the catalog, additionally in `GET /health`.
- One container image per service, multi-arch (`linux/amd64`, `linux/arm64`). Rust services as a statically linked binary in a minimal image plus FFmpeg where needed.
- **Mac Mini:** Encoder and hash worker (Python, embedded runtime) run natively as child processes of the menu bar app (11.2); connection to NATS on the NAS; NAS share mounted via SMB by the user (see 3.3). The launchd services remain only as a deprecated fallback under `deploy/macos/legacy/` (11.2).

### 11.1 NAS with TrueNAS Scale

**Containers:** TrueNAS Scale runs apps with Docker. The pipeline is installed as a **custom app via YAML** (Docker Compose). One stack contains NATS, catalog (with web UI), analyzer, hash worker, matcher, sorter and optionally a QSV encoder. The compose file is in the repository under `/deploy`.

```yaml
services:
  hash-worker:
    image: ghcr.io/<project>/hash-service:latest
    command: ["worker"]
    devices:
      - /dev/dri/renderD128:/dev/dri/renderD128   # Quick Sync for decoding
    group_add: ["<GID of the render group>"]
    volumes:
      - /mnt/<pool>/videos:/data
    deploy:
      resources:
        limits: { memory: 512M, cpus: "3" }
  matcher:
    image: ghcr.io/<project>/hash-service:latest
    command: ["matcher"]
    volumes:
      - /mnt/<pool>/apps/vp/matcher:/state          # index snapshot
    deploy:
      resources:
        limits: { memory: 1536M }
  # analyzer, sorter, catalog, nats … likewise
```

- **Quick Sync in the container:** `/dev/dri` must exist on the host (check with `ls /dev/dri` in the shell). In the container the process needs access to `renderD128`, i.e. the matching group via `group_add`. Then check with `vainfo` in the container whether HEVC and AV1 decoding are reported. This is the first test in M2. If it does not work, the hash worker decodes in software; the Mac worker compensates for this during the initial backlog.
- **Datasets:**
  - `videos`: **a single dataset** for `inbox`, `work`, `staging`, `library`, `duplicates`, `rejected`, `trash` (atomic moves, 3.2). Shared via SMB for the Mac. A large `recordsize` (e.g. 1M) suits large video files.
  - `apps/vp`: `catalog.db`, NATS data, index snapshot. Preferably on SSD, if available. A small `recordsize` (e.g. 16K) for SQLite.
  - ZFS snapshots of `apps/vp` complement the daily SQLite backup.
- **Permissions:** The containers run with a fixed UID/GID that has write permissions on both datasets. The Mac's SMB user gets the same permissions on `videos`, so that files written by the Mac remain readable for the containers.
- **RAM and ZFS cache:** ZFS uses free RAM as a read cache (ARC) and releases it when needed. With only 8 GB this can still get tight under load. Therefore:
  - fixed memory limits for all containers (matcher 1.5 GB – whether the index fits depends on the index type, see 5.4 and #29 –, hash worker 512 MB, Rust services 128–256 MB each, NATS 256 MB),
  - monitor memory usage under full load in M7,
  - only if containers are terminated due to lack of memory: limit the ARC via an init script (`zfs_arc_max`, e.g. to 3 GB).
- **Updates:** TrueNAS updates can change the kernel and thus the GPU drivers. Repeat the Quick Sync test (`vainfo`) after every update.
- **Network:** NATS with user/token and TLS; NATS and web UI reachable only on the local network; access from outside exclusively via VPN.
- **Versioning:** Event schemas versioned (`version` field); services accept at least the current and the previous version.
- **Backups:** `catalog.db` via SQLite online backup daily, NATS data directory, configuration bucket.

### 11.2 Mac app (menu bar)

A native menu bar app replaces the launchd services on the Mac Mini. It makes visible whether and what is running in the background, and bundles all settings in one UI. Code: `macos-app/`.

**Guidelines:**
- Native **SwiftUI** app in the **menu bar** (`MenuBarExtra`, style `.window`, no Dock icon, `LSUIElement = YES`). Target platform macOS 14+, Apple Silicon.
- Encoder (`vp-encoder`) and hash worker (`vp-hash-service worker`) run **only as child processes of the app** and only as long as it is running. No launchd service, nothing invisible in the background.
- All the code lives in `macos-app/` and does not mix with `crates/`, `python/`, `web/`.
- **Fully bundled:** `vp-encoder`, `SvtAv1EncApp`, `ffmpeg`/`ffprobe` and an embedded Python runtime with `hash-service` are inside the `.app` bundle.
- The **user mounts the SMB share themselves**; the app only checks whether `storage_root` is reachable and shows the state.
- Connection to the pipeline, as before, exclusively via NATS on the NAS (TLS, user `encoder` or `hash-worker`). The instances appear via `vp.service.heartbeat` in the catalog's service registry (`crates/catalog/src/live/services.rs`) and in the web UI; there are no new subjects.

**Architecture:** The app is a supervisor for two child processes. Settings are passed to the child processes as `VP_*` environment variables (the mapping is a pure function in the core module, #278). Passwords are kept only in the keychain and reach the child process exclusively via its environment. The Swift package separates a UI-free core module (`VideoPipelineCore`, testable on Linux as well), the app target (`VideoPipeline`) and the tests. A Swift package instead of an Xcode project, because it builds without a GUI with `swift build`/`swift test` and remains reviewable; `macos-app/scripts/build-app.sh` assembles the `.app` bundle.

**Settings and environment (#278):** The settings (`AppSettings`) are stored as JSON in `UserDefaults` (key `settings.v1`); the type has no password field. Passwords are kept only in the keychain (login keychain, service `com.tree4free.videopipeline.nats`, account = service role `encoder`/`hash-worker`), are read only when a child process is started, passed exclusively via its environment (`VP_NATS_PASSWORD`) and never logged or written to files (on `kill -9` of the app they remain only in the child process's environment, visible to the same user via `ps eww` – as before with `vp.env`). The mapping settings → environment is the pure function `ChildEnvironment.make` in the core module; from the app environment only `HOME`, `USER`, `LOGNAME`, `TMPDIR`, `LANG` are taken over, and `PATH` contains the bundled `bin/` and the system paths (no Homebrew).

| Variable | Encoder | Hash worker | Source |
|---|---|---|---|
| `VP_NATS_URL`, `VP_INSTANCE`, `VP_LOG_FORMAT=json` | yes | yes | Settings |
| `VP_NATS_CA_FILE`, `VP_STORAGE_ROOT` | if set | if set | Settings |
| `VP_NATS_USER`, `VP_NATS_PASSWORD` | yes (only together) | yes (only together) | Settings, keychain |
| `RUST_LOG`, `VP_WORKDIR`, `VP_FFMPEG`, `VP_FFPROBE`, `VP_SVTAV1` | yes | – | Log level, settings, bundle or override |
| `VP_LOG_FORWARD_LEVEL` | no (default `info`) | no (default `info`, #369) | Minimum level of the logs forwarded via NATS (4.3); the app does not set the variable |
| `VP_XAV` | only with override | – | Override |
| `VP_LOG_LEVEL` | – | yes | Log level |

Deliberately not set: `VP_HEARTBEAT_INTERVAL_S`, `VP_NATS_CONNECT_TIMEOUT_S` (defaults), `VP_DEV_FAULTS`, `VP_STATE_DIR`, `VP_MATCHER_*` (NAS only), `VP_LOG_FORWARD_LEVEL` (default `info`), `VP_GIT_COMMIT` (build time only, exported by `build-app.sh`, #367). `VP_EXIT_WITH_PARENT` is set by the supervisor (#279). A test compares the `VP_*` variables read in the code with the list in `ChildEnvironment`.

**Settings window (#287):** A SwiftUI `Settings` window, opened via "Settings…" in the menu bar window (the app is activated first, otherwise with `LSUIElement` it opens behind other windows). It edits a draft of the `AppSettings`; only "Save" writes to `UserDefaults`, "Revert" discards. Validation errors from the core validator appear as a red line directly below the respective field; saving remains possible even with errors, whereas starting a service is blocked (#279, `SettingsModel.startBlockers(for:)`). Password fields never show a stored value: empty = keep the stored password, not empty = replace it in the keychain on save; "Remove" deletes it. New passwords are kept only in the window's memory until saved. The check buttons run off the main actor with a time limit: "Check NATS" only opens a TCP connection, reads the `INFO` line (server name, version, `tls_required`) and checks whether the CA file contains at least one valid X.509 certificate; there is neither a TLS handshake nor a login. "Check storage" checks whether `storage_root` is a readable directory, without blocking the interface on a hanging SMB mount.

**Live status (#283):** The window shows per service how recent the heartbeat is ("last heartbeat 5 s ago"), the status including `status_detail` (`running`, `paused` = "Paused via web UI", `degraded`), for the encoder the running jobs with progress and ETA, and for the hasher active jobs and the number of videos hashed since startup. The source is the status pipe of the child processes (`VP_STATUS_PIPE`, #303): for each start the app creates a FIFO (mode 0600, in the temporary directory), opens the read end **before** the spawn and passes the path; the services write each successfully published event as one JSON line `{"subject", "event"}` (at most 16 KiB; if too long, with `data: null` and `data_omitted`). The core parses the lines (`StatusLine`) and merges them in a pure reducer (`LiveStatus`); the channel is lossy, and the reducer tolerates gaps (the heartbeat repairs the state, jobs without an update expire after 10 heartbeat intervals, a heartbeat older than 3 intervals is considered stale). Rejected: a NATS subscription by the app (the users `encoder`/`hash-worker` are not allowed to subscribe to `vp.service.heartbeat` and `vp.encode.progress`; a third user including password and a Swift NATS client with its own CA would be needed) and the catalog REST API (catalog URL and login, nothing visible when the catalog is down). Limitation: "registered" means "the service has successfully published its heartbeat", not "the catalog has received it"; the service view of the web UI remains authoritative for that. Pause and resume remain in the web UI; the app only shows "Paused via web UI".

**Lifecycle:**
- Start/stop per service in the UI: start = start the process, stop = SIGTERM, SIGKILL after a grace period.
- Rust services exit no later than 20 s after SIGTERM, even without NATS; a second SIGTERM exits immediately (#299). The supervisor's SIGKILL grace period should therefore be ≥ 20 s.
- Quitting the app stops both services in an orderly fashion.
- If the app crashes (including `kill -9`), the child processes exit on their own via `VP_EXIT_WITH_PARENT=1` (#277); JetStream redelivers unacknowledged jobs.
- **Supervisor (#279, `VideoPipelineCore/Supervisor`):** a pure state machine (`SupervisorMachine`) per service with the states stopped, starting, running, stopping, error (with restart after backoff) and error (start manually). A process counts as "running" after 3 s. **Crash:** automatic restart with backoff 2/4/8/16/32 s, at most 5 restarts in a row, then "error – start manually"; a run of at least 60 s resets the counter, as does a manual start. The error message contains the exit status and the last output line. **Stop:** SIGTERM to the service, after the grace period (encoder 60 s, hasher 30 s, configurable) SIGKILL to the whole process group; the escalation is mandatory because a service can hang on exit when NATS is unreachable (#299). After every process exit the group is cleaned up via SIGKILL (orphaned `ffmpeg`/`SvtAv1EncApp`). `SupervisorGroup.stopAll` stops both services in parallel and returns at the latest after the longest grace period plus 10 s.
- **Starting the child processes:** directly via `posix_spawn` (no shell or wrapper process, because `VP_EXIT_WITH_PARENT` watches the parent PID and that must be the app), in its own process group, stdin = `/dev/null`, stdout and stderr into a pipe, no other file descriptors (`POSIX_SPAWN_CLOEXEC_DEFAULT`). The environment is that of the settings plus `VP_EXIT_WITH_PARENT=1`; it is never logged.
- **Logs:** per service `~/Library/Logs/VideoPipeline/encoder.log` or `hash-worker.log` (rotation at 10 MB, 3 old files) and an in-memory ring buffer of the last 500 lines. Lines from the service are written unchanged (JSON); the supervisor's own lines carry a timestamp and `[supervisor]`. The corresponding interface is described in the next item.
- **Menu bar window (#300):** per service a toggle with a status text ("Stopped", "Starting…", "Running", "Stopping…", "Error – retrying in N s", "Error – start manually") and the last error message. The toggle is locked while the service is stopping, the app is quitting or `startBlockers(for:)` is not empty (then the hint "Settings incomplete" with a link to the settings; `prepare` additionally throws as a second lock). If the settings have changed since the start, the row offers "Restart". The menu bar icon shows the overall state (off, active, error). "Show Logs…" opens a log window (ring buffer, one refresh per second, "Open in Console", "Show in Finder"). **Quitting:** The Quit button asks for confirmation if a service is running or awaiting a restart (a running encode is aborted and redelivered); logging out, shutting down and restarting the Mac do not ask. Then `SupervisorGroup.stopAll` stops both services (SIGTERM, bounded wait, SIGKILL), and only then does the app quit (`applicationShouldTerminate` with `.terminateLater`). **Toggle state:** The desired state per service is stored in `UserDefaults` (`supervisor.desired.<dienst>`), is changed only by the toggle (not by crashes or quitting) and is restored when the app starts, unless `startBlockers(for:)` is not empty.
- **Threading rule:** `prepare` runs on the supervisor's queue and does not touch any `@MainActor` objects; it only reads a lock-protected copy of the settings and start blockers (`LaunchInputs`) and the keychain. The main thread never calls `ServiceSupervisor.state` and `recentLines()` synchronously (state comes from `onChange`, log lines are read in the background), otherwise a deadlock between `queue.sync` and `main.sync` threatens. The command and environment of a child process are created only in the pure function `launchSpec` (including `VP_EXIT_WITH_PARENT=1`).
- No automatic start of a hidden service; optionally "Open at login" only for the visible app (see below, #282).
- **Storage check (#282, `StorageMonitor` in core):** checks `storage_root` every 30 s and immediately after wake (`NSWorkspace.didWakeNotification`, again after 10 s, because SMB reconnects with a delay) as well as when the path changes. Each check runs on a background queue, never on main; after 5 s without a result "Not responding" (`timedOut`) applies. A hanging check (a `stat` on a dead SMB mount) cannot be aborted; therefore at most one check per path runs at a time as long as it has not returned (at most one blocked thread per path). Its late result is then published normally. The app does not mount anything.
- **Missing share:** does not block a start. Both services tolerate a missing share at runtime (the encoder reports itself as `degraded`, #107; the hash worker fails requests for missing files and stays registered). The app shows the warning persistently: a line in the menu bar window ("Storage not reachable – mount the share in Finder"), a hint on each running service and the warning symbol in the menu bar icon, as long as a service is active and storage is not `ok` (priority: error, warning, active, off). There is no confirmation dialog.
- **Prevent sleep (#282):** as long as at least one service is active (starting, running, stopping or waiting for the automatic restart after a crash), the app holds an IOKit assertion `PreventUserIdleSystemSleep` with the reason "Video Pipeline: encoder/hasher running" (visible in `pmset -g assertions`). The display may still sleep; closing the lid or "Sleep" in the Apple menu is not prevented by the assertion. The setting "Prevent sleep while a service runs", on by default, takes effect immediately and is stored as an app preference (`app.preventSleep`) outside of `AppSettings`, so that it does not trigger a "Restart to apply" hint. The assertion is released on quit.
- **Open at login (#282):** setting "Open at login" via `SMAppService.mainApp`, off by default (nothing is registered). The system is the source of truth (no storage of its own); on `requiresApproval` the app shows the hint "Approve in System Settings → General → Login Items" with a button. Only the visible app is registered, never a helper process or `LaunchAgent`. With ad hoc signed builds, registration may require the app to be in `/Applications` and re-approval after an update.
- **Status channel (#303, `VP_STATUS_PIPE`):** With their NATS permissions the services are not allowed to subscribe to `vp.service.heartbeat` and `vp.encode.progress`; an additional read-only user including a NATS client in Swift, or catalog credentials in the app, would add new credentials and dependencies. Instead, the app creates a FIFO (0600, private temp directory, read end opened before the start) and passes the absolute path in `VP_STATUS_PIPE` (`vp-common` and Python runtime; without the variable, behavior is unchanged; a relative path is a configuration error). Every **successfully published** event (JetStream after the PubAck, core NATS after the flush, heartbeats included) is written into it as one JSON line `{"subject": "<NATS subject>", "event": <envelope as published>}`. A line is at most **16 KiB** including `\n` (matches the default of the `LineSplitter` in the app; both only change together); if the envelope does not fit, `data` is replaced by `null` and `"data_omitted": true` is added; if that does not fit either, the line is dropped. The channel is **non-blocking and lossy**: `publish` only enqueues the line into a bounded queue (256), and a dedicated thread writes; if the queue is full, the line is dropped; on a regular stop, lines still queued are written for up to 1 s (Rust and Python), after which, or on a hard exit, lines may be lost; a write error (`EPIPE`, `EBADF`) disables the mirror with a warning, and if the reader is missing at startup (`ENXIO`), the service runs without a mirror with a warning. The app's reader must tolerate gaps (#283). **FIFO path instead of an inherited file descriptor:** the workspace forbids `unsafe_code`, Rust could neither adopt an inherited descriptor nor set it to `FD_CLOEXEC`, and an inherited descriptor would leak into `ffmpeg`/`SvtAv1EncApp`; a FIFO opened by the service itself is close-on-exec. Shared test vectors: `crates/common/tests/fixtures/status_pipe/vectors.json`.

**Bundle layout** (`Resources/bin`, `Resources/licenses` and `Resources/python` are fixed, #280/#281):

```
VideoPipeline.app/Contents/
  Info.plist
  MacOS/VideoPipeline
  Resources/bin/{vp-encoder,SvtAv1EncApp,ffmpeg,ffprobe}
  Resources/python/          # embedded runtime (bin/python3, lib/…) with hash-service
  Resources/licenses/
```

Logs under `~/Library/Logs/VideoPipeline/`, the encoder's working directory under `~/Library/Application Support/VideoPipeline/` (local disk).

**Tools and licenses:** `build-app.sh` builds `vp-encoder` (`cargo build --release -p vp-encoder --target aarch64-apple-darwin`) and calls `macos-app/scripts/build-tools.sh`. That script builds `ffmpeg`/`ffprobe` **from source** as an LGPL-2.1+ build (without `--enable-gpl`/`--enable-nonfree`) with VideoToolbox/AudioToolbox, statically linked dav1d (AV1 decoding) and libopus, as well as `SvtAv1EncApp` via `deploy/macos/build-svtav1-essential.sh` (same version as the Docker image; `check-versions.sh` checks this). Pinned sources including SHA-256 are in `macos-app/scripts/versions.env`; `--disable-autodetect` and a `PKG_CONFIG_LIBDIR` restricted to private dependencies keep Homebrew libraries out, and `check-linkage.sh` (`otool -L`) enforces that only `/usr/lib` and `/System/Library` are linked. **There is no `libx265` on the Mac:** the `hevc-x265` profile is not available there (the encoder logs this during the capability check); HEVC runs via `hevc-videotoolbox`, AV1 via `av1-svt-essential` (default). Also not bundled are `libsvtav1` in ffmpeg (`av1-svt-mainline`) and `xav`. All embedded binaries are ad hoc signed; their license texts and `SOURCES.txt` (sources, versions, ffmpeg configuration) are in `Resources/licenses/`. Anyone who wants x265 on the Mac only changes the configure flags (`--enable-gpl --enable-libx265`) and the license texts; the bundle would then be GPL.

**Embedded Python (#281):** `macos-app/scripts/build-python.sh` unpacks a relocatable CPython 3.13 runtime (python-build-standalone, `aarch64-apple-darwin`, version and SHA-256 in `versions.env`) to `Resources/python/` and installs `vp-hash-service` including `pdqhash`; the environment is sanitized (`env -i`, system paths only), pdqhash is built without a wheel using Apple clang, and Homebrew is never needed. The worker is started as `python3 -I -B -u -m hash_service worker` (`LaunchCommand.hasher`): `-I` ignores `PYTHON*` and the user site directory, `-B` prevents writing `.pyc` files into the signed bundle (they are created during the build); the console script `vp-hash-service` is not used because its shebang points to the absolute build path. **Deviation from the `hashing` extra:** `vpdq` and `faiss-cpu` are not in the bundle. The worker only needs ffmpeg, `pdqhash` and `numpy`; `vpdq` only serves the reference tool (`hash_service.reference`) and links against shared libav libraries, `faiss-cpu` only serves the matcher, which runs on the NAS. `hasher-requirements.py` derives the list from the extra and fails if an exclusion becomes outdated. The worker finds `ffmpeg`/`ffprobe` via `PATH` (`ChildEnvironment` prepends the bundled `bin/`). All `.so`/`.dylib` files are ad hoc signed; `check-linkage.sh --bundle-root` allows, besides `/usr/lib` and `/System/Library`, only dependencies located inside the app, and the CI smoke test checks at runtime via `DYLD_PRINT_LIBRARIES` that no image is loaded from outside, and hashes a test clip without NATS.

**Build and distribution:** The CI job `macos-app` (`.github/workflows/macos-app.yml`, `macos-14`/arm64) runs lint, tests and `build-app.sh` and uploads the ad hoc signed `.app` (`codesign -s -`) as `.dmg` and zip artifacts. On `main` it also publishes both as a GitHub release (`macos-app-v<version>-build.<run number>`); the app checks these releases, downloads a newer build, verifies it (SHA-256 from the asset digest, bundle id, build number, code signature) and swaps it in when it quits (`UpdateFeed`, `UpdateModel`). No Apple Developer account, no notarization: Gatekeeper sets the quarantine flag, so on first launch right-click → Open or `xattr -dr com.apple.quarantine VideoPipeline.app`.

**Replacing launchd (#284):** The app replaces the launchd services. The old files remain as a deprecated fallback under `deploy/macos/legacy/` until the app has been verified on a real Mac (#286), and are removed afterwards (#308). Migration is done via `deploy/macos/uninstall-launchd.sh` and the instructions in `deploy/macos/README.md`; the app warns as long as old plists exist. Unattended operation means: automatic login plus "Open at login"; there is no start without login.

## 12. Alternatives

| Alternative | Why not (for now) |
|---|---|
| Run HMA as a service | Separate service and separate database alongside SQLite; its added value lies mainly in exchanging external hash lists, which is not a goal here. The algorithms used still come from the same suite. |
| TMK+PDQF instead of vPDQ | Does not detect excerpts; Python binding only via third-party projects |
| Central orchestrator instead of choreography | Easier to follow, but an additional bottleneck; the catalog provides the overall view anyway |
| SQLite on the network share for all services | Unreliable locking over NFS/SMB, risk of corrupted databases |
| Postgres instead of SQLite | Would be the more robust choice for multiple writers; with a single writer (catalog) SQLite is sufficient. A later switch only affects the catalog. |
| Hardware encoding as the default | Considerably larger files at the same quality; contradicts the goal of minimal file size |

## 13. Risks

- **False-positive duplicates** (intros, credits, still images, similar episodes of a series) → quality filter, calibrate thresholds on the test set, exception list, never delete automatically.
- **Encoding duration of the initial backlog** (2,500 h of material, only the Mac encodes AV1) → from v0.7 it no longer blocks the library, and the encode rules (6.8) only encode large or inefficient files; benchmark in M4; faster speed level for the initial backlog; evaluate xav; the pipeline runs for weeks, so restarts, updates and Mac sleep must be survived without data loss.
- **Hashing on the weak NAS** → QSV decoding; additional hash worker on the Mac for the initial backlog.
- **Ambiguous file names** ("Artist Title" without separator) → artist list, longest match, otherwise _Unsortiert; never guess.
- **SMB connection** between Mac and NAS (disconnects, sleep, SMB signing) → local working copy, check the share before each job, measure throughput in the benchmark as well.
- **Unicode in file names** between macOS and Linux/SMB → NFC normalization in the sorter.
- **Library file changes during encoding** (re-sorting, artist renamed, duplicate replaced) → the encoder reads via the current path, the sorter checks `source_sha256` and the current path before putting the result in place (7.6); when in doubt, the result is discarded, never the library file.
- **Encoder reads from the library via SMB** while users play the same files → read-only access; swapping via `rename` on the NAS does not disturb open read handles.
- **Remux changes the file** (new SHA-256, `.mp4` instead of the original extension) → only lossless cases (7.5), check before storing, original in the trash; duplicate detection continues to use the SHA-256 and hashes of the original.
- **Event schemas** change over time → versioning from day one.
- **NAS RAM** (8 GB for TrueNAS, ZFS cache, FAISS index and services) → Rust instead of JVM, fixed memory limits, measure index size in M3; if needed, lower the sampling rate or limit the ARC.
- **Quick Sync under TrueNAS** does not always work right away in the container (device, group permissions, drivers after updates) → early test in M2; software decoding as a fallback.
- **Two languages** (Rust and Python) mean two toolchains → shared JSON schemas with code generation; Python stays limited to the hash service.
- **Mac app requires a logged-in session** (after a power failure: automatic login, not compatible with FileVault) → documented in `deploy/macos/README.md`.
- **macOS build not yet verified** (app, bundle, instructions) → verification on the Mac Mini in #286.
- **Licenses:** PDQ/vPDQ under their own license in the ThreatExchange repo; x265 is GPL → check before distributing the images. The Mac bundle therefore only contains LGPL ffmpeg (without x265) with dav1d/opus (BSD) and SVT-AV1-Essential (BSD-3-Clause-Clear + patent license); license texts are in the bundle (11.2).

## 14. Implementation plan

| Milestone | Content |
|---|---|
| **M1 Foundation** | Monorepo, JSON schemas with code generation for Rust and Python, `crates/common`, NATS setup, catalog service with event log and schema, custom app on TrueNAS, datasets and SMB share |
| **M2 Analyzer** | Analyzer (Rust): recursive watcher, ingest, probe, rejects, SHA-256; hash service (Python): worker with QSV decoding (`vainfo` test first), matcher with FAISS index and snapshot |
| **M3 Calibration** | Build the test set, measure thresholds, measure index size and query time with simulated 10,000–20,000 videos on the N95; finalize sampling rate and thinning |
| **M4 Encoder** | Profiles SVT-AV1-Essential, x265, VideoToolbox; decode check; benchmark on the M6: speed levels, `parallel_jobs`, xav in comparison (speed, file size, VMAF) |
| **M5 Sorter** | Letter groups, naming rules, artist list with pre-run, _Unsortiert, re-sorting, collisions, Unicode, trash, replace flow |
| **M6 Web UI** | Dashboard, Services, Videos with timeline, Duplikate, Rejects, _Unsortiert, Künstler, Papierkorb, Einstellungen, Anmeldung (login) |
| **M7 Operations** | Backups, failure tests (crashes, network interruption, Mac sleep), documentation; start of the initial backlog |
| **Umbau v0.7** (v0.7 rework) | Encoding optional at the end (6.8, 7.5, 7.6, 10): schemas first, then analyzer, sorter, encoder, catalog, web UI, end-to-end test and migration guide (drain the pipeline, deploy, `vp-catalog rebuild`). Issues under #53. Migration guide: [`deploy/upgrade-v0.7/README.md`](../deploy/upgrade-v0.7/README.md). |
| **Phase 2** | Download service; xav with target quality, if a supported GPU becomes available |

## 15. Test plan

- **Duplicates:** test set of own videos plus variants (re-encoded, scaled, cropped, with logo, shortened, mirrored, different frame rate). Measure precision and recall per threshold; the result determines the default values.
- **Scaling:** fill the index with synthetic hashes up to 20 M frames; measure query time per video and RAM.
- **Encoding:** speed, file size and VMAF per profile and machine on 10–20 representative videos.
- **Robustness:** kill every service in every phase; disconnect the network to the Mac; restart NATS. Expectation: no data loss, no duplicate entries, resumption without intervention.
- **Inbox:** files in several subfolder levels; folders created during copying; macOS companion files (`._*`, `.DS_Store`) are ignored; empty subfolders are cleaned up.
- **File names:** all three name forms; titles with further hyphens; artists whose name is a prefix of another one ("Lena" / "Lena Muster"); artists starting with an umlaut, digit or special character (letter group); special characters, umlauts (NFC/NFD), very long names, collisions. Check in advance with a list of real file names from the existing collection how many would end up in _Unsortiert.
- **Remux (7.5):** one source per case (MP4, MKV with H.264/AAC, MKV with HEVC, MKV with ASS subtitles, AVI/WMV, MKV with DTS) → correct decision between remux and original container, duration and streams unchanged.
- **Optional encoding (6.8, 7.6):** rules apply only to the expected videos; manual encode/exclude; result larger than the original → file stays; video is re-sorted or replaced during encoding → result is put at the new path or discarded; crash between the two `rename`s in 7.6 → resumption without data loss.
- **End-to-end:** drop a video → the timeline in the UI shows all steps with timestamps and host; the video is playable after sorting, before any encode starts.

## 16. Open questions

None at present. Further decisions will be made based on the measurements in M3 (thresholds, sampling rate) and M4 (speed level, `parallel_jobs`, xav).

Resolved in v0.5: letter groups (phone keypad plus `0-9`), folder `_Unsortiert` next to the groups, Rust as the language.
Resolved in v0.4: languages (Python only for hashing), folder structure `group/artist/video.mp4`, artist list starts empty, import from subfolders, NAS operating system (TrueNAS Scale).
Resolved in v0.3: naming scheme, sizing, originals (trash), hardware, playback devices (AV1), UI access (single user, VPN outside the application).

## Sources

- ThreatExchange repository (PDQ, vPDQ, TMK+PDQF, HMA): https://github.com/facebook/ThreatExchange
- vPDQ Python package: https://pypi.org/project/vpdq/
- SVT-AV1-Essential: https://github.com/nekotrix/SVT-AV1-Essential
- xav: https://github.com/emrakyz/xav
- Jellyfin, hardware acceleration on Apple: https://jellyfin.org/docs/general/post-install/transcoding/hardware-acceleration/apple
- Intel, Media Engine Hardware (AV1 encoding from Arc): https://www.intel.com/content/www/us/en/docs/oneapi/optimization-guide-gpu/2025-2/media-engine-hardware.html
- HomeTechOps, Mac mini and VideoToolbox in containers: https://hometechops.com/mac/mac-mini-plex-jellyfin-transcoding
- Apple, M6 announcement (Media Engine: AV1 decoding only): https://www.apple.com/newsroom/2026/08/apple-introduces-m6-and-m5-ultra-for-a-big-leap-in-performance-and-ai-compute/
- Notebookcheck, Intel N95 (Quick Sync, AV1 decoding): https://www.notebookcheck.net/Intel-Processor-N95-CPU-Benchmarks-and-Specs.690317.0.html
- TrueNAS, custom apps via YAML: https://www.truenas.com/docs/scale/apps/installcustomappscreens
- Jellyfin on TrueNAS Scale (compose example with `/dev/dri`): https://jellyfin.org/docs/general/installation/advanced/truenas
