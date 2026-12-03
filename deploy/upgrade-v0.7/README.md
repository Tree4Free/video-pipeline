# Umstieg auf v0.7 (optionales Encoding)

Anleitung für ein laufendes System (v0.6 oder älter) auf den Ablauf ab v0.7: Ein neues Video wird nach Hashing und Duplikatprüfung **zuerst abgelegt** (`STORED`/`UNORGANIZED`, wo möglich verlustfrei nach MP4 umgepackt) und erst danach **optional kodiert** – per Regel oder manuell (Design-Doc 6.8, 7.5, 7.6, 10). Die Reihenfolge der Schritte ist wichtig: Die Pipeline wird leergefahren, dann werden die Dienste ausgetauscht, danach baut der Catalog seine Tabellen aus dem Event-Log neu auf.

Maßgeblich sind [`docs/design-doc.md`](../../docs/design-doc.md) (Abschnitte 6.8, 10 und 14), [`docs/operations.md`](../../docs/operations.md) und [`docs/backup.md`](../../docs/backup.md). Kurzfassung: **Backup → Zulauf stoppen → leerlaufen lassen → Konfiguration prüfen → Images, NATS-Rechte und Mac-App ausrollen → `vp-catalog rebuild` → Prüfliste → Zulauf starten.**

> **Nicht auf echter Hardware erprobt.** Die Befehle folgen dem Stand auf `main` und den genannten Anleitungen. Sie sind weder auf dem NAS noch auf dem Mac ausgeführt worden; der Ende-zu-Ende-Lauf gegen den Dev-Stack steht aus (CI-Pause, #96). Schritte, die nur auf dem NAS oder Mac gehen, sind **[Nutzerschritt]**.

## Was sich ändert

| Bis v0.6 | Ab v0.7 |
|---|---|
| Jedes Video wird vor der Ablage kodiert (`ENCODE_QUEUED` → `ENCODING` → `VERIFIED` → `STORED`) | Ablage zuerst (`HASHED` → `SORT_QUEUED` → `STORED`/`UNORGANIZED`), Encoding danach |
| Encode- oder Verify-Fehler → Video `REJECTED` | Fehler nur in `encode_status` (`FAILED`), die Bibliotheksdatei bleibt gültig |
| Encoder-Optionen `skip_if_already_efficient`, `already_efficient` | ersetzt durch `analyzer.encode_policy` (Design-Doc 6.8) |
| Sorter legt die kodierte Datei ab | Sorter packt verlustfrei nach MP4 um (7.5) und setzt kodierte Fassungen ein (7.6); er braucht `ffmpeg`/`ffprobe` |
| Ein Statusfeld | `status` plus `encode_status` (`NONE`, `QUEUED`, `ENCODING`, `DONE`, `SKIPPED`, `FAILED`, `EXCLUDED`) |

Neue Subjects (`vp.sort.requested`, `vp.encode.select`, `vp.encode.scheduled`, `vp.encode.skipped`, `vp.library.reencoded`) brauchen die NATS-Rechte der neuen `nats.conf`. Alte und neue Dienste dürfen nicht gemischt laufen.

## 1. Backup

Vor allem anderen, mit den Befehlen aus [`docs/backup.md`](../../docs/backup.md):

```sh
docker compose exec catalog vp-catalog backup --out /var/lib/vp/backups
```

Zusätzlich einen ZFS-Snapshot von `apps/vp` (NATS-Daten, Catalog) und `videos` anlegen **[Nutzerschritt]**. Den Export des KV-Buckets `vp-config` (`vp-config-<ts>.json`) mitsichern; er enthält die aktuelle Konfiguration und wird für den Rückweg und für Schritt 6 gebraucht.

## 2. Zulauf in die Inbox stoppen

Keine neuen Dateien mehr in die Inbox legen: SMB-Kopien und Automationen anhalten **[Nutzerschritt]**. Bereits liegende Dateien werden normal verarbeitet.

**Den Analyzer nicht pausieren.** Er bringt die Videos bis zur Ablage; ein pausierter Analyzer lässt die Pipeline stehen, und der Schritt „Leerlaufen“ käme nie zum Ende. Auch die anderen Dienste laufen weiter.

## 3. Pipeline leerlaufen lassen

Ziel: Kein Video steht mehr in einem Zwischenzustand. Kernbedingung: **`ENCODE_QUEUED`, `ENCODING` und `VERIFIED` sind leer.** Diese Zustände durchläuft ab v0.7 kein Video mehr; ein dort hängendes Video würde nach dem Umstieg nicht weiterlaufen.

In der Web-UI (Videoliste, Filter Status) oder per API (Cookie-Anmeldung wie in [`docs/api/openapi.yaml`](../../docs/api/openapi.yaml), `POST /auth/login`):

```sh
API=http://<LAN-IP>:8080/api/v1
curl -s -c vp.cookies -H 'Content-Type: application/json' \
  -d '{"username":"admin","password":"<Passwort>"}' "$API/auth/login"

for s in DISCOVERED INGESTED PROBED HASH_QUEUED HASHED ENCODE_QUEUED ENCODING VERIFIED; do
  n=$(curl -s -b vp.cookies "$API/videos?status=$s&limit=1" | jq -r '.total // (.items | length)')
  echo "$s: $n"
done
```

Alle acht Zeilen müssen `0` zeigen. Der Dashboard-Endpunkt `GET $API/dashboard` (`queues`) liefert dieselben Warteschlangen auf einen Blick. Dauert es lange, hilft ein Blick in die Seite **Services** (Heartbeats, Fortschritt) und in `docs/operations.md` Abschnitt 8 (Fehlerbehebung). Läuft ein Encode zu lange, kann er mit `POST /videos/{video_id}/jobs/cancel` abgebrochen werden; das Video wird dann nach dem Umstieg wie jedes andere über `POST /videos/encode` neu eingereiht.

Offene Duplikate (`DUPLICATE`) und offene Rejects (`REJECTED`) dürfen stehen bleiben: Sie warten auf eine Entscheidung und laufen nach dem Umstieg über `sort.requested` weiter (#338). `DUPLICATE`-Fälle mit erteilter Entscheidung (replace / not_duplicate) vorher abschließen lassen, bis das Video `STORED` ist.

Erst wenn alles leer ist, mit Schritt 4 weitermachen.

## 4. Konfiguration prüfen

Die Konfiguration liegt im KV-Bucket `vp-config` und wird über **Einstellungen** (API `PUT /settings/{key}`) geändert; Hintergrund in [`docs/operations.md`](../../docs/operations.md) Abschnitt 6.4.

1. **Veraltete Encoder-Optionen.** `skip_if_already_efficient` und `already_efficient` sind seit #340 aus dem Schema entfernt. Gespeicherte Werte schaden nicht: Die Dienste ignorieren die beiden Schlüssel beim Laden (`RETIRED_KEYS` in `crates/common/src/config.rs`), und der Catalog entfernt sie beim Lesen und Schreiben von `encoder` über die Einstellungen-API. Ein Eintrag im Bucket kann trotzdem stehen bleiben; er verschwindet beim nächsten Speichern der Encoder-Einstellungen. Prüfen mit `GET $API/settings/encoder`.
2. **Encode-Regeln bewusst setzen.** `analyzer.encode_policy` gilt nur für neu abgelegte Videos. Ohne Eintrag gelten die Standardwerte: nur Dateien ab 1 GB (`min_size_mb: 1024`), nichts unter `min_bits_per_pixel: 0.05` („schon effizient“), `skip_codecs: [av1]`, `mode: rules`. Wer bisher alles kodiert hat und das beibehalten will, setzt z. B. `min_size_mb: 0` und `min_bits_per_pixel: 0`; wer nur manuell kodieren will, `mode: off`. Die Vorschau der Encode-Regeln (`GET /encode/preview`, auch in den **Einstellungen**) zeigt, wie viele Bestandsvideos die Regeln treffen würden. Beschreibung der Felder: Design-Doc 6.8 und [`schemas/config/analyzer.schema.json`](../../schemas/config/analyzer.schema.json).
3. **Remux.** `sorter.remux_to_mp4` ist standardmäßig `true` (Design-Doc 7.5). Wer neue Videos im Originalcontainer behalten will, setzt es auf `false`.
4. `encoder.min_saving_percent` (Standard 10, Design-Doc 6.1): Kodierte Fassungen, die weniger sparen, werden verworfen (`encode_status` `SKIPPED`, Grund `NOT_SMALLER`).

Änderungen an der Konfiguration können vor oder nach dem Ausrollen gemacht werden; die Dienste übernehmen sie per `vp.config.changed`.

## 5. Neue Version ausrollen

Alle Dienste auf dieselbe neue Version bringen. Reihenfolge wie in [`docs/operations.md`](../../docs/operations.md) Abschnitt 6.1: zuerst NATS und Catalog, dann Analyzer, Sorter, Matcher, zuletzt Hash-Worker und Encoder.

**NAS (TrueNAS-Custom-App), siehe [`deploy/truenas/README.md`](../truenas/README.md) und [`deploy/README.md`](../README.md):**

1. **NATS-Rechte.** Die neuen Subjects stehen in [`deploy/nats/nats.conf`](../nats/nats.conf) (erzeugt von `deploy/nats/gen_permissions.py` aus `schemas/catalog.json`). In der Variante mit `custom-app.yml` steckt die NATS-Konfiguration in der Datei (`custom-app.yml` ist aus `nats.conf` generiert): die neue `custom-app.yml` verwenden und den eigenen Block `x-settings` (Pfade, LAN-IP, Passwörter, Passwort-Hash, GID) hineinkopieren. In der klassischen Variante `cp deploy/nats/*.conf /mnt/<pool>/apps/vp/nats-config/` (Abschnitt 7 der TrueNAS-Anleitung). Danach NATS neu starten, damit die Rechte gelten; die JetStream-Daten in `apps/vp/nats` bleiben erhalten. Ohne die neue Konfiguration kann der Sorter `vp.sort.requested` nicht lesen und der Analyzer nicht `vp.encode.scheduled` senden: Videos bleiben dann in `HASHED` bzw. `SORT_QUEUED`.
2. **Images.** `VP_VERSION` auf den neuen Tag setzen und `docker compose pull && docker compose up -d` (bzw. die Custom App mit der neuen Datei aktualisieren). Der **Sorter braucht jetzt FFmpeg**: sein Image wird aus dem Ziel `runtime-ffmpeg` gebaut (`deploy/docker/rust.Dockerfile`), `ffmpeg` und `ffprobe` liegen im `PATH` des Containers. Wer den Sorter ohne dieses Image betreibt (eigener Build, anderes Basisimage), setzt `VP_FFMPEG` und `VP_FFPROBE` auf die Pfade der Programme; fehlen sie, wird die Ablage so lange erneut zugestellt, bis sie startbar sind (Design-Doc 7.5).
3. Der Catalog gleicht beim Start die Streams an die Referenz an und migriert die Datenbank (Migration 6: Spalte `encode_status`, bereits kodierte Videos zählen als `DONE`).

**Mac (Encoder, Hash-Worker), siehe [`deploy/macos/README.md`](../macos/README.md) Abschnitt 8 und `docs/operations.md` Abschnitt 6.2:** Die Mac-App **gleichzeitig** mit dem NAS aktualisieren: Der Encoder v0.7 kodiert Bibliotheksdateien und liest `vp.encode.requested.<profil>` mit anderem Inhalt. Ältere Encoder dürfen nicht weiterlaufen. Dazu vor dem Update den Encoder pausieren (Seite **Services**), die App beenden, die neue `VideoPipeline.app` nach `/Applications` kopieren und starten, danach in der Seite **Services** prüfen, dass nur noch Instanzen mit der neuen Version melden. Läuft der Encoder noch als launchd-Dienst, zuerst die Migration aus dem Mac-README durchführen **[Nutzerschritt]**.

## 6. Catalog neu aufbauen (`vp-catalog rebuild`)

Der Rebuild baut `videos`, `rejects` und die übrigen Fachtabellen aus dem Event-Log neu auf. Nur so entsteht der Zustand ab v0.7 konsistent: Videos mit alter Event-Folge (`HASHED → ENCODE_QUEUED → ENCODING → VERIFIED → STORED/UNORGANIZED`) bekommen `encode_status` `DONE`, neue Videos durchlaufen diese Zustände nicht mehr (Design-Doc 10, „Alte Event-Folgen“).

```sh
# Catalog stoppen
docker compose stop catalog

# Sorter-Konfiguration aus dem Export (Schritt 1) ziehen: sie bestimmt die Alias-Schlüssel
jq .sorter vp-config-<ts>.json > sorter.json

# Fachtabellen aus dem Event-Log neu aufbauen (wie docs/backup.md Abschnitt 3 (c))
docker compose run --rm --no-deps catalog rebuild --sorter-config /pfad/sorter.json

# Catalog wieder starten
docker compose start catalog
```

Unter TrueNAS sind die Befehle gleich (Compose-Projekt der Custom App bzw. Shell des Catalog-Containers); die genaue Aufrufform auf dem NAS ist **[Nutzerschritt]** und nicht erprobt. Der Rebuild verändert keine Dateien, nur `catalog.db`. Eine zusätzliche Sicherung liegt aus Schritt 1 vor. Dauer: abhängig von der Zahl der Events; der Lauf meldet am Ende „rebuilt from N events“.

## 7. Prüfliste

- [ ] Seite **Services**: alle Dienste (Catalog, Analyzer, Sorter, Matcher, Hash-Worker, Encoder) zeigen die neue Version und einen aktuellen Heartbeat, keiner `degraded`.
- [ ] Stichprobe Altbestand: ein früher abgelegtes Video ist `STORED` mit `encode_status` `DONE` (Videoliste, Filter „Encode-Status“; `GET $API/videos?encode_status=DONE&limit=5`).
- [ ] Anzahl der Videos im Dashboard entspricht dem Stand vor dem Umstieg (`GET $API/dashboard`).
- [ ] Ein Testvideo in die Inbox legen: Es wird `STORED` **bevor** ein Encode beginnt (Zeitleiste: `sort.completed` vor `encode.scheduled`); ist es H.264 und unter den Regeln, bleibt `encode_status` `NONE`. Ein `.mkv` mit H.264/AAC liegt danach als `.mp4` in der Bibliothek, das Original im Papierkorb.
- [ ] Die Vorschau der Encode-Regeln (`GET /encode/preview`) zeigt die erwarteten Treffer.
- [ ] Danach den Zulauf in die Inbox wieder starten.

## 8. Rückweg

Ein Mischbetrieb aus alten und neuen Diensten ist nicht vorgesehen. Wer zurück will: Dienste stoppen, die **alten Images** (vorherigen `VP_VERSION`-Tag und alte `nats.conf`/`custom-app.yml`) wieder ausrollen, `catalog.db` aus dem Backup aus Schritt 1 und bei Bedarf `vp-config` zurückspielen ([`docs/backup.md`](../../docs/backup.md) Abschnitt 3 (a) und (b)), Catalog starten. Videos, die seit dem Umstieg abgelegt oder kodiert wurden, kennt die alte Version nicht; Dateien werden dabei nie gelöscht, kodierte Fassungen und Originale liegen in der Bibliothek bzw. in `trash/`. Danach kann der Umstieg nach Klärung der Ursache wiederholt werden.
