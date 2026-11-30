# Mac Mini: Encoder und Hash-Worker nativ (launchd)

Design-Doc 3.3 (SMB), 6.2 (Encoder nativ, VideoToolbox-Erkennung), 11 (Deployment).
Der Encoder (`vp-encoder`, `aarch64-apple-darwin`) und optional ein Hash-Worker für den Erstbestand
laufen als launchd-Dienste. NATS, Catalog und die übrigen Services laufen auf dem NAS
([`../truenas/README.md`](../truenas/README.md)).

| Datei | Zweck |
|---|---|
| `install.sh` | idempotente Installation (Homebrew, Verzeichnisse, Binärdatei, venv, Plists) |
| `build-svtav1-essential.sh` | baut `SvtAv1EncApp` (gleiche Version wie `docker/rust.Dockerfile`) |
| `run-with-env.sh` | lädt die Env-Datei und startet den Dienst (launchd liest keine Env-Dateien) |
| `launchd/*.plist` | Vorlagen für Encoder und Hash-Worker (Platzhalter `@PREFIX@` usw. setzt `install.sh`) |
| `vp.env.example` | Vorlage für `/opt/vp/etc/vp.env`, nur Platzhalter |

Layout auf dem Mac: `/opt/vp/{bin,etc,venv}`, Arbeitsverzeichnis des Encoders `/var/lib/vp/encoder`
(**lokale SSD**, nie auf der Freigabe), Logs `~/Library/Logs/vp/` (LaunchAgent) bzw. `/var/log/vp/` (`--system`).

## 1. Voraussetzungen

