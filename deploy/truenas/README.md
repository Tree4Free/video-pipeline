# TrueNAS-Scale: Custom App (Compose)

## Schnellstart: eine Datei, zwei Ordner

[`custom-app.yml`](custom-app.yml) enthält alle Dienste samt Einstellungen und der NATS-Konfiguration. Sie brauchen weder `vp.env` noch weitere Dateien aus dem Repository.

1. Zwei Datasets anlegen (**keine Unter-Datasets** darunter): `<pool>/videos` (die Videos, `recordsize` 1M) und `<pool>/apps/vp` (Datenbank, NATS-Daten, Index; `recordsize` 16K).
2. Die Datei `custom-app.yml` öffnen und **nur den Block `x-settings` am Dateianfang** anpassen; weiter unten wird per Alias darauf verwiesen, dort ist nichts zu ändern:

   | Eintrag | Bedeutung |
   |---|---|
   | `videos-dataset` | Dataset für die Videos (gemountet nach `/data`) |
   | `apps-dataset` | Dataset für Datenbank/Config |
   | `apps-nats`, `apps-catalog`, `apps-matcher` | Unterordner des App-Datasets, **immer** `<apps-dataset>/nats` usw. (ein Alias kann keinen Pfad zusammensetzen; ein Test prüft die Übereinstimmung) |
   | `lan-ip` | LAN-IP des NAS (NATS-Port und Web-UI) |
   | `render-gid` | GID der Gruppe `render` (`stat -c %g /dev/dri/renderD128`) |
   | `web-password-hash` | Hash des Web-UI-Passworts (Befehl steht als Kommentar am Eintrag, `$` doppelt) |
   | `passwords` | acht NATS-Passwörter, je Dienst eines (`pw-`-Präfix, siehe Kommentar) |

3. *Apps → Discover Apps → Custom App → Install via YAML*, Inhalt einfügen, installieren. Der Dienst `storage-init` legt alle Unterordner an und setzt die Rechte (UID/GID 568).
4. Prüfen: UI unter `http://<LAN-IP>:8080`, NATS für den Mac unter `nats://<LAN-IP>:4222` (Benutzer `encoder`, Passwort `passwords.encoder` aus `x-settings`).

Die Datei ist **generiert** (`python3 deploy/truenas/gen_custom_app.py` aus `custom-app.template.yml`, `deploy/nats/nats.conf` und `init-storage.sh`); ein Test prüft, dass sie aktuell ist. **Update:** Aus einer neuen `custom-app.yml` nur den eigenen `x-settings`-Block in die neue Datei übernehmen. Der TrueNAS-Editor kann Aliase beim Speichern auflösen; die Werte bleiben dann trotzdem korrekt. Ohne TLS: Passwörter gehen im LAN im Klartext über die Leitung, NATS ist nur an die LAN-IP gebunden (Zugriff von außen nur über VPN, Design-Doc 11.1). Für TLS und die übrigen Details der klassischen Variante weiter unten lesen.

---

# Klassische Variante: `compose.yml` mit `vp.env` und TLS

Betrieb der Pipeline auf dem NAS (Design-Doc 11.1, 3.2, 3.3). Enthalten:

| Datei | Zweck |
|---|---|
| `compose.yml` | Stack: NATS, Catalog (mit Web-UI), Analyzer, Hash-Worker, Matcher, Sorter, optional `encoder-qsv` (Profil `qsv`) |
| `vp.env.example` | alle Variablen mit Platzhaltern; als `vp.env` kopieren (von Git ausgeschlossen) |
| `init-storage.sh` | legt die Ordnerstruktur aus 3.2 an (läuft im Container `storage-init`, alternativ in der TrueNAS-Shell) |
| `tests/` | pytest: prüft Compose-Datei und Init-Skript |

> **Ungetestet auf echter Hardware.** Compose-Datei und Skript sind lokal validiert
> (`docker compose config`, pytest). Datasets, SMB, Quick Sync und der Start auf TrueNAS sind
> noch nicht erprobt (Quick-Sync-Test: Issue #26). Die verwendete TrueNAS-Version (Scale mit
> Docker-Apps, ab 24.10 „Electric Eel“) ist nach dem ersten echten Lauf hier einzutragen.

## 1. Voraussetzungen

