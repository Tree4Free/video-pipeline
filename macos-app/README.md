# macos-app

Native macOS menu bar app (SwiftUI) that starts the encoder and hash worker as child processes. Concept: design doc 11.2. **User guide** (installation, settings, operation, migration from launchd): [`../deploy/macos/README.md`](../deploy/macos/README.md).

| Path | Contents |
|---|---|
| `Sources/VideoPipelineCore` | Logic without UI (Foundation), also builds on Linux |
| `Sources/VideoPipelineCore/Settings` | Settings model, validation, `UserDefaults` store, `SecretStore` protocol, settings → environment (`ChildEnvironment`); for the settings window `IssueLookup`, `NatsServerInfo` (`INFO` line), `PEM`, `BlockingTimeout`, `StorageRootCheck` |
| `Sources/VideoPipelineCore/Supervisor` | Process supervisor without UI (#279): `SupervisorMachine` (pure state machine), `ServiceSupervisor`/`SupervisorGroup`, `ProcessLauncher` protocol, `ServiceLog` (log file with rotation, ring buffer), `LineSplitter`, `supervisedEnvironment` (`VP_EXIT_WITH_PARENT=1`); for the UI (#300) `launchSpec` (command + environment of a service) and `Presentation` (`OverallStatus`, state texts, `rolesToRestore`, `needsRestart`) |
| `Sources/VideoPipelineCore/Live` | Live status (#283): `StatusLine` (parser for the lines of the status pipe `VP_STATUS_PIPE`, #303), `LiveStatus` (pure reducer: heartbeat, jobs, counters, freshness, display texts) |
| `Sources/VideoPipelineCore/System` | System integration without UI (#282): `StorageMonitor` (periodic `storage_root` check with timeout, at most one hanging check per path), `PowerAssertionController`/`PowerAssertionAPI`, `shouldPreventSleep`; `LegacyServices` (#284, detects plists of the old launchd services for the warning in the menu bar) |
| `Sources/VideoPipeline` | SwiftUI app (macOS only); `KeychainSecretStore`, `SettingsModel`, settings window (`SettingsView`, `SettingsSections`, `CheckResultText`), NATS check (`NatsProbe`, Network.framework), `PosixProcessLauncher` (`posix_spawn`, creates the status FIFO on each start); live display (#283): `LiveStatusView` in the service block; menu bar and supervisor integration (#300): `AppDelegate` (start, quit with confirmation), `SupervisorModel` (states, toggles, restoration, `LaunchInputs`), `MenuBarContentView`, `ServiceRowView`, `StatusIcon`, `LogWindow`; storage, sleep, login item (#282): `SystemModel`, `IOKitPowerAssertion` (IOKit), `SMAppService.mainApp` |
| `Sources/VideoPipelineCore/Update` | Auto-update without UI: `UpdateFeed` (GitHub release feed, tag `macos-app-v<version>-build.<n>`, asset digest), `UpdateInstaller` (install blockers, swap script run after quit); the app side is `UpdateModel` (check, download, verification with CryptoKit/`codesign`, install on quit) |
| `Tests/VideoPipelineCoreTests` | XCTest |
| `Resources/Info.plist` | Template (`@VERSION@`, `@BUILD@`), `LSUIElement = true` |
| `scripts/build-app.sh` | builds, bundles (tools in `Resources/bin`, licenses in `Resources/licenses`), signs ad hoc, zips and creates the disk image (`build/VideoPipeline-macos-arm64.{zip,dmg}`) |
| `scripts/build-tools.sh` | builds ffmpeg/ffprobe (LGPL, VideoToolbox) and SvtAv1EncApp into `build/tools` (idempotent via stamp) |
| `scripts/build-python.sh` | unpacks python-build-standalone into `build/python` and installs `hash-service` + `pdqhash` (stamp, cache key in CI) |
| `scripts/hasher-requirements.py`, `smoke-hasher.py` | Worker dependencies from the `hashing` extra (without `vpdq`/`faiss-cpu`); hash test without NATS |
| `scripts/versions.env` | pinned source versions and SHA-256 |
| `scripts/check-versions.sh`, `check-linkage.sh` | Version parity with Docker/script; `otool -L` check (system libraries only; with `--bundle-root` also dependencies within the app) |

```bash
# macOS (Xcode 15+, brew install swift-format)
swift-format lint --strict --recursive Package.swift Sources Tests
swift test
scripts/build-app.sh

# Core + tests only, on Linux
docker run --rm -v "$PWD/..:/src" -w /src/macos-app swift:5.10 swift test
```

## Bundled tools

```bash
brew install nasm meson ninja cmake pkg-config   # build time only
scripts/build-tools.sh                           # target: $VP_TOOLS_PREFIX, default build/tools
scripts/build-app.sh                             # uses the tools; VP_APP_SKIP_TOOLS=1 builds only the UI
scripts/build-python.sh                          # target: $VP_PYTHON_PREFIX, default build/python
scripts/check-versions.sh && scripts/tests/test-check-versions.sh && scripts/tests/test-check-linkage.sh && scripts/tests/test-hasher-requirements.sh   # also on Linux
```

ffmpeg is an LGPL build without x265: on the Mac there are `hevc-videotoolbox` and `av1-svt-essential`, no `hevc-x265` (design doc 11.2, 13).

### Updating pinned sources

`versions.env` pins version, URL and SHA-256 of FFmpeg (8.0.1), dav1d, opus and python-build-standalone; the provenance of the checksums is in the header comment. `build-tools.sh`/`build-python.sh` abort on `UNVERIFIED` and on a mismatching hash; `check-versions.sh` additionally fails on `UNVERIFIED` and on values that are not 64 hex characters (lowercase). To update: download the archive, compute `sha256sum` and verify it against the upstream signature (`gpg --verify` with the documented key fingerprint) or the upstream `SHA256SUMS`, then enter version, URL, hash and provenance together. Never adopt the "actual" value of a failed build or CI run without verification.

## Embedded Python

`build-python.sh` embeds a relocatable CPython runtime (python-build-standalone) with `vp-hash-service` and `pdqhash` in `Contents/Resources/python`; `vpdq` and `faiss-cpu` are deliberately missing (design doc 11.2). `PBS_SHA256` in `versions.env` is verified against the `SHA256SUMS` of the PBS release; on mismatch the script aborts. The CI step "Embedded Python smoke test" checks `--version`/`--help`, isolated `sys.path`, libraries loaded per `DYLD_PRINT_LIBRARIES`, and hashes a test clip. Starting the worker: `LaunchCommand.hasher(...)` (`python3 -I -B -u -m hash_service worker`).

## First launch (quarantine)

The app is only signed ad hoc. After downloading: right-click → Open, or `xattr -dr com.apple.quarantine VideoPipeline.app`.

Passwords are stored only in the keychain (service `com.tree4free.videopipeline.nats`). Since the app is signed ad hoc, the code signature changes with every new build; after an update macOS may ask again for access to the keychain item (choose "Always Allow").

## Manual test of the menu bar (macOS, #300)

Not testable on Linux; see also #286 for the procedure.

1. Each toggle starts and stops its process; state and menu bar icon follow (off, active, error).
2. Wrong NATS password for the hasher: "Error – retrying in N s" up to "Error – start manually"; the message contains the last log line.
3. Both services on, "Quit": confirmation, afterwards both processes are gone (`ps`), no `ffmpeg`/`SvtAv1EncApp` left. If NATS is unreachable, the app exits at the latest after the deadline plus 10 s.
4. `kill -9` of the app: `vp-encoder` and the Python worker exit after a few seconds (`VP_EXIT_WITH_PARENT`).
5. "Show Logs…" shows new lines continuously; "Open in Console" and "Show in Finder" work.
6. Service on, quit the app, restart it: the service starts again. With incomplete settings it stays off and the notice "Settings incomplete" appears.

## Manual test: storage, sleep, login (macOS, #282)

Not testable on Linux; see also #286 for the procedure.

1. Eject the share: within 30 s the window shows "Storage: Not mounted / missing"; with a running service, the warning on the service and the warning symbol in the icon. Disconnect the NAS from the network (hanging mount): "Not responding"; the menu bar stays usable.
2. `pmset -g assertions`: "Video Pipeline: encoder/hasher running" only while a service is active; turning off the setting "Prevent sleep while a service runs" removes it immediately.
3. Sleep and wake: the storage line updates without intervention.
4. "Open at login" is off on a fresh installation; on: the app starts after logout/login (or the approval notice appears); off: no more start.

## Manual test: live status (macOS, #283)

Not testable on Linux; see also #286 for the procedure.

1. Both services on: the window shows "Running · last heartbeat N s ago" per service (updated every 5 s, without restart).
2. Encode running: line with short ID, profile, percent and ETA plus a progress bar, which keep advancing; more than three jobs: "+N more". Hasher: "Hashed since start" increases after a video has been hashed.
3. Pause via the web UI: within one heartbeat interval "Paused via web UI – resume there" appears; resume: "Running" again.
4. Eject the share: "Degraded: <Detail>" from the encoder's heartbeat.
5. Disconnect NATS or stop the service (`kill -STOP`): after 3 intervals "No heartbeat for N s" in orange.
6. Quit during an encode: the dialog lists the running encodes with percent.
7. While the services run: `ls $TMPDIR/videopipeline-*.status` shows one FIFO each (`prw-------`); after stopping they are gone.
