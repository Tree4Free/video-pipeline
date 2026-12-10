# Operations manual

Installation, initial backlog, updates, backup and troubleshooting of the video pipeline. The authoritative source is the
[design doc](design-doc.md) (sections 3.2, 3.3, 6.7, 11, 11.1, 13). This manual refers to the
guides in `deploy/` and does not repeat them.

> **Verification status:** None of the steps on real hardware (TrueNAS, Mac Mini) have **been
> tried yet**. The Compose file, scripts and plists are only validated locally (see the verification notes
> in the individual guides). Steps that need real hardware are marked
> **[user step]**; please record deviations and results in the respective individual guide.
> Places whose UI is still missing carry the note **UI to follow** with an issue reference; they
> name the API that already exists. Where a UI exists, the UI workflow is described there; the
> API calls remain as an alternative for scripts.

## 1. Overview

| Where | Services | Task |
|---|---|---|
| NAS (TrueNAS Scale, Intel N95, 8 GB) | NATS, catalog (with web UI), analyzer, hash worker, matcher, sorter, optional `encoder-qsv` | Broker, database, ingest, hashing, duplicates, sorting |
| Mac Mini (Apple M6) | Mac app: encoder and hash worker (child processes) | AV1/H.265 encoding; additional hashing during the initial backlog |

Data flow: files land in `inbox/`. The analyzer takes them over into `work/<id>/`, checks them (probe) and
has them hashed. The matcher searches for duplicates; unique videos go into the encoding queue as a job. The Mac
encodes locally and puts the result into `staging/<id>/`. The sorter files it into `library/` and
moves the original to `trash/`. The catalog stores all events in `catalog.db` and shows the state in
the web UI. All files live on **one** ZFS dataset (`videos`, `/data`), so that every move is an
atomic `rename` (design doc 3.2). The pipeline never deletes files; "deleting" means `trash/`.

`<pool>`, the NAS LAN IP and the share name are placeholders; real values are never in the repository.

## 2. NAS installation (TrueNAS Scale)

Short route: paste [`deploy/truenas/custom-app.yml`](../deploy/truenas/custom-app.yml) as a Custom App (quick start in [`deploy/truenas/README.md`](../deploy/truenas/README.md); only adjust the `x-settings` block at the top of the file). Detailed commands for the classic variant: [`deploy/truenas/README.md`](../deploy/truenas/README.md). Order:

1. **[user step] Prerequisites:** TrueNAS Scale 24.10 or newer, iGPU enabled (`ls /dev/dri` shows
   `renderD128`), shell access. Create datasets `<pool>/videos` (one dataset, `recordsize` 1M) and `<pool>/apps/vp`
   (`16K`, preferably SSD), **no** child datasets in `videos` (section 2 of the individual guide).
2. **Permissions and SMB:** user `apps` (568:568), SMB user for the Mac in group `apps`, share on
   `videos` (sections 3 and 4 of the individual guide). The folder structure from design doc 3.2 is created by the
   `storage-init` container with [`init-storage.sh`](../deploy/truenas/init-storage.sh).
3. **Secrets:** create `vp.env` from [`vp.env.example`](../deploy/truenas/vp.env.example): per NATS user
   a bcrypt hash (server) and a plain-text password (client), TLS certificates to `apps/vp/tls/`, catalog
   password with `vp-catalog hash-password` ([`deploy/nats/README.md`](../deploy/nats/README.md), sections
   "Credentials" and "TLS"). `vp.env` is excluded from Git and stays on the NAS.
4. **Custom App:** copy the NATS configuration and the web UI build to the dataset, install `compose.yml` as a Custom App
   (section 7 of the individual guide).
5. **Network access** (design doc 9 "Access", 11.1 "Network"):
   - NATS (4222) and the web UI (`VP_UI_PORT`) are bound only to the NAS LAN IP (`VP_LAN_IP` in `vp.env`,
     never `0.0.0.0`) and reachable only on the local network. **No** port forwarding in the router.
   - Access from outside exclusively via a network-level VPN, e.g. the router's VPN or WireGuard
     on TrueNAS. The application needs nothing of its own for this and is never exposed directly to the internet.
     Setting up a VPN is not part of this manual.
   - NATS runs with user and password and, where possible, with TLS (`nats-tls.conf`;
     [`deploy/nats/README.md`](../deploy/nats/README.md), section "TLS"). The Mac Mini connects to NATS on the LAN
     or via the VPN.
   - **[user step] Verify:** From outside the LAN without VPN, `http://<public IP>:<VP_UI_PORT>`
     and `<public IP>:4222` are not reachable; with VPN, the web UI is reachable at `http://<VP_LAN_IP>:<VP_UI_PORT>`.
