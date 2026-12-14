# Mac Mini: Video Pipeline app

Design doc 3.3 (SMB), 6.2 (native encoder, VideoToolbox detection), 11.2 (Mac app), 13 (risks).

> **Status:** The app has **not yet been built or tested on a real Mac**. Everything here describes
> the behavior according to the implementation; the first check on the Mac Mini is tracked in
> [#286](https://github.com/Tree4Free/video-pipeline/issues/286), after which this guide will be corrected.

## 1. Overview

The **Video Pipeline app** (`VideoPipeline.app`, source code in [`../../macos-app/`](../../macos-app/README.md)) lives in the
menu bar and starts the encoder (`vp-encoder`) and the hash worker (`vp-hash-service worker`) as **child processes**. Both
run only while the app is running; when the app quits or crashes, they end too. There is no
launchd service and nothing running invisibly in the background (design doc 11.2).

Everything needed is inside the `.app` bundle: `vp-encoder`, `SvtAv1EncApp`, LGPL `ffmpeg`/`ffprobe` (with VideoToolbox) and an
embedded Python runtime with `hash-service`. Homebrew, Rust or Python do not need to be installed on the Mac.
NATS, the catalog and the other services run on the NAS ([`../truenas/README.md`](../truenas/README.md)).

| File | Purpose |
|---|---|
| `build-svtav1-essential.sh` | builds `SvtAv1EncApp` (same version and same commit as `docker/rust.Dockerfile`, verified after cloning); used by `macos-app/scripts/build-tools.sh` |
| `build-xav.sh` | optionally builds `xav`; the app uses it only via the tool override in the settings |
| `uninstall-launchd.sh` | migration helper: removes the old launchd services, shows the settings to carry over |
| `tests/test-uninstall-launchd.sh` | test of the migration helper with stubs (also runs on Linux) |
| [`legacy/`](legacy/README.md) | **deprecated** launchd fallback until the app has been verified (#286); removed in #308 |

## 2. Requirements

- Apple Silicon, macOS 14 or newer.
- On the NAS: NATS reachable with TLS, users `encoder` and `hash-worker` created (passwords matching the bcrypt hash in the
  NATS configuration), CA certificate `nats-ca.pem` copied to the Mac. The location is up to you as long as the
  file is readable, e.g. `~/Library/Application Support/VideoPipeline/nats-ca.pem`; it is selected in the settings.

## 3. Installation

1. Download `VideoPipeline-macos-arm64.dmg` from the newest `macos-app-v…` entry under
   [GitHub Releases](https://github.com/Tree4Free/video-pipeline/releases). Every push to `main` that changes the app
   publishes one. Builds of pull requests are only available as artifacts of the workflow **macOS App** (`macos-app`):
   `VideoPipeline-macos-arm64-dmg` (disk image) and `VideoPipeline-macos-arm64` (zip).
2. Open the disk image and drag `VideoPipeline.app` onto the `Applications` link.
3. First start: the app is only **ad hoc signed** and not notarized, so Gatekeeper blocks it.
   Right-click the app → **Open** → confirm Open, or in a terminal:

   ```bash
   xattr -dr com.apple.quarantine /Applications/VideoPipeline.app
   ```

4. The app appears as an icon in the menu bar (no Dock icon). Continue with sections 4 and 5.

## 4. Mounting the SMB share

The **user mounts the share themselves**; the app only checks whether `storage_root` is reachable and shows the state
(section 6). The encoder reads and writes via `storage_root`. **Recommended: autofs**, because it remounts after sleep and
network changes.

From v0.7 on, the encoder encodes the **library file** under `library/` and reads it via this SMB mount; the mount
must therefore be readable. The encoder no longer rejects anything: failures end as `encode.failed`/`verify.failed`, a result that is not
smaller as `encode.skipped`, and the library file remains unchanged.

Note: mount options such as `noowners`, `-d`/`-f` only affect the view on the Mac. Ownership and permissions of folders
created by the Mac on the NAS are determined by the SMB share; for the analyzer to be able to take over files from inbox subfolders,
see `deploy/truenas/README.md`, section "Inbox permissions (SMB)".

**a) `/etc/nsmb.conf`: SMB signing off (throughput, design doc 3.3)** – only if the NAS allows it:

```ini
[default]
signing_required=no
```

**b) autofs.** Credentials **not** in files in the repo; `auto_smb` is readable by root only.

```bash
# /etc/auto_master: add line BEFORE "+auto_master", separated by tabs:
/System/Volumes/Data/mnt/vp   auto_smb   -nobrowse,nosuid

# /etc/auto_smb (sudo; chmod 600 root:wheel):
videos   -fstype=smbfs,soft,noowners,nosuid,-d=0750,-f=0640   ://VP_USER:VP_PASSWORD@nas.local/videos
```

URL-encode `VP_USER`/`VP_PASSWORD` (`@` = `%40`). Then:

```bash
sudo chmod 600 /etc/auto_smb && sudo automount -cv
ls /System/Volumes/Data/mnt/vp/videos
```

`/Volumes` is managed by macOS; therefore the **Storage root** in the settings is
`/System/Volumes/Data/mnt/vp/videos` (mount point from `auto_master` plus name from `auto_smb`).

**Simpler variant:** in the Finder, **Go → Connect to Server…** (`smb://nas.local/videos`), save the credentials in the keychain
and add the share under **System Settings → General → Login Items**. The storage root is then
`/Volumes/videos`. After sleep this does not remount reliably; the app then shows "Storage: Not mounted / missing".

**Names (NFD/NFC):** macOS may deliver file names over SMB in decomposed form (NFD). The encoder writes only its own
names (`out.mp4`); paths in events are logical (relative to `storage_root`) and are normalized by `vp-common`;
original names are normalized by the sorter on the NAS. `storage_root` points to the mount point, nothing more.

## 5. Settings

Menu bar icon → **Settings…**. The services start only once the settings are complete.

| Setting | Meaning |
|---|---|
| NATS URL | e.g. `tls://nas.local:4222` |
| CA file | the NAS's `nats-ca.pem` (section 2) |
| User and password per role | encoder (`encoder`) and hash worker (`hash-worker`); the **passwords are stored in the keychain** (service `com.tree4free.videopipeline.nats`), never in files |
| Instance | instance name; the encoder appears as `encoder@<Host>` in the web UI |
| Storage root | mount point of the share (section 4) |
| Work directory | local working directory of the encoder, default `~/Library/Application Support/VideoPipeline/encoder-work` (**local SSD**, never on the share) |
| Log level | verbosity of the service logs |
| Tool overrides | for development only; empty = bundled tool (e.g. own `xav` via `build-xav.sh`) |
| Prevent sleep while a service runs, Open at login | **system** options, take effect immediately and are not part of *Save* |

**Check NATS** checks reachability, TLS and CA; **Check storage** checks the storage root. **Save** saves the
settings. If they are changed while a service is running, the app shows "Settings changed – restart"; only a restart of the service applies them.

## 6. Operation

- **Toggles** in the menu bar window start and stop the encoder and hash worker individually. A service that crashes
  is restarted with a delay (backoff); after several failed attempts it shows "Error – start manually" with the last log line.
- **Live status** per service: age of the last heartbeat, "Paused via web UI – resume there" (paused via the web UI),
  `degraded` with reason (e.g. share not reachable), running jobs with progress and ETA, for the hash worker the number
  of videos hashed since startup.
- **Icon:** off, active, warning (e.g. share not reachable), error.
- **Logs:** "Show Logs…" shows the output live; files under `~/Library/Logs/VideoPipeline/{encoder,hash-worker}.log`
  (rotated at 10 MB, three generations). In addition, the services forward their logs (from level `info`, credentials
  masked) via NATS to the catalog (`vp.log.batch.<service>`, #366); the files remain unchanged.
  The Mac app does not set `VP_LOG_FORWARD_LEVEL`, so the default `info` applies; the variable (`off` disables forwarding) controls the level for the NAS services or when started manually.
- **Quit:** "Quit Video Pipeline" asks for confirmation and stops both services cleanly. If the app crashes, the
  child processes exit by themselves after a few seconds (`VP_EXIT_WITH_PARENT`); the app also sets `VP_STATUS_PIPE` for
  the internal status channel. Both are part of the implementation; no intervention is needed.
- The instances appear via `vp.service.heartbeat` in the catalog's service registry and in the web UI.

## 7. Sleep and restart

- As long as a service is running and **Prevent sleep while a service runs** (default: on) is set, the app keeps the Mac awake
  (power assertion, check with `pmset -g assertions`). The display may sleep.
- Before each job, the encoder checks whether `storage_root` is reachable. If the share is not back yet after waking up,
  it reports itself as `degraded` via heartbeat, accepts no jobs (the job stays in the queue) and continues
  by itself as soon as the share is back (#107).
- After a power outage: `sudo pmset -a autorestart 1 womp 1`.
- **Unattended operation:** the app needs a **logged-in session**. For this, set up **automatic login** for the user
  (not possible with FileVault enabled; then a manual login is required after a restart) and enable
  **Open at login** in the settings (macOS may require approval under System Settings → General → Login Items).
  Services that were on when quitting then start again automatically.
- Starting entirely without login (formerly LaunchDaemon, `install.sh --system`) is deliberately no longer available with the app.

## 8. Update

The app updates itself from GitHub Releases:

- It checks the releases 15 seconds after launch and then every 6 hours (setting **Check for updates automatically**
  in the System section; **Check for Updates…** in the menu checks right away). Only releases tagged
  `macos-app-v<version>-build.<n>` with a higher build number than the running app count.
- A newer build is downloaded in the background and verified before it is offered: file size and SHA-256 against the
  digest GitHub reports for the release asset, bundle identifier, build number and code signature
  (`codesign --verify --strict --deep`).
- The menu then shows "Update … is ready". **Restart to Update** quits the app (with the usual confirmation if a
  service runs; running encodes are redelivered later), swaps the bundle and opens the new version. A plain quit
  installs the update too, without reopening the app.
- Updates need write access to the folder containing the app. They are disabled when the app runs from the disk image
  or from a quarantined download (App Translocation): move it to `/Applications` and open it from there.
- The previous version is kept in a temporary folder until macOS cleans it up.

Manual update: quit the app, copy the new `VideoPipeline.app` to `/Applications`, start it. Optionally pause the encoder via
the web UI beforehand. Since every build is newly ad hoc signed, macOS may ask again after an update for access to the
keychain entries: choose **Always Allow**.

## Migration from launchd

For Mac Minis on which the encoder and/or hash worker have so far been running as launchd services via `install.sh`. **Never run both
at the same time:** same instance, duplicate consumers, competing CPU load. The app shows "Old launchd services installed" as long as old plists exist.

1. **Pause the encoder** (web UI) and wait for running jobs to finish or cancel them ([`../../docs/operations.md`](../../docs/operations.md) 4.5).
2. **Remove the old services:**

   ```bash
   deploy/macos/uninstall-launchd.sh --dry-run       # only shows what would happen
   deploy/macos/uninstall-launchd.sh                 # LaunchAgents (default)
   sudo deploy/macos/uninstall-launchd.sh --system   # only if installed with --system (LaunchDaemons)
   ```

   The script stops (`launchctl bootout`) and removes the plists of `com.tree4free.vp.encoder` and `com.tree4free.vp.hash-worker`
   and prints the **non-secret** settings from `/opt/vp/etc/vp.env` and `vp-hash.env` (`VP_NATS_URL`, `VP_NATS_CA_FILE`,
   `VP_NATS_USER`, `VP_STORAGE_ROOT`, `VP_WORKDIR`, `VP_INSTANCE`, log level). The password is never shown, only whether it is set. Note down the output.
3. **Check that nothing is running any more:**

   ```bash
   launchctl print gui/$(id -u)/com.tree4free.vp.encoder   # expected: Could not find service
   pgrep -fl vp-encoder                                    # expected: no output
   ```

4. **Install the app** (section 3) and enter the noted settings. Enter the **passwords** from `/opt/vp/etc/vp.env`
   and `vp-hash.env` in the settings (they end up in the keychain). The CA certificate can stay where it is
   (`/opt/vp/etc/nats-ca.pem`) as long as `/opt/vp` is not deleted. The working directory may remain `/var/lib/vp/encoder` or switch to the default.
5. **Start:** toggle on; `encoder@<Host>` appears with a heartbeat in the web UI.
6. **Clean up (optional):** after confirmation (`yes`), `deploy/macos/uninstall-launchd.sh --purge` additionally removes `/opt/vp` (**including the
   old env files with passwords**, so only after step 4) and `/var/lib/vp`. Logs under `~/Library/Logs/vp` and `/var/log/vp` remain and are only listed.
   If the CA certificate is still under `/opt/vp/etc`, copy it to another location beforehand and select it again in the settings.
7. Only remove the old Homebrew FFmpeg if nothing else uses it; the app does not need it.

## Uninstalling the app

1. Disable **Open at login** in the settings (or remove it under System Settings → General → Login Items), quit the app.
2. Delete `/Applications/VideoPipeline.app`.
3. Remove leftovers:

   ```bash
   rm -rf ~/Library/Application\ Support/VideoPipeline ~/Library/Logs/VideoPipeline
   defaults delete com.tree4free.videopipeline
   security delete-generic-password -s com.tree4free.videopipeline.nats -a encoder
   security delete-generic-password -s com.tree4free.videopipeline.nats -a hash-worker
   ```

## Troubleshooting

| Symptom | Cause / solution |
|---|---|
| No heartbeat in the web UI | NATS URL, CA file or password wrong: **Check NATS** in the settings, then look at the log window ("Show Logs…") |
| "Error – start manually" | The message contains the last log line; fix the cause, switch the toggle on again |
| "Storage: Not mounted / missing" or "Not responding" | Share not mounted or NAS not reachable: check the mount (`ls <Storage root>`), `sudo automount -cv`; the encoder then continues by itself |
| Keychain asks again after an update | new ad hoc signature: **Always Allow** |
| macOS blocks the app | remove quarantine (section 3) |
| "Old launchd services installed" | old plists present: migration from launchd (above) |
| "Settings changed – restart" | switch the service off and on again |

## Fallback

If the app does not yet run on a Mac (not ruled out until the check in #286), there is the **deprecated** launchd path in
[`legacy/README.md`](legacy/README.md). Never run it together with the app.

## Limitations / status

- No `hevc-x265` on the Mac: the bundled FFmpeg is an LGPL build without libx265 (design doc 11.2, 13); available are `hevc-videotoolbox` and `av1-svt-essential`.
- `vpdq` and `faiss-cpu` are missing from the bundle; the hash worker does not need them (design doc 11.2).
- `xav` only via the tool override (`build-xav.sh`, unverified according to [`../../docs/encoder/xav.md`](../../docs/encoder/xav.md)).
- The pinned tool versions and SHA-256 checksums in `macos-app/scripts/versions.env` are partly still `UNVERIFIED`.
- **The entire app has not yet been built or tested on macOS**: [#286](https://github.com/Tree4Free/video-pipeline/issues/286).
  This also applies to installation, autofs, sleep and this guide itself.
