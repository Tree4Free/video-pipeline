# Backups and restore

Authoritative: design doc 11.1. This guide describes what is backed up, how the backup runs and how to restore.

## 1. What is backed up

| What | How | Where |
|---|---|---|
| `catalog.db` | SQLite online backup (backup API) by the catalog, daily | `VP_CATALOG_BACKUP_DIR` (Compose: `/var/lib/vp/backups` = `apps/vp/catalog/backups`) |
| KV bucket `vp-config` | JSON export by the catalog, in the same run | the same directory, `vp-config-<ts>.json` |
| NATS data directory (`VP_EVENTS`, work queues, KV) | ZFS snapshot of `apps/vp` | TrueNAS |
| Media (`videos`) | ZFS snapshot of `videos`, replication as desired | TrueNAS |
| FAISS index snapshot (`apps/vp/matcher`) | not separately; can be rebuilt from `vpdq_frames` (#143) | – |

File names: `catalog-<YYYYMMDDTHHMMSSZ>.db` and `vp-config-<YYYYMMDDTHHMMSSZ>.json` (UTC). A backup is first written as `*.tmp`, checked with `PRAGMA integrity_check`, flushed with `fsync`, and only then renamed via `rename`. An incomplete backup therefore never carries the final name.

**Rotation:** For each kind, the `VP_CATALOG_BACKUP_KEEP` (default 7) newest files are kept. Only files that exactly match the two name patterns are removed, plus leftover `*.tmp` files older than 1 hour. Other files in the folder are left untouched. These are the pipeline's own backup files, not media; the rule "the pipeline never deletes files" applies to videos. Rotation only happens after a successful run, so a failed backup never displaces old ones.

### Configuration

| Variable | Default | Meaning |
|---|---|---|
| `VP_CATALOG_BACKUP_DIR` | – (backup off) | Target folder; created if needed |
| `VP_CATALOG_BACKUP_KEEP` | `7` (min. 1) | Number of backups kept per kind |
| `VP_CATALOG_BACKUP_INTERVAL_H` | `24` (min. 1) | Interval between runs in hours |

The first run happens 5 minutes after startup, then at the interval. Errors are logged as `ERROR` and do not stop the service. Each run logs size, duration and the number of rotated files (`backup finished`).

One-off by hand (e.g. before an update, without NATS):

```sh
docker compose exec catalog vp-catalog backup --out /var/lib/vp/backups
```

The `vp-config` export only runs inside the service (it needs NATS).

## 2. ZFS snapshots

*Data Protection → Periodic Snapshot Tasks*:

| Dataset | Schedule | Retention |
|---|---|---|
| `<pool>/apps/vp` | hourly | 48 hours, plus daily for 14 days |
| `<pool>/videos` | daily | 14 days, plus weekly for 8 weeks |

The schedules are recommendations. Since the backup directory is in `apps/vp`, the DB copies are included in these snapshots. To protect against pool loss, transfer the snapshots to a second system via ZFS replication or Cloud Sync (not part of the pipeline).

### NATS data directory

The JetStream file store is crash-consistent. A snapshot during operation is sufficient. For a completely clean backup, stop the service first: `docker compose stop nats`, snapshot, `docker compose start nats`. Events pause briefly; services reconnect on their own.

The stream `VP_EVENTS` has `max_age: 0` and `max_bytes: 10 GiB` (`deploy/nats/jetstream/VP_EVENTS.json`): it keeps the history until the limit is reached; after that it discards the oldest events.

## 3. Restore

Stop the catalog before every restore: `docker compose stop catalog`.

### (a) `catalog.db` from a backup

```sh
cd /mnt/<pool>/apps/vp/catalog
mv catalog.db catalog.db.defekt          # do not delete; clean up only after a successful start
rm -f catalog.db-wal catalog.db-shm      # stale WAL files do not belong to the copy
cp backups/catalog-<ts>.db catalog.db
chown 568:568 catalog.db
docker compose start catalog
```

The copy is self-contained (no `-wal`/`-shm`). Events created after the backup are delivered to the catalog on startup as long as its consumer has not yet acknowledged them; anything already acknowledged is missing and can only be derived from the backup itself via (c). Therefore keep the time window small (lower the interval, snapshots).

### (b) Restoring `vp-config`

With a NATS user that may write to `vp-config` (admin; the catalog only reads the bucket):

```sh
jq -r 'keys[]' vp-config-<ts>.json | while read -r key; do
  jq -c --arg k "$key" '.[$k]' vp-config-<ts>.json | nats kv put vp-config "$key"
done
nats kv ls vp-config      # check keys
```

If the bucket does not exist, first run `nats kv add vp-config` or the init step from `deploy/nats`.

### (c) DB lost or domain tables damaged: rebuild from the event log

`events` is the unmodified log; `videos`, `vpdq_frames`, `rejects` etc. are derived from it.

1. Copy back the latest backup as in (a).
2. Rebuild the domain tables (catalog stopped):

   ```sh
   docker compose run --rm --no-deps catalog rebuild --sorter-config /pfad/sorter.json
   ```

   `sorter.json` is the `sorter` entry from `vp-config-<ts>.json` (`jq .sorter vp-config-<ts>.json > sorter.json`). It determines the alias keys; without it, the sorter defaults apply.
3. `docker compose start catalog`.

**Without any backup (d):** `vp-catalog replay` builds an **empty** `catalog.db` from the stream `VP_EVENTS`. The run uses its own short-lived consumer `catalog-replay` (from sequence 1; only the catalog may create and delete it) and the same projection as normal operation. The operational consumer `catalog-all` is left untouched: afterwards it delivers from its old position, and the projection recognizes anything already imported as a duplicate by its event ID.

1. `docker compose stop catalog`
2. Set the old or broken DB aside (rename, **do not delete**): `mv catalog.db catalog.db.alt` together with `-wal`/`-shm`. The command aborts with exit code 2 if the `events` table already contains rows.
3. ```sh
   docker compose run --rm catalog replay            # optionally with --sorter-config /pfad/sorter.json
   ```
   - Alias keys follow the sorter rules: `--sorter-config`, otherwise the `sorter` entry in the KV bucket `vp-config`, otherwise the defaults (shown in the log).
   - If the stream has already been truncated by `max_bytes` (it does not start at sequence 1, see section 2), the run aborts with "history incomplete". With `--allow-partial`, only what is available is imported; older videos are then missing.
   - `--batch <n>` (default 500) sets the messages per fetch and transaction.
   - The log shows progress every 5 s; at the end there is a summary (events, videos, sequences, duration).
   - If a run aborts (exit code 1, message with event ID and sequence), clear away the half-filled DB and start over. A leftover consumer `catalog-replay` is replaced on the next run or expires after 10 minutes.
4. `docker compose start catalog`
5. Verify: compare the video count in the UI or `GET /api/v1/dashboard` with the state before the loss.

**Limits:** Thumbnails and backups are not affected (thumbnails are regenerated on demand). The version history of the settings (`config_revisions`) is **not** restored, because `vp.config.changed` contains no values; the settings themselves are in the KV bucket `vp-config`. The duration for very large streams (up to 10 GiB) has not been measured yet.

## 4. Restore test log

Performed on 2026-11-29 locally with the debug binary (`cargo build -p vp-catalog`), temporary DB with three `video.ingested` events from `schemas/examples`. `cnt` denotes a query of the row counts from `events` and `videos`.

```text
$ vp-catalog rebuild                      # create DB, insert events, project
rebuilt from 3 events (0 skipped)
$ cnt
events 3 videos 3

$ vp-catalog backup --out ./backups
./backups/catalog-20261129T225604Z.db

$ rm data/catalog.db*                     # DB lost
$ cp backups/catalog-20261129T225604Z.db data/catalog.db
$ cnt
events 3 videos 3                         # row counts match, integrity_check = ok

$ <DELETE FROM videos>                    # domain table destroyed
$ cnt
events 3 videos 0
$ vp-catalog rebuild
rebuilt from 3 events (0 skipped)
$ cnt
events 3 videos 3                         # rebuilt from the copy
```

Covered by automated tests (`cargo test -p vp-catalog --test backup`): backup under concurrent write load (`integrity_check = ok`, at least all rows committed beforehand, same schema version), rebuild from the copy, error cases (target not writable, source missing, aborted backup leaves only `*.tmp`).

**Not verified locally:** the `vp-config` export against real NATS and the procedure on the NAS (ZFS snapshots, Compose variables). See PR.
