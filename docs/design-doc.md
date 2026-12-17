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
│                                            worker API) ── vp-matcher (FAISS)      │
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
| `vp-analyzer` | Inbox scan, stability check, ingest, probe, SHA-256, rejects, duplicate step and decisions, quality comparison |
| `vp-hasher` | Local hash worker (video-hasher), job dispatcher with weights, server side of the Hash Worker API |
| `vp-matcher` | Duplicate detection: FAISS candidate index over all frame hashes, full vPDQ comparison, match job |
| `vp-hash-api` | Protocol types and version constants of the Hash Worker API (shared by server and workers) |
| `vp-sorter` | Artist and title from the file name, remux to MP4, library moves |
| `vp-web` | Web UI and its routes |
| `vp-server` (bin) | Wiring, CLI: `serve`, `import`, `check` |
| `vp-hash-worker` (bin) | Standalone remote hash worker |

### 2.1 Internal communication

Modules call each other through Rust functions. What happened is announced on an in-process
event bus (`vp_core::events::EventBus`); the catalog stores those events as the per-video
timeline and the web UI streams them to the browser.

Work that must survive a crash goes through the **persistent job queue** (`jobs` table):
probe, hash, match and sort are jobs (the ingest runs in the inbox loop and reuses a
half-finished video row after a crash). A worker claims a job with a lease; an expired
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

1. **Ingest:** the inbox is scanned every `scan_interval_s` (polling, so it works the same on
   local disks, ZFS and SMB). A file whose size and modification time stayed the same for
   `stability_period_s` is moved to `work/<id>/original.<ext>`.
2. **Probe:** `ffprobe` and SHA-256; unsupported extensions, files without a video stream,
   broken files and videos shorter than `min_duration_s` are rejected to `rejected/<id>/`
   (job `probe`).
3. **Hash:** vPDQ frame hashes by a local or remote worker (job `hash`).
4. **Match:** exact match by SHA-256, then FAISS candidate search and the full vPDQ comparison
   (job `match`, strictly one at a time so simultaneous copies are still detected).
5. **Decide:** unique videos are sorted; duplicates move to `duplicates/<id>/`, get a quality
   comparison with the existing video and wait for a decision in the UI: *discard* (new video
   to the trash), *keep both* (recorded as "not a duplicate", then sorted) or *replace*
   (existing video to the trash, new one sorted).
6. **Sort:** artist and title from the file name, remux to MP4 when lossless, move into the
   library with a free name (` (2)`, ...); after a remux the original goes to the trash
   (job `sort`).

### 3.1 Inbox rules

- Ignored: hidden files, `.part`/`.tmp`/`.crdownload`, `._*`, `.DS_Store`, `Thumbs.db`,
  `desktop.ini` (settings `ignored_suffixes`, `ignored_names`, `ignore_hidden_files`).
- Inbox subfolders that stayed empty for `cleanup_empty_dirs_after_s` are removed, except
  protected ones: globs relative to the inbox (`Downloads`, `Downloads/*`, `Downloads/**`,
  `*/incoming`) from the setting `protected_dirs` and the environment variable
  `VP_INBOX_PROTECTED_DIRS` (comma or newline separated; commas inside `{a,b}` stay part of the
  pattern).

### 3.2 Naming rules

Ported from v1: the separator rule (` - `, ` – `, ` — `; a new artist is added
automatically), the artist list rule (longest known artist or alias at the start, at a word
boundary, case and accents folded) and the optional parent folder hint. Videos without an
artist go to `library/_Unsortiert/` (or are rejected with `SORT_NO_RULE` when
`unorganized_fallback` is off). Letter groups follow the phone keypad (`abc`, `def`, ...,
`0-9`). Settings key `sorter`.

### 3.3 Quality comparison

Criteria with weights 16/8/4/2/1: resolution, duration (±2 s), HDR then bit depth, effective
quality (video bit rate per pixel and frame × codec efficiency, ±10 %) and audio (channels,
then bit rate ±10 %). The new video is better if the weighted sum is above 0. Settings key
`analyzer.quality`.

## 4. Hashing

- Library: [`video-hasher`](https://github.com/Tree4Free/video-hasher), which calls
  ffmpeg/ffprobe as processes.
- Every set of frame hashes is tagged with a **hash profile** (algorithm, hasher version
  series, frame size, sampling policy, frame dedupe distance). The server has one active profile
  and refuses results produced with another one.
- Matching (`vp-matcher`): binary FAISS index via [`faiss-rs`](https://github.com/Enet4/faiss-rs)
  (`IndexBinaryMultiHash`, 16 sub-hashes of 16 bits; FAISS is built from source and linked
  statically). See section 4.1.

### 4.1 Duplicate detection

The index holds the frames of every video that has been matched (statuses `HASHED`,
`DUPLICATE`, `STORED`, `UNORGANIZED`) with the active hash profile. It lives in memory and is
rebuilt from the catalog at every start; there is no snapshot file.

A match job (strictly one at a time) checks one video:

1. **Exact:** another indexed video with the same SHA-256.
2. **Candidates:** an evenly spread sample of the video's frames (at least `sample_size`, every
   4th frame up to 1024) is searched with radius `distance_tolerance`. Videos hit by at least
   `candidate_min_hits` sample frames are candidates.
3. **Full comparison** against the candidates: the share of the new video's frames found in
   the candidate (`query_match_pct`) and the other way round (`target_match_pct`). Both
   directions at least `match_percent_duplicate`: **perceptual** duplicate; one direction at
   least `match_percent_partial`: **partial** (one video contains the other).

Frames below `quality_tolerance` are ignored on both sides. After the check, the video is added
to the index, so two copies delivered at once are still detected. Pairs marked "not a
duplicate" (`duplicate_exceptions`) are never reported again. Removed videos leave tombstones;
the index is compacted when they exceed `compact_ratio`.

Results go to the `duplicates` table. A new video with a match gets the status `DUPLICATE` and
waits for a decision; a unique one gets a `sort` job. A library video that is re-hashed keeps
its status and only gets the duplicate records.

Settings (key `matcher`): `thresholds` (`distance_tolerance` 31, `quality_tolerance` 50,
`match_percent_duplicate` 80, `match_percent_partial` 80, `candidate_min_hits` 8,
`sample_size` 64), `index` and `compact_ratio` 0.25. Thresholds apply to the next match; the
index type applies at the next start.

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
