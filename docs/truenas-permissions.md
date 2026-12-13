# File permissions on TrueNAS Scale

This guide summarizes which permissions the video pipeline needs on TrueNAS Scale, why, and how to set them up and verify them. It complements the installation steps in [`deploy/truenas/README.md`](../deploy/truenas/README.md) (sections 2–4) and in the [operations manual, section 2](operations.md#2-nas-installation-truenas-scale). It is based on design doc [3.2](design-doc.md#32-shared-storage), [3.3](design-doc.md#33-mac-mini-access-via-smb) and 11.1.

> **Status:** The settings described here have not yet been fully verified on real TrueNAS hardware (#96).

## Contents

1. [Overview: who accesses what?](#1-overview-who-accesses-what)
2. [Ground rules](#2-ground-rules)
3. [Creating datasets](#3-creating-datasets)
4. [Users and groups](#4-users-and-groups)
5. [Permissions on the `videos` dataset](#5-permissions-on-the-videos-dataset)
6. [SMB share for the Mac](#6-smb-share-for-the-mac)
7. [Permissions on the `apps/vp` dataset](#7-permissions-on-the-appsvp-dataset)
8. [GPU access (/dev/dri)](#8-gpu-access-devdri)
9. [What `storage-init` does automatically](#9-what-storage-init-does-automatically)
10. [Verification](#10-verification)
11. [Troubleshooting](#11-troubleshooting)
12. [Checklist](#12-checklist)

## 1. Overview: who accesses what?

All containers run as **UID/GID 568:568**, the built-in TrueNAS user and group `apps`. Only the one-shot service `storage-init` runs as root.

| Who | Identity | Path (host) | Access | Purpose |
|---|---|---|---|---|
| `storage-init` | `0:0` (root) | `videos`, `apps/vp` | read/write, `chown`/`chmod` | Create folders, set ownership, repair inbox |
| `analyzer` | `568:568` | `videos` (`/data`) | read/write | Move `inbox/` → `work/`, `duplicates/`, `rejected/` |
| `sorter` | `568:568` | `videos` (`/data`) | read/write | `work/`/`staging/` → `library/`, `trash/` |
| `catalog` | `568:568` | `videos` (`/data`), `apps/vp/catalog` | read/write | Empty the trash (`vp.trash.purge`), `catalog.db`, backups |
| `hash-worker` | `568:568` + group `render` | `videos` (`/data`, **read only**), `/dev/dri/renderD128` | read | Decode videos (Quick Sync) |
| `matcher` | `568:568` | `apps/vp/matcher` | read/write | FAISS index snapshot, lock file |
| `nats` | `568:568` | `apps/vp/nats`, `apps/vp/tls` | read/write or read | JetStream data, TLS keys |
| `encoder-qsv` (optional) | `568:568` + group `render` | `videos` (`/data`), `/dev/dri/renderD128` | read/write | Encoding on the NAS |
| Mac Mini (encoder, hash worker, Finder) | SMB user, member of `apps` | `videos` via SMB | read/write | Drop files into `inbox/`, read library files, write encodes to `staging/<id>/` |

This leads to the central problem: **files and folders the Mac creates via SMB belong to the SMB user**, but the containers (UID 568) must be able to move them. This mainly affects `inbox/` (drop via the Finder) and `staging/<id>/` (the encoder creates the folder). The shared group `apps` with write permission solves this.

## 2. Ground rules

- **One dataset for all video folders.** `inbox`, `work`, `staging`, `library`, `duplicates`, `rejected` and `trash` live in **one** ZFS dataset without child datasets. Only then is every move an atomic `rename`. `storage-init` aborts if a folder is on a different file system.
- **Writing to the parent directory is what counts.** For `rename` (move), a process needs write and search permission (`w`+`x`) on the **source and the target folder**, not on the file itself. A subfolder with mode `0755` owned by the SMB user therefore blocks the analyzer, even if the file inside it is readable.
- **No sticky bit** (`chmod +t`) on the video folders: with the sticky bit, only a file's owner may move it.
- **Group `apps` with write permission, inherited.** New files and folders must automatically belong to group `apps` and be group-writable: via setgid folders (`2775`) plus SMB masks (POSIX) or via an inherited ACL (NFSv4).
- **Never `chmod -R 777`** and no world-readable keys. The group `apps` is sufficient.

## 3. Creating datasets

*Datasets → Add Dataset*:

| Dataset | Purpose | Recommendation |
|---|---|---|
| `<pool>/videos` | all videos (`/data` in the containers), SMB share for the Mac | `recordsize` 1M; preset **SMB** (ACL type NFSv4) or **Generic** (POSIX), see section 5; **no child datasets** |
| `<pool>/apps/vp` | `catalog.db`, NATS data, matcher index, TLS | `recordsize` 16K, preferably on SSD; preset **Generic**, do not share via SMB |

The shell shows which ACL type a dataset has:

```sh
zfs get acltype,aclmode,aclinherit <pool>/videos
```

`acltype=nfsv4` means NFSv4 ACL (TrueNAS default for the "SMB" preset), `posix`/`posixacl` means POSIX ACL.

## 4. Users and groups

1. **User `apps` (568) and group `apps` (568)** already exist on TrueNAS Scale; do not create anything. Check:

   ```sh
   getent passwd apps   # apps:x:568:568:...
   getent group apps    # apps:x:568:
   ```

2. Create an **SMB user for the Mac**: *Credentials → Local Users → Add*, e.g. `vpmac`, with a password and *Samba Authentication* enabled. Under *Auxiliary Groups*, add the group **`apps`**. A dedicated user instead of `apps` itself has the advantage that the SMB password has nothing to do with the containers.

3. UID/GID 568 is hard-coded in `custom-app.yml` and configurable in `compose.yml` via `VP_UID`/`VP_GID`. A different ID is possible, but then it must replace 568 or `apps` everywhere in this guide. Recommendation: stay with 568.

## 5. Permissions on the videos dataset

Goal: `apps:apps` owns the folders from design doc 3.2, mode `2775`, and everything newly created (including via SMB) is writable for group `apps`. `storage-init` creates the folders themselves (section 9). Inheritance is set up differently depending on the ACL type; use only **one** of the two variants.

### 5.1 NFSv4 ACL ("SMB" preset, TrueNAS default)

1. *Datasets → `videos` → Permissions → Edit*.
2. **Owner** `apps`, **Owner Group** `apps` (each with *Apply User/Group*).
3. ACL entries (type *Allow*, flags *Inherit*, so files and folders inherit):

   | Who | Permissions |
   |---|---|
   | `owner@` | Full Control |
   | `group@` | Modify |
   | Group `apps` | Modify |
   | `everyone@` | none (remove entry) or Read |

4. Check **Apply permissions recursively** and *Apply permissions to child datasets* (there should be none), then save.
5. On NFSv4, `storage-init` deliberately does not change the mode bits, it only sets the group; the ACL is authoritative. `chmod` may fail with `aclmode=restricted`; that is expected here.

### 5.2 POSIX ACL ("Generic" preset)

1. `storage-init` sets ownership and mode. To set them yourself in advance:

   ```sh
   chown -R apps:apps /mnt/<pool>/videos
   find /mnt/<pool>/videos -type d -exec chmod 2775 {} +
   find /mnt/<pool>/videos -type f -exec chmod 0664 {} +
   ```

2. Default ACL so that new folders and files are created group-writable:

   ```sh
   setfacl -R -m g:apps:rwX /mnt/<pool>/videos
   setfacl -R -d -m g:apps:rwx /mnt/<pool>/videos
   ```

   The `storage-init` image (`alpine:3.22`) does not include `setfacl`; the command must therefore be run once in the TrueNAS shell.

3. Additionally set the SMB masks from section 6.

### 5.3 No sticky bit

```sh
find /mnt/<pool>/videos -maxdepth 2 -type d -perm -1000 -exec chmod -t {} +
```

## 6. SMB share for the Mac

*Shares → SMB → Add*:

- **Path:** `/mnt/<pool>/videos` (the whole root, not just `inbox/`: the encoder reads `library/` and writes to `staging/`).
- **Purpose:** "Default share".
- **Access:** only the SMB user from section 4 (or the group `apps`); no guest access.

Depending on the ACL type:

| ACL type | Auxiliary parameters of the share |
|---|---|
| NFSv4 | no additional masks; the inherited ACL from 5.1 handles everything |
| POSIX | `force group = apps`<br>`create mask = 0664`<br>`directory mask = 2775` |

Simplest alternative for both types: `force user = apps` (and `force group = apps`). Then everything the Mac writes belongs directly to UID 568. Drawback: on the NAS you can no longer tell who wrote via SMB.

More SMB notes (signing, Apple extensions, Unicode) are in [`deploy/truenas/README.md`, section 4](../deploy/truenas/README.md#4-smb-share-for-the-mac).

## 7. Permissions on the apps/vp dataset

Subfolders and ownership:

| Folder | Owner | Mode | Used by |
|---|---|---|---|
| `nats/` | `568:568` | `0750` or `0755` | NATS (JetStream data) |
| `catalog/`, `catalog/backups/` | `568:568` | `0750` or `0755` | Catalog (`catalog.db`, daily backup) |
| `matcher/` | `568:568` | `0750` or `0755` | Matcher (index snapshot, `matcher.lock`) |
| `nats-config/` (classic variant only) | root | `0755` | NATS configuration, read only |
| `tls/` (classic variant only) | root, group `568` | `0750` | Certificates, read only |

- **Quick start (`custom-app.yml`):** `storage-init` creates `nats`, `catalog`, `catalog/backups` and `matcher` and sets `568:568`. Nothing else to do.
- **Classic variant (`compose.yml`):**

  ```sh
  mkdir -p /mnt/<pool>/apps/vp/{nats,nats-config,catalog,catalog/backups,matcher,tls}
  chown -R 568:568 /mnt/<pool>/apps/vp/{nats,catalog,matcher}
  ```

- **TLS key:** `server-key.pem` must be readable by NATS (568), but **never world-readable**:

  ```sh
  chown root:568 /mnt/<pool>/apps/vp/tls/server-key.pem
  chmod 0640 /mnt/<pool>/apps/vp/tls/server-key.pem
  chmod 0644 /mnt/<pool>/apps/vp/tls/{ca.pem,server.pem}
  ```

- Do **not** share `apps/vp` via SMB. After restoring from a snapshot or backup, set ownership back to `568:568` ([`backup.md`](backup.md)).

## 8. GPU access (/dev/dri)

`hash-worker` (and optionally `encoder-qsv`) get `/dev/dri/renderD128` passed through and additionally join the group `render` (`group_add`). Its GID differs from system to system:

```sh
ls -l /dev/dri                    # renderD128 must exist, group render, mode crw-rw----
stat -c %g /dev/dri/renderD128    # GID -> render-gid (custom-app.yml) or VP_RENDER_GID (vp.env)
```

The GID can change after TrueNAS updates; then adjust the value ([`deploy/truenas/README.md`, section 10](../deploy/truenas/README.md#10-after-truenas-updates)). Without a matching GID, the hash worker falls back to software decoding.

## 9. What storage-init does automatically

The `storage-init` service ([`init-storage.sh`](../deploy/truenas/init-storage.sh)) runs once as root on every app start, before the other services start:

1. Creates the folders from design doc 3.2 under `/data` (`inbox`, `work`, `staging`, `duplicates`, `rejected`, `trash`, `library` with `abc` … `0-9` and `_Unsortiert`).
2. Checks that all of them are on the same file system; otherwise aborts.
3. Sets ownership `568:568` and mode `2775` on exactly these folders (not recursively).
4. **Repairs `inbox/`:** Existing entries lacking group `apps` or group write permission get group 568 plus `g+rwx`+setgid (folders) or `g+rw` (files). On NFSv4 datasets only the group, no mode bits. Limited to 120 s (`VP_INBOX_REPAIR_TIMEOUT`), can be disabled with `VP_INBOX_REPAIR=off`. The owner stays the same; nothing is deleted or moved.
5. On POSIX datasets, tries to set a default ACL on `inbox/` (only if `setfacl` is available, which it is not in the shipped image).
6. `custom-app.yml` only: creates `apps/vp/{nats,catalog,catalog/backups,matcher}` and sets `568:568`.

**Limits:** The repair only takes effect at startup and only under `inbox/`. Anything created afterwards via SMB – including folders under `staging/` – can only be moved by the containers if the ACL or SMB masks from sections 5 and 6 are correct. Details: [`deploy/truenas/README.md`, "Inbox repair at startup"](../deploy/truenas/README.md#inbox-repair-at-startup-storage-init).

## 10. Verification

In the TrueNAS shell (*System → Shell*):

```sh
# Ownership and mode of the root folders: apps apps, drwxrwsr-x
ls -ld /mnt/<pool>/videos /mnt/<pool>/videos/*
ls -ln /mnt/<pool>/apps/vp

# Show ACL
nfs4xdr_getfacl /mnt/<pool>/videos/inbox   # NFSv4
getfacl /mnt/<pool>/videos/inbox           # POSIX

# Write test as the container user
sudo -u apps sh -c 'd=/mnt/<pool>/videos/inbox/.permtest && mkdir "$d" && touch "$d/f" && mv "$d/f" /mnt/<pool>/videos/work/.permtest-f && rm /mnt/<pool>/videos/work/.permtest-f && rmdir "$d"' && echo ok
```

From the Mac (after mounting, see [`deploy/macos/README.md`](../deploy/macos/README.md)):

```sh
mkdir "$VP_STORAGE_ROOT/inbox/permtest" && touch "$VP_STORAGE_ROOT/inbox/permtest/a.txt"
```

Then on the NAS:

```sh
ls -ln /mnt/<pool>/videos/inbox/permtest
```

Expected: group `568`, folder `drwxrwsr-x` (POSIX) or an ACL with `apps` *Modify* (NFSv4). If it shows `drwxr-xr-x` with a foreign group, inheritance is not working (sections 5 and 6). Remove the test folder from the Mac afterwards.

During operation, the analyzer reports permission problems itself: log `inbox ingest blocked by file permissions` (the `hint` field names the likely cause) and status `degraded` with reason `inbox_permission` in the service list of the web UI.

## 11. Troubleshooting

| Symptom | Cause | Remedy |
|---|---|---|
| `storage-init` aborts: "anderen Dateisystem" (different file system) | Child dataset or foreign mount in `videos` | Use one dataset without child datasets (section 3) |
| `permission denied` under `/data` | Wrong ownership, mode or ACL | `apps:apps`, `2775`, group `apps` with write permission (section 5) |
| `Operation not permitted (os error 1)`, `degraded: inbox_permission` | Subfolder created by the Mac belongs to the SMB user, mode `0755` | Set up ACL inheritance or SMB masks (5, 6); existing folders: `chgrp -R apps` + `chmod -R g+rwX` on `inbox/` (POSIX) or apply the ACL recursively (NFSv4); or restart the app (repair). No service restart needed; the analyzer retries within 10 minutes at the latest |
| Files directly in `inbox/` go through, files in subfolders do not | as above | as above |
| Sorter cannot take over encode from `staging/<id>/` | Folder created by the Mac encoder without group write permission | Check inheritance/SMB masks (5, 6); existing folders: `chgrp -R apps` + `chmod -R g+rwX` on `staging/` |
| `init-storage: inbox: Reparatur unvollständig` (repair incomplete) | NFSv4 with `aclmode=restricted`, very large inbox, foreign mount | Set the ACL in the UI (5.1), increase `VP_INBOX_REPAIR_TIMEOUT` |
| Mac cannot write | SMB user not in `apps`, ACL without `apps` | Sections 4 and 5 |
| Catalog/NATS/matcher do not start, "permission denied" on `/var/lib/…` or `/state` | `apps/vp` subfolders not owned by 568 (e.g. after a restore) | `chown -R 568:568 /mnt/<pool>/apps/vp/{nats,catalog,matcher}` |
| NATS does not start, TLS key not readable | `server-key.pem` not readable by 568 | `chown root:568`, `chmod 0640` (section 7) |
| `vainfo` without profiles, hash worker slow | wrong `render` GID | Section 8 |

More error scenarios: [`deploy/truenas/README.md`, section 13](../deploy/truenas/README.md#13-troubleshooting) and [operations manual, section 8](operations.md#8-troubleshooting).

## 12. Checklist

- [ ] `<pool>/videos` is **one** dataset without child datasets; `<pool>/apps/vp` created
- [ ] ACL type of `videos` known (`zfs get acltype`)
- [ ] SMB user for the Mac created, member of group `apps`
- [ ] `videos`: owner `apps:apps`; NFSv4: `apps` *Modify* with inheritance, applied recursively – or POSIX: default ACL `g:apps:rwx`
- [ ] SMB share on `/mnt/<pool>/videos`; for POSIX `force group = apps`, `create mask = 0664`, `directory mask = 2775`
- [ ] no sticky bit on the video folders
- [ ] `apps/vp/{nats,catalog,matcher}` owned by `568:568`; `tls/server-key.pem` `root:568` `0640`
- [ ] `render-gid` or `VP_RENDER_GID` = `stat -c %g /dev/dri/renderD128`
- [ ] `storage-init` finished with exit code 0, log without warnings
- [ ] Write test from the Mac and as `apps` successful (section 10)
