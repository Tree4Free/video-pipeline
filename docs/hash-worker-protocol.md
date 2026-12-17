# Hash Worker API, version 1

Remote hash workers compute vPDQ frame hashes for the server so that more machines can work through the hashing backlog. This document describes the protocol; the machine-readable spec is [`api/hash-worker-v1.yaml`](api/hash-worker-v1.yaml) (OpenAPI 3.1, generated from `crates/vp-hash-api`). The reference implementation is `vp-hash-worker` (`crates/vp-hash-worker`).

## Overview

```
worker                                     server
  │ POST /handshake  (token, versions)  ──▶ checks compatibility
  │ ◀── session id, hash profile, limits
  │ POST /jobs/lease (long-poll)        ──▶ weighted dispatch
  │ ◀── jobs
  │ GET  /jobs/{id}/source              ──▶ (or read a shared mount)
  │ POST /jobs/{id}/heartbeat  (every heartbeat_seconds)
  │ POST /jobs/{id}/result  |  POST /jobs/{id}/fail
  │ POST /session/close  (on shutdown)
```

- All paths are relative to `/api/hash-worker/v1`.
- Bodies are JSON (UTF-8). Unknown fields must be ignored by both sides.
- The worker always initiates the connection (pull model). It needs no inbound port and works behind NAT.
- Use HTTPS when the server is reachable outside a trusted network; the token is a bearer credential.

## Authentication

Every worker has its own token, created on the server with only an id (web UI: **Hash workers → Add a remote worker**):

```sh
vp-server worker add macmini
```

