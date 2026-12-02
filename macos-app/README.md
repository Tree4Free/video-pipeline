# macos-app

Native macOS-Menüleisten-App (SwiftUI), die Encoder und Hash-Worker als Kindprozesse startet. Konzept: Design-Doc 11.2.

| Pfad | Inhalt |
|---|---|
| `Sources/VideoPipelineCore` | Logik ohne UI (Foundation), baut auch unter Linux |
| `Sources/VideoPipelineCore/Settings` | Einstellungsmodell, Validierung, `UserDefaults`-Store, `SecretStore`-Protokoll, Einstellungen → Umgebung (`ChildEnvironment`); für das Einstellungsfenster `IssueLookup`, `NatsServerInfo` (`INFO`-Zeile), `PEM`, `BlockingTimeout`, `StorageRootCheck` |
| `Sources/VideoPipeline` | SwiftUI-App (nur macOS); `KeychainSecretStore`, `SettingsModel`, Einstellungsfenster (`SettingsView`, `SettingsSections`, `CheckResultText`), NATS-Prüfung (`NatsProbe`, Network.framework) |
| `Tests/VideoPipelineCoreTests` | XCTest |
| `Resources/Info.plist` | Vorlage (`@VERSION@`, `@BUILD@`), `LSUIElement = true` |
| `scripts/build-app.sh` | baut, bündelt (Werkzeuge in `Resources/bin`, Lizenzen in `Resources/licenses`), signiert ad hoc, zippt (`build/`) |
| `scripts/build-tools.sh` | baut ffmpeg/ffprobe (LGPL, VideoToolbox) und SvtAv1EncApp nach `build/tools` (idempotent per Stamp) |
| `scripts/versions.env` | gepinnte Quellversionen und SHA-256 |
| `scripts/check-versions.sh`, `check-linkage.sh` | Versionsgleichheit mit Docker/Skript; `otool -L`-Prüfung (nur Systembibliotheken) |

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
scripts/check-versions.sh && scripts/tests/test-check-linkage.sh   # laufen auch unter Linux
```

ffmpeg ist ein LGPL-Build ohne x265: auf dem Mac gibt es `hevc-videotoolbox` und `av1-svt-essential`, kein `hevc-x265` (Design-Doc 11.2, 13).

## Erster Start (Quarantäne)

Die App ist nur ad hoc signiert. Nach dem Download: Rechtsklick → Öffnen oder `xattr -dr com.apple.quarantine VideoPipeline.app`.

Passwörter liegen nur im Schlüsselbund (Dienst `com.tree4free.videopipeline.nats`). Da die App ad hoc signiert ist, ändert sich mit jedem neuen Build die Code-Signatur; macOS kann nach einem Update erneut nach Zugriff auf den Schlüsselbund-Eintrag fragen („Immer erlauben“ wählen).
