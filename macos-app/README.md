# macos-app

Native macOS-Menüleisten-App (SwiftUI), die Encoder und Hash-Worker als Kindprozesse startet. Konzept: Design-Doc 11.2. **Anwenderanleitung** (Installation, Einstellungen, Betrieb, Migration von launchd): [`../deploy/macos/README.md`](../deploy/macos/README.md).

| Pfad | Inhalt |
|---|---|
| `Sources/VideoPipelineCore` | Logik ohne UI (Foundation), baut auch unter Linux |
| `Sources/VideoPipelineCore/Settings` | Einstellungsmodell, Validierung, `UserDefaults`-Store, `SecretStore`-Protokoll, Einstellungen → Umgebung (`ChildEnvironment`); für das Einstellungsfenster `IssueLookup`, `NatsServerInfo` (`INFO`-Zeile), `PEM`, `BlockingTimeout`, `StorageRootCheck` |
| `Sources/VideoPipelineCore/Supervisor` | Prozess-Supervisor ohne UI (#279): `SupervisorMachine` (reiner Zustandsautomat), `ServiceSupervisor`/`SupervisorGroup`, `ProcessLauncher`-Protokoll, `ServiceLog` (Logdatei mit Rotation, Ringpuffer), `LineSplitter`, `supervisedEnvironment` (`VP_EXIT_WITH_PARENT=1`); für die UI (#300) `launchSpec` (Befehl + Umgebung eines Dienstes) und `Presentation` (`OverallStatus`, Zustandstexte, `rolesToRestore`, `needsRestart`) |
| `Sources/VideoPipelineCore/Live` | Live-Status (#283): `StatusLine` (Parser für die Zeilen der Status-Pipe `VP_STATUS_PIPE`, #303), `LiveStatus` (reiner Reducer: Heartbeat, Jobs, Zähler, Frische, Anzeigetexte) |
| `Sources/VideoPipelineCore/System` | Systemanbindung ohne UI (#282): `StorageMonitor` (periodischer `storage_root`-Check mit Timeout, höchstens eine hängende Prüfung je Pfad), `PowerAssertionController`/`PowerAssertionAPI`, `shouldPreventSleep`; `LegacyServices` (#284, erkennt Plists der alten launchd-Dienste für die Warnung in der Menüleiste) |
| `Sources/VideoPipeline` | SwiftUI-App (nur macOS); `KeychainSecretStore`, `SettingsModel`, Einstellungsfenster (`SettingsView`, `SettingsSections`, `CheckResultText`), NATS-Prüfung (`NatsProbe`, Network.framework), `PosixProcessLauncher` (`posix_spawn`, legt je Start die Status-FIFO an); Live-Anzeige (#283): `LiveStatusView` im Dienstblock; Menüleiste und Supervisor-Anbindung (#300): `AppDelegate` (Start, Beenden mit Rückfrage), `SupervisorModel` (Zustände, Schalter, Wiederherstellung, `LaunchInputs`), `MenuBarContentView`, `ServiceRowView`, `StatusIcon`, `LogWindow`; Speicher, Ruhezustand, Login-Item (#282): `SystemModel`, `IOKitPowerAssertion` (IOKit), `SMAppService.mainApp` |
| `Tests/VideoPipelineCoreTests` | XCTest |
| `Resources/Info.plist` | Vorlage (`@VERSION@`, `@BUILD@`), `LSUIElement = true` |
| `scripts/build-app.sh` | baut, bündelt (Werkzeuge in `Resources/bin`, Lizenzen in `Resources/licenses`), signiert ad hoc, zippt (`build/`) |
| `scripts/build-tools.sh` | baut ffmpeg/ffprobe (LGPL, VideoToolbox) und SvtAv1EncApp nach `build/tools` (idempotent per Stamp) |
| `scripts/build-python.sh` | entpackt python-build-standalone nach `build/python` und installiert `hash-service` + `pdqhash` (Stamp, Cache-Schlüssel in CI) |
| `scripts/hasher-requirements.py`, `smoke-hasher.py` | Abhängigkeiten des Workers aus dem Extra `hashing` (ohne `vpdq`/`faiss-cpu`); Hash-Test ohne NATS |
| `scripts/versions.env` | gepinnte Quellversionen und SHA-256 |
| `scripts/check-versions.sh`, `check-linkage.sh` | Versionsgleichheit mit Docker/Skript; `otool -L`-Prüfung (nur Systembibliotheken; mit `--bundle-root` auch Abhängigkeiten innerhalb der App) |

```bash
# macOS (Xcode 15+, brew install swift-format)
swift-format lint --strict --recursive Package.swift Sources Tests
swift test
scripts/build-app.sh

# Nur Core + Tests unter Linux
docker run --rm -v "$PWD/..:/src" -w /src/macos-app swift:5.10 swift test
```

## Gebündelte Werkzeuge

```bash
brew install nasm meson ninja cmake pkg-config   # nur zur Build-Zeit
scripts/build-tools.sh                           # Ziel: $VP_TOOLS_PREFIX, Standard build/tools
scripts/build-app.sh                             # nutzt die Werkzeuge; VP_APP_SKIP_TOOLS=1 baut nur die UI
scripts/build-python.sh                          # Ziel: $VP_PYTHON_PREFIX, Standard build/python
scripts/check-versions.sh && scripts/tests/test-check-versions.sh && scripts/tests/test-check-linkage.sh && scripts/tests/test-hasher-requirements.sh   # auch unter Linux
```

ffmpeg ist ein LGPL-Build ohne x265: auf dem Mac gibt es `hevc-videotoolbox` und `av1-svt-essential`, kein `hevc-x265` (Design-Doc 11.2, 13).

### Gepinnte Quellen aktualisieren

`versions.env` pinnt Version, URL und SHA-256 von FFmpeg (8.0.1), dav1d, opus und python-build-standalone; die Herkunft der Prüfsummen steht im Kopfkommentar. `build-tools.sh`/`build-python.sh` brechen bei `UNVERIFIED` und bei abweichendem Hash ab, `check-versions.sh` scheitert zusätzlich bei `UNVERIFIED` und bei Werten, die keine 64 Hex-Zeichen (Kleinbuchstaben) sind. Aktualisieren: Archiv laden, `sha256sum` bilden und gegen die Upstream-Signatur (`gpg --verify` mit dem dokumentierten Schlüssel-Fingerprint) oder die Upstream-`SHA256SUMS` prüfen, dann Version, URL, Hash und Provenienz gemeinsam eintragen. Den „actual“-Wert eines fehlgeschlagenen Builds oder CI-Laufs nie ungeprüft übernehmen.

## Eingebettetes Python

`build-python.sh` bettet eine relocatable CPython-Laufzeit (python-build-standalone) mit `vp-hash-service` und `pdqhash` in `Contents/Resources/python` ein; `vpdq` und `faiss-cpu` fehlen bewusst (Design-Doc 11.2). `PBS_SHA256` in `versions.env` ist gegen die `SHA256SUMS` des PBS-Releases geprüft; bei Abweichung bricht das Skript ab. Der CI-Schritt „Embedded Python smoke test“ prüft `--version`/`--help`, isolierten `sys.path`, per `DYLD_PRINT_LIBRARIES` geladene Bibliotheken und hasht einen Testclip. Start des Workers: `LaunchCommand.hasher(...)` (`python3 -I -B -u -m hash_service worker`).

## Erster Start (Quarantäne)

Die App ist nur ad hoc signiert. Nach dem Download: Rechtsklick → Öffnen oder `xattr -dr com.apple.quarantine VideoPipeline.app`.

Passwörter liegen nur im Schlüsselbund (Dienst `com.tree4free.videopipeline.nats`). Da die App ad hoc signiert ist, ändert sich mit jedem neuen Build die Code-Signatur; macOS kann nach einem Update erneut nach Zugriff auf den Schlüsselbund-Eintrag fragen („Immer erlauben“ wählen).

## Manueller Test der Menüleiste (macOS, #300)

Nicht unter Linux prüfbar; Ablauf siehe auch #286.

1. Jeder Schalter startet und stoppt seinen Prozess; Zustand und Menüleisten-Symbol folgen (aus, aktiv, Fehler).
2. Falsches NATS-Passwort für den Hasher: „Error – retrying in N s“ bis „Error – start manually“, die Meldung enthält die letzte Logzeile.
3. Beide Dienste an, „Quit“: Rückfrage, danach sind beide Prozesse weg (`ps`), kein `ffmpeg`/`SvtAv1EncApp` übrig. Bei unerreichbarem NATS beendet sich die App spätestens nach Frist plus 10 s.
4. `kill -9` der App: `vp-encoder` und der Python-Worker beenden sich nach wenigen Sekunden (`VP_EXIT_WITH_PARENT`).
5. „Show Logs…“ zeigt laufend neue Zeilen; „Open in Console“ und „Show in Finder“ funktionieren.
6. Dienst an, App beenden, neu starten: der Dienst startet wieder. Mit unvollständigen Einstellungen bleibt er aus und der Hinweis „Settings incomplete“ erscheint.

## Manueller Test: Speicher, Ruhezustand, Anmeldung (macOS, #282)

Nicht unter Linux prüfbar; Ablauf siehe auch #286.

1. Freigabe auswerfen: das Fenster zeigt innerhalb von 30 s „Storage: Not mounted / missing“, bei laufendem Dienst die Warnung am Dienst und das Warnsymbol im Icon. NAS vom Netz trennen (hängender Mount): „Not responding“, die Menüleiste bleibt bedienbar.
2. `pmset -g assertions`: „Video Pipeline: encoder/hasher running“ nur, solange ein Dienst aktiv ist; Einstellung „Prevent sleep while a service runs“ aus entfernt sie sofort.
3. Ruhezustand und Aufwachen: die Speicherzeile aktualisiert sich ohne Eingriff.
4. „Open at login“ ist bei frischer Installation aus; an: App startet nach Ab-/Anmeldung (oder der Freigabe-Hinweis erscheint); aus: kein Start mehr.

## Manueller Test: Live-Status (macOS, #283)

Nicht unter Linux prüfbar; Ablauf siehe auch #286.

1. Beide Dienste an: das Fenster zeigt je Dienst „Running · last heartbeat N s ago“ (Aktualisierung alle 5 s, ohne Neustart).
2. Encode läuft: Zeile mit Kurz-ID, Profil, Prozent und ETA sowie ein Fortschrittsbalken, die weiterlaufen; mehr als drei Jobs: „+N more“. Hasher: „Hashed since start“ steigt nach einem gehashten Video.
3. Pause über die Web-UI: innerhalb eines Heartbeat-Intervalls erscheint „Paused via web UI – resume there“; Resume: wieder „Running“.
4. Freigabe auswerfen: „Degraded: <Detail>“ aus dem Heartbeat des Encoders.
5. NATS trennen oder Dienst anhalten (`kill -STOP`): nach 3 Intervallen „No heartbeat for N s“ in Orange.
6. Quit während eines Encodes: der Dialog nennt die laufenden Encodes mit Prozent.
7. Während der Dienste: `ls $TMPDIR/videopipeline-*.status` zeigt je eine FIFO (`prw-------`); nach dem Stoppen sind sie weg.
