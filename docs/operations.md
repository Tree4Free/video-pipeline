# Betriebshandbuch

Installation, Erstbestand, Updates, Backup und Fehlerbehebung der Video-Pipeline. Maßgeblich ist das
[Design-Doc](design-doc.md) (Abschnitte 3.2, 3.3, 6.7, 11, 11.1, 13). Dieses Handbuch verweist auf die
Anleitungen in `deploy/` und wiederholt sie nicht.

> **Stand der Verifikation:** Alle Schritte auf echter Hardware (TrueNAS, Mac Mini) sind **noch nicht
> erprobt**. Compose-Datei, Skripte und Plists sind nur lokal validiert (siehe die Hinweise zur
> Verifikation in den Teil-Anleitungen). Schritte, die echte Hardware brauchen, sind mit
> **[Nutzerschritt]** markiert; Abweichungen und Ergebnisse bitte in die jeweilige Teil-Anleitung
> eintragen. Stellen, deren Oberfläche noch fehlt, tragen den Hinweis **UI folgt** mit Issue-Verweis; dort ist
> die API genannt, die schon vorhanden ist. Wo eine Oberfläche existiert, steht der Bedienweg dort; die
> API-Aufrufe bleiben als Alternative für Skripte.

## 1. Überblick

| Wo | Dienste | Aufgabe |
|---|---|---|
| NAS (TrueNAS Scale, Intel N95, 8 GB) | NATS, Catalog (mit Web-UI), Analyzer, Hash-Worker, Matcher, Sorter, optional `encoder-qsv` | Broker, Datenbank, Ingest, Hashing, Duplikate, Einsortierung |
| Mac Mini (Apple M6) | Mac-App: Encoder und Hash-Worker (Kindprozesse) | AV1-/H.265-Encoding; beim Erstbestand zusätzliches Hashing |

Datenfluss: Dateien landen in `inbox/`. Der Analyzer übernimmt sie nach `work/<id>/`, prüft sie (Probe) und
lässt sie hashen. Der Matcher sucht Duplikate; eindeutige Videos gehen als Job in die Encoding-Queue. Der Mac
kodiert lokal und legt das Ergebnis nach `staging/<id>/`. Der Sorter sortiert es in `library/` ein und
verschiebt das Original nach `trash/`. Der Catalog speichert alle Events in `catalog.db` und zeigt den Stand in
der Web-UI. Alle Dateien liegen auf **einem** ZFS-Dataset (`videos`, `/data`), damit jedes Verschieben ein
atomares `rename` ist (Design-Doc 3.2). Die Pipeline löscht nie Dateien; „Löschen“ heißt `trash/`.

`<pool>`, die LAN-IP des NAS und der Name der Freigabe sind Platzhalter; echte Werte stehen nie im Repository.

## 2. Installation NAS (TrueNAS Scale)

Kurzweg: [`deploy/truenas/custom-app.yml`](../deploy/truenas/custom-app.yml) als Custom App einfügen (Schnellstart in [`deploy/truenas/README.md`](../deploy/truenas/README.md); dort nur den Block `x-settings` am Dateianfang anpassen). Ausführliche Befehle der klassischen Variante: [`deploy/truenas/README.md`](../deploy/truenas/README.md). Reihenfolge:

1. **[Nutzerschritt] Voraussetzungen:** TrueNAS Scale 24.10 oder neuer, iGPU aktiv (`ls /dev/dri` zeigt
   `renderD128`), Shell-Zugriff. Datasets `<pool>/videos` (ein Dataset, `recordsize` 1M) und `<pool>/apps/vp`
   (`16K`, bevorzugt SSD) anlegen, **keine** Unter-Datasets in `videos` (Abschnitt 2 der Teil-Anleitung).
2. **Rechte und SMB:** Benutzer `apps` (568:568), SMB-Benutzer für den Mac in der Gruppe `apps`, Freigabe auf
   `videos` (Abschnitte 3 und 4 der Teil-Anleitung). Die Ordnerstruktur aus Design-Doc 3.2 legt der Container
   `storage-init` mit [`init-storage.sh`](../deploy/truenas/init-storage.sh) an.
