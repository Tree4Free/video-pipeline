# Upgrading to v0.7 (optional encoding)

Guide for moving a running system (v0.6 or older) to the flow from v0.7 onwards: after hashing and the duplicate check, a new video is **stored first** (`STORED`/`UNORGANIZED`, losslessly repackaged to MP4 where possible) and only afterwards **optionally encoded** – by rule or manually (design doc 6.8, 7.5, 7.6, 10). The order of the steps matters: the pipeline is drained, then the services are replaced, and then the catalog rebuilds its tables from the event log.

Authoritative are [`docs/design-doc.md`](../../docs/design-doc.md) (sections 6.8, 10 and 14), [`docs/operations.md`](../../docs/operations.md) and [`docs/backup.md`](../../docs/backup.md). Short version: **backup → stop intake → let it drain → check configuration → roll out images, NATS permissions and Mac app → `vp-catalog rebuild` → checklist → start intake.**

> **Not tested on real hardware.** The commands follow the state on `main` and the guides mentioned. They have been run neither on the NAS nor on the Mac; the end-to-end run against the dev stack is still pending (CI pause, #96). Steps that only work on the NAS or Mac are marked **[user step]**.

## What changes

| Up to v0.6 | From v0.7 |
|---|---|
| Every video is encoded before being stored (`ENCODE_QUEUED` → `ENCODING` → `VERIFIED` → `STORED`) | Storing first (`HASHED` → `SORT_QUEUED` → `STORED`/`UNORGANIZED`), encoding afterwards |
| Encode or verify error → video `REJECTED` | Error only in `encode_status` (`FAILED`), the library file remains valid |
| Encoder options `skip_if_already_efficient`, `already_efficient` | replaced by `analyzer.encode_policy` (design doc 6.8) |
| Sorter stores the encoded file | Sorter losslessly repackages to MP4 (7.5) and swaps in encoded versions (7.6); it needs `ffmpeg`/`ffprobe` |
| One status field | `status` plus `encode_status` (`NONE`, `QUEUED`, `ENCODING`, `DONE`, `SKIPPED`, `FAILED`, `EXCLUDED`) |

New subjects (`vp.sort.requested`, `vp.encode.select`, `vp.encode.scheduled`, `vp.encode.skipped`, `vp.library.reencoded`) need the NATS permissions of the new `nats.conf`. Old and new services must not run mixed.

## 1. Backup

Before anything else, with the commands from [`docs/backup.md`](../../docs/backup.md):

```sh
docker compose exec catalog vp-catalog backup --out /var/lib/vp/backups
```

Additionally create a ZFS snapshot of `apps/vp` (NATS data, catalog) and `videos` **[user step]**. Also keep the export of the KV bucket `vp-config` (`vp-config-<ts>.json`); it contains the current configuration and is needed for rolling back and for step 6.

## 2. Stop intake into the inbox

Stop putting new files into the inbox: pause SMB copies and automations **[user step]**. Files already there are processed normally.

**Do not pause the analyzer.** It carries the videos through to storage; a paused analyzer stalls the pipeline, and the "drain" step would never finish. The other services keep running as well.

## 3. Let the pipeline drain

Goal: no video is in an intermediate state any more. Core condition: **`ENCODE_QUEUED`, `ENCODING` and `VERIFIED` are empty.** From v0.7 on no video passes through these states any more; a video stuck there would not continue after the upgrade.

In the web UI (video list, status filter) or via the API (cookie login as in [`docs/api/openapi.yaml`](../../docs/api/openapi.yaml), `POST /auth/login`):

```sh
API=http://<LAN-IP>:8080/api/v1
curl -s -c vp.cookies -H 'Content-Type: application/json' \
  -d '{"username":"admin","password":"<Passwort>"}' "$API/auth/login"

for s in DISCOVERED INGESTED PROBED HASH_QUEUED HASHED ENCODE_QUEUED ENCODING VERIFIED; do
  n=$(curl -s -b vp.cookies "$API/videos?status=$s&limit=1" | jq -r '.total // (.items | length)')
  echo "$s: $n"
done
```

All eight lines must show `0`. The dashboard endpoint `GET $API/dashboard` (`queues`) shows the same queues at a glance. If it takes long, look at the **Services** page (heartbeats, progress) and at `docs/operations.md` section 8 (troubleshooting). If an encode runs too long, it can be cancelled with `POST /videos/{video_id}/jobs/cancel`; after the upgrade the video is then re-queued via `POST /videos/encode` like any other.

Open duplicates (`DUPLICATE`) and open rejects (`REJECTED`) may remain: they are waiting for a decision and continue via `sort.requested` after the upgrade (#338). Let `DUPLICATE` cases with a decision already made (replace / not_duplicate) complete beforehand, until the video is `STORED`.

Only continue with step 4 once everything is empty.

## 4. Check configuration

The configuration lives in the KV bucket `vp-config` and is changed via **Einstellungen** (settings; API `PUT /settings/{key}`); background in [`docs/operations.md`](../../docs/operations.md) section 6.4.

1. **Obsolete encoder options.** `skip_if_already_efficient` and `already_efficient` were removed from the schema in #340. Stored values do no harm: the services ignore both keys when loading (`RETIRED_KEYS` in `crates/common/src/config.rs`), and the catalog removes them when reading and writing `encoder` via the settings API. An entry may still remain in the bucket; it disappears the next time the encoder settings are saved. Check with `GET $API/settings/encoder`.
2. **Set encode rules deliberately.** `analyzer.encode_policy` applies only to newly stored videos. Without an entry the defaults apply: only files from 1 GB (`min_size_mb: 1024`), nothing below `min_bits_per_pixel: 0.05` ("already efficient"), `skip_codecs: [av1]`, `mode: rules`. Anyone who has encoded everything so far and wants to keep doing so sets e.g. `min_size_mb: 0` and `min_bits_per_pixel: 0`; anyone who only wants to encode manually sets `mode: off`. The encode rule preview (`GET /encode/preview`, also in **Einstellungen**) shows how many existing videos the rules would match. Description of the fields: design doc 6.8 and [`schemas/config/analyzer.schema.json`](../../schemas/config/analyzer.schema.json).
3. **Remux.** `sorter.remux_to_mp4` is `true` by default (design doc 7.5). Anyone who wants to keep new videos in their original container sets it to `false`.
4. `encoder.min_saving_percent` (default 10, design doc 6.1): encoded versions that save less are discarded (`encode_status` `SKIPPED`, reason `NOT_SMALLER`).

Configuration changes can be made before or after the rollout; the services pick them up via `vp.config.changed`.

## 5. Roll out the new version

Bring all services to the same new version. Order as in [`docs/operations.md`](../../docs/operations.md) section 6.1: first NATS and catalog, then analyzer, sorter, matcher, finally hash worker and encoder.

**NAS (TrueNAS Custom App), see [`deploy/truenas/README.md`](../truenas/README.md) and [`deploy/README.md`](../README.md):**

1. **NATS permissions.** The new subjects are in [`deploy/nats/nats.conf`](../nats/nats.conf) (generated by `deploy/nats/gen_permissions.py` from `schemas/catalog.json`). In the `custom-app.yml` variant, the NATS configuration is embedded in the file (`custom-app.yml` is generated from `nats.conf`): use the new `custom-app.yml` and copy your own `x-settings` block (paths, LAN IP, passwords, password hash, GID) into it. In the classic variant `cp deploy/nats/*.conf /mnt/<pool>/apps/vp/nats-config/` (section 7 of the TrueNAS guide). Then restart NATS so the permissions take effect; the JetStream data in `apps/vp/nats` is preserved. Without the new configuration the sorter cannot read `vp.sort.requested` and the analyzer cannot send `vp.encode.scheduled`: videos then stay in `HASHED` or `SORT_QUEUED`.
2. **Images.** Set `VP_VERSION` to the new tag and run `docker compose pull && docker compose up -d` (or update the Custom App with the new file). The **sorter now needs FFmpeg**: its image is built from the target `runtime-ffmpeg` (`deploy/docker/rust.Dockerfile`), `ffmpeg` and `ffprobe` are in the container's `PATH`. Anyone running the sorter without this image (own build, different base image) sets `VP_FFMPEG` and `VP_FFPROBE` to the paths of the programs; if they are missing, storing is redelivered until they can be started (design doc 7.5).
3. On startup the catalog reconciles the streams with the reference and migrates the database (migration 6: column `encode_status`, already encoded videos count as `DONE`).

**Mac (encoder, hash worker), see [`deploy/macos/README.md`](../macos/README.md) section 8 and `docs/operations.md` section 6.2:** update the Mac app **at the same time** as the NAS: the v0.7 encoder encodes library files and reads `vp.encode.requested.<profil>` with different contents. Older encoders must not keep running. To do so, pause the encoder before the update (**Services** page), quit the app, copy the new `VideoPipeline.app` to `/Applications` and start it, then check on the **Services** page that only instances with the new version report. If the encoder still runs as a launchd service, first perform the migration from the Mac README **[user step]**.

## 6. Rebuild the catalog (`vp-catalog rebuild`)

The rebuild rebuilds `videos`, `rejects` and the other domain tables from the event log. Only this produces a consistent v0.7 state: videos with the old event sequence (`HASHED → ENCODE_QUEUED → ENCODING → VERIFIED → STORED/UNORGANIZED`) get `encode_status` `DONE`, new videos no longer pass through these states (design doc 10, "Old event sequences").

```sh
# Stop the catalog
docker compose stop catalog

# Extract the sorter configuration from the export (step 1): it determines the alias keys
jq .sorter vp-config-<ts>.json > sorter.json

# Rebuild the domain tables from the event log (as in docs/backup.md section 3 (c))
docker compose run --rm --no-deps catalog rebuild --sorter-config /pfad/sorter.json

# Start the catalog again
docker compose start catalog
```

On TrueNAS the commands are the same (compose project of the Custom App or shell of the catalog container); the exact invocation on the NAS is a **[user step]** and not tested. The rebuild changes no files, only `catalog.db`. An additional backup exists from step 1. Duration: depends on the number of events; at the end the run reports "rebuilt from N events".

## 7. Checklist

- [ ] **Services** page: all services (catalog, analyzer, sorter, matcher, hash worker, encoder) show the new version and a current heartbeat, none `degraded`.
- [ ] Spot check of existing videos: a video stored earlier is `STORED` with `encode_status` `DONE` (video list, filter „Encode-Status“; `GET $API/videos?encode_status=DONE&limit=5`).
- [ ] The number of videos in the dashboard matches the state before the upgrade (`GET $API/dashboard`).
- [ ] Put a test video into the inbox: it becomes `STORED` **before** an encode starts (timeline: `sort.completed` before `encode.scheduled`); if it is H.264 and below the rules, `encode_status` stays `NONE`. An `.mkv` with H.264/AAC then ends up as `.mp4` in the library, the original in the trash.
- [ ] The encode rule preview (`GET /encode/preview`) shows the expected matches.
- [ ] Then restart intake into the inbox.

## 8. Rollback

Mixed operation of old and new services is not supported. To go back: stop the services, roll out the **old images** again (previous `VP_VERSION` tag and old `nats.conf`/`custom-app.yml`), restore `catalog.db` from the backup from step 1 and, if needed, `vp-config` ([`docs/backup.md`](../../docs/backup.md) section 3 (a) and (b)), start the catalog. The old version does not know about videos stored or encoded since the upgrade; files are never deleted in the process, encoded versions and originals are in the library or in `trash/`. After the cause has been clarified, the upgrade can be repeated.
