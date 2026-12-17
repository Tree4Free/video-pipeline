# Video Pipeline Worker (macOS menu bar app)

A menu bar app for Apple silicon Macs that runs `vp-hash-worker` so the Mac helps the server
hash videos. Everything is bundled: the app contains `vp-hash-worker`, `ffmpeg` and `ffprobe`
(an LGPL build with VideoToolbox and dav1d), so nothing has to be installed.

The worker's lifecycle is tied to the app. It runs as a child process of the app, never as a
background service: quitting the app stops the worker (it gets SIGTERM and, after 10 seconds,
SIGKILL), and if the app crashes or is killed, the worker notices that its stdin pipe closed
(`--exit-with-parent`) and stops by itself. Nothing is installed in `launchd`.

## Install and set up

1. Install the app with Homebrew:

   ```bash
   brew install --cask tree4free/tools/video-pipeline-worker
   ```

   `brew upgrade` picks up new releases. Without Homebrew, download
   `VideoPipelineWorker-macos-arm64.dmg` from the latest release (or the CI run of a pull request),
   open it and drag the app to Applications.
2. The app is signed ad hoc only, not notarized. The cask removes the quarantine flag, so it
   opens directly. A copy from the disk image needs this on the first start: right-click the
   app → Open, or run `xattr -dr com.apple.quarantine "/Applications/Video Pipeline Worker.app"`.
3. On the server, open **Hash workers**, add a worker with just an id (for example `macbook`)
   and copy its token; it is shown only once. The app reports its name and parallel jobs when it
   first connects.
4. In the app: menu bar icon → **Settings…**. Enter the server address (for example
   `http://nas.local:8080`) and the token, then **Save**. The token is stored in the login
   keychain (service `com.tree4free.vp-hash-worker`), never in the settings or on the command
   line.
5. Switch the worker on in the menu.

### Coming from VP Hash Worker

The app was called VP Hash Worker before (cask `vp-hash-worker`). `brew upgrade` moves an
existing installation to the new cask. The settings and the token carry over, because the bundle
identifier did not change. Switch **Open at login** on again, because the login item belongs to
the old app. If you installed from the disk image, delete `VPHashWorker.app` from Applications.

### Reading files: download or shared folder

By default the worker downloads each video from the server. If the Mac has the server's
storage root mounted (for example the SMB share at `/Volumes/videos`), choose it as **Shared
folder**: the worker then reads the files directly, which is faster and needs no local space.
**Automatic** uses the shared folder when one is set and downloads otherwise; the server
confirms the mode in the handshake (shown in the menu).

### Other settings

- **Worker name** and **Parallel jobs** (default: the host name and half of the cores) are
  synced with the server's **Hash workers** page: change them in the app or on the web page and
  the other side follows. A change on the web page applies while the worker runs, without a
  restart. The weight is set on the web page only; the settings window shows it.
- **Downloads:** without a shared folder, each video is downloaded to
  `~/Library/Caches/vp-hash-worker/` and deleted as soon as it is hashed (also when hashing
  fails). Files left behind by a crash are removed the next time the worker starts. A shared
  folder needs no local space at all.
- **Start the worker when the app starts** and **Open at login** together make the Mac a worker
  whenever someone is logged in.
- **Keep the Mac awake while hashing** holds an idle-sleep assertion only while a video is being
  hashed (`pmset -g assertions` shows "Video Pipeline Worker is hashing videos").

## What the menu shows

The current state (connecting, waiting for videos, hashing *n* videos), a progress bar per
video, counts since the start, the server version and the file access mode. **Show Log** opens
the worker's log, which is also written to `~/Library/Logs/Video Pipeline Worker/worker.log` (rotated
at 5 MB).

When the worker ends unexpectedly the app restarts it after 2, 5, 15, 30 and then every 60
seconds. A wrong token or a server with an incompatible protocol version is not retried: the
menu shows the server's message until the settings change.

## Development

| Path | Contents |
|---|---|
| `Sources/HashWorkerCore` | Logic without UI (Foundation only, also builds on Linux): settings and validation, launch command (`LaunchSpec`), status line parser (`StatusEvent`), menu state reducer (`WorkerStatus`), restart policy, process supervision (`WorkerProcess`), log buffer |
| `Sources/VideoPipelineWorker` | SwiftUI app (macOS only): menu bar, settings and log windows, keychain, sleep assertion, login item |
| `Tests/HashWorkerCoreTests` | XCTest; `Fixtures/status-lines.jsonl` is written by the Rust test `status_lines_match_the_app_fixture` in `vp-hash-worker`, so both sides check the status line format |
| `scripts/build-tools.sh` | Builds ffmpeg/ffprobe (pinned and verified sources in `versions.env`) |
| `scripts/build-app.sh` | Builds the app, bundles the worker and the tools, signs ad hoc, creates the zip and the disk image |
| `scripts/make-icon.py` | Draws `Resources/AppIcon.icns` from the web UI's icon (`crates/vp-web/assets/icon.svg`); needs Pillow |
| `scripts/render-cask.sh` | Writes the Homebrew cask from `homebrew/video-pipeline-worker.rb.in`; the release job pushes it to the `Tree4Free/homebrew-tools` tap (secret `HOMEBREW_TAP_TOKEN`) |
| `scripts/check-linkage.sh` | Fails when a bundled program links anything outside the system libraries |

```bash
# macOS (Xcode 16+): lint, test, build
swift format lint --strict --recursive Package.swift Sources Tests
swift test
scripts/build-app.sh                     # VP_APP_SKIP_TOOLS=1 builds only the UI

# Core and tests on Linux
docker run --rm -v "$PWD:/src" -w /src swift:6.1-noble swift test
```

Build-time Homebrew packages for the tools: `brew install nasm meson ninja pkg-config`.

### Manual test

1. Switch the worker on and off in the menu; `ps -ax | grep vp-hash-worker` follows.
2. Quit the app while a video is being hashed: the worker process is gone within seconds.
3. `kill -9` the app: the worker ends by itself within a second.
4. Enter a wrong token: the menu shows the server's error and the worker is not restarted.
5. Disconnect the network while running: the menu shows "Connecting…" and recovers.
