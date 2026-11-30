# Backups und Restore

Maßgeblich: Design-Doc 11.1. Diese Anleitung beschreibt, was gesichert wird, wie die Sicherung läuft und wie man wiederherstellt.

## 1. Was wird gesichert

| Was | Wie | Wo |
|---|---|---|
| `catalog.db` | SQLite-Online-Backup (Backup-API) durch den Catalog, täglich | `VP_CATALOG_BACKUP_DIR` (Compose: `/var/lib/vp/backups` = `apps/vp/catalog/backups`) |
| KV-Bucket `vp-config` | JSON-Export durch den Catalog, im selben Lauf | dasselbe Verzeichnis, `vp-config-<ts>.json` |
| NATS-Datenverzeichnis (`VP_EVENTS`, Work-Queues, KV) | ZFS-Snapshot von `apps/vp` | TrueNAS |
| Medien (`videos`) | ZFS-Snapshot von `videos`, Replikation nach Wunsch | TrueNAS |
| FAISS-Index-Snapshot (`apps/vp/matcher`) | nicht gesondert; lässt sich aus `vpdq_frames` neu aufbauen (#143) | – |

Dateinamen: `catalog-<YYYYMMDDTHHMMSSZ>.db` und `vp-config-<YYYYMMDDTHHMMSSZ>.json` (UTC). Ein Backup entsteht zuerst als `*.tmp`, wird mit `PRAGMA integrity_check` geprüft, mit `fsync` gesichert und erst dann per `rename` umbenannt. Ein unvollständiges Backup trägt also nie den endgültigen Namen.

**Rotation:** Pro Art bleiben die `VP_CATALOG_BACKUP_KEEP` (Vorgabe 7) neuesten Dateien. Entfernt werden nur Dateien, die exakt auf die beiden Namensmuster passen, sowie liegengebliebene `*.tmp` älter als 1 Stunde. Fremde Dateien im Ordner bleiben unberührt. Das sind eigene Sicherungsdateien, keine Medien; die Regel „Die Pipeline löscht nie Dateien“ betrifft Videos. Rotiert wird nur nach einem erfolgreichen Lauf, ein fehlgeschlagenes Backup verdrängt also keine alten.

### Konfiguration

| Variable | Vorgabe | Bedeutung |
|---|---|---|
| `VP_CATALOG_BACKUP_DIR` | – (Backup aus) | Zielordner; wird bei Bedarf angelegt |
| `VP_CATALOG_BACKUP_KEEP` | `7` (min. 1) | Anzahl aufbewahrter Sicherungen je Art |
| `VP_CATALOG_BACKUP_INTERVAL_H` | `24` (min. 1) | Abstand der Läufe in Stunden |

Der erste Lauf erfolgt 5 Minuten nach dem Start, danach im Intervall. Fehler werden als `ERROR` geloggt und beenden den Dienst nicht. Jeder Lauf loggt Größe, Dauer und Zahl der rotierten Dateien (`backup finished`).

Einmalig von Hand (z. B. vor einem Update, ohne NATS):

```sh
docker compose exec catalog vp-catalog backup --out /var/lib/vp/backups
```

Der `vp-config`-Export läuft nur im Dienst (er braucht NATS).

## 2. ZFS-Snapshots

*Data Protection → Periodic Snapshot Tasks*:

| Dataset | Rhythmus | Aufbewahrung |
|---|---|---|
| `<pool>/apps/vp` | stündlich | 48 Stunden, dazu täglich 14 Tage |
| `<pool>/videos` | täglich | 14 Tage, dazu wöchentlich 8 Wochen |

Die Rhythmen sind Empfehlungen. Da das Backup-Verzeichnis in `apps/vp` liegt, sind die DB-Kopien in diesen Snapshots enthalten. Für den Schutz gegen Pool-Verlust die Snapshots per ZFS-Replikation oder Cloud-Sync auf ein zweites System übertragen (nicht Teil der Pipeline).

### NATS-Datenverzeichnis

Der JetStream-File-Store ist absturzkonsistent. Ein Snapshot im laufenden Betrieb genügt. Für ein ganz sauberes Backup vorher den Dienst anhalten: `docker compose stop nats`, Snapshot, `docker compose start nats`. Dabei pausieren Events kurz; Services verbinden sich selbstständig neu.

Der Stream `VP_EVENTS` hat `max_age: 0` und `max_bytes: 10 GiB` (`deploy/nats/jetstream/VP_EVENTS.json`): Er hält die Historie, bis die Grenze erreicht ist; danach verwirft er die ältesten Events.

## 3. Restore

Vor jedem Restore den Catalog anhalten: `docker compose stop catalog`.

### (a) `catalog.db` aus einer Sicherung

```sh
cd /mnt/<pool>/apps/vp/catalog
mv catalog.db catalog.db.defekt          # nicht löschen, erst nach erfolgreichem Start aufräumen
rm -f catalog.db-wal catalog.db-shm      # veraltete WAL-Dateien gehören nicht zur Kopie
cp backups/catalog-<ts>.db catalog.db
chown 568:568 catalog.db
docker compose start catalog
```

Die Kopie ist eigenständig (kein `-wal`/`-shm`). Events, die nach dem Backup entstanden sind, liefert der Catalog beim Start nach, soweit sein Consumer sie noch nicht bestätigt hat; was bereits bestätigt war, fehlt und lässt sich über (c) nur aus der Sicherung selbst ableiten. Zeitfenster daher klein halten (Intervall senken, Snapshots).

### (b) `vp-config` zurückspielen

Mit einem NATS-Benutzer, der in `vp-config` schreiben darf (Admin; der Catalog liest den Bucket nur):

```sh
jq -r 'keys[]' vp-config-<ts>.json | while read -r key; do
  jq -c --arg k "$key" '.[$k]' vp-config-<ts>.json | nats kv put vp-config "$key"
done
nats kv ls vp-config      # Schlüssel prüfen
```

Existiert der Bucket nicht, zuerst `nats kv add vp-config` bzw. den Init-Schritt aus `deploy/nats` ausführen.

### (c) DB verloren oder Fachtabellen beschädigt: Neuaufbau aus dem Event-Log

`events` ist das unveränderte Log; `videos`, `vpdq_frames`, `rejects` usw. sind daraus abgeleitet.

1. Letzte Sicherung zurückkopieren wie in (a).
2. Fachtabellen neu aufbauen (Catalog gestoppt):

   ```sh
   docker compose run --rm --no-deps catalog rebuild --sorter-config /pfad/sorter.json
   ```

   `sorter.json` ist der Eintrag `sorter` aus `vp-config-<ts>.json` (`jq .sorter vp-config-<ts>.json > sorter.json`). Er bestimmt die Alias-Schlüssel; ohne die Angabe gelten die Sorter-Vorgaben.
3. `docker compose start catalog`.

**Ohne jede Sicherung (d):** `vp-catalog replay` baut eine **leere** `catalog.db` aus dem Stream `VP_EVENTS` auf. Der Lauf nutzt einen eigenen, kurzlebigen Consumer `catalog-replay` (ab Sequenz 1, nur der Catalog darf ihn anlegen und löschen) und dieselbe Projektion wie der Betrieb. Der Betriebs-Consumer `catalog-all` bleibt unberührt: Er liefert danach ab seiner alten Position nach, und was schon eingespielt ist, erkennt die Projektion an der Event-ID als Duplikat.

1. `docker compose stop catalog`
2. Alte oder defekte DB beiseitelegen (umbenennen, **nicht löschen**): `mv catalog.db catalog.db.alt` samt `-wal`/`-shm`. Der Aufruf bricht mit Exit-Code 2 ab, wenn die Tabelle `events` schon Zeilen enthält.
3. ```sh
   docker compose run --rm catalog replay            # ggf. mit --sorter-config /pfad/sorter.json
   ```
   - Alias-Schlüssel richten sich nach den Sorter-Regeln: `--sorter-config`, sonst der Eintrag `sorter` im KV-Bucket `vp-config`, sonst die Vorgaben (steht im Log).
   - Ist der Stream durch `max_bytes` schon gekürzt (er beginnt nicht bei Sequenz 1, siehe Abschnitt 2), bricht der Lauf mit „history incomplete“ ab. Mit `--allow-partial` wird nur das Vorhandene eingespielt; ältere Videos fehlen dann.
   - `--batch <n>` (Vorgabe 500) bestimmt Nachrichten je Abruf und Transaktion.
   - Das Log zeigt alle 5 s den Fortschritt; am Ende steht eine Zusammenfassung (Events, Videos, Sequenzen, Dauer).
   - Bricht ein Lauf ab (Exit-Code 1, Meldung mit Event-ID und Sequenz), die halb gefüllte DB wegräumen und von vorn beginnen. Ein übrig gebliebener Consumer `catalog-replay` wird beim nächsten Lauf ersetzt oder verfällt nach 10 Minuten.
4. `docker compose start catalog`
5. Prüfen: Videoanzahl in der UI bzw. `GET /api/v1/dashboard` mit dem Stand vor dem Verlust vergleichen.

**Grenzen:** Thumbnails und Sicherungen sind nicht betroffen (Thumbnails entstehen bei Bedarf neu). Der Versionsverlauf der Einstellungen (`config_revisions`) wird **nicht** wiederhergestellt, weil `vp.config.changed` keine Werte enthält; die Einstellungen selbst liegen im KV-Bucket `vp-config`. Die Dauer bei sehr großen Streams (bis 10 GiB) ist noch nicht gemessen.

## 4. Protokoll des Restore-Tests

Ausgeführt am 29.11.2026 lokal mit dem Debug-Binary (`cargo build -p vp-catalog`), temporäre DB mit drei `video.ingested`-Events aus `schemas/examples`. `cnt` bezeichnet eine Abfrage der Zeilenzahlen aus `events` und `videos`.

```text
$ vp-catalog rebuild                      # DB anlegen, Events einfügen, projizieren
rebuilt from 3 events (0 skipped)
$ cnt
events 3 videos 3

$ vp-catalog backup --out ./backups
./backups/catalog-20261129T225604Z.db

$ rm data/catalog.db*                     # DB verloren
$ cp backups/catalog-20261129T225604Z.db data/catalog.db
$ cnt
events 3 videos 3                         # Zeilenzahlen stimmen, integrity_check = ok

$ <DELETE FROM videos>                    # Fachtabelle zerstört
$ cnt
events 3 videos 0
$ vp-catalog rebuild
rebuilt from 3 events (0 skipped)
$ cnt
events 3 videos 3                         # aus der Kopie neu aufgebaut
```

Automatisiert abgedeckt (`cargo test -p vp-catalog --test backup`): Backup unter laufender Schreiblast (`integrity_check = ok`, mindestens alle vorab committeten Zeilen, gleiche Schema-Version), Neuaufbau aus der Kopie, Fehlerfälle (Ziel nicht beschreibbar, Quelle fehlt, abgebrochenes Backup hinterlässt nur `*.tmp`).

**Nicht lokal geprüft:** der `vp-config`-Export gegen echtes NATS und der Ablauf auf dem NAS (ZFS-Snapshots, Compose-Variablen). Siehe PR.