6. **Verify:**
   - `docker compose ps`: all services running, `storage-init` exited with 0.
   - `curl -s http://127.0.0.1:8222/healthz` on the NAS returns `{"status":"ok"}`.
   - Web UI reachable at `http://<VP_LAN_IP>:<VP_UI_PORT>`, log in with `VP_CATALOG_USER`.
   - The NAS services appear with a heartbeat (`GET /api/v1/services`, live via the [live stream](api/websocket.md)).
   - Quick Sync: `docker exec <hash-worker-container> vainfo` reports HEVC profiles with `VAEntrypointVLD`.
     Throughput and deviation from `vpdq` are measured by `python -m hash_service.measure`, instructions in
     [`measurements/hashing.md`](measurements/hashing.md).
     If it is missing, the hash worker decodes in software (see section 8).

## 3. Mac Mini installation

In detail: [`deploy/macos/README.md`](../deploy/macos/README.md). Short version, everything is a **[user step]**:

1. Copy the app from the CI artifact `VideoPipeline-macos-arm64` (workflow `macos-app`) to `/Applications`; Gatekeeper
   (ad hoc signed): right-click → Open, or `xattr -dr com.apple.quarantine /Applications/VideoPipeline.app`.
2. Mount the SMB share yourself via autofs, `signing_required=no` in `/etc/nsmb.conf` if the NAS allows it
   (design doc 3.3); enter the mount point as **Storage root**. The app only checks reachability.
3. Copy the NAS CA certificate to the Mac; in the app settings enter the NATS URL, CA file, user and passwords
   (`encoder`, `hash-worker`; keychain), run **Check NATS** and **Check storage**, save.
4. Sleep and restart: `sudo pmset -a autorestart 1 womp 1`; for unattended operation, automatic login
   (not with FileVault) and **Open at login** (the app needs a logged-in session).
5. Turn on the encoder switch (and the hash worker if needed). **Verify:** `encoder@<host>` appears with a heartbeat in the
   service list (capabilities and profiles, see heartbeat). No heartbeat: check NATS reachability, certificate and password
   (section 8). Test the mount: `ls "<Storage root>"` must show `inbox`, `work`, `library` etc.

