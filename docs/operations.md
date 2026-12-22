# Operations

How to run, configure, back up and troubleshoot `vp-server` v2. Installation on TrueNAS:
[`deploy/truenas/README.md`](../deploy/truenas/README.md). Design: [`design-doc.md`](design-doc.md).

## 1. Overview

One process, `vp-server`, does everything: inbox scan, probing, hashing (built-in worker plus
remote workers), duplicate detection, filing into the library, the web UI and the Hash Worker
API. State lives in one SQLite database (`catalog.db`); all video files live below one storage
root.

| Port / path | What |
|---|---|
| `:8080/` | Web UI |
| `:8080/api/hash-worker/v1/` | Hash Worker API (token per worker) |
| `:8080/health` | Health check (`{"status":"ok","version":…}`) |

## 2. Configuration

Settings that the server needs before it starts come from a TOML file (`--config`, or
`VP_CONFIG`) and environment variables, which win over the file. Everything else (inbox rules,
naming, hashing, duplicate thresholds, workers) is changed at runtime in the web UI and stored
in the database.

| TOML key | Environment | Default | Meaning |
|---|---|---|---|
| `storage_root` | `VP_STORAGE_ROOT` | `/data` | Root of the video folders |
| `data_dir` | `VP_DATA_DIR` | `/config` | Folder of `catalog.db` |
| `listen` | `VP_LISTEN` | `0.0.0.0:8080` | Address of the web UI and the API |
| `extensions_dir` | `VP_EXTENSIONS_DIR` | `extensions` in `data_dir` | Folder of the [extensions](extensions.md) |
| `extension_editor` | `VP_EXTENSION_EDITOR` | `true` | Extensions can be created, edited and deleted in the web UI |
| `tools.ffmpeg` | `VP_FFMPEG` | `ffmpeg` | ffmpeg binary |
| `tools.ffprobe` | `VP_FFPROBE` | `ffprobe` | ffprobe binary |
| | `VP_INBOX_PROTECTED_DIRS` | | Comma-separated inbox folders that the empty-folder cleanup keeps |
| | `RUST_LOG` | `info` | Log filter, e.g. `info,vp_matcher=debug` |

Folders below the storage root (created on start):

| Folder | Contents |
|---|---|
| `inbox/` | Drop new videos here (subfolders are fine) |
| `work/<id>/` | Videos being processed |
| `staging/<id>/` | Remux output before it is filed |
| `library/` | The library: `<group>/<Artist>/<Artist> - <Title>.mp4`, `_Unsortiert/`, `_Ohne Künstler/` |
| `duplicates/<id>/` | New videos that wait for a duplicate decision |
| `rejected/<id>/` | Files the pipeline could not process |
| `trash/<id>/` | Discarded, replaced and remuxed-away files; deleted only by **Purge** in the UI, which also removes those videos from the catalog |

All of them must be on one file system (one ZFS dataset): files are only ever moved with an
atomic `rename`.

## 3. Permissions

The container runs as UID/GID 568:568 (`apps` on TrueNAS). Rules:

- **Write permission on the folders counts.** Moving a file needs write and search permission
  on the source and the target folder, not on the file. A folder created over SMB with mode
  `0755` by another user blocks the server even when the file inside is readable.
- **Group `apps` with write permission, inherited.** Files and folders created over SMB (for
  example by the Mac in `inbox/`) must belong to group `apps` and be group-writable: setgid
  folders (`2775`) plus SMB create masks on a POSIX ACL dataset, or an inherited NFSv4 ACL.
- **No sticky bit** on the video folders: with it, only the owner may move a file.
- **Never `chmod -R 777`.** The group is enough.

### NFSv4 ACL (TrueNAS "SMB" preset)

*Datasets → videos → Permissions → Edit*: owner `apps`, group `apps`, entries with the
*Inherit* flags: `owner@` Full Control, `group@` Modify, group `apps` Modify, `everyone@`
removed or Read. Apply recursively.

### POSIX ACL ("Generic" preset)

```sh
chown -R apps:apps /mnt/<pool>/videos
find /mnt/<pool>/videos -type d -exec chmod 2775 {} +
find /mnt/<pool>/videos -type f -exec chmod 0664 {} +
setfacl -R -m g:apps:rwX /mnt/<pool>/videos
setfacl -R -d -m g:apps:rwx /mnt/<pool>/videos
```

### SMB share for the Mac

Share the videos dataset, add a dedicated SMB user (for example `vpmac`) with the auxiliary
group `apps`. On a POSIX dataset set the share's auxiliary parameters
`create mask = 0664`, `directory mask = 2775`, `force group = apps`. The Mac then drops files
into `inbox/`, and the Mac app's worker can read the library through the share
(**Shared folder** in its settings).

### Check

```sh
# As the container user: can it create and move in every folder?
docker exec <container> sh -c 'for d in /data/*/; do t="$d.vp-perm-test"; touch "$t" && mv "$t" "$t.2" && mv "$t.2" /data/trash/ && echo "ok $d"; done'
```

The test files end up in `trash/` (the pipeline itself never deletes); remove them by hand.
A `Permission denied` in the log names the folder that needs fixing.

## 4. Command line

All commands use the same configuration as the server.

