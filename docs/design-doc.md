# Design doc: Video pipeline v2

Status: in progress on the `feat/v2` integration branch. Version 1 (NATS, Python hash service,
encoder, Svelte SPA) is described in the git history of `main` before the v2 merge.

## 1. Summary

The pipeline takes in videos, detects duplicates with vPDQ perceptual hashing and files them
into a library based on the file name. Version 2 is **one Rust binary** (`vp-server`) that
contains catalog, analyzer, hasher and sorter as separate crates. Hashing can be spread over
other machines through a **public Hash Worker API**; the reference worker is `vp-hash-worker`,
which also runs inside the macOS menu bar app.

Kept from v1: the folder layout below the storage root, the naming and letter-group rules, the
artist list with aliases, the duplicate workflow with the quality comparison, and the rule that
the pipeline never deletes files (it moves them to `trash/`).

Dropped: NATS, the JSON-schema event codegen, the Python hash service, the encoder and the
Svelte SPA.

## 2. Architecture

```
                 Browser (htmx)                 remote vp-hash-worker (n×)
                       │ HTML + SSE                        │ Hash Worker API v1 (HTTPS, pull)
┌──────────────────────▼───────────────────────────────────▼──────────────────────┐
│ vp-server                                                                         │
│  vp-web (axum, askama, htmx, Tailwind) ── vp-hasher (dispatcher, local worker,    │
│                                                     FAISS matcher, worker API)    │
│  vp-analyzer (inbox, ingest, probe, decide) ── vp-sorter (naming, library, trash) │
│  vp-catalog (SQLite: videos, artists, jobs, events)   vp-core (paths, probe, bus) │
└───────────────────────────────────────────────────────────────────────────────────┘
                       │ ffprobe / ffmpeg as child processes
                    /data (inbox, work, staging, library, duplicates, rejected, trash)
```

| Crate | Responsibility |
|---|---|
| `vp-core` | Domain types, static configuration, logical paths, naming helpers, ffprobe wrapper, in-process event bus |
| `vp-catalog` | SQLite schema and migrations, repositories, event log, persistent job queue |
| `vp-analyzer` | Inbox watcher, stability check, ingest, probe, SHA-256, rejects, duplicate decision, quality comparison |
| `vp-hasher` | Local hash worker (video-hasher), FAISS matcher, job dispatcher with weights, server side of the Hash Worker API |
| `vp-hash-api` | Protocol types and version constants of the Hash Worker API (shared by server and workers) |
| `vp-sorter` | Artist and title from the file name, remux to MP4, library moves, trash, re-sorting |
| `vp-web` | Web UI and its routes |
| `vp-server` (bin) | Wiring, CLI: `serve`, `import`, `check` |
| `vp-hash-worker` (bin) | Standalone remote hash worker |

### 2.1 Internal communication

Modules call each other through Rust functions. What happened is announced on an in-process
event bus (`vp_core::events::EventBus`); the catalog stores those events as the per-video
timeline and the web UI streams them to the browser.

Work that must survive a crash goes through the **persistent job queue** (`jobs` table):
ingest, probe, hash, match and sort are jobs. A worker claims a job with a lease; an expired
lease puts the job back into the queue, so every handler must be idempotent (at-least-once).
At most one active job exists per kind and video.

### 2.2 Storage layout

```
/data
├── inbox/            manual drop folder (also subfolders)
├── work/<id>/        originals taken over from the inbox until they are stored
├── staging/<id>/     remux output before it is moved into the library
├── library/          final structure: <group>/<Artist>/<Title>.<ext>,
│                     _Unsortiert/<name>, _Ohne Künstler/<title>
├── duplicates/<id>/  detected duplicates waiting for a decision
├── rejected/<id>/    rejected files
└── trash/<id>/       files removed by the pipeline; purged only on request
```

All folders live on one file system so moves are atomic `rename`s. Paths stored in the database
or sent over the API are logical (relative to the storage root, `/`-separated, NFC).

## 3. Pipeline

1. **Ingest:** a stable file in the inbox is moved to `work/<id>/` (job `ingest`).
2. **Probe:** `ffprobe` and SHA-256; rejects go to `rejected/<id>/` (job `probe`).
3. **Hash:** vPDQ frame hashes by a local or remote worker (job `hash`).
4. **Match:** exact match by SHA-256, then FAISS candidate search and the full vPDQ comparison
   (job `match`, strictly one at a time so simultaneous copies are still detected).
5. **Decide:** unique videos are sorted; duplicates move to `duplicates/<id>/` and wait for a
   decision in the UI.
6. **Sort:** artist and title from the file name, remux to MP4 when lossless, move into the
   library (job `sort`).

## 4. Hashing

- Library: [`video-hasher`](https://github.com/Tree4Free/video-hasher), which calls
  ffmpeg/ffprobe as processes.
- Every set of frame hashes is tagged with a **hash profile** (algorithm, hasher version
  series, frame size, sampling policy, frame dedupe distance). The server has one active profile
  and refuses results produced with another one.
- Matching: binary FAISS index via [`faiss-rs`](https://github.com/Enet4/faiss-rs), range search
  with the distance tolerance, then the vPDQ comparison against the candidates.

## 5. Hash Worker API

Remote machines run a worker that pulls hash jobs over HTTPS. The protocol is versioned and
starts with a handshake that checks protocol version, hash profile and hasher version. Each
worker, including the built-in local one, has a weight, a concurrency limit and an on/off
switch; the local worker can be disabled so that hashing only runs remotely. The full
specification is in [`hash-worker-protocol.md`](hash-worker-protocol.md), the OpenAPI document
in [`api/hash-worker-v1.yaml`](api/hash-worker-v1.yaml).

## 6. Migration from v1

Only the files on disk are imported: `vp-server import library` scans `library/`, creates
artists and videos, probes and re-hashes everything. The v1 database is not migrated. The
guide follows in phase 6 (`docs/migration-v1-to-v2.md`).

## 7. Delivery

Phases are merged into the `feat/v2` integration branch; `feat/v2` is merged into `main` when
the server replaces v1.

1. Foundation: `vp-core`, `vp-catalog`, `vp-server` skeleton.
2. Hash Worker API, dispatcher, `vp-hash-worker`.
3. Hasher and FAISS matcher.
4. Analyzer and sorter.
5. Web UI.
6. Library import and migration guide.
7. macOS menu bar app wrapping `vp-hash-worker`.
8. Deployment (Docker, TrueNAS), operations and permission guides.
