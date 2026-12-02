# Veralteter Fallback: Encoder und Hash-Worker als launchd-Dienste

> **VERALTET (#284).** Der empfohlene Weg ist die Mac-App, siehe [`../README.md`](../README.md).
> Dieser Ordner bleibt nur als Fallback, bis die App auf einem echten Mac geprüft ist (#286),
> und wird danach entfernt (#308).
>
> **Nie gleichzeitig mit der App betreiben** (gleiche Instanz, doppelte Consumer). Vor dem Wechsel zur App
> [`../uninstall-launchd.sh`](../uninstall-launchd.sh) ausführen, siehe
> [Migration von launchd](../README.md#migration-von-launchd).

Wann nutzen: nur, wenn die App auf dem Mac noch nicht funktioniert (#286). SMB-Freigabe, NATS-Zugang und
Voraussetzungen wie in [`../README.md`](../README.md); das CA-Zertifikat liegt hier unter `/opt/vp/etc/nats-ca.pem`.

| Datei | Zweck |
|---|---|
| `install.sh` | idempotente Installation (Homebrew, Verzeichnisse, Binärdatei, venv, Plists) |
| `run-with-env.sh` | lädt die Env-Datei und startet den Dienst (launchd liest keine Env-Dateien) |
| `launchd/*.plist` | Vorlagen für Encoder und Hash-Worker (Platzhalter `@PREFIX@` usw. setzt `install.sh`) |
| `vp.env.example` | Vorlage für `/opt/vp/etc/vp.env`, nur Platzhalter |

Layout auf dem Mac: `/opt/vp/{bin,etc,venv}`, Arbeitsverzeichnis des Encoders `/var/lib/vp/encoder`
(**lokale SSD**, nie auf der Freigabe), Logs `~/Library/Logs/vp/` (LaunchAgent) bzw. `/var/log/vp/` (`--system`).

## Installation

```bash
git clone https://github.com/Tree4Free/video-pipeline && cd video-pipeline
# Variante A: Encoder aus CI-Artefakt (vp-encoder-aarch64-apple-darwin)
deploy/macos/legacy/install.sh --encoder-binary ~/Downloads/vp-encoder
# Variante B: lokal bauen (cargo build --release -p vp-encoder)
deploy/macos/legacy/install.sh
# Autostart beim Booten ohne Login (LaunchDaemon, mit sudo):
sudo deploy/macos/legacy/install.sh --system --encoder-binary ~/Downloads/vp-encoder
```

Optionen: `--no-brew`, `--no-hash-worker`, `--no-start`. Das Skript legt `/opt/vp/etc/vp.env` und `vp-hash.env`
aus der Vorlage an (Modus `0600`, nur wenn nicht vorhanden) und startet danach die Dienste. **Danach beide
Dateien anpassen** (`VP_NATS_URL`, `VP_STORAGE_ROOT`, `VP_NATS_USER`, `VP_INSTANCE=macmini` → Instanz `encoder@macmini`).

**Secrets:** `VP_NATS_PASSWORD` steht nur in `/opt/vp/etc/*.env` (`chmod 600`, Besitzer = Dienstbenutzer), nie im Repo.
Das Passwort muss zum bcrypt-Hash des Benutzers in der NATS-Konfiguration auf dem NAS passen.

## Betrieb

```bash
D=gui/$(id -u)            # bei --system: D=system
launchctl print $D/com.tree4free.vp.encoder | head   # Status
launchctl kickstart -k $D/com.tree4free.vp.encoder   # (Neu-)Start nach Änderung von vp.env
launchctl bootout $D/com.tree4free.vp.encoder        # Stopp
tail -f ~/Library/Logs/vp/encoder.err.log            # Logs (JSON; VP_LOG_FORMAT=pretty zum Lesen)
# Log-Level: Encoder liest RUST_LOG, der Hash-Worker (Python) VP_LOG_LEVEL
```

Bei Absturz startet launchd den Dienst neu (`KeepAlive`, `ThrottleInterval` 10 s).

**Update:** neuen Stand pullen und `install.sh` erneut ausführen (Env-Dateien bleiben unverändert).
**Deinstallation:** [`../uninstall-launchd.sh`](../uninstall-launchd.sh).

## Hash-Worker für den Erstbestand (venv)

`install.sh` richtet ihn ein; manuell entspricht das:

```bash
python3.13 -m venv /opt/vp/venv
/opt/vp/venv/bin/pip install --upgrade pip
/opt/vp/venv/bin/pip install './python/hash-service[hashing]'    # vpdq, pdqhash, faiss-cpu
cp deploy/macos/legacy/vp.env.example /opt/vp/etc/vp-hash.env && chmod 600 /opt/vp/etc/vp-hash.env   # VP_NATS_USER=hash-worker
```

- Start: `launchctl bootstrap $D ~/Library/LaunchAgents/com.tree4free.vp.hash-worker.plist`.
- Stopp (nach dem Erstbestand): `launchctl bootout $D/com.tree4free.vp.hash-worker`.
- Logs: `~/Library/Logs/vp/hash-worker.{out,err}.log`; Prozess ruft `vp-hash-service worker`.
- Direkter Test ohne launchd: `VP_ENV_FILE=/opt/vp/etc/vp-hash.env /opt/vp/bin/run-with-env.sh /opt/vp/venv/bin/vp-hash-service worker`.