- TrueNAS Scale mit Docker-basierten Apps (24.10 oder neuer), Zugriff auf die Shell.
- Intel-iGPU mit Quick Sync (für `hash-worker` und optional `encoder-qsv`); ohne sie dekodiert der Hash-Worker in Software.
- Mac im selben LAN (Encoder), erreichbar über NATS (Port 4222) und SMB.

## 2. Datasets anlegen

| Dataset | Zweck | recordsize | compression |
|---|---|---|---|
| `<pool>/videos` | **ein** Dataset für `inbox`, `work`, `staging`, `library`, `duplicates`, `rejected`, `trash` (atomare `rename`, Design-Doc 3.2) | `1M` | `lz4` |
| `<pool>/apps/vp` | NATS-Daten, `catalog.db`, Index-Snapshot, TLS-Dateien | `16K` (SQLite; Design-Doc 11.1) | `lz4` |

Unterordner in `apps/vp`: `nats`, `nats-config`, `catalog`, `matcher`, `tls`.

```sh
mkdir -p /mnt/<pool>/apps/vp/{nats,nats-config,catalog,matcher,tls}
chown -R 568:568 /mnt/<pool>/apps/vp/{nats,catalog,matcher}
```

Der NATS-Container läuft als 568: `tls/server-key.pem` muss für 568 lesbar sein (`chgrp 568` und Modus `0640`, nie weltlesbar).

Optional: `apps/vp/catalog` als eigenes Dataset mit `16K` und den Rest (`nats`, `matcher`) mit `128K`, da NATS-Daten und Index-Snapshot größere Records bevorzugen.

`apps/vp` bevorzugt auf SSD-Pool legen und regelmäßig per ZFS-Snapshot sichern (*Data Protection → Periodic Snapshot Tasks*; ergänzt das SQLite-Backup, siehe [docs/backup.md](../../docs/backup.md)).
**Keine Unter-Datasets** für `videos` anlegen: sonst wird jedes Verschieben zu Kopieren + Löschen.

## 3. Benutzer und Rechte

Zusammenhängende Anleitung mit Prüfschritten und Checkliste: [`docs/truenas-permissions.md`](../../docs/truenas-permissions.md).

- Container laufen als UID/GID **568:568** (TrueNAS-Benutzer `apps`), fest in `compose.yml` (`VP_UID`/`VP_GID`).
- `videos` gehört `apps:apps`; der Init-Container setzt die Ordner auf Modus `2775` (setgid), damit per SMB geschriebene Dateien die Gruppe `apps` behalten, und repariert bei jedem Start die Inbox (siehe „Inbox-Reparatur beim Start“).
- SMB-Benutzer des Mac (*Credentials → Local Users*): Mitglied der Gruppe `apps`. Auf dem Dataset `videos` (ACL-Typ POSIX oder NFSv4) braucht die Gruppe `apps` Schreibrechte, damit vom Mac geschriebene Dateien für die Container les- und verschiebbar bleiben.

### Inbox-Rechte (SMB)

Der Analyzer (UID 568) **verschiebt** Dateien per `rename` aus `inbox/` nach `work/`. Dafür braucht die Gruppe `apps`
Schreib- und Suchrecht auf **jedem** Inbox-Unterordner, auch auf denen, die der Mac per SMB neu anlegt. Gehört so ein Ordner
dem SMB-Benutzer und hat Modus `0755` (Samba-Standard: das setgid-Bit von `inbox/` vererbt nur die Gruppe, nicht `g+w`),
darf der Dienst darin nichts entfernen. OpenZFS meldet das als `Operation not permitted (os error 1)` (`EPERM`), nicht
als `EACCES`. Typisches Bild: Dateien direkt in `inbox/` werden übernommen, Dateien in Unterordnern nicht.

Prüfen: `ls -ln /mnt/<pool>/videos/inbox` (fremde UID, `drwxr-sr-x` an den betroffenen Unterordnern) und
`getfacl <ordner>` bzw. `nfs4xdr_getfacl <ordner>`. Der Analyzer loggt je Ordner einmal
`inbox ingest blocked by file permissions` (Felder `op`, `from`, `to`, `parent_uid`, `parent_mode`, `process_uid`, `hint`)
und meldet `degraded` mit Grund `inbox_permission`; das Feld `hint` nennt die wahrscheinliche Ursache.