3. **Secrets:** `vp.env` aus [`vp.env.example`](../deploy/truenas/vp.env.example) erzeugen: je NATS-Benutzer
   ein bcrypt-Hash (Server) und ein Klartext-Passwort (Client), TLS-Zertifikate nach `apps/vp/tls/`, Catalog-
   Passwort mit `vp-catalog hash-password` ([`deploy/nats/README.md`](../deploy/nats/README.md), Abschnitte
   „Zugangsdaten“ und „TLS“). `vp.env` ist von Git ausgeschlossen und bleibt auf dem NAS.
4. **Custom App:** NATS-Konfiguration und Web-UI-Build auf das Dataset kopieren, `compose.yml` als Custom App
   installieren (Abschnitt 7 der Teil-Anleitung).
5. **Netzwerkzugriff** (Design-Doc 9 „Zugriff“, 11.1 „Netzwerk“):
   - NATS (4222) und Web-UI (`VP_UI_PORT`) sind nur an die LAN-IP des NAS gebunden (`VP_LAN_IP` in `vp.env`,
     nie `0.0.0.0`) und nur im lokalen Netz erreichbar. **Keine** Portfreigabe im Router.
   - Zugriff von außen ausschließlich über ein VPN auf Netzwerkebene, z. B. das VPN des Routers oder WireGuard
     auf TrueNAS. Die Anwendung braucht dafür nichts Eigenes und wird nie direkt ins Internet freigegeben.
     Die Einrichtung eines VPN ist nicht Teil dieses Handbuchs.
   - NATS läuft mit Benutzer und Passwort und, wo möglich, mit TLS (`nats-tls.conf`;
     [`deploy/nats/README.md`](../deploy/nats/README.md), Abschnitt „TLS“). Der Mac Mini verbindet sich im LAN
     oder über das VPN mit NATS.
   - **[Nutzerschritt] Prüfen:** Von außerhalb des LANs ohne VPN sind `http://<öffentliche IP>:<VP_UI_PORT>`
     und `<öffentliche IP>:4222` nicht erreichbar; mit VPN ist die Web-UI unter `http://<VP_LAN_IP>:<VP_UI_PORT>`
     erreichbar.
6. **Prüfen:**
   - `docker compose ps`: alle Dienste laufen, `storage-init` ist mit 0 beendet.
   - `curl -s http://127.0.0.1:8222/healthz` auf dem NAS liefert `{"status":"ok"}`.
   - Web-UI unter `http://<VP_LAN_IP>:<VP_UI_PORT>` erreichbar, Anmeldung mit `VP_CATALOG_USER`.
   - Die NAS-Dienste erscheinen mit Heartbeat (`GET /api/v1/services`, live über [Live-Stream](api/websocket.md)).
   - Quick Sync: `docker exec <hash-worker-container> vainfo` meldet HEVC-Profile mit `VAEntrypointVLD`.
     Durchsatz und Abweichung zu `vpdq` misst `python -m hash_service.measure`, Anleitung in
     [`measurements/hashing.md`](measurements/hashing.md).
     Fehlt es, dekodiert der Hash-Worker in Software (siehe Abschnitt 8).

## 3. Installation Mac Mini

Ausführlich: [`deploy/macos/README.md`](../deploy/macos/README.md). Kurzfassung, alles **[Nutzerschritt]**:

1. App aus dem CI-Artefakt `VideoPipeline-macos-arm64` (Workflow `macos-app`) nach `/Applications` kopieren; Gatekeeper
   (ad hoc signiert): Rechtsklick → Öffnen oder `xattr -dr com.apple.quarantine /Applications/VideoPipeline.app`.
2. SMB-Freigabe per autofs selbst einhängen, `signing_required=no` in `/etc/nsmb.conf`, wenn das NAS es zulässt
   (Design-Doc 3.3); den Einhängepunkt als **Storage root** eintragen. Die App prüft nur die Erreichbarkeit.
3. CA-Zertifikat des NAS auf den Mac kopieren; in den Einstellungen der App NATS-URL, CA-Datei, Benutzer und Passwörter
   (`encoder`, `hash-worker`; Schlüsselbund) eintragen, **Check NATS** und **Check storage** ausführen, speichern.
4. Ruhezustand und Neustart: `sudo pmset -a autorestart 1 womp 1`; für Betrieb ohne Aufsicht automatische Anmeldung
   (nicht mit FileVault) und **Open at login** (die App braucht eine angemeldete Sitzung).
