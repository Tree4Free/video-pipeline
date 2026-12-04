# Mac Mini: Video-Pipeline-App

Design-Doc 3.3 (SMB), 6.2 (Encoder nativ, VideoToolbox-Erkennung), 11.2 (Mac-App), 13 (Risiken).

> **Stand:** Die App ist noch **nicht auf einem echten Mac gebaut oder getestet**. Alle Angaben beschreiben
> das Verhalten laut Implementierung; die erste Prüfung auf dem Mac Mini läuft in
> [#286](https://github.com/Tree4Free/video-pipeline/issues/286), danach wird diese Anleitung korrigiert.

## 1. Überblick

Die **Video-Pipeline-App** (`VideoPipeline.app`, Quellcode in [`../../macos-app/`](../../macos-app/README.md)) lebt in der
Menüleiste und startet Encoder (`vp-encoder`) und Hash-Worker (`vp-hash-service worker`) als **Kindprozesse**. Beide
laufen nur, solange die App läuft; beim Beenden oder Absturz der App enden sie ebenfalls. Es gibt keinen
launchd-Dienst und nichts, was unsichtbar im Hintergrund läuft (Design-Doc 11.2).

Alles Nötige steckt im `.app`-Bundle: `vp-encoder`, `SvtAv1EncApp`, LGPL-`ffmpeg`/`ffprobe` (mit VideoToolbox) und eine
eingebettete Python-Laufzeit mit `hash-service`. Homebrew, Rust oder Python müssen auf dem Mac nicht installiert sein.
NATS, Catalog und die übrigen Dienste laufen auf dem NAS ([`../truenas/README.md`](../truenas/README.md)).

| Datei | Zweck |
|---|---|
| `build-svtav1-essential.sh` | baut `SvtAv1EncApp` (gleiche Version und gleicher Commit wie `docker/rust.Dockerfile`, geprüft nach dem Klonen); genutzt von `macos-app/scripts/build-tools.sh` |
| `build-xav.sh` | baut optional `xav`; die App nutzt es nur über die Werkzeug-Überschreibung in den Einstellungen |
| `uninstall-launchd.sh` | Migrationshelfer: entfernt die alten launchd-Dienste, zeigt die zu übernehmenden Einstellungen |
| `tests/test-uninstall-launchd.sh` | Test des Migrationshelfers mit Stubs (läuft auch unter Linux) |
| [`legacy/`](legacy/README.md) | **veralteter** launchd-Fallback, bis die App geprüft ist (#286); wird in #308 entfernt |

## 2. Voraussetzungen

- Apple Silicon, macOS 14 oder neuer.
- Auf dem NAS: NATS mit TLS erreichbar, Benutzer `encoder` und `hash-worker` angelegt (Passwörter zum bcrypt-Hash der
  NATS-Konfiguration passend), CA-Zertifikat `nats-ca.pem` auf den Mac kopiert. Der Ablageort ist frei, solange die
  Datei lesbar ist, z. B. `~/Library/Application Support/VideoPipeline/nats-ca.pem`; er wird in den Einstellungen gewählt.

## 3. Installation aus dem CI-Artefakt

1. Im GitHub-Workflow **macOS App** (`macos-app`) das Artefakt `VideoPipeline-macos-arm64` herunterladen und entpacken.
2. `VideoPipeline.app` nach `/Applications` verschieben.
3. Erster Start: Die App ist nur **ad hoc signiert** und nicht notarisiert, Gatekeeper blockiert sie deshalb.
   Rechtsklick auf die App → **Öffnen** → Öffnen bestätigen, oder in einem Terminal:

   ```bash
   xattr -dr com.apple.quarantine /Applications/VideoPipeline.app
   ```

4. Die App erscheint als Symbol in der Menüleiste (kein Dock-Symbol). Weiter mit Abschnitt 4 und 5.

## 4. SMB-Freigabe einhängen

Die Freigabe hängt der **Nutzer selbst** ein; die App prüft nur, ob `storage_root` erreichbar ist, und zeigt den Zustand
(Abschnitt 6). Der Encoder liest und schreibt über `storage_root`. **Empfohlen: autofs**, weil es nach Ruhezustand und
Netzwechsel neu einhängt.

Ab v0.7 kodiert der Encoder die **Bibliotheksdatei** unter `library/` und liest sie dafür über diesen SMB-Mount; der Mount
muss daher lesbar sein. Der Encoder weist nichts mehr ab: Fehlschläge enden als `encode.failed`/`verify.failed`, ein nicht
kleineres Ergebnis als `encode.skipped`, und die Bibliotheksdatei bleibt unverändert.

Hinweis: Mount-Optionen wie `noowners`, `-d`/`-f` betreffen nur die Sicht auf dem Mac. Besitz und Rechte der vom Mac
angelegten Ordner auf dem NAS bestimmt die SMB-Freigabe; damit der Analyzer Dateien aus Inbox-Unterordnern übernehmen kann,
siehe `deploy/truenas/README.md`, Abschnitt „Inbox-Rechte (SMB)“.

**a) `/etc/nsmb.conf`: SMB-Signing aus (Durchsatz, Design-Doc 3.3)** – nur, wenn das NAS es zulässt:

```ini
[default]
signing_required=no
```

**b) autofs.** Zugangsdaten **nicht** in Dateien im Repo; `auto_smb` ist nur für root lesbar.

