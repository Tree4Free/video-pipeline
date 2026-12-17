# TrueNAS Scale: Custom App (Compose)

## Quick start: one file, two folders

[`custom-app.yml`](custom-app.yml) contains all services including settings and the NATS configuration. You need neither `vp.env` nor any other files from the repository.

1. Create two datasets (**no child datasets** below them): `<pool>/videos` (the videos, `recordsize` 1M) and `<pool>/apps/vp` (database, NATS data, index; `recordsize` 16K).
2. Open the file `custom-app.yml` and adjust **only the `x-settings` block at the top of the file**; further down it is referenced via aliases, nothing needs to be changed there:

   | Entry | Meaning |
   |---|---|
   | `videos-dataset` | dataset for the videos (mounted at `/data`) |
   | `apps-dataset` | dataset for database/config |
   | `apps-nats`, `apps-catalog`, `apps-matcher` | subfolders of the app dataset, **always** `<apps-dataset>/nats` etc. (an alias cannot compose a path; a test checks that they match) |
   | `lan-ip` | LAN IP of the NAS (NATS port and web UI) |
   | `render-gid` | GID of the group `render` (`stat -c %g /dev/dri/renderD128`) |
   | `inbox-protected-dirs` | optional: inbox subfolders that are never removed when empty, e.g. fixed folders of a downloader (globs relative to the inbox, comma separated, `""` = none; details in `crates/analyzer/README.md`) |
   | `web-password-hash` | hash of the web UI password (the command is given as a comment on the entry, `$` doubled) |
   | `passwords` | eight NATS passwords, one per service (`pw-` prefix, see comment) |

3. *Apps → Discover Apps → Custom App → Install via YAML*, paste the content, install. The service `storage-init` creates all subfolders and sets the permissions (UID/GID 568).
4. Verify: UI at `http://<LAN-IP>:8080`, NATS for the Mac at `nats://<LAN-IP>:4222` (user `encoder`, password `passwords.encoder` from `x-settings`).

The file is **generated** (`python3 deploy/truenas/gen_custom_app.py` from `custom-app.template.yml`, `deploy/nats/nats.conf` and `init-storage.sh`); a test checks that it is up to date. **Update:** from a new `custom-app.yml`, only carry over your own `x-settings` block into the new file. The TrueNAS editor may resolve aliases when saving; the values still remain correct. Without TLS: passwords travel over the wire in plain text on the LAN, NATS is bound only to the LAN IP (external access only via VPN, design doc 11.1). For TLS and the remaining details of the classic variant, read on below.

---

# Classic variant: `compose.yml` with `vp.env` and TLS

Running the pipeline on the NAS (design doc 11.1, 3.2, 3.3). Contents:

| File | Purpose |
|---|---|
| `compose.yml` | stack: NATS, catalog (with web UI), analyzer, hash worker, matcher, sorter, optionally `encoder-qsv` (profile `qsv`) |
| `vp.env.example` | all variables with placeholders; copy as `vp.env` (excluded from Git) |
| `init-storage.sh` | creates the folder structure from 3.2 (runs in the container `storage-init`, alternatively in the TrueNAS shell) |
| `tests/` | pytest: checks the compose file and init script |

> **Untested on real hardware.** The compose file and script are validated locally
> (`docker compose config`, pytest). Datasets, SMB, Quick Sync and startup on TrueNAS have
> not been tried yet (Quick Sync test: issue #26). The TrueNAS version used (Scale with
> Docker apps, 24.10 "Electric Eel" or later) is to be entered here after the first real run.

## 1. Requirements

- TrueNAS Scale with Docker-based apps (24.10 or newer), shell access.
- Intel iGPU with Quick Sync (for `hash-worker` and optionally `encoder-qsv`); without it the hash worker decodes in software.
- Mac on the same LAN (encoder), reachable via NATS (port 4222) and SMB.

## 2. Creating datasets

| Dataset | Purpose | recordsize | compression |
|---|---|---|---|
| `<pool>/videos` | **one** dataset for `inbox`, `work`, `staging`, `library`, `duplicates`, `rejected`, `trash` (atomic `rename`, design doc 3.2) | `1M` | `lz4` |
| `<pool>/apps/vp` | NATS data, `catalog.db`, index snapshot, TLS files | `16K` (SQLite; design doc 11.1) | `lz4` |

Subfolders in `apps/vp`: `nats`, `nats-config`, `catalog`, `matcher`, `tls`.

