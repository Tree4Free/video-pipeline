# Installing on TrueNAS SCALE

Version 2 is one container, `vp-server`. It serves the web UI and the Hash Worker API on one
port, runs the whole pipeline and includes a hash worker of its own. Other machines can help
with hashing as remote workers (the Mac app, or the `vp-hash-worker` image on Linux).

Coming from v1? Read [`docs/migration-v1-to-v2.md`](../../docs/migration-v1-to-v2.md) first.

## 1. Datasets

| Dataset | Mounted at | Contents | Recommendation |
|---|---|---|---|
| `<pool>/videos` | `/data` | `inbox/`, `work/`, `staging/`, `library/`, `duplicates/`, `rejected/`, `trash/` | `recordsize=1M`, **no child datasets**, SMB share for the Mac (optional) |
| `<pool>/apps/vp` | `/config` | `catalog.db` (SQLite, WAL) | `recordsize=16K`, preferably on SSD, not shared |

All video folders must be in **one** dataset: the pipeline only ever moves files with an
atomic `rename`, which does not work across datasets.

## 2. Permissions

The container runs as the built-in TrueNAS user and group `apps` (568:568). It needs read,
write and search permission on every folder of the videos dataset (a move needs write
permission on the source and the target folder) and on the apps dataset. Details, SMB settings
for the Mac and checks: [`docs/operations.md`, section 3](../../docs/operations.md#3-permissions).

Short version for a new installation (TrueNAS shell, as root):

```sh
chown -R apps:apps /mnt/<pool>/videos /mnt/<pool>/apps/vp
find /mnt/<pool>/videos -type d -exec chmod 2775 {} +
```

The server creates the folders below `/data` on its first start.

## 3. Install the app

*Apps → Discover Apps → ⋮ → Install via YAML*, name `video-pipeline`, and paste
[`compose.yml`](compose.yml) with the two dataset paths filled in:

```yaml
    volumes:
      - /mnt/tank/videos:/data
      - /mnt/tank/apps/vp:/config
```

On another Docker host:

```sh
cat >vp.env <<'ENV'
VP_VIDEOS_DATASET=/srv/videos
VP_APPS_DATASET=/srv/vp
ENV
docker compose -f deploy/truenas/compose.yml --env-file vp.env up -d
```

Then open `http://<nas>:8080`.

## 4. First steps

1. **Settings:** check the naming rules and the inbox settings.
2. **Hash workers:** the built-in worker is enabled. Add remote workers there (each gets a token
   that is shown once) and give them a weight; disable the built-in worker if the NAS should
   only match and sort.
3. Drop a video into `inbox/` and follow it on the dashboard.

Command-line tools run in the container:

```sh
docker exec -it video-pipeline-vp-server-1 vp-server --help
docker exec -it video-pipeline-vp-server-1 vp-server worker list
docker exec -it video-pipeline-vp-server-1 vp-server backup /config/backup-$(date +%F).db
```

(On TrueNAS the container name is shown under *Apps → video-pipeline → Containers*.)

## 5. Remote workers on Linux

```sh
docker run -d --name vp-hash-worker --restart unless-stopped \
  -e VP_SERVER_URL=http://nas.local:8080 \
  -e VP_WORKER_TOKEN=vpw_... \
  ghcr.io/tree4free/video-pipeline/vp-hash-worker:latest
```

With the videos dataset mounted (read only is enough), add
`-v /mnt/videos:/data:ro -e VP_SHARED_ROOT=/data` so the worker reads files directly instead
of downloading them.
