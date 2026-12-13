# vp-hash-service

Design doc 5.3/5.4. One image, two roles:

- `worker`: stateless, takes jobs from `vp.hash.requested`, decodes (QSV / VideoToolbox / software), computes PDQ frame hashes with thinning and reports `vp.video.hashed`.
- `matcher`: exactly one instance, holds the FAISS binary index, searches candidates, computes vPDQ match values, reports `vp.match.completed`.

```bash
cd python/hash-service && pip install -e '.[dev]' && pytest
```

The Mac app (`macos-app/`, #281) bundles the worker with embedded Python, but without `vpdq` and `faiss-cpu` (only `pdqhash`; the reference tool and the matcher do not run on the Mac).

## Hashing (`hash_service.hashing`)

`compute_frame_hashes(path, config, hwaccel)` decodes via `ffmpeg` (QSV, VideoToolbox or software; `auto` chooses by platform), selects frames exactly like `vpdq`, hashes them with `pdqhash` and applies quality filters and thinning. If hardware decoding fails, it falls back to software with a warning. The `FrameHash` data type lives in `hash_service.types`.

Measure the deviation from `vpdq.computeHash` (requires the `hashing` extra):

```bash
python -m hash_service.reference VIDEO [VIDEO ...] --hwaccel qsv
```

Measurement report over a folder (deviation and throughput per method, Markdown and JSON; for the Quick Sync test #26, instructions in [`docs/measurements/hashing.md`](../../docs/measurements/hashing.md)):

```bash
python -m hash_service.measure VIDEOS_DIR --methods qsv,none --out report.md --json report.json
```

Tests with real FFmpeg carry the marker `native` and are skipped without `ffmpeg` or without `pip install -e '.[hashing]'` (`vpdq` needs the libav headers to build, see CI job `python-native`).

## Worker (`hash_service.worker`, issue #25)

`python -m hash_service worker` (env `VP_NATS_URL`, `VP_STORAGE_ROOT`) pulls one job per instance from `vp.hash.requested` (work queue `VP_HASH`, shared consumer `hash-worker-hash-requested`; scaling is done via multiple instances), hashes in a thread (the event loop stays free for `in_progress` and heartbeat) and sends `vp.video.hashed`. If the frame list does not fit into one message (`min(4 MiB, max_payload)`, 10 % reserve), it is split evenly into parts with `chunk {index, count}`. `hash_method` names the decoding method actually used (e.g. `pdqhash-ffmpeg/0.2.9+none` after fallback). File missing → `vp.video.rejected` (`HASH_FAILED`) and `term`; decoding error → retry, on the last attempt `HASH_FAILED`. After partial delivery all parts are sent again; the matcher merges them per `(video_id, chunk.index)` (#136).

## Runtime (`hash_service.runtime`, issue #23)

NATS basics shared by the hash worker and matcher that behave like the Rust counterpart (`vp-common`): `connect` (env `VP_NATS_URL`, `VP_NATS_USER`, `VP_NATS_PASSWORD`, `VP_NATS_CA_FILE`), `build_envelope`/`Publisher` (generated models, `Nats-Msg-Id` = event ID), `decode`, `ensure_streams` (create only, never modify), `ConsumerSpec`/`ensure_consumer`/`run_consumer` (ack/nak/`in_progress`, duplicate protection via `ProcessedStore`), `StorageRoot` (logical ↔ physical paths), `ConfigWatch` (KV `vp-config` → `hash-service`). Heartbeat, pause/resume, shutdown and CLI follow in #86.

`VP_EXIT_WITH_PARENT=1` (also `true`/`yes`/`on`; off by default, invalid values abort startup) enables monitoring of the parent process (Mac app, #277): the parent PID is checked every second, and as soon as it changes (parent process exited, process was handed over to `init`/`launchd`), the same orderly shutdown as on SIGTERM starts (log `parent process exited, shutting down`). The parent process must start the service directly or via `exec`, not through a shell that keeps running; starting with PPID 1 exits immediately. Rust counterpart: `vp_common::parent`.

**Log forwarding (`hash_service.runtime.logs`, #369):** A `logging.Handler` on the root logger masks every entry (field names with `password`/`token`/…, URL credentials, `Bearer`; rules as in `crates/common/src/telemetry/redact.rs`, shared test vector `crates/common/tests/data/redact_cases.json`) and puts it into a ring buffer (10,000 entries; on overflow the oldest is dropped and counted as `dropped`). `ServiceRuntime` sends the buffer at most once per second as `log.batch` (at most 500 entries or 256 KiB per batch) on `vp.log.batch.<service>` while NATS is connected, using its own publisher without status pipe. A send error discards the batch and produces exactly one warning per outage; logs from `nats*` and `hash_service.runtime.logs` are never forwarded. On exit a bounded final flush follows. `VP_LOG_FORWARD_LEVEL` (`off|error|warn|info|debug|trace`, default `info`) controls the minimum level independently of `VP_LOG_LEVEL` (stderr); `off` disables forwarding. Logging never blocks.

The integration tests (marker `nats`) start a real `nats-server` (`NATS_SERVER_BIN` or `PATH`; skipped without the binary, an error with `VP_REQUIRE_NATS_SERVER=1`).

## Matcher: snapshot and rebuild

- The snapshot (directory `matcher/` with `meta.json` and `.npy` files, format v2, + `idmap.json`) lives in `VP_STATE_DIR` (default `/state`) and is written every `VP_MATCHER_SNAPSHOT_INTERVAL_S` seconds (default 300, only on change) and on shutdown (atomically via a temporary directory and rename). On load, `codes.npy` is read block by block and inserted into the index so that no second full copy is created in RAM. A v1 snapshot (`matcher.snapshot`) is considered outdated and leads to a rebuild.
- Index type: `VP_MATCHER_INDEX` (default `multihash:16x16`, alternative `hash:20`, see `hash_service.index`). If the snapshot differs from the configured type, it is rebuilt. Invalid values abort startup.
- At startup the snapshot is loaded and **always** reconciled with the catalog (`vp.catalog.hashes.export`, page by page). Missing or corrupt snapshot = full rebuild. Until then the heartbeat reports `degraded`, and `vp.video.hashed` is not processed.

**Build commit (#367):** `hash_service.build_info.commit()` returns the commit for the heartbeat field `commit`: first the file `hash_service/BUILD_COMMIT` (written by the Dockerfile from the build arg `VP_GIT_COMMIT` or by `macos-app/scripts/build-python.sh`; excluded via `.gitignore`, included in the wheel via `artifacts`), otherwise `git` in the package directory (development), otherwise `unknown`.

**Heartbeat status:** priority `stopping` > `starting` > `paused` > `degraded` > `running`, identical to Rust (`crates/common/README.md`). Failed background tasks set `degraded` immediately.