```sh
mkdir -p /mnt/<pool>/apps/vp/{nats,nats-config,catalog,matcher,tls}
chown -R 568:568 /mnt/<pool>/apps/vp/{nats,catalog,matcher}
```

The NATS container runs as 568: `tls/server-key.pem` must be readable by 568 (`chgrp 568` and mode `0640`, never world-readable).

Optional: `apps/vp/catalog` as a separate dataset with `16K` and the rest (`nats`, `matcher`) with `128K`, since NATS data and the index snapshot prefer larger records.

Preferably put `apps/vp` on an SSD pool and back it up regularly via ZFS snapshot (*Data Protection → Periodic Snapshot Tasks*; complements the SQLite backup, see [docs/backup.md](../../docs/backup.md)).
Create **no child datasets** for `videos`: otherwise every move becomes copy + delete.

## 3. Users and permissions

Coherent guide with verification steps and checklist: [`docs/truenas-permissions.md`](../../docs/truenas-permissions.md).

- Containers run as UID/GID **568:568** (TrueNAS user `apps`), fixed in `compose.yml` (`VP_UID`/`VP_GID`).
- `videos` is owned by `apps:apps`; the init container sets the folders to mode `2775` (setgid) so that files written via SMB keep the group `apps`, and repairs the inbox at every start (see "Inbox repair at startup").
- SMB user of the Mac (*Credentials → Local Users*): member of the group `apps`. On the dataset `videos` (ACL type POSIX or NFSv4) the group `apps` needs write permissions so that files written by the Mac remain readable and movable for the containers.

### Inbox permissions (SMB)

The analyzer (UID 568) **moves** files via `rename` from `inbox/` to `work/`. For this the group `apps` needs
write and search permission on **every** inbox subfolder, including those newly created by the Mac via SMB. If such a folder is owned by
the SMB user and has mode `0755` (Samba default: the setgid bit of `inbox/` only inherits the group, not `g+w`),
the service may not remove anything from it. OpenZFS reports this as `Operation not permitted (os error 1)` (`EPERM`), not
as `EACCES`. Typical pattern: files directly in `inbox/` are picked up, files in subfolders are not.

Check: `ls -ln /mnt/<pool>/videos/inbox` (foreign UID, `drwxr-sr-x` on the affected subfolders) and
`getfacl <ordner>` or `nfs4xdr_getfacl <ordner>`. The analyzer logs once per folder
`inbox ingest blocked by file permissions` (fields `op`, `from`, `to`, `parent_uid`, `parent_mode`, `process_uid`, `hint`)
and reports `degraded` with reason `inbox_permission`; the field `hint` names the likely cause.

- **NFSv4 ACL (TrueNAS default for SMB datasets):** *Datasets → videos → Edit ACL*: `owner@`, `group@` and the group `apps`
  with *Modify* and inheritance (files + folders); once *Apply permissions recursively*. Share purpose "Default share",
  without an additional `create mask`.
- **POSIX ACL:** in the share's *Auxiliary Parameters* `force group = apps`, `create mask = 0664`,
  `directory mask = 2775` (alternatively `inherit permissions = yes`); default ACL `setfacl -R -d -m g:apps:rwx <videos>`.
- No sticky bit on `inbox/` and its subfolders (`chmod -t`). Simple alternative: `force user = apps`, then all new files
  are owned by UID 568.
- Repair existing folders: `chgrp -R apps` and `chmod -R g+rwX` on `inbox/` (or apply the ACL recursively).
- **No restart** is needed afterwards: the analyzer retries after 10 minutes at the latest, and as soon as one file
  of a folder goes through, the remaining files of that folder are picked up immediately.
- `chmod 2775` from `storage-init` may fail on an NFSv4 ACL dataset with `aclmode=restricted`; then set the ACL via
  the UI.

### Inbox repair at startup (storage-init)

At every start of the app, `storage-init` runs as root and repairs, **only under `inbox/`**, the permissions of existing entries that are not writable for the containers (typically: subfolders created via SMB/Finder, owned by the Mac user and with mode `0755`):

- Group `apps` (568) and `g+rwx` plus setgid on folders, `g+rw` on files, each only where missing (a second run changes nothing).
- The owner remains unchanged. Nothing is ever deleted or moved; symlinks and foreign mounts in the inbox are not followed.
- The repair is limited to 120 s (`VP_INBOX_REPAIR_TIMEOUT`); the rest follows at the next start. Errors are only logged, startup is never blocked.

**Limits:**