| Command | What it does |
|---|---|
| `vp-server` / `vp-server serve` | Runs the server |
| `vp-server check` | Checks configuration, storage root and database, then exits |
| `vp-server worker list` | Lists the hash workers |
| `vp-server worker add <id> [--name N] [--weight W] [--max-concurrent C]` | Adds a remote worker and prints its token once; without `--name` and `--max-concurrent` the worker supplies both when it first connects |
| `vp-server worker set <id> [--enabled true/false] [--weight W] [--max-concurrent C] [--name N]` | Changes a worker (`local` is the built-in one); a connected app picks up name and parallel jobs right away |
| `vp-server worker token <id>` / `worker remove <id>` | New token / remove |
| `vp-server import [--dry-run] [--verbose]` | Imports an existing `library/` ([migration guide](migration-v1-to-v2.md)); also under **Settings → Library import** in the web UI |
| `vp-server backup <file>` | Writes a consistent copy of the database (safe while running) |

## 5. Web UI access

The web UI has **no login**. Run it in a trusted network, or put it behind a reverse proxy that
authenticates (for example with the proxy's basic auth or single sign-on). Cross-site form
posts are refused, so another website cannot trigger changes through your browser; behind a
proxy that rewrites the `Host` header, pass the original host in `X-Forwarded-Host`.

Extensions can be edited in the web UI as well, and their scripts can read the tokens saved in
their settings. Set `VP_EXTENSION_EDITOR=false` if not everyone who can open the UI should be able
to do that.

Do not put authentication in front of `/api/hash-worker/v1/` that the workers cannot pass:
the workers authenticate with their own tokens.

## 6. Hash workers

Each worker (the built-in `local` one and every remote one) has an on/off switch, a weight
(0 to 100) and a limit of parallel jobs. A new hash job goes to the free, enabled worker with
the highest weight; a job that the preferred workers do not take within a few seconds may go to
any worker. To hash only remotely, disable `local`.

A remote worker is added with only an id; it reports its name and parallel jobs when it first
connects. After that, name and parallel jobs stay in sync between the **Hash workers** page and
the macOS app: a change on either side shows up on the other.

The page also shows each worker's throughput for the last 24 hours and the last 7 days:
videos hashed, videos per hour while busy (only the time in which the worker ran at least one
job, so parallel jobs count), the average time per video (including the download), the speed
in seconds of video per second and in MB/s, and failures. When a worker ran with different
parallel job settings during the week, each setting gets its own line. To tune a machine, run
it for a while with one value, then another, and keep the one with the most videos per hour.
Finished jobs are kept for 30 days for these numbers.

Remote workers: the macOS app ([`macos-app/README.md`](../macos-app/README.md)) or the
`vp-hash-worker` image on Linux ([`deploy/truenas/README.md`](../deploy/truenas/README.md#5-remote-workers-on-linux)).
The handshake refuses a worker whose protocol, hash profile or hasher version does not fit the
server; the worker shows the reason and stops. Update it, then start it again.

## 7. Backup and restore

What to back up:

- **The videos dataset**: ZFS snapshots (for example a daily periodic snapshot task with two
  weeks of retention) and, if possible, a replication to a second machine.
- **The database**: `vp-server backup /config/backups/catalog-$(date +%F).db` gives a consistent
  copy while the server runs (a plain file copy of a running SQLite database in WAL mode is
  not safe). Run it daily, for example as a TrueNAS cron job with `docker exec`, and keep a few
  copies. A snapshot of the apps dataset is a good second line.

- **The extensions folder** (`/config/extensions`), if you use extensions. Their settings and the
  external data are in the database.

Restore: stop the server, put the copy in place as `/config/catalog.db` (remove a stale
`catalog.db-wal` and `catalog.db-shm` next to it), start the server. The duplicate index is
rebuilt from the database on start. Videos that were filed after the backup are in the library
but not in the database; `vp-server import` adds them again (it skips the known ones).

## 8. Upgrades

Pull the new image and restart (TrueNAS: *Apps → video-pipeline → Update*, or change the
image tag in the app YAML). Database migrations run on start; take a database backup first. A
server never opens a database written by a newer version (it refuses to start with a clear message), so
rolling back means restoring the backup.

After an upgrade that changes the Hash Worker API, update the remote workers too: the handshake
tells them when they are too old.

## 9. Logs and troubleshooting

Logs go to stdout (`docker logs`, TrueNAS *Apps → Logs*), structured with `tracing`; set
`RUST_LOG=debug` for details. The web UI shows each video's timeline (ingest, probe, hash,
matches, filing) on its detail page.

| Symptom | Likely cause |
|---|---|
| TrueNAS app is *Stopped* with no containers | The deploy failed before a container was created: the YAML is invalid, a host path under `volumes:` was not changed or does not exist, or the host port is taken. The reason is in the failed job (*Jobs*, top right) or in `/var/log/app_lifecycle.log` |
| Files stay in `inbox/` | They are still being written (stability period), have an extension that is not in the inbox list, or the server cannot move them (permissions, see section 3) |
| A video is under **Rejects** | The reason is listed: too short, no video stream, probe or hash failed, unsupported extension. **Retry** moves it back into the inbox |
| Hash jobs queue up, nothing runs | All workers disabled or not connected (dashboard, **Hash workers**); a remote worker may have been refused in the handshake (its log says why) |
| "neither … nor … exists" in a sort error | A file was moved or deleted by hand while the pipeline processed it; put it back, the job is retried |
| Web UI answers 403 on every form | A reverse proxy rewrites `Host`; set `X-Forwarded-Host` |