```bash
# /etc/auto_master: Zeile VOR "+auto_master" ergänzen, mit Tabulator getrennt:
/System/Volumes/Data/mnt/vp   auto_smb   -nobrowse,nosuid

# /etc/auto_smb (sudo; chmod 600 root:wheel):
videos   -fstype=smbfs,soft,noowners,nosuid,-d=0750,-f=0640   ://VP_USER:VP_PASSWORD@nas.local/videos
```

`VP_USER`/`VP_PASSWORD` im URL-Format kodieren (`@` = `%40`). Dann:

```bash
sudo chmod 600 /etc/auto_smb && sudo automount -cv
ls /System/Volumes/Data/mnt/vp/videos
```

`/Volumes` wird von macOS verwaltet; deshalb ist der **Storage root** in den Einstellungen
`/System/Volumes/Data/mnt/vp/videos` (Einhängepunkt aus `auto_master` plus Name aus `auto_smb`).

**Einfachere Variante:** Im Finder **Gehe zu → Mit Server verbinden…** (`smb://nas.local/videos`), Zugangsdaten im Schlüsselbund
sichern und die Freigabe unter **Systemeinstellungen → Allgemein → Anmeldeobjekte** hinzufügen. Der Storage root ist dann
`/Volumes/videos`. Nach dem Ruhezustand hängt das nicht zuverlässig neu ein; die App zeigt dann „Storage: Not mounted / missing“.

**Namen (NFD/NFC):** macOS kann Dateinamen über SMB zerlegt (NFD) liefern. Der Encoder schreibt nur eigene
Namen (`out.mp4`); Pfade in Events sind logisch (relativ zu `storage_root`) und werden von `vp-common`
normalisiert, Originalnamen normalisiert der Sorter auf dem NAS. `storage_root` zeigt auf den Einhängepunkt, nichts weiter.

## 5. Einstellungen

Menüleisten-Symbol → **Settings…**. Die Dienste starten erst, wenn die Einstellungen vollständig sind.

| Einstellung | Bedeutung |
|---|---|
| NATS URL | z. B. `tls://nas.local:4222` |
| CA file | `nats-ca.pem` des NAS (Abschnitt 2) |
| Benutzer und Passwort je Rolle | Encoder (`encoder`) und Hash-Worker (`hash-worker`); die **Passwörter liegen im Schlüsselbund** (Dienst `com.tree4free.videopipeline.nats`), nie in Dateien |
| Instance | Instanzname; der Encoder erscheint als `encoder@<Host>` in der Web-UI |
| Storage root | Einhängepunkt der Freigabe (Abschnitt 4) |
| Work directory | lokales Arbeitsverzeichnis des Encoders, Standard `~/Library/Application Support/VideoPipeline/encoder-work` (**lokale SSD**, nie auf der Freigabe) |
| Log level | Detailgrad der Dienst-Logs |
| Tool overrides | nur für Entwicklung; leer = gebündeltes Werkzeug (z. B. eigenes `xav` über `build-xav.sh`) |
| Prevent sleep while a service runs, Open at login | **System**-Optionen, wirken sofort und gehören nicht zu *Save* |

**Check NATS** prüft Erreichbarkeit, TLS und CA; **Check storage** prüft den Storage root. **Save** speichert die
Einstellungen. Ändert man sie bei laufendem Dienst, zeigt die App „Settings changed – restart“; erst ein Neustart des Dienstes übernimmt sie.

## 6. Betrieb

- **Schalter** im Menüleistenfenster starten und stoppen Encoder und Hash-Worker einzeln. Ein Dienst, der abstürzt,
  wird mit Wartezeit (Backoff) neu gestartet; nach mehreren Fehlversuchen steht dort „Error – start manually“ mit der letzten Logzeile.
- **Live-Status** je Dienst: Alter des letzten Heartbeats, „Paused via web UI – resume there“ (Pause über die Web-UI),
  `degraded` mit Grund (z. B. Freigabe nicht erreichbar), laufende Jobs mit Fortschritt und ETA, beim Hash-Worker die Zahl
  der gehashten Videos seit dem Start.