Existing launchd installation: for migration see
[`deploy/macos/README.md`](../deploy/macos/README.md#migration-from-launchd). Fallback until #286:
[`deploy/macos/legacy/README.md`](../deploy/macos/legacy/README.md) (deprecated).

**Not verified:** The entire Mac part (app, autofs, sleep, services on real hardware) is still unverified,
see [#286](https://github.com/Tree4Free/video-pipeline/issues/286).

## 4. Initial backlog

Background and calculation: design doc 6.7 (2,500 h of material for 10,000 videos) and 13. The duration depends solely
on the Mac's overall speed (1× real time ≈ 104 days, 4× ≈ 26 days, 8× ≈ 13 days).

### 4.1 Artist list pre-run

Before the initial backlog, build the artist list so that the sorter does not send everything to `_Unsortiert`
(design doc 7.2/7.3):

1. Put the initial backlog files into `inbox/` (subfolders are allowed) and halt processing for as long
   as the pre-run takes: pause the services (section 4.5).
2. Trigger the pre-run: in the UI on the **Künstler** (artists) page or via `POST /api/v1/artists/prerun`. The sorter only reads
   the file names in the inbox (recursively, nothing is moved), collects artists from names with separators and
   predicts how many files would land in `_Unsortiert` after the import; the result is returned by
   `GET /api/v1/artists/prerun`. The inbox is read as a snapshot: anything added during the scan
   is missing from the result.

   Without a running pipeline, the same analysis can be checked on the command line, also with a list of real
   file names (one line per file, optionally prefixed with a folder) and a known artist list (design doc 15):

   ```bash
   vp-sorter prerun --dir /data/inbox
   vp-sorter prerun --names dateinamen.txt --artists kuenstler.json --json
   ```

   `--artists` takes `.txt` (one name per line) or `.json` (names or `{"name": …, "aliases": […]}`), `--config`
   a sorter configuration as JSON, `--json` outputs the payload of `vp.artist.prerun_completed`.
3. Review candidates, maintain and merge aliases (page **Künstler**; via API
   `POST /artists/{artist_id}/merge`, `POST /artists/{artist_id}/aliases`), then apply the reviewed list
   (`POST /artists/import`): the sorter creates new artists (`vp.artist.added`, `source: import`), the catalog
   adds aliases to existing artists (`vp.artist.alias_added`).
4. Test naming rules: `POST /api/v1/settings/sorter/test` shows how a file name would be split.

Paths, roles and responses are in [`api/openapi.yaml`](api/openapi.yaml) and
[`api/README.md`](api/README.md).

### 4.2 Additional hash worker on the Mac

Hashing on the weak NAS can become a bottleneck. For this, an additional hash worker runs on the Mac
as a child process of the Mac app (design doc 11.2/13, [`deploy/macos/README.md`](../deploy/macos/README.md) section 6):

- It is another consumer of the `VP_HASH` work queue; JetStream distributes the jobs.
- Start and stop it (after the initial backlog) with the hash worker switch in the menu bar app.
- It needs the NATS user `hash-worker` and access to `storage_root` via SMB.
- The Mac shares its CPU with the encoder: while the hash worker runs, encoding speed drops.
  So only run it while many videos are waiting for their hash.

### 4.3 Choosing the speed preset

The speed preset of the AV1 profiles (`speed`, `parallel_jobs`) determines duration and file size
(design doc 6.3/6.7, configuration schema [`schemas/config/encoder.schema.json`](../schemas/config/encoder.schema.json)).
The basis for the decision is the measurement log [`measurements/encoder.md`](measurements/encoder.md) (benchmark
`vp-encoder bench`, instructions [`tools/bench-encoder/README.md`](../tools/bench-encoder/README.md)). **The
measurement is pending** (**[user step]**, issue #167); until then the schema default applies.
It is possible to encode the initial backlog with a faster preset and switch to the slower one
afterwards. The change is made on the **Einstellungen** (settings) page (via API `PUT /api/v1/settings/{key}`,
version history see section 6.4).

### 4.4 Monitoring under full load

The NAS memory (8 GB) is the scarcest resource (design doc 11.1/13). Monitor during the first days:

- **RAM and containers:** `docker stats` on the NAS; limits per design doc 11.1 (matcher 1.5 GB, hash worker
  512 MB, Rust services 128–256 MB, NATS 256 MB). If containers are killed due to lack of memory (`docker
  inspect` shows `OOMKilled`), limit the ARC
  ([`deploy/truenas/README.md`](../deploy/truenas/README.md) section 11).
- **Disk space:** fill level of `videos` (`work/` and `staging/` grow if the sorter falls behind;
  `trash/` grows with every finished video until it is emptied) and of `apps/vp` (NATS streams, `catalog.db`).
- **Services:** status `degraded` in the heartbeat (e.g. share not reachable on the Mac, section 8) and
  queues: `nats --user admin stream ls` shows the size of `VP_HASH` and `VP_ENCODE`
  ([`deploy/nats/README.md`](../deploy/nats/README.md)).
- **Extrapolate duration:** after one or two days, read off the finished video minutes per day and compare them with the
  table in design doc 6.7.

### 4.5 Pausing and resuming

Halt services individually: **Services** page, **Pausieren** (pause) or **Fortsetzen** (resume) button per instance;
paused instances carry the marker `paused`. Via API: `POST /api/v1/services/{instance}/pause` and
`…/resume` (command `vp.service.pause`/`resume`). The pipeline is meant to survive restarts,
updates and sleep of the Mac without data loss (design doc 13); an unfinished job
stays in the queue. This has not yet been tested on real hardware (M7, failure tests).

## 5. Day-to-day operation

- **Filling the inbox:** put files into `inbox/` (via SMB or locally on the NAS). The watcher only runs on the
  NAS (design doc 5.1).
- **Duplicates:** matches appear on the **Duplikate** (duplicates) page; open a case, view the comparison and choose an action under
  **Entscheidung** (decision) (via API `POST /api/v1/duplicates/{duplicate_id}/resolve`). Nothing is deleted automatically. A
  discarded duplicate or a replaced existing file goes to `trash/`.
- **Rejects:** rejected files are under `rejected/<id>/`; on the **Rejects** page retry them
  (**Erneut versuchen** (retry), API `POST /rejects/{reject_id}/retry`) or move them to the trash (API `…/trash`).
- **Unsorted:** files without a unique artist are in `library/_Unsortiert/`. Assign them on the
  **Unsortiert** (unsorted) page (**Zuordnen** (assign), confirm suggestions per artist; API `POST /unsorted/{video_id}/assign` or
  `POST /unsorted/suggestions/confirm`).
- **Rejecting without artist:** With `sorter.unorganized_fallback: false` (**Einstellungen** → Sorter), videos without a recognized artist do not land in `_Unsortiert` but become a reject `SORT_NO_RULE` in `rejected/<id>/`; the original stays in `work/<id>/`. **Erneut versuchen** (`vp.job.retry`, stage `sort`) moves the file back to `staging/<id>/` and sorts it again with the current configuration and artist list, e.g. after the artist has been created; if still no rule matches, a new reject is created and the old one counts as `RETRIED`. The old marker is kept as `staging/<id>/sort.<command_id>.rejected.json`. Markers from before #212 cannot be retried (only a log entry). **In den Papierkorb** (move to trash) takes the original from `work/<id>/` along as a separate entry (kind `original`); both entries can be restored individually. If the original has disappeared in the meantime, the reject entry remains and the sorter only logs a warning.
- **Trash:** originals and discarded files are in `trash/<id>/`. Restore them on the
  **Papierkorb** (trash) page (**Wiederherstellen** (restore), API `POST /trash/{trash_id}/restore`). **Permanent deletion happens only
  there or via `POST /trash/{trash_id}/purge` and `POST /trash/purge`** (command `vp.trash.purge`, design doc 7.4). Automatic emptying is off by default.
- **Event log:** **Event-Log** page (API `GET /api/v1/events`); event log, dashboard and services update live via the [live stream](api/websocket.md).
- Change the **configuration** only via the settings (section 6.4), not inside the containers.

## 6. Updates

### 6.1 Images (NAS)

Tags and order according to [`deploy/README.md`](../deploy/README.md) and section 10 of the
[TrueNAS guide](../deploy/truenas/README.md):

1. Set `VP_VERSION` in `vp.env` to the new tag (`latest`, `main`, `sha-<commit>` or a release version).
2. First NATS and the catalog (the catalog aligns the streams with the reference), then analyzer, sorter,
   matcher, finally hash worker/encoder: `docker compose pull && docker compose up -d`.
3. Then check the web UI and the heartbeats of all services (section 2, item 5). Services accept at least the
   current and the previous schema version (design doc 11.1).

**Upgrading from v0.6 to v0.7** (storage before encoding, optional encoding): do not simply swap the images, but follow the guide [`deploy/upgrade-v0.7/README.md`](../deploy/upgrade-v0.7/README.md) (drain the pipeline, NATS permissions, Mac app, `vp-catalog rebuild`).

### 6.2 Updating the Mac app

Download the new CI artifact `VideoPipeline-macos-arm64`, quit the app, copy the new `VideoPipeline.app` to
`/Applications` and start it ([`deploy/macos/README.md`](../deploy/macos/README.md) section 8); the
settings are preserved. Before the update, pause the encoder (section 4.5) and wait for running
jobs to finish or cancel them (`POST /videos/{video_id}/jobs/cancel`).

### 6.3 After TrueNAS updates

TrueNAS updates can change the kernel and GPU drivers (design doc 11.1, 13):

1. `ls -l /dev/dri` and `stat -c %g /dev/dri/renderD128`: device and GID unchanged? Otherwise adjust
   `VP_RENDER_GID`.
2. **Repeat `vainfo` in the hash worker container** (HEVC with `VAEntrypointVLD`).
3. If it fails, the hash worker decodes in software; the Mac worker (4.2) compensates for this.

### 6.4 Configuration changes

The configuration lives in the KV bucket `vp-config` and is written only by the catalog. Changes are made on the
**Einstellungen** page (API `PUT /api/v1/settings/{key}`); the **Verlauf** (history) (API `GET …/history`) lets you bring back an
earlier state with **Wiederherstellen** (restore) (API `POST …/history/{revision}/restore`). The services pick up new values via the event
`vp.config.changed`. The schemas are under [`schemas/config/`](../schemas/config).

### 6.5 Changing the matcher index type

The matcher keeps the frame hashes in a FAISS index. The type is set in `VP_MATCHER_INDEX`
(default `multihash:16x16`; alternatives `hash:20` or e.g. `multihash:8x24`). This is a deployment
decision, not a runtime setting; background and measurements are in design doc 5.4 and
[`docs/measurements/index.md`](measurements/index.md).

1. In `compose.yml`, uncomment the `VP_MATCHER_INDEX` line for the matcher and set it in `vp.env`.
2. Restart the matcher. If the stored snapshot does not match the type (or is in the old format v1), it
   is discarded and the index is **fully rebuilt from `catalog.db`**; until then the matcher reports
   `degraded` and processes no videos. The snapshot in the `matcher/` directory under `/state` is
   rewritten afterwards. An invalid value for `VP_MATCHER_INDEX` aborts startup.

## 7. Backup and restore

Complete guide with the restore test log: [`backup.md`](backup.md). Short version:

| What | How | Where |
|---|---|---|
| `catalog.db` | daily SQLite online backup run in the catalog (`catalog-<ts>.db`, checked with `integrity_check`) | `apps/vp/catalog/backups` |
| KV bucket `vp-config` | JSON export in the same run (`vp-config-<ts>.json`) | the same directory |
| NATS data directory | ZFS snapshot of `apps/vp` (crash-consistent) | TrueNAS |
| Media (`videos`) | ZFS snapshot, replication as desired | TrueNAS |
| Matcher snapshot (`apps/vp/matcher`) | not backed up separately; can be rebuilt from `vpdq_frames` (#143) | – |
| `vp.env`, TLS keys | by hand, separately and encrypted, never in the repository | outside the repository |

- **Rotation:** for each kind, the `VP_CATALOG_BACKUP_KEEP` (default 7) newest files are kept; the interval is
  `VP_CATALOG_BACKUP_INTERVAL_H` (default 24 h), the first run follows 5 minutes after startup. Errors are
  logged as `ERROR`, the service keeps running. Without `VP_CATALOG_BACKUP_DIR` the backup is off; the TrueNAS
  Compose file sets it.
- **One-off before an update:** `docker compose exec catalog vp-catalog backup --out /var/lib/vp/backups`.
- **Set up ZFS snapshots (recommendation):** `apps/vp` hourly (48 hours, plus daily for 14 days), `videos`
  daily (14 days, plus weekly for 8 weeks); **[user step]** under *Data Protection → Periodic Snapshot
  Tasks*. To protect against pool loss, additionally replicate to a second system (not part of the pipeline).
- **Restore:** before every restore, `docker compose stop catalog`.
  (a) copy `catalog.db` back from a backup (set the old file and `-wal`/`-shm` aside, owner
  568:568), (b) restore `vp-config` from the JSON with `nats kv put`, (c) if needed, rebuild the domain tables from the event log with
  `docker compose run --rm --no-deps catalog rebuild --sorter-config <sorter.json>`.
  The exact commands are in [`backup.md`](backup.md) section 3. Without any backup: (d) `vp-catalog replay` from the NATS stream, ibid.
- **Limit:** Without any database backup, the version history of the settings (`config_revisions`) is lost, and `replay` can only recover what `VP_EVENTS` still holds ([`backup.md`](backup.md) section 3 (d)). So check the backups regularly.
- **Verified:** backup and rebuild locally (test `cargo test -p vp-catalog --test backup`, log in
  [`backup.md`](backup.md) section 4). **Not verified:** `vp-config` export against real NATS and the
  entire procedure on the NAS (ZFS snapshots, Compose variables); these steps are **[user step]**.
- **Restore drill on the NAS:** once after installation, restore a backup into a test directory
  and compare the row counts of `events` and `videos` with the running database
  (**[user step]**).

## 8. Troubleshooting

| Symptom | Cause | Solution |
|---|---|---|
| Encoder `degraded`, accepts no jobs | SMB share not reachable on the Mac (sleep, network, login) | Check the mount (`ls "$VP_STORAGE_ROOT"`), reload autofs (`sudo automount -cv`); the encoder resumes on its own ([`deploy/macos/README.md`](../deploy/macos/README.md) section 3) |
| Encoder missing from the service list | NATS not reachable, wrong password or CA, service not started | In the app, "Check NATS" and "Show Logs…" (file `~/Library/Logs/VideoPipeline/encoder.log`); check NATS URL, user, password and CA file in the settings |
| Encoder without profiles | `ffmpeg` or `SvtAv1EncApp` not found | Check tool paths (`--ffmpeg`, `--svtav1`); `build-svtav1-essential.sh`; for xav see [`encoder/xav.md`](encoder/xav.md) |
| Hash worker slow, `vainfo` without profiles | `/dev/dri` missing, wrong `VP_RENDER_GID`, driver after update | Section 6.3; fallback is software decoding |
| Startup fails on `/dev/dri/renderD128` | iGPU disabled in BIOS | Enable the iGPU or remove the device entry for `hash-worker` ([`deploy/truenas/README.md`](../deploy/truenas/README.md) section 13) |
| Matcher does not start (lock `matcher.lock`) | A second matcher instance holds the lock in `/state` | Run exactly **one** matcher instance (design doc 5.4); stop the other one. Do not delete `matcher.lock` while a process is running |
| Log level cannot be changed | Rust services read `RUST_LOG`, the Python services (`hash-worker`, `matcher`) `VP_LOG_LEVEL` | Set the matching variable in the env file and restart the service |
| Hash service `degraded` with "Hintergrund-Task … ausgefallen" (background task … failed) | Heartbeat or pause task of the runtime ended with an exception (log `background task failed`) | Check the log, restart the service |
| Videos stuck in a state | Job lost or service crashed during the job | Trigger again: **Videos** page → open the video → **Erneut versuchen** (retry) (API `POST /api/v1/videos/{video_id}/jobs/retry`, command `vp.job.retry`). Cancel: open the video → **Abbrechen** (cancel) (API `POST /api/v1/videos/{video_id}/jobs/cancel`, command `vp.job.cancel`) |
| Catalog `degraded`, progress in the UI stalls | The projection is stuck on an event (persistent database or projection error; after 3 failed attempts over at least 60 s), the reason is in the heartbeat (`status_detail`) | Check the catalog log (`projection failed`), check space and permissions of `catalog.db`; for a broken event, `vp-catalog rebuild` (catalog stopped), see [`backup.md`](backup.md) section 3. After recovery the catalog reports `running` again |
| Live view has gaps, error `replay_truncated` | Catch-up after a connection drop covers more than 1000 events | The UI reloads via REST (`GET /api/v1/events`), see [live stream](api/websocket.md) |
| Database missing, damaged or inconsistent with the files | File system error, wrong restore | First restore the latest backup, then `rebuild` if needed (catalog stopped, from the event log); commands in [`backup.md`](backup.md) section 3 |
| `storage-init` aborts ("anderen Dateisystem", different file system) | Child datasets in `videos` | Use one dataset |
| `permission denied` under `/data`, Mac files not readable | UID/GID, mode or SMB group wrong | `apps:apps`, mode `2775`, SMB user in group `apps` |
| Disk full (`videos`) | `trash/`, `work/` or `staging/` growing | Empty `trash/` via the UI (permanently only there). If `staging/` grows, the sorter is not running: check the sorter log. Never delete by hand in `work/` or `staging/` |
| Disk full (`apps/vp`) | NATS streams or `catalog.db` growing | Check stream sizes (`nats stream ls`), free up space or extend the dataset |
| Container killed (`OOMKilled`) | NAS RAM scarce | Section 4.4, limit the ARC |
| NATS does not start, `variable is not set` | Password variable missing or `$` in the hash quoted incorrectly | Compare `vp.env` with `vp.env.example`; [`deploy/nats/README.md`](../deploy/nats/README.md) section "Credentials" |
| Port not reachable | `VP_LAN_IP` wrong | Must be the NAS IP; ports are never bound to `0.0.0.0` |
| UI login locked (429) | More than 5 failed attempts in 60 s | Wait 60 s (`Retry-After`) |
| Names with umlauts filed incorrectly | NFD/NFC between macOS and Linux | The sorter normalizes to NFC (design doc 3.3); do not rename original names on the Mac |

## 9. Verification of this manual

Verified locally: all relative links and heading anchors in `docs/**/*.md` and `deploy/**/README.md`
(`python tools/check_docs.py`). Commands and procedures on real hardware are **not** verified; the
individual guides collect the results of the first real run. The following count as **[user step]**: installation
of NAS and Mac (sections 2 and 3), measurement of the speed preset (4.3), ZFS snapshots and restore drill (7), VPN check of network access (2, item 5).