5. Encoder-Schalter (und bei Bedarf Hash-Worker) einschalten. **Prüfen:** `encoder@<Host>` erscheint mit Heartbeat in der
   Dienstliste (Fähigkeiten und Profile siehe Heartbeat). Ohne Heartbeat: NATS-Erreichbarkeit, Zertifikat und Passwort prüfen
   (Abschnitt 8). Mount testen: `ls "<Storage root>"` muss `inbox`, `work`, `library` usw. zeigen.

Bestehende launchd-Installation: Migration siehe
[`deploy/macos/README.md`](../deploy/macos/README.md#migration-von-launchd). Fallback bis #286:
[`deploy/macos/legacy/README.md`](../deploy/macos/legacy/README.md) (veraltet).

**Nicht geprüft:** Der gesamte Mac-Teil (App, autofs, Ruhezustand, Dienste auf echter Hardware) ist noch ungeprüft,
siehe [#286](https://github.com/Tree4Free/video-pipeline/issues/286).

## 4. Erstbestand

Hintergrund und Rechnung: Design-Doc 6.7 (2.500 h Material für 10.000 Videos) und 13. Die Dauer hängt allein
von der Gesamtgeschwindigkeit des Mac ab (1× Echtzeit ≈ 104 Tage, 4× ≈ 26 Tage, 8× ≈ 13 Tage).

### 4.1 Vorlauf der Künstlerliste

Vor dem Erstbestand die Künstlerliste aufbauen, damit der Sorter nicht alles nach `_Unsortiert` schickt
(Design-Doc 7.2/7.3):

1. Dateien des Erstbestands nach `inbox/` legen (Unterordner sind erlaubt) und die Verarbeitung so lange
   anhalten, wie der Vorlauf dauert: Dienste pausieren (Abschnitt 4.5).
2. Vorlauf auslösen: in der UI auf der Seite **Künstler** oder per `POST /api/v1/artists/prerun`. Der Sorter liest nur
   die Dateinamen in der Inbox (rekursiv, nichts wird verschoben), sammelt Künstler aus Namen mit Trennzeichen und
   prognostiziert, wie viele Dateien nach dem Import in `_Unsortiert` landen würden; das Ergebnis liefert
   `GET /api/v1/artists/prerun`. Die Inbox wird als Momentaufnahme gelesen: Was während des Scans neu hinzukommt,
   fehlt im Ergebnis.

   Ohne laufende Pipeline lässt sich dieselbe Auswertung auf der Kommandozeile prüfen, auch mit einer Liste echter
   Dateinamen (eine Zeile je Datei, optional mit Ordner davor) und einer bekannten Künstlerliste (Design-Doc 15):

   ```bash
   vp-sorter prerun --dir /data/inbox
   vp-sorter prerun --names dateinamen.txt --artists kuenstler.json --json
   ```

   `--artists` nimmt `.txt` (ein Name je Zeile) oder `.json` (Namen oder `{"name": …, "aliases": […]}`), `--config`
   eine Sorter-Konfiguration als JSON, `--json` gibt den Payload von `vp.artist.prerun_completed` aus.
3. Kandidaten prüfen, Aliasse pflegen und zusammenführen (Seite **Künstler**; per API
   `POST /artists/{artist_id}/merge`, `POST /artists/{artist_id}/aliases`), dann die geprüfte Liste übernehmen
   (`POST /artists/import`): Neue Künstler legt der Sorter an (`vp.artist.added`, `source: import`), Aliasse zu
   bestehenden Künstlern der Catalog (`vp.artist.alias_added`).
4. Namensregeln testen: `POST /api/v1/settings/sorter/test` zeigt, wie ein Dateiname zerlegt würde.

Pfade, Rollen und Antworten stehen in [`api/openapi.yaml`](api/openapi.yaml) und
[`api/README.md`](api/README.md).

### 4.2 Zusätzlicher Hash-Worker auf dem Mac

Das Hashing auf dem schwachen NAS kann zum Engpass werden. Auf dem Mac läuft dafür ein zusätzlicher
Hash-Worker als Kindprozess der Mac-App (Design-Doc 11.2/13, [`deploy/macos/README.md`](../deploy/macos/README.md) Abschnitt 6):

- Er ist ein weiterer Verbraucher der Work-Queue `VP_HASH`; JetStream verteilt die Aufträge.
- Starten und stoppen (nach dem Erstbestand) mit dem Schalter des Hash-Workers in der Menüleisten-App.
- Er braucht den NATS-Benutzer `hash-worker` und Zugriff auf `storage_root` über SMB.
- Der Mac teilt sich die CPU mit dem Encoder: Läuft der Hash-Worker, sinkt die Encoding-Geschwindigkeit.
  Ihn darum nur betreiben, solange viele Videos auf den Hash warten.

### 4.3 Speed-Stufe wählen

Die Speed-Stufe der AV1-Profile (`speed`, `parallel_jobs`) bestimmt Dauer und Dateigröße
(Design-Doc 6.3/6.7, Konfigurationsschema [`schemas/config/encoder.schema.json`](../schemas/config/encoder.schema.json)).
Entscheidungsgrundlage ist das Messprotokoll [`measurements/encoder.md`](measurements/encoder.md) (Benchmark
`vp-encoder bench`, Anleitung [`tools/bench-encoder/README.md`](../tools/bench-encoder/README.md)). **Die
Messung steht aus** (**[Nutzerschritt]**, Issue #167); bis dahin gilt der Standard aus dem Schema.
Möglich ist, den Erstbestand mit einer schnelleren Stufe zu kodieren und danach auf die langsamere
umzustellen. Die Änderung läuft über die Seite **Einstellungen** (per API `PUT /api/v1/settings/{key}`,
Versionsverlauf siehe Abschnitt 6.4).

### 4.4 Beobachtung unter Volllast

Der Speicher des NAS (8 GB) ist die knappste Ressource (Design-Doc 11.1/13). In den ersten Tagen beobachten:

- **RAM und Container:** `docker stats` auf dem NAS; Limits laut Design-Doc 11.1 (Matcher 1,5 GB, Hash-Worker
  512 MB, Rust-Dienste 128–256 MB, NATS 256 MB). Werden Container wegen Speichermangel beendet (`docker
  inspect` zeigt `OOMKilled`), die ARC begrenzen
  ([`deploy/truenas/README.md`](../deploy/truenas/README.md) Abschnitt 11).
- **Plattenplatz:** Füllstand von `videos` (`work/` und `staging/` wachsen, wenn der Sorter hinterherhinkt;
  `trash/` wächst mit jedem fertigen Video, bis es geleert wird) und von `apps/vp` (NATS-Streams, `catalog.db`).
- **Dienste:** Status `degraded` im Heartbeat (z. B. Freigabe am Mac nicht erreichbar, Abschnitt 8) und
  Warteschlangen: `nats --user admin stream ls` zeigt die Größe von `VP_HASH` und `VP_ENCODE`
  ([`deploy/nats/README.md`](../deploy/nats/README.md)).
- **Dauer hochrechnen:** nach ein bis zwei Tagen die fertigen Videominuten pro Tag ablesen und gegen die
  Tabelle in Design-Doc 6.7 halten.

### 4.5 Pausieren und Fortsetzen

Dienste einzeln anhalten: Seite **Services**, Schaltfläche **Pausieren** bzw. **Fortsetzen** je Instanz;
pausierte Instanzen tragen die Kennzeichnung `paused`. Per API: `POST /api/v1/services/{instance}/pause` und
`…/resume` (Command `vp.service.pause`/`resume`). Die Pipeline soll Neustarts,
Updates und Ruhezustand des Mac ohne Datenverlust überstehen (Design-Doc 13); ein nicht abgeschlossener Job
bleibt in der Queue. Das ist auf echter Hardware noch nicht getestet (M7, Fehlertests).

## 5. Laufender Betrieb

- **Inbox befüllen:** Dateien nach `inbox/` legen (SMB oder lokal auf dem NAS). Der Watcher läuft nur auf dem
  NAS (Design-Doc 5.1).
- **Duplikate:** Treffer erscheinen auf der Seite **Duplikate**; Fall öffnen, Vergleich ansehen und unter
  **Entscheidung** eine Aktion wählen (per API `POST /api/v1/duplicates/{duplicate_id}/resolve`). Nichts wird automatisch gelöscht. Ein
  verworfenes Duplikat oder eine ersetzte Bestandsdatei geht nach `trash/`.
- **Rejects:** Abgewiesene Dateien liegen unter `rejected/<id>/`; auf der Seite **Rejects** erneut versuchen
  (**Erneut versuchen**, API `POST /rejects/{reject_id}/retry`) oder in den Papierkorb legen (API `…/trash`).
- **Unsortiert:** Dateien ohne eindeutigen Künstler liegen in `library/_Unsortiert/`. Zuordnung auf der Seite
  **Unsortiert** (**Zuordnen**, Vorschläge je Künstler bestätigen; API `POST /unsorted/{video_id}/assign` bzw.
  `POST /unsorted/suggestions/confirm`).
- **Ohne Künstler abweisen:** Mit `sorter.unorganized_fallback: false` (Einstellungen → Sorter) landen Videos ohne erkannten Künstler nicht in `_Unsortiert`, sondern als Reject `SORT_NO_RULE` in `rejected/<id>/`; das Original bleibt in `work/<id>/`. **Erneut versuchen** (`vp.job.retry`, Stufe `sort`) legt die Datei zurück nach `staging/<id>/` und sortiert sie mit der aktuellen Konfiguration und Künstlerliste neu, z. B. nach dem Anlegen des Künstlers; passt weiter keine Regel, entsteht ein neuer Reject und der alte gilt als `RETRIED`. Der alte Marker bleibt als `staging/<id>/sort.<command_id>.rejected.json` erhalten. Marker aus der Zeit vor #212 lassen sich nicht wiederholen (nur ein Log-Eintrag). **In den Papierkorb** nimmt das Original aus `work/<id>/` als eigenen Eintrag (Art `original`) mit; beide Einträge sind einzeln wiederherstellbar. Ist das Original zwischenzeitlich verschwunden, bleibt der Reject-Eintrag bestehen und der Sorter loggt nur eine Warnung.
- **Papierkorb:** Originale und verworfene Dateien liegen in `trash/<id>/`. Wiederherstellen auf der
  Seite **Papierkorb** (**Wiederherstellen**, API `POST /trash/{trash_id}/restore`). **Endgültig gelöscht wird nur
  dort bzw. über `POST /trash/{trash_id}/purge` und `POST /trash/purge`** (Command `vp.trash.purge`, Design-Doc 7.4). Ein automatisches Leeren ist standardmäßig aus.
- **Event-Log:** Seite **Event-Log** (API `GET /api/v1/events`); Event-Log, Dashboard und Services aktualisieren sich live über den [Live-Stream](api/websocket.md).
- **Konfiguration** nur über die Einstellungen ändern (Abschnitt 6.4), nicht in den Containern.

## 6. Updates

### 6.1 Images (NAS)

Tags und Reihenfolge laut [`deploy/README.md`](../deploy/README.md) und Abschnitt 10 der
[TrueNAS-Anleitung](../deploy/truenas/README.md):

1. `VP_VERSION` in `vp.env` auf den neuen Tag setzen (`latest`, `main`, `sha-<commit>` oder Release-Version).
2. Zuerst NATS und Catalog (der Catalog gleicht die Streams an die Referenz an), danach Analyzer, Sorter,
   Matcher, zuletzt Hash-Worker/Encoder: `docker compose pull && docker compose up -d`.
3. Danach Web-UI und Heartbeats aller Dienste prüfen (Abschnitt 2, Punkt 5). Dienste akzeptieren mindestens die
   aktuelle und die vorherige Schema-Version (Design-Doc 11.1).

**Umstieg von v0.6 auf v0.7** (Ablage vor dem Encoding, optionales Encoding): nicht einfach die Images tauschen, sondern der Anleitung [`deploy/upgrade-v0.7/README.md`](../deploy/upgrade-v0.7/README.md) folgen (Pipeline leerfahren, NATS-Rechte, Mac-App, `vp-catalog rebuild`).

### 6.2 Mac-App aktualisieren

Neues CI-Artefakt `VideoPipeline-macos-arm64` laden, die App beenden, die neue `VideoPipeline.app` nach
`/Applications` kopieren und starten ([`deploy/macos/README.md`](../deploy/macos/README.md) Abschnitt 8); die
Einstellungen bleiben erhalten. Vor dem Update den Encoder pausieren (Abschnitt 4.5) und laufende
Jobs abwarten oder abbrechen (`POST /videos/{video_id}/jobs/cancel`).

### 6.3 Nach TrueNAS-Updates

TrueNAS-Updates können Kernel und GPU-Treiber ändern (Design-Doc 11.1, 13):

1. `ls -l /dev/dri` und `stat -c %g /dev/dri/renderD128`: Gerät und GID unverändert? Sonst `VP_RENDER_GID`
   anpassen.
2. **`vainfo` im Hash-Worker-Container wiederholen** (HEVC mit `VAEntrypointVLD`).
3. Schlägt es fehl, dekodiert der Hash-Worker in Software; der Mac-Worker (4.2) gleicht das aus.

### 6.4 Konfigurationsänderungen

Die Konfiguration liegt im KV-Bucket `vp-config` und wird nur vom Catalog geschrieben. Änderungen laufen über die
Seite **Einstellungen** (API `PUT /api/v1/settings/{key}`); der **Verlauf** (API `GET …/history`) erlaubt, einen
früheren Stand mit **Wiederherstellen** zurückzuholen (API `POST …/history/{revision}/restore`). Die Dienste übernehmen neue Werte per Event
`vp.config.changed`. Die Schemas stehen unter [`schemas/config/`](../schemas/config).

### 6.5 Matcher-Indextyp ändern

Der Matcher hält die Frame-Hashes in einem FAISS-Index. Der Typ steht in `VP_MATCHER_INDEX`
(Vorgabe `multihash:16x16`; Alternativen `hash:20` oder z. B. `multihash:8x24`). Das ist eine Deploy-
Entscheidung, keine Einstellung zur Laufzeit; Hintergrund und Messwerte stehen in Design-Doc 5.4 und
[`docs/measurements/index.md`](measurements/index.md).

1. In `compose.yml` die Zeile `VP_MATCHER_INDEX` beim Matcher einkommentieren und in `vp.env` setzen.
2. Matcher neu starten. Passt der gespeicherte Snapshot nicht zum Typ (oder ist er im alten Format v1), wird
   er verworfen und der Index **vollständig aus `catalog.db` neu aufgebaut**; bis dahin meldet der Matcher
   `degraded` und verarbeitet keine Videos. Der Snapshot im Verzeichnis `matcher/` unter `/state` wird
   danach neu geschrieben. Ein ungültiger Wert für `VP_MATCHER_INDEX` bricht den Start ab.

## 7. Backup und Restore

Vollständige Anleitung mit Protokoll des Restore-Tests: [`backup.md`](backup.md). Kurzfassung:

| Was | Wie | Wo |
|---|---|---|
| `catalog.db` | täglicher SQLite-Online-Backup-Lauf im Catalog (`catalog-<ts>.db`, mit `integrity_check` geprüft) | `apps/vp/catalog/backups` |
| KV-Bucket `vp-config` | JSON-Export im selben Lauf (`vp-config-<ts>.json`) | dasselbe Verzeichnis |
| NATS-Datenverzeichnis | ZFS-Snapshot von `apps/vp` (absturzkonsistent) | TrueNAS |
| Medien (`videos`) | ZFS-Snapshot, Replikation nach Wunsch | TrueNAS |
| Matcher-Snapshot (`apps/vp/matcher`) | nicht gesondert gesichert; aus `vpdq_frames` neu aufbaubar (#143) | – |
| `vp.env`, TLS-Schlüssel | von Hand, getrennt und verschlüsselt, nie ins Repository | außerhalb des Repositories |

- **Rotation:** je Art bleiben die `VP_CATALOG_BACKUP_KEEP` (Standard 7) neuesten Dateien; der Abstand beträgt
  `VP_CATALOG_BACKUP_INTERVAL_H` (Standard 24 h), der erste Lauf folgt 5 Minuten nach dem Start. Fehler werden
  als `ERROR` geloggt, der Dienst läuft weiter. Ohne `VP_CATALOG_BACKUP_DIR` ist das Backup aus; die TrueNAS-
  Compose-Datei setzt es.
- **Einmalig vor einem Update:** `docker compose exec catalog vp-catalog backup --out /var/lib/vp/backups`.
- **ZFS-Snapshots einrichten (Empfehlung):** `apps/vp` stündlich (48 Stunden, dazu täglich 14 Tage), `videos`
  täglich (14 Tage, dazu wöchentlich 8 Wochen); **[Nutzerschritt]** unter *Data Protection → Periodic Snapshot
  Tasks*. Gegen Pool-Verlust zusätzlich auf ein zweites System replizieren (nicht Teil der Pipeline).
- **Restore:** vor jedem Restore `docker compose stop catalog`.
  (a) `catalog.db` aus einer Sicherung zurückkopieren (alte Datei und `-wal`/`-shm` beiseitelegen, Besitzer
  568:568), (b) `vp-config` aus dem JSON mit `nats kv put` zurückspielen, (c) Fachtabellen bei Bedarf mit
  `docker compose run --rm --no-deps catalog rebuild --sorter-config <sorter.json>` aus dem Event-Log neu
  aufbauen. Die genauen Befehle stehen in [`backup.md`](backup.md) Abschnitt 3. Ohne jede Sicherung: (d) `vp-catalog replay` aus dem NATS-Stream, ebenda.
- **Grenze:** Ohne jede Datenbanksicherung geht der Versionsverlauf der Einstellungen (`config_revisions`) verloren, und `replay` kann nur zurückholen, was `VP_EVENTS` noch hält ([`backup.md`](backup.md) Abschnitt 3 (d)). Darum die Sicherungen regelmäßig prüfen.
- **Geprüft:** Backup und Neuaufbau lokal (Test `cargo test -p vp-catalog --test backup`, Protokoll in
  [`backup.md`](backup.md) Abschnitt 4). **Nicht geprüft:** `vp-config`-Export gegen echtes NATS sowie der
  gesamte Ablauf auf dem NAS (ZFS-Snapshots, Compose-Variablen); diese Schritte sind **[Nutzerschritt]**.
- **Restore-Probe auf dem NAS:** einmal nach der Installation eine Sicherung in ein Testverzeichnis
  zurückspielen und die Zeilenzahlen von `events` und `videos` mit der laufenden Datenbank vergleichen
  (**[Nutzerschritt]**).

## 8. Fehlerbehebung

| Symptom | Ursache | Lösung |
|---|---|---|
| Encoder `degraded`, nimmt keine Jobs an | SMB-Freigabe am Mac nicht erreichbar (Ruhezustand, Netz, Anmeldung) | Mount prüfen (`ls "$VP_STORAGE_ROOT"`), autofs neu laden (`sudo automount -cv`); der Encoder macht von selbst weiter ([`deploy/macos/README.md`](../deploy/macos/README.md) Abschnitt 3) |
| Encoder fehlt in der Dienstliste | NATS nicht erreichbar, falsches Passwort oder CA, Dienst nicht gestartet | In der App „Check NATS“ und „Show Logs…“ (Datei `~/Library/Logs/VideoPipeline/encoder.log`); NATS-URL, Benutzer, Passwort und CA-Datei in den Einstellungen prüfen |
| Encoder ohne Profile | `ffmpeg` oder `SvtAv1EncApp` nicht gefunden | Werkzeugpfade (`--ffmpeg`, `--svtav1`) prüfen; `build-svtav1-essential.sh`; xav siehe [`encoder/xav.md`](encoder/xav.md) |
| Hash-Worker langsam, `vainfo` ohne Profile | `/dev/dri` fehlt, falsche `VP_RENDER_GID`, Treiber nach Update | Abschnitt 6.3; Rückfall ist Software-Dekodierung |
| Start scheitert an `/dev/dri/renderD128` | iGPU im BIOS aus | iGPU aktivieren oder Geräteeintrag bei `hash-worker` entfernen ([`deploy/truenas/README.md`](../deploy/truenas/README.md) Abschnitt 13) |
| Matcher startet nicht (Sperre `matcher.lock`) | Eine zweite Matcher-Instanz hält die Sperre in `/state` | Genau **eine** Matcher-Instanz betreiben (Design-Doc 5.4); die andere stoppen. `matcher.lock` nicht löschen, solange ein Prozess läuft |
| Log-Level lässt sich nicht ändern | Rust-Dienste lesen `RUST_LOG`, die Python-Dienste (`hash-worker`, `matcher`) `VP_LOG_LEVEL` | Die jeweils passende Variable in der Env-Datei setzen und den Dienst neu starten |
| Hash-Dienst `degraded` mit „Hintergrund-Task … ausgefallen“ | Heartbeat- oder Pause-Task der Laufzeit ist mit einer Ausnahme beendet (Log `background task failed`) | Log prüfen, Dienst neu starten |
| Videos hängen in einem Zustand | Job verloren oder Dienst während des Jobs abgestürzt | Erneut anstoßen: Seite **Videos** → Video öffnen → **Erneut versuchen** (API `POST /api/v1/videos/{video_id}/jobs/retry`, Command `vp.job.retry`). Abbrechen: Video öffnen → **Abbrechen** (API `POST /api/v1/videos/{video_id}/jobs/cancel`, Command `vp.job.cancel`) |
| Catalog `degraded`, Fortschritt in der UI steht still | Die Projektion hängt an einem Event (dauerhafter Datenbank- oder Projektionsfehler; ab 3 Fehlversuchen über mindestens 60 s), der Grund steht im Heartbeat (`status_detail`) | Catalog-Log prüfen (`projection failed`), Platz und Rechte von `catalog.db` prüfen; bei defektem Event `vp-catalog rebuild` (Catalog gestoppt), siehe [`backup.md`](backup.md) Abschnitt 3. Nach Erholung meldet der Catalog wieder `running` |
| Live-Ansicht lückenhaft, Fehler `replay_truncated` | Nachholen nach einem Verbindungsabbruch umfasst mehr als 1000 Events | Die UI lädt per REST nach (`GET /api/v1/events`), siehe [Live-Stream](api/websocket.md) |
| Datenbank fehlt, ist beschädigt oder passt nicht zu den Dateien | Dateisystemfehler, falscher Restore | Zuerst die letzte Sicherung zurückspielen, danach bei Bedarf `rebuild` (Catalog gestoppt, aus dem Event-Log); Befehle in [`backup.md`](backup.md) Abschnitt 3 |
| `storage-init` bricht ab („anderen Dateisystem“) | Unter-Datasets in `videos` | Ein Dataset verwenden |
| `permission denied` unter `/data`, Mac-Dateien nicht lesbar | UID/GID, Modus oder SMB-Gruppe falsch | `apps:apps`, Modus `2775`, SMB-Benutzer in Gruppe `apps` |
| Platte voll (`videos`) | `trash/`, `work/` oder `staging/` wachsen | `trash/` über die UI leeren (endgültig nur dort). Wächst `staging/`, läuft der Sorter nicht: Sorter-Log prüfen. Nie von Hand in `work/` oder `staging/` löschen |
| Platte voll (`apps/vp`) | NATS-Streams oder `catalog.db` wachsen | Streamgrößen prüfen (`nats stream ls`), Platz schaffen oder Dataset erweitern |
| Container beendet (`OOMKilled`) | RAM des NAS knapp | Abschnitt 4.4, ARC begrenzen |
| NATS startet nicht, `variable is not set` | Passwort-Variable fehlt oder `$` im Hash falsch gequotet | `vp.env` mit `vp.env.example` vergleichen; [`deploy/nats/README.md`](../deploy/nats/README.md) Abschnitt „Zugangsdaten“ |
| Port nicht erreichbar | `VP_LAN_IP` falsch | Muss die NAS-IP sein; Ports sind nie auf `0.0.0.0` gebunden |
| UI-Anmeldung gesperrt (429) | Mehr als 5 Fehlversuche in 60 s | 60 s warten (`Retry-After`) |
| Namen mit Umlauten falsch einsortiert | NFD/NFC zwischen macOS und Linux | Der Sorter normalisiert auf NFC (Design-Doc 3.3); Originalnamen nicht auf dem Mac umbenennen |

## 9. Verifikation dieses Handbuchs

Lokal geprüft: alle relativen Links und Überschriften-Anker in `docs/**/*.md` und `deploy/**/README.md`
(`python tools/check_docs.py`). Befehle und Abläufe auf echter Hardware sind **nicht** geprüft; die
Teil-Anleitungen sammeln das Ergebnis des ersten echten Laufs. Als **[Nutzerschritt]** gelten: Installation
NAS und Mac (Abschnitte 2 und 3), Messung der Speed-Stufe (4.3), ZFS-Snapshots und Restore-Probe (7), VPN-Prüfung des Netzwerkzugriffs (2, Punkt 5).