- **Symbol:** aus, aktiv, Warnung (z. B. Freigabe nicht erreichbar), Fehler.
- **Logs:** „Show Logs…“ zeigt die Ausgabe live; Dateien unter `~/Library/Logs/VideoPipeline/{encoder,hash-worker}.log`
  (rotiert bei 10 MB, drei Generationen). Zusätzlich leiten die Dienste ihre Logs (ab Level `info`, Zugangsdaten
  maskiert) über NATS an den Catalog weiter (`vp.log.batch.<service>`, #366); die Dateien bleiben unverändert.
  Die Mac-App setzt `VP_LOG_FORWARD_LEVEL` nicht, es gilt der Standard `info`; die Variable (`off` schaltet die Weiterleitung ab) steuert das Level bei den NAS-Diensten bzw. beim manuellen Start.
- **Beenden:** „Quit Video Pipeline“ fragt nach und stoppt beide Dienste geordnet. Bei Absturz der App beenden sich die
  Kindprozesse nach wenigen Sekunden von selbst (`VP_EXIT_WITH_PARENT`); die App setzt außerdem `VP_STATUS_PIPE` für
  den internen Statuskanal. Beides ist Teil der Implementierung, ein Eingriff ist nicht nötig.
- Die Instanzen erscheinen über `vp.service.heartbeat` in der Service-Registry des Catalog und in der Web-UI.

## 7. Ruhezustand und Neustart

- Solange ein Dienst läuft und **Prevent sleep while a service runs** (Standard: an) gesetzt ist, hält die App den Mac wach
  (Power-Assertion, prüfbar mit `pmset -g assertions`). Das Display darf schlafen.
- Der Encoder prüft vor jedem Job, ob `storage_root` erreichbar ist. Ist die Freigabe nach dem Aufwachen noch nicht wieder
  da, meldet er sich per Heartbeat als `degraded`, nimmt keine Jobs an (der Job bleibt in der Queue) und macht von selbst
  weiter, sobald die Freigabe zurück ist (#107).
- Nach einem Stromausfall: `sudo pmset -a autorestart 1 womp 1`.
- **Betrieb ohne Aufsicht:** Die App braucht eine **angemeldete Sitzung**. Dafür **automatische Anmeldung** des Benutzers einrichten
  (nicht möglich bei eingeschaltetem FileVault; dann ist nach einem Neustart eine manuelle Anmeldung nötig) und in den Einstellungen
  **Open at login** einschalten (macOS verlangt ggf. eine Freigabe unter Systemeinstellungen → Allgemein → Anmeldeobjekte).
  Dienste, die beim Beenden an waren, starten dann wieder automatisch.
- Ein Start ganz ohne Anmeldung (früher LaunchDaemon, `install.sh --system`) gibt es mit der App bewusst nicht mehr.

## 8. Update

App beenden (die Dienste stoppen geordnet), neue `VideoPipeline.app` nach `/Applications` kopieren, starten. Optional vorher den
Encoder über die Web-UI pausieren. Da jeder Build neu ad hoc signiert wird, fragt macOS nach einem Update eventuell erneut nach
Zugriff auf die Schlüsselbund-Einträge: **Immer erlauben** wählen.

## Migration von launchd

Für Mac Minis, auf denen Encoder und/oder Hash-Worker bisher per `install.sh` als launchd-Dienste laufen. **Nie beides gleichzeitig
betreiben:** gleiche Instanz, doppelte Consumer, konkurrierende CPU-Last. Die App zeigt „Old launchd services installed“, solange alte Plists existieren.

1. **Encoder pausieren** (Web-UI) und laufende Jobs abwarten oder abbrechen ([`../../docs/operations.md`](../../docs/operations.md) 4.5).
2. **Alte Dienste entfernen:**

   ```bash
   deploy/macos/uninstall-launchd.sh --dry-run       # zeigt nur, was passieren würde
   deploy/macos/uninstall-launchd.sh                 # LaunchAgents (Standard)
   sudo deploy/macos/uninstall-launchd.sh --system   # nur falls mit --system installiert (LaunchDaemons)
   ```

   Das Skript stoppt (`launchctl bootout`) und entfernt die Plists von `com.tree4free.vp.encoder` und `com.tree4free.vp.hash-worker`
   und gibt die **nicht geheimen** Einstellungen aus `/opt/vp/etc/vp.env` und `vp-hash.env` aus (`VP_NATS_URL`, `VP_NATS_CA_FILE`,
   `VP_NATS_USER`, `VP_STORAGE_ROOT`, `VP_WORKDIR`, `VP_INSTANCE`, Log-Level). Das Passwort wird nie angezeigt, nur ob es gesetzt ist. Ausgabe notieren.
3. **Prüfen, dass nichts mehr läuft:**

   ```bash
   launchctl print gui/$(id -u)/com.tree4free.vp.encoder   # erwartet: Could not find service
   pgrep -fl vp-encoder                                    # erwartet: keine Ausgabe
   ```

4. **App installieren** (Abschnitt 3) und die notierten Einstellungen eintragen. Die **Passwörter** aus `/opt/vp/etc/vp.env`
   und `vp-hash.env` in den Einstellungen eingeben (sie landen im Schlüsselbund). Das CA-Zertifikat kann bleiben, wo es liegt
   (`/opt/vp/etc/nats-ca.pem`), solange `/opt/vp` nicht gelöscht wird. Das Arbeitsverzeichnis darf `/var/lib/vp/encoder` bleiben oder auf den Standard wechseln.
5. **Starten:** Schalter an; `encoder@<Host>` erscheint mit Heartbeat in der Web-UI.
6. **Aufräumen (optional):** `deploy/macos/uninstall-launchd.sh --purge` entfernt nach Bestätigung (`yes`) zusätzlich `/opt/vp` (**mit den
   alten Env-Dateien samt Passwörtern**, also erst nach Schritt 4) und `/var/lib/vp`. Logs unter `~/Library/Logs/vp` und `/var/log/vp` bleiben und werden nur aufgelistet.
   Liegt das CA-Zertifikat noch unter `/opt/vp/etc`, vorher an einen anderen Ort kopieren und in den Einstellungen neu wählen.
7. Das alte Homebrew-FFmpeg nur entfernen, wenn nichts anderes es nutzt; die App braucht es nicht.

## Deinstallation der App

1. In den Einstellungen **Open at login** ausschalten (oder unter Systemeinstellungen → Allgemein → Anmeldeobjekte entfernen), App beenden.
2. `/Applications/VideoPipeline.app` löschen.
3. Reste entfernen:

   ```bash
   rm -rf ~/Library/Application\ Support/VideoPipeline ~/Library/Logs/VideoPipeline
   defaults delete com.tree4free.videopipeline
   security delete-generic-password -s com.tree4free.videopipeline.nats -a encoder
   security delete-generic-password -s com.tree4free.videopipeline.nats -a hash-worker
   ```

## Fehlersuche

| Symptom | Ursache / Lösung |
|---|---|
| Kein Heartbeat in der Web-UI | NATS-URL, CA-Datei oder Passwort falsch: **Check NATS** in den Einstellungen, danach das Log-Fenster („Show Logs…“) ansehen |
| „Error – start manually“ | Die Meldung enthält die letzte Logzeile; Ursache beheben, Schalter erneut einschalten |
| „Storage: Not mounted / missing“ oder „Not responding“ | Freigabe nicht eingehängt bzw. NAS nicht erreichbar: Mount prüfen (`ls <Storage root>`), `sudo automount -cv`; der Encoder macht danach von selbst weiter |
| Schlüsselbund fragt nach einem Update erneut | neue ad-hoc-Signatur: **Immer erlauben** |
| macOS blockiert die App | Quarantäne entfernen (Abschnitt 3) |
| „Old launchd services installed“ | alte Plists vorhanden: Migration von launchd (oben) |
| „Settings changed – restart“ | Dienst aus- und wieder einschalten |

## Fallback

Läuft die App auf einem Mac noch nicht (bis zur Prüfung in #286 nicht ausgeschlossen), gibt es den **veralteten** launchd-Weg in
[`legacy/README.md`](legacy/README.md). Nie zusammen mit der App betreiben.

## Einschränkungen / Stand

- Kein `hevc-x265` auf dem Mac: das gebündelte FFmpeg ist ein LGPL-Build ohne libx265 (Design-Doc 11.2, 13); verfügbar sind `hevc-videotoolbox` und `av1-svt-essential`.
- Im Bundle fehlen `vpdq` und `faiss-cpu`; der Hash-Worker braucht sie nicht (Design-Doc 11.2).
- `xav` nur über die Werkzeug-Überschreibung (`build-xav.sh`, laut [`../../docs/encoder/xav.md`](../../docs/encoder/xav.md) ungeprüft).
- Die gepinnten Werkzeugversionen und SHA-256-Prüfsummen in `macos-app/scripts/versions.env` sind teilweise noch `UNVERIFIED`.
- **Die gesamte App ist noch nicht auf macOS gebaut oder getestet**: [#286](https://github.com/Tree4Free/video-pipeline/issues/286).
  Das betrifft auch Installation, autofs, Ruhezustand und diese Anleitung selbst.