- **NFSv4-ACL (TrueNAS-Standard für SMB-Datasets):** *Datasets → videos → Edit ACL*: `owner@`, `group@` und die Gruppe `apps`
  mit *Modify* und Vererbung (Dateien + Ordner); einmalig *Apply permissions recursively*. Freigabe-Zweck „Default share“,
  ohne zusätzliche `create mask`.
- **POSIX-ACL:** in den *Auxiliary Parameters* der Freigabe `force group = apps`, `create mask = 0664`,
  `directory mask = 2775` (alternativ `inherit permissions = yes`); Default-ACL `setfacl -R -d -m g:apps:rwx <videos>`.
- Kein Sticky-Bit an `inbox/` und den Unterordnern (`chmod -t`). Einfache Alternative: `force user = apps`, dann gehören
  alle neuen Dateien UID 568.
- Bestehende Ordner reparieren: `chgrp -R apps` und `chmod -R g+rwX` auf `inbox/` (bzw. ACL rekursiv anwenden).
- Danach ist **kein Neustart** nötig: Der Analyzer versucht es spätestens nach 10 Minuten erneut, und sobald eine Datei
  eines Ordners durchgeht, werden die übrigen Dateien dieses Ordners sofort nachgezogen.
- `chmod 2775` aus `storage-init` kann auf einem NFSv4-ACL-Dataset mit `aclmode=restricted` scheitern; dann die ACL über
  die Oberfläche setzen.

### Inbox-Reparatur beim Start (storage-init)

Bei jedem Start der App läuft `storage-init` als root und repariert **nur unter `inbox/`** die Rechte vorhandener Einträge, die für die Container nicht beschreibbar sind (typisch: per SMB/Finder angelegte Unterordner mit Besitzer des Mac-Benutzers und Modus `0755`):

- Gruppe `apps` (568) und `g+rwx` plus setgid auf Ordnern, `g+rw` auf Dateien, jeweils nur dort, wo es fehlt (zweiter Lauf ändert nichts).
- Der Besitzer bleibt unverändert. Es wird nie gelöscht oder verschoben; Symlinks und fremde Mounts in der Inbox werden nicht verfolgt.
- Die Reparatur ist auf 120 s begrenzt (`VP_INBOX_REPAIR_TIMEOUT`); der Rest folgt beim nächsten Start. Fehler werden nur geloggt, der Start wird nie blockiert.

**Grenzen:**

- Die Reparatur wirkt nur **beim Start**. Was danach per SMB entsteht, ist nur dann für die Container verschiebbar, wenn die SMB-Freigabe passt (`force group = apps`, `create mask = 0664`, `directory mask = 2775` bzw. vererbte ACL); sonst genügt ein Neustart der App.
- **NFSv4-ACL-Datasets** (TrueNAS-Standard für SMB-Freigaben): Das Skript erkennt sie an den Mount-Optionen und ändert nur die Gruppe, nicht die Modusbits (`chmod` würde die ACL umschreiben bzw. bei `aclmode=restricted` scheitern). Hier ist die ACL in der TrueNAS-UI der richtige Weg: Gruppe `apps` mit „Modify“ und Vererbung, „Apply permissions recursively“.
- **Standard-ACL für neue Ordner** (`setfacl -d`) wird nur versucht, wenn `setfacl` vorhanden und das Dataset kein NFSv4 ist. Das ausgelieferte `alpine:3.22` enthält `setfacl` nicht, der Schritt wird dann übersprungen. Auf POSIX-ACL-Datasets auf dem Host: `setfacl -R -d -m g:apps:rwx /mnt/<pool>/videos/inbox`.
- Abschalten mit `VP_INBOX_REPAIR=off` (Umgebungsvariable des Dienstes `storage-init`, in `compose.yml` per `environment` nachrüstbar).