The worker supplies its name and parallel jobs when it first connects (see [Settings sync](#settings-sync)). `--name` and `--max-concurrent` set them on the server instead, `--weight` sets the dispatch weight. The token is printed once; the server stores only its SHA-256. Every request carries `Authorization: Bearer <token>`. After the handshake every request also carries the header `vp-session: <session_id>`.

`vp-server worker token <id>` replaces a token, `vp-server worker remove <id>` revokes the worker.

## Handshake and version checks

`POST /handshake`

```json
{
  "protocol_version": "1.1",
  "worker": { "name": "Mac mini", "version": "0.1.0 (3f2a9c1e5b7d)", "platform": "macos-aarch64" },
  "hasher": { "implementation": "video-hasher", "version": "0.1.0", "profiles": [] },
  "capabilities": { "max_concurrent": 4, "source_access": ["shared_path", "download"], "hwaccel": [] },
  "settings_sync": { "revision": 3, "changed": false }
}
```

The server checks in this order and answers with the first failure:

| Check | Rule | Error (HTTP) |
|---|---|---|
| Token | known and not revoked | `unauthorized` (401) |
| Protocol | same major version, minor ≥ the server's minimum | `protocol_incompatible` (426), `details.supported` = `{major, min_minor, max_minor}` |
| Worker enabled | not disabled on the server | `worker_disabled` (403) |
| Hash profile | `hasher.profiles` contains the active profile id, or is empty | `profile_mismatch` (409), `details` = the active profile and its id |
| Hasher version | same implementation and `major.minor` series as the active profile | `hasher_version_unsupported` (409), `details` = required implementation and series |

On success:

```json
{
  "session_id": "vps_…",
  "worker_id": "macmini",
  "protocol_version": "1.1",
  "server_version": "0.1.0 (…)",
  "profile": { "algorithm": "vpdq", "hasher": "video-hasher", "hasher_series": "0.1", "frame_size": 512, "sampling": { "mode": "auto" } },
  "profile_id": "1f3c…",
  "source_access": "shared_path",
  "max_concurrent": 4,
  "lease_seconds": 120,
  "heartbeat_seconds": 30,
  "settings": { "name": "Mac mini", "max_concurrent": 4, "weight": 80, "revision": 3 }
}
```

- `source_access` is the first mode of the worker's list (the server supports both).
- `max_concurrent` is the smaller of the worker's wish and the limit configured on the server; for a worker with `settings_sync` it is the server's limit.
- A new handshake replaces the worker's previous session; jobs leased in the old session go back to the queue.
- When the server restarts, sessions are gone. Any call then answers `session_expired` (410): perform the handshake again.

### Settings sync

Since 1.1 the worker's name and parallel jobs can be edited on either side. The server keeps them with a `revision` that it raises on every change.

- A worker added with its id only takes `worker.name` and `capabilities.max_concurrent` from its first handshake, whether or not it syncs.
- A worker that sends `settings_sync` follows the server: it reports the `revision` it last received and sets `changed: true` when its user changed name or parallel jobs since then. With `changed` the server takes the worker's values and raises the revision; otherwise the server's values stand.
- The handshake answer, every lease answer and every heartbeat answer carry `settings`. A syncing worker applies them when `revision` is newer than its own: it runs up to `max_concurrent` jobs from then on and stores the values as its own settings. A change on the server ends a waiting long poll right away, so a connected worker hears about it within a moment.
- The `weight` is set on the server only; workers may show it.

| Version | Changes |
|---|---|
| 1.0 | First version |
| 1.1 | `settings_sync` in the handshake, `settings` in the handshake, lease and heartbeat answers |

### Versioning rules

- **Major** changes break compatibility. Server and worker must agree on the major version.
- **Minor** changes only add optional fields or endpoints. A worker may speak a newer minor version than the server; it must cope with fields it expects being absent.
- The server accepts every minor version of its major version from `min_minor` on.

### Hash profiles

Hashes are only comparable when they were produced the same way. A profile names the algorithm, the hasher implementation and its `major.minor` series, the frame size and the sampling policy. Its id is the first 16 hex digits of the SHA-256 of its JSON. The server has exactly one active profile, refuses results with another id, and changing the active profile means re-hashing the library. Within a hasher series the output must not change; a hasher that changes its output must bump its minor version.

A worker built on a configurable hasher (like `vp-hash-worker`) sends an empty `profiles` list and hashes with the parameters from the handshake response. A worker that can only produce fixed profiles lists their ids.

## Jobs

### Lease

`POST /jobs/lease` with `{"max_jobs": 2, "wait_seconds": 25}` returns `{"jobs": [...]}` as soon as a job is available, or an empty list after `wait_seconds` (at most 30). Each job:

```json
{
  "job_id": 42,
  "video_id": 7,
  "profile_id": "1f3c…",
  "source": {
    "path": "work/7/Lena Muster - Sommerlied.mp4",
    "download_url": "/api/hash-worker/v1/jobs/42/source",
    "size_bytes": 734003200,
    "sha256": "9b1c…",
    "file_name": "Lena Muster - Sommerlied.mp4"
  },
  "duration_s": 312.4,
  "lease_expires_at": "2026-12-17T19:30:00.000Z"
}
```

### Reading the file

- `download`: `GET source.download_url` (relative to the server origin). Supports `Range`. Verify `size_bytes` and `sha256` when present.
- `shared_path`: `source.path` is relative to the server's storage root, `/`-separated. Join it below the worker's own mount point of that root and reject `..` segments. Never write to the shared mount.

### Heartbeat

`POST /jobs/{id}/heartbeat` with `{"frames_hashed": 120, "percent": 38.5}` at least every `heartbeat_seconds`. It extends the lease by `lease_seconds`. `lease_lost` (409) means the job was taken away (lease expired, job cancelled, worker disabled): stop working on it and discard the result.

### Result

`POST /jobs/{id}/result`:

```json
{
  "profile_id": "1f3c…",
  "hasher_version": "0.1.0",
  "frames": [
    { "frame_number": 0, "timestamp_s": 0.0, "quality": 100, "hash": "65de02bd…a44b" }
  ],
  "elapsed_s": 41.2
}
```

- Frames in ascending order; frame numbers strictly ascending; `hash` is 64 hex digits (256-bit PDQ); `quality` 0–100.
- The server thins consecutive near-identical frames itself; send every sampled frame.
- `invalid_result` (422) means the result was rejected (wrong profile, malformed data).
- If the job was already completed by another worker, the answer is `200` with `"accepted": false`.

### Failure

`POST /jobs/{id}/fail` with `{"retryable": true, "message": "…", "detail": "…"}`.

- `retryable: true` for problems of the worker or the network (download failed, disk full, missing tools). The job goes back to the queue after a backoff, possibly to another worker.
- `retryable: false` when the video itself cannot be hashed (no decodable video stream, ffmpeg decode error). After the last attempt the video is rejected.

### Closing

`POST /session/close` on shutdown. Running jobs go back to the queue immediately instead of waiting for their leases to expire.

## Dispatch, weights and the local worker

Every worker, including the server's built-in one (id `local`), has three settings:

| Setting | Meaning |
|---|---|
| `enabled` | Disabled workers get no jobs (`worker_disabled`). Disabling `local` makes hashing remote-only. |
| `weight` | 0–100. A new job goes to the live worker with the highest weight that has a free slot. |
| `max_concurrent` | Upper bound of parallel jobs; the handshake grants the smaller of this and the worker's wish. |

A worker counts as live while it is polling `/jobs/lease` (or polled within the last 3 seconds). Lower-weight workers leave as many ready jobs as the preferred workers can take and take the rest, so a single new video goes to the preferred machine while a backlog keeps every machine busy. A job that stays ready for `yield_seconds` (default 10) goes to any worker, so a preferred worker that stopped polling cannot hold up the queue.

Change the settings on the web UI's **Hash workers** page or with `vp-server worker set <id> --weight 80 --max-concurrent 4 --enabled true`. A syncing worker picks up name and parallel jobs while it runs.

## Errors

Every error has the body `{"error": "<code>", "message": "…", "details": {…}}`.

| Code | HTTP | Worker reaction |
|---|---|---|
| `bad_request` | 400 | Fix the request. |
| `unauthorized` | 401 | Stop; the token is wrong or revoked. |
| `worker_disabled` | 403 | Wait and retry the handshake later. |
| `not_found` | 404 | Drop the job. |
| `profile_mismatch` | 409 | Stop; the worker cannot produce the active profile. |
| `hasher_version_unsupported` | 409 | Stop; update the worker. |
| `lease_lost` | 409 | Drop the job. |
| `session_expired` | 410 | Handshake again. |
| `invalid_result` | 422 | Report a bug; the job will be retried. |
| `protocol_incompatible` | 426 | Stop; update the worker or the server. |
| `internal` | 500 | Retry with backoff. |

## Running `vp-hash-worker`

```sh
VP_WORKER_TOKEN=vpw_… vp-hash-worker --server http://nas.local:8080 \
  --shared-root /Volumes/videos --concurrency 4
```

| Option | Env | Default |
|---|---|---|
| `--server` | `VP_SERVER_URL` | required |
| `--token` / `--token-file` | `VP_WORKER_TOKEN` / `VP_WORKER_TOKEN_FILE` | required |
| `--name` | `VP_WORKER_NAME` | host name |
| `--concurrency` | `VP_WORKER_CONCURRENCY` | half the CPU cores |
| `--access download\|shared\|auto` | `VP_WORKER_ACCESS` | `auto`: shared mount if `--shared-root` is set, else download |
| `--shared-root` | `VP_SHARED_ROOT` | none |
| `--work-dir` | `VP_WORK_DIR` | `vp-hash-worker` in the system temp dir. Each download is deleted as soon as its job ends; leftovers of a crash are removed on the next start, so give every worker its own directory |
| `--sync-settings` | `VP_SYNC_SETTINGS` | off: name and parallel jobs follow the server (see [Settings sync](#settings-sync)); `--settings-revision N` and `--settings-changed` carry the sync state between runs |
| `--ffmpeg`, `--ffprobe` | `VP_FFMPEG`, `VP_FFPROBE` | from `PATH` |
| `--status-json` | | off: prints one JSON status object per line on stdout (job progress at most once per second) |

Exit codes: `0` stopped normally, `2` configuration error, `3` refused by the server (token, versions).