- Apple Silicon, macOS 14 oder neuer, [Homebrew](https://brew.sh), Rust-Toolchain (nur wenn nicht das CI-Artefakt genutzt wird).
- Auf dem NAS: NATS mit TLS erreichbar, Benutzer `encoder` (und `hash-worker`) angelegt, CA-Zertifikat (`nats-ca.pem`) kopiert nach `/opt/vp/etc/nats-ca.pem`.

## 2. SMB-Freigabe einhängen

Der Encoder liest und schreibt über `storage_root` (hier `/Volumes/videos`). Die Freigabe muss auch
ohne angemeldeten Benutzer und nach dem Ruhezustand verfügbar sein. **Empfohlen: autofs.**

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

`/Volumes` wird von macOS verwaltet; deshalb setzt man **`VP_STORAGE_ROOT=/System/Volumes/Data/mnt/vp/videos`**
(Einhängepunkt aus `auto_master` plus Name aus `auto_smb`).

**Alternative (launchd-Mount):** ein LaunchDaemon mit `mount_smbfs //USER@nas.local/videos /Volumes/videos`
und `StartInterval 60`; Zugangsdaten über den Schlüsselbund des System-Kontos. autofs ist bevorzugt, weil es nach Ruhezustand und Netzwechsel neu einhängt.

**Namen (NFD/NFC):** macOS kann Dateinamen über SMB zerlegt (NFD) liefern. Der Encoder schreibt nur eigene
Namen (`out.mp4`); Pfade in Events sind logisch (relativ zu `storage_root`) und werden von `vp-common`
normalisiert, Originalnamen normalisiert der Sorter auf dem NAS. `storage_root` zeigt auf den Einhängepunkt, nichts weiter.

## 3. Ruhezustand

- Der Encoder prüft vor jedem Job, ob `storage_root` erreichbar ist. Ist die Freigabe nach dem Aufwachen noch
  nicht wieder da, meldet er sich per Heartbeat als `degraded`, nimmt keine Jobs an (der Job bleibt in der Queue) und
  macht von selbst weiter, sobald die Freigabe zurück ist (#107).
- Trotzdem Ruhezustand vermeiden: `sudo pmset -a sleep 0 disksleep 0 womp 1 autorestart 1` (Display darf schlafen).
- Nach einem Stromausfall startet der Mac neu (`autorestart`); damit der Dienst ohne Login läuft: `install.sh --system`.

## 4. Installation

```bash
git clone https://github.com/Tree4Free/video-pipeline && cd video-pipeline
# Variante A: Encoder aus CI-Artefakt (vp-encoder-aarch64-apple-darwin)
deploy/macos/install.sh --encoder-binary ~/Downloads/vp-encoder
# Variante B: lokal bauen (cargo build --release -p vp-encoder)
deploy/macos/install.sh
# Autostart beim Booten ohne Login (LaunchDaemon, mit sudo):
sudo deploy/macos/install.sh --system --encoder-binary ~/Downloads/vp-encoder
```

Optionen: `--no-brew`, `--no-hash-worker`, `--no-start`. Das Skript legt `/opt/vp/etc/vp.env` und `vp-hash.env`
aus der Vorlage an (Modus `0600`, nur wenn nicht vorhanden) und startet danach die Dienste. **Danach beide
Dateien anpassen** (`VP_NATS_URL`, `VP_STORAGE_ROOT`, `VP_NATS_USER`, `VP_INSTANCE=macmini` → Instanz `encoder@macmini`).

**Secrets:** `VP_NATS_PASSWORD` steht nur in `/opt/vp/etc/*.env` (`chmod 600`, Besitzer = Dienstbenutzer), nie im Repo.
Das Passwort muss zum bcrypt-Hash des Benutzers in der NATS-Konfiguration auf dem NAS passen.

## 5. Betrieb

```bash
D=gui/$(id -u)            # bei --system: D=system
launchctl print $D/com.tree4free.vp.encoder | head   # Status
launchctl kickstart -k $D/com.tree4free.vp.encoder   # (Neu-)Start nach Änderung von vp.env
launchctl bootout $D/com.tree4free.vp.encoder        # Stopp
tail -f ~/Library/Logs/vp/encoder.err.log            # Logs (JSON; VP_LOG_FORMAT=pretty zum Lesen)
# Log-Level: Encoder liest RUST_LOG, der Hash-Worker (Python) VP_LOG_LEVEL
```

Bei Absturz startet launchd den Dienst neu (`KeepAlive`, `ThrottleInterval` 10 s). Der Encoder erscheint in der UI
als `encoder@macmini` mit Heartbeat.

**Update:** neuen Stand pullen und `install.sh` erneut ausführen (Env-Dateien bleiben unverändert).
**Deinstallation:** beide Dienste `bootout`, Plists aus `~/Library/LaunchAgents` bzw. `/Library/LaunchDaemons` löschen, danach `/opt/vp` und `/var/lib/vp` entfernen.

## 6. Hash-Worker für den Erstbestand (venv)

`install.sh` richtet ihn ein; manuell entspricht das:

```bash
python3.13 -m venv /opt/vp/venv
/opt/vp/venv/bin/pip install --upgrade pip
/opt/vp/venv/bin/pip install './python/hash-service[hashing]'    # vpdq, pdqhash, faiss-cpu
cp deploy/macos/vp.env.example /opt/vp/etc/vp-hash.env && chmod 600 /opt/vp/etc/vp-hash.env   # VP_NATS_USER=hash-worker
```

- Start: `launchctl bootstrap $D ~/Library/LaunchAgents/com.tree4free.vp.hash-worker.plist` (nach `install.sh --no-start` oder zuvor `bootout`).
- Stopp (nach dem Erstbestand): `launchctl bootout $D/com.tree4free.vp.hash-worker`; wieder entfernen mit Plist-Löschung.
- Logs: `~/Library/Logs/vp/hash-worker.{out,err}.log`; Prozess ruft `vp-hash-service worker`.
- Direkter Test ohne launchd: `VP_ENV_FILE=/opt/vp/etc/vp-hash.env /opt/vp/bin/run-with-env.sh /opt/vp/venv/bin/vp-hash-service worker`.
- FFmpeg kommt aus Homebrew (`/opt/homebrew/bin/ffmpeg`); VideoToolbox-Dekodierung wird nur über `capabilities` erkannt (kein eigenes Profil).

## 7. Geprüft

| Was | Stand |
|---|---|
| `shellcheck deploy/macos/*.sh` | lokal ohne Befund |
| Plists als XML/plist parsebar | lokal (Python `plistlib`); `plutil -lint` läuft in CI |
| `cargo build` für `aarch64-apple-darwin` | CI-Job `macos-encoder` (CI derzeit pausiert, #96); lokal nicht möglich (C-Abhängigkeit `ring` braucht macOS-SDK) |
| Installation, autofs, Ruhezustand, Dienste auf dem echten Mac Mini | **noch nicht geprüft** – Schritte 2–6 durch den Nutzer ausführen; Ergebnis hier nachtragen |