Die Log-Zeilen `init-storage: inbox: …` stehen in den App-Logs des Dienstes `storage-init` und nennen, was getan oder übersprungen wurde. Nicht auf echter TrueNAS-Hardware geprüft (#96).

## 4. SMB-Freigabe für den Mac

1. *Shares → SMB → Add*: Pfad `/mnt/<pool>/videos`, Zweck „Default share“ bzw. „Multi-user“.
2. Hinweise (Design-Doc 3.3):
   - **SMB-Signing:** auf macOS oft aktiv und bremst; falls NAS es zulässt, auf dem Mac `/etc/nsmb.conf` mit `signing_required=no`.
   - **Apple SMB2/3 Protocol Extensions:** einschalten, wenn der Mac die Freigabe per Finder/`mount_smbfs` nutzt (bessere Metadaten/Dateinamen-Behandlung); der native Encoder braucht sie nicht zwingend. Bei Problemen mit Dateinamen testweise ausschalten.
   - **Unicode:** macOS liefert Namen ggf. als NFD; der Sorter normalisiert nach NFC. Der Encoder schreibt nur eigene Namen (`out.mp4`).
   - Dateisystem-Events über SMB sind unzuverlässig: der Inbox-Watcher läuft ausschließlich auf dem NAS.

## 5. Quick Sync prüfen

```sh
ls -l /dev/dri                       # renderD128 muss existieren
stat -c %g /dev/dri/renderD128       # GID der Gruppe render -> VP_RENDER_GID
getent group render
```

Nach dem Start:

```sh
docker exec <hash-worker-container> vainfo
```

Erwartet: Profile für HEVC (und, je nach iGPU, AV1) mit `VAEntrypointVLD`. Fehlt etwas, dekodiert der Hash-Worker in Software (der Mac-Worker gleicht das beim Erstbestand aus). Fehlt `/dev/dri` ganz, kann `compose.yml` nicht starten: Geräteeintrag bei `hash-worker` entfernen.

## 6. Secrets erzeugen

```sh
cp vp.env.example vp.env
# NATS-Passwörter je Service (Klartext für den Client):
openssl rand -base64 24
# bcrypt-Hash für den Server (je Service einmal):
docker run --rm -it natsio/nats-box nats server passwd
```

- Je Service **zwei** Variablen: `VP_NATS_<SERVICE>_PASSWORD` (bcrypt-Hash, für den Server) und `VP_NATS_<SERVICE>_CLIENT_PASSWORD` (Klartext, für den Client). Hashes enthalten `$`: in `vp.env` in einfache Anführungszeichen setzen; Details in `deploy/nats/README.md`.
- TLS: Zertifikat `server.pem`, Schlüssel `server-key.pem` und `ca.pem` nach `apps/vp/tls/` (Erzeugung siehe `deploy/nats/README.md`, Abschnitt „TLS“). Für Tests ohne TLS: `VP_NATS_CONFIG=nats.conf` und `VP_NATS_URL=nats://nats:4222`.
- Catalog-Passwort: `docker run --rm -i <image>/catalog hash-password` (Eingabe über stdin), Ergebnis in `VP_CATALOG_PASSWORD_HASH`.
- **Keine echten Secrets einchecken**; `deploy/truenas/vp.env` ist in `.gitignore`.

## 7. Custom App installieren

1. NATS-Konfiguration auf das Dataset kopieren (relative Pfade wie `../nats` funktionieren in TrueNAS nicht):
   `cp deploy/nats/*.conf /mnt/<pool>/apps/vp/nats-config/` und `VP_NATS_CONFIG_DIR=/mnt/<pool>/apps/vp/nats-config` setzen.
2. Die Web-UI ist im Catalog-Image enthalten; es ist nichts zu kopieren.
3. `init-storage.sh` liegt als Bind-Mount an: `compose.yml` und `init-storage.sh` gemeinsam auf das NAS legen (z. B. `apps/vp/deploy/`).
4. Zwei Wege, Variablen bereitzustellen (Compose-Interpolation braucht sie):
   - **Dateien:** `vp.env` als `.env` neben `compose.yml` legen, dann `docker compose up -d` in der Shell.
   - **App-Dialog:** *Apps → Discover Apps → Custom App → Install via YAML*, YAML einfügen und die Variablen aus `vp.env` in den Dialog übernehmen; relative Pfade (`./init-storage.sh`) durch absolute ersetzen.
5. `storage-init` läuft einmalig und legt die Ordner an, danach starten die übrigen Services.

## 8. Prüfen

```sh
docker compose ps                       # alle healthy / running, storage-init exited 0
curl -s http://127.0.0.1:8222/healthz   # NATS: {"status":"ok"}
```

UI im LAN: `http://<VP_LAN_IP>:<VP_UI_PORT>` (Standard 8080). Nur `VP_LAN_IP` ist freigegeben, NATS-Monitoring (8222) nur auf `127.0.0.1`.

## 9. Optional: QSV-Encoder auf dem NAS

```sh
docker compose --profile qsv up -d encoder-qsv
```

## 10. Nach TrueNAS-Updates

1. `ls -l /dev/dri` und `stat -c %g /dev/dri/renderD128`: Gerät und GID unverändert? Sonst `VP_RENDER_GID` anpassen.
2. `vainfo` im Hash-Worker wiederholen.
3. Images aktualisieren: `VP_VERSION` setzen, `docker compose pull && docker compose up -d`. Reihenfolge: zuerst NATS und Catalog, dann Analyzer, Sorter, Matcher, zuletzt Hash-Worker/Encoder.

## 11. Optional: ARC-Limit

Nur wenn Container wegen Speichermangel beendet werden (Design-Doc 11.1): *System → Advanced → Init/Shutdown Scripts*, Typ Command, „Post Init“:

```sh
echo 3221225472 > /sys/module/zfs/parameters/zfs_arc_max    # 3 GiB
```

## 12. Umgebungsvariablen der Services

Konvention für alle Services (umgesetzt in `common::runtime` und der Python-Laufzeit):

| Variable | Bedeutung | Beispiel |
|---|---|---|
| `VP_NATS_URL` | NATS-Server | `tls://nats:4222` |
| `VP_NATS_USER` | Benutzer laut `nats.conf` | `analyzer` |
| `VP_NATS_PASSWORD` | Klartext-Passwort des Clients | – |
| `VP_NATS_CA_FILE` | CA für TLS | `/etc/nats-tls/ca.pem` |
| `VP_STORAGE_ROOT` | physische Wurzel der logischen Pfade | `/data` |
| `VP_INSTANCE` | Host-Teil des Instanznamens (Default: Hostname) | `nas-01` |
| `RUST_LOG` | Log-Level der Rust-Dienste (analyzer, encoder, sorter, catalog) | `info` |
| `VP_LOG_FORWARD_LEVEL` | Mindestlevel der über NATS (`vp.log.batch.<service>`) an den Catalog weitergeleiteten Logs: `off`, `error`, `warn`, `info`, `debug`, `trace` (unabhängig von `RUST_LOG`) | `info` |
| `VP_LOG_LEVEL` | Log-Level der Python-Dienste (`hash-worker`, `matcher`; Default `INFO`) | `INFO` |

Catalog zusätzlich: `VP_CATALOG_BIND` (im Container `0.0.0.0:8080`; Freigabe begrenzt Compose auf die LAN-IP), `VP_CATALOG_DB`, `VP_CATALOG_WEB_DIR`, `VP_CATALOG_USER`, `VP_CATALOG_PASSWORD_HASH`, `VP_CATALOG_BACKUP_DIR` (Compose: `/var/lib/vp/backups`), `VP_CATALOG_BACKUP_KEEP` (7), `VP_CATALOG_BACKUP_INTERVAL_H` (24) – Details in [docs/backup.md](../../docs/backup.md).

## 13. Fehlerbehebung

| Symptom | Ursache / Abhilfe |
|---|---|
| `storage-init` bricht ab („anderen Dateisystem“) | `videos` enthält Unter-Datasets/Mounts: ein Dataset verwenden |
| `init-storage: inbox: Reparatur unvollständig` / `… abgebrochen` | NFSv4-`aclmode=restricted`, sehr große Inbox oder fremder Mount: ACL in der TrueNAS-UI setzen bzw. `VP_INBOX_REPAIR_TIMEOUT` erhöhen (Abschnitt 3) |
| `permission denied` unter `/data` | Besitz/ACL prüfen: `apps:apps`, Modus `2775`, SMB-Benutzer in Gruppe `apps` |
| `Operation not permitted (os error 1)` / Log `inbox ingest blocked by file permissions` / `degraded: inbox_permission` | Feld `hint` im Log bzw. den `degraded`-Text lesen; meist fehlt `apps` das Schreibrecht auf einem vom Mac angelegten Inbox-Unterordner, siehe „Inbox-Rechte (SMB)“ in Abschnitt 3 |
| Start scheitert an `/dev/dri/renderD128` | iGPU im BIOS aktivieren; `ls /dev/dri`; sonst Geräteeintrag entfernen |
| `vainfo` meldet keine Profile | `VP_RENDER_GID` prüfen; Software-Dekodierung als Rückfall |
| Port nicht erreichbar | `VP_LAN_IP` muss die NAS-IP sein; Ports sind nie auf `0.0.0.0` gebunden |
| `variable is not set` beim Start | `vp.env` fehlt/unvollständig; Vergleich mit `vp.env.example` |