- The repair only takes effect **at startup**. Whatever is created via SMB afterwards is only movable for the containers if the SMB share fits (`force group = apps`, `create mask = 0664`, `directory mask = 2775` or inherited ACL); otherwise restarting the app is enough.
- **NFSv4 ACL datasets** (TrueNAS default for SMB shares): the script detects them by their mount options and only changes the group, not the mode bits (`chmod` would rewrite the ACL or fail with `aclmode=restricted`). Here the ACL in the TrueNAS UI is the right way: group `apps` with "Modify" and inheritance, "Apply permissions recursively".
- **Default ACL for new folders** (`setfacl -d`) is only attempted if `setfacl` is present and the dataset is not NFSv4. The shipped `alpine:3.22` does not contain `setfacl`; the step is then skipped. On POSIX ACL datasets on the host: `setfacl -R -d -m g:apps:rwx /mnt/<pool>/videos/inbox`.
- Disable with `VP_INBOX_REPAIR=off` (environment variable of the `storage-init` service, can be added in `compose.yml` via `environment`).

The log lines `init-storage: inbox: …` appear in the app logs of the `storage-init` service and state what was done or skipped. Not verified on real TrueNAS hardware (#96).

## 4. SMB share for the Mac

1. *Shares → SMB → Add*: path `/mnt/<pool>/videos`, purpose "Default share" or "Multi-user".
2. Notes (design doc 3.3):
   - **SMB signing:** often active on macOS and slows things down; if the NAS allows it, set `signing_required=no` in `/etc/nsmb.conf` on the Mac.
   - **Apple SMB2/3 Protocol Extensions:** enable if the Mac uses the share via Finder/`mount_smbfs` (better handling of metadata/file names); the native encoder does not strictly need them. If there are problems with file names, disable them as a test.
   - **Unicode:** macOS may deliver names as NFD; the sorter normalizes to NFC. The encoder writes only its own names (`out.mp4`).
   - File system events over SMB are unreliable: the inbox watcher runs exclusively on the NAS.

## 5. Checking Quick Sync

```sh
ls -l /dev/dri                       # renderD128 must exist
stat -c %g /dev/dri/renderD128       # GID of the render group -> VP_RENDER_GID
getent group render
```

After startup:

```sh
docker exec <hash-worker-container> vainfo
```

Expected: profiles for HEVC (and, depending on the iGPU, AV1) with `VAEntrypointVLD`. If something is missing, the hash worker decodes in software (the Mac worker compensates for this during the initial backlog). If `/dev/dri` is missing entirely, `compose.yml` cannot start: remove the device entry for `hash-worker`.

## 6. Generating secrets

```sh
cp vp.env.example vp.env
# NATS passwords per service (plain text for the client):
openssl rand -base64 24
# bcrypt hash for the server (once per service):
docker run --rm -it natsio/nats-box nats server passwd
```

- **Two** variables per service: `VP_NATS_<SERVICE>_PASSWORD` (bcrypt hash, for the server) and `VP_NATS_<SERVICE>_CLIENT_PASSWORD` (plain text, for the client). Hashes contain `$`: put them in single quotes in `vp.env`; details in `deploy/nats/README.md`.
- TLS: certificate `server.pem`, key `server-key.pem` and `ca.pem` to `apps/vp/tls/` (for generating them see `deploy/nats/README.md`, section "TLS"). For tests without TLS: `VP_NATS_CONFIG=nats.conf` and `VP_NATS_URL=nats://nats:4222`.
- Catalog password: `docker run --rm -i <image>/catalog hash-password` (input via stdin), result in `VP_CATALOG_PASSWORD_HASH`.
- **Do not commit real secrets**; `deploy/truenas/vp.env` is in `.gitignore`.

## 7. Installing the Custom App

1. Copy the NATS configuration to the dataset (relative paths like `../nats` do not work in TrueNAS):
   `cp deploy/nats/*.conf /mnt/<pool>/apps/vp/nats-config/` and set `VP_NATS_CONFIG_DIR=/mnt/<pool>/apps/vp/nats-config`.
2. The web UI is included in the catalog image; there is nothing to copy.
3. `init-storage.sh` is attached as a bind mount: put `compose.yml` and `init-storage.sh` together on the NAS (e.g. `apps/vp/deploy/`).
4. Two ways to provide the variables (compose interpolation needs them):
   - **Files:** put `vp.env` as `.env` next to `compose.yml`, then `docker compose up -d` in the shell.
   - **App dialog:** *Apps → Discover Apps → Custom App → Install via YAML*, paste the YAML and transfer the variables from `vp.env` into the dialog; replace relative paths (`./init-storage.sh`) with absolute ones.
5. `storage-init` runs once and creates the folders, then the remaining services start.

## 8. Verifying

```sh
docker compose ps                       # all healthy / running, storage-init exited 0
curl -s http://127.0.0.1:8222/healthz   # NATS: {"status":"ok"}
```

UI on the LAN: `http://<VP_LAN_IP>:<VP_UI_PORT>` (default 8080). Only `VP_LAN_IP` is exposed, NATS monitoring (8222) only on `127.0.0.1`.

## 9. Optional: QSV encoder on the NAS

```sh
docker compose --profile qsv up -d encoder-qsv
```

## 10. After TrueNAS updates

1. `ls -l /dev/dri` and `stat -c %g /dev/dri/renderD128`: device and GID unchanged? Otherwise adjust `VP_RENDER_GID`.
2. Repeat `vainfo` in the hash worker.
3. Update images: set `VP_VERSION`, `docker compose pull && docker compose up -d`. Order: first NATS and catalog, then analyzer, sorter, matcher, finally hash worker/encoder.

## 11. Optional: ARC limit

Only if containers are killed due to lack of memory (design doc 11.1): *System → Advanced → Init/Shutdown Scripts*, type Command, "Post Init":

```sh
echo 3221225472 > /sys/module/zfs/parameters/zfs_arc_max    # 3 GiB
```

## 12. Service environment variables

Convention for all services (implemented in `common::runtime` and the Python runtime):

| Variable | Meaning | Example |
|---|---|---|
| `VP_NATS_URL` | NATS server | `tls://nats:4222` |
| `VP_NATS_USER` | user as in `nats.conf` | `analyzer` |
| `VP_NATS_PASSWORD` | plain-text password of the client | – |
| `VP_NATS_CA_FILE` | CA for TLS | `/etc/nats-tls/ca.pem` |
| `VP_STORAGE_ROOT` | physical root of the logical paths | `/data` |
| `VP_INSTANCE` | host part of the instance name (default: hostname) | `nas-01` |
| `RUST_LOG` | log level of the Rust services (analyzer, encoder, sorter, catalog) | `info` |
| `VP_LOG_FORWARD_LEVEL` | minimum level of logs forwarded to the catalog via NATS (`vp.log.batch.<service>`): `off`, `error`, `warn`, `info`, `debug`, `trace` (independent of `RUST_LOG`) | `info` |
| `VP_LOG_LEVEL` | log level of the Python services (`hash-worker`, `matcher`; default `INFO`) | `INFO` |

Catalog additionally: `VP_CATALOG_BIND` (in the container `0.0.0.0:8080`; compose limits exposure to the LAN IP), `VP_CATALOG_DB`, `VP_CATALOG_WEB_DIR`, `VP_CATALOG_USER`, `VP_CATALOG_PASSWORD_HASH`, `VP_CATALOG_BACKUP_DIR` (compose: `/var/lib/vp/backups`), `VP_CATALOG_BACKUP_KEEP` (7), `VP_CATALOG_BACKUP_INTERVAL_H` (24) – details in [docs/backup.md](../../docs/backup.md).

## 13. Troubleshooting

| Symptom | Cause / remedy |
|---|---|
| `storage-init` aborts („anderen Dateisystem“, i.e. different file system) | `videos` contains child datasets/mounts: use a single dataset |
| `init-storage: inbox: Reparatur unvollständig` / `… abgebrochen` (repair incomplete / aborted) | NFSv4 `aclmode=restricted`, very large inbox or foreign mount: set the ACL in the TrueNAS UI or increase `VP_INBOX_REPAIR_TIMEOUT` (section 3) |
| `permission denied` under `/data` | check ownership/ACL: `apps:apps`, mode `2775`, SMB user in group `apps` |
| `Operation not permitted (os error 1)` / log `inbox ingest blocked by file permissions` / `degraded: inbox_permission` | read the field `hint` in the log or the `degraded` text; usually `apps` lacks write permission on an inbox subfolder created by the Mac, see "Inbox permissions (SMB)" in section 3 |
| Startup fails on `/dev/dri/renderD128` | enable the iGPU in the BIOS; `ls /dev/dri`; otherwise remove the device entry |
| `vainfo` reports no profiles | check `VP_RENDER_GID`; software decoding as fallback |
| Port not reachable | `VP_LAN_IP` must be the NAS IP; ports are never bound to `0.0.0.0` |
| `variable is not set` at startup | `vp.env` missing/incomplete; compare with `vp.env.example` |
