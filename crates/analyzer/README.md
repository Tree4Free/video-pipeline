# vp-analyzer

Design doc section 5 (Rust part): recursive inbox watcher, ingest into `work/<id>/`, `ffprobe`, SHA-256, rejects, and after `vp.match.completed` the *new / duplicate* decision including quality comparison (5.7) and moving the file. Runs as exactly one instance on the NAS.

## Ingest flow (`ingest`, #20)

Sources: stable files from the inbox watcher (origin `manual`) and `vp.file.available` (e.g. download service).
Per file, strictly one after another:

1. assign a new video ID (ULID), create the marker `work/<id>/ingest.json`,
2. atomic `rename` to `work/<id>/original.<ext>` (extension lowercased) – never copy+delete; if the source is on a different file system, that is an error and the heartbeat becomes `degraded`,
3. extension check: unknown → `rejected/<id>/`, `vp.video.rejected` (`UNSUPPORTED_EXTENSION`), **no** `video.ingested`,
4. streaming SHA-256 → `vp.video.ingested`,
5. `ffprobe` → `vp.video.probed` and `vp.hash.requested`, or reject (`TOO_SHORT`, `NO_VIDEO_STREAM`, `PROBE_FAILED`) with a move to `rejected/<id>/`. If `ffprobe` cannot be started (defer), the file stays in `work/`, the heartbeat is `degraded`, and the probe is retried after 30 s, 2 min, then every 10 min.

`correlation_id` is the video ID, `causation_id` chains `file.available → ingested → probed → hash.requested` (or `→ rejected`). All paths in events are logical.

### Marker and restart

`ingest.json` holds the stage (`created → moved → ingested → probed → done`, or `rejecting → rejected`) and the **prebuilt envelope** of the next event (`pending`). Order: store envelope → send → advance stage. On startup, `resume_all` resumes all unfinished ingests (before watcher and consumer) and resends `pending` with **the same event ID** (JetStream dedupe; the catalog deduplicates by event ID). A repeated `file.available` with a known event ID does not create a second video. Files are never deleted; on rejects the marker stays in `work/<id>/`.

### Inbox: NFD names, retry, diagnostics (#362)

- macOS delivers file names over SMB decomposed (NFD). The ingest normalizes the logical path
  (`source_path`, `original_name`, `inbox_relpath`) to NFC, but remembers the on-disk path
  in `source_fs_relpath` and uses it for the `rename`. The file is not renamed.
- The inbox loop (`inbox::run_inbox_loop`) retries failed ingests with
  `DEFER_BACKOFF` (30 s, 120 s, 600 s, then 600 s) instead of leaving the file untouched until
  the next restart. Waiting files are listed in the heartbeat (`degraded`).
- Logs: full-scan summary (`inbox full scan`, `info` on changes, otherwise `debug`),
  ignored files with reason (`debug`), unreadable folders (`warn`), watcher failure
  (`error` and `degraded`).

### Large inbox batches (#412)

The ingest deliberately runs serially (SHA-256 and `rename` are I/O-bound); throttling comes from the
bounded intake (channel with backpressure on the watcher), at most one retry per
loop iteration, and backoff with jitter (±20 %).

- Per failed attempt one line `inbox ingest failed, will retry` with `kind` and `error`
  (cause chain); at most 5 per 60 s window (plus the first per new `kind`), after that only counters.
- Per window one summary `inbox ingest failures in the last window`
  (`failed`, `suppressed`, `top_kind`, `top_cause`, `example`) and, while work is pending,
  `inbox progress` (`done`, `rejected`, `deferred`, `pending_retry`, `failed_permanent`).
- NATS outage (`kind = nats`): the inbox pauses (`inbox paused: NATS publish failing`), takes
  no new files and makes no attempts; after the wait time exactly one probe attempt.
- `degraded`: `inbox_retry` names the last cause; permanent errors (invalid name/path,
  message too large) are not retried and are listed under `inbox_failed`.
- If the watcher reports a file again whose marker is still in `Created`, that marker
  is reused (no second marker).

### Permission errors in the inbox (#418)

`EPERM`/`EACCES` on `rename`/`create_dir_all` (typically: an inbox subfolder created by the Mac via SMB in which
the service's group may not move anything; OpenZFS reports this as `EPERM`) are a separate error class
(`IngestError::Permission`, `kind = permission`) with diagnostics in `ingest::perm`.

- Per operation/folder/errno exactly one line `inbox ingest blocked by file permissions` (reminder after 1 h at the earliest) with
  `op`, `from`, `to`, `errno`, `file_*`, `parent`, `parent_uid/gid/mode/acl`, `target_parent_mode`, `process_uid/gid/groups`, `hint`,
  `retry_in_s`; no `will retry` lines.
- `degraded` reason `inbox_permission` (number of files/folders, example with owner, mode and hint); `inbox_retry`
  counts only the remaining entries. After success the reason disappears (`inbox permission problem resolved`).
- Retry with `permission_backoff` (production 60 s, 300 s, 600 s, ±20 % jitter) **without an attempt limit**: the interval is capped,
  not the count, so that a permission fix takes effect without a restart. When one file goes through, the remaining files
  of the same folder are moved to the front.
- Remedy: `deploy/truenas/README.md`, section "Inbox permissions (SMB)".

### Protected inbox folders

The cleanup removes inbox subfolders that have been empty for `cleanup_empty_dirs_after_s`. Folders matching a protected pattern are never removed, and neither are their parents. Patterns are globs relative to the inbox with `/` as separator, case-sensitive, compared in NFC:

| Pattern | Protects |
|---|---|
| `Downloads` | only `Downloads` |
| `Downloads/*` | every direct subfolder of `Downloads` (and so `Downloads` itself) |
| `Downloads/**` | every folder below `Downloads` at any depth |
| `*/incoming` | `incoming` in every top-level folder |

Sources, combined: `analyzer.inbox.protected_dirs` (web UI settings, applied live) and the environment variable `VP_INBOX_PROTECTED_DIRS` (comma or newline separated; commas inside `{a,b}` stay part of the pattern, `\,` is a literal comma; TrueNAS custom app: `inbox-protected-dirs` in `x-settings`). Invalid patterns are logged and skipped.

### Single instance

On startup, `work/.analyzer.lock` is locked exclusively via `flock`; if it is taken, the analyzer aborts with an error message. Local file system only (NAS), not SMB/NFS.

### Configuration

`inbox.extensions` and `probe.min_duration_s` take effect immediately for new files, `inbox.protected_dirs` at the next cleanup; `inbox.stability_period_s`, `full_scan_interval_s` and `cleanup_empty_dirs_after_s` only after a restart.
