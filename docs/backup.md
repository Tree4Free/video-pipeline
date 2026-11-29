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

**Ohne jede Sicherung:** Der Catalog nutzt einen dauerhaften Consumer auf `VP_EVENTS` mit `deliver_policy: all`. Das Anlegen einer neuen, leeren DB spielt die Historie also nicht von selbst ein, weil der Consumer in NATS seinen Fortschritt behält. Ein Neuaufbau aus dem Stream müsste den Consumer des Catalog (Name aus `nats consumer ls VP_EVENTS`) zurücksetzen; dieser Weg ist **nicht getestet und nicht automatisiert**. Er ist bis zur Klärung eine bekannte Lücke (Folge-Issue). Er funktioniert außerdem nur, solange der Stream die Historie noch hält (siehe Abschnitt 2).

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
