# Deprecated fallback: encoder and hash worker as launchd services

> **DEPRECATED (#284).** The recommended way is the Mac app, see [`../README.md`](../README.md).
> This folder remains only as a fallback until the app has been verified on a real Mac (#286),
> and will be removed afterwards (#308).
>
> **Never run at the same time as the app** (same instance, duplicate consumers). Before switching to the app,
> run [`../uninstall-launchd.sh`](../uninstall-launchd.sh), see
> [Migration from launchd](../README.md#migration-from-launchd).

When to use: only if the app does not work on the Mac yet (#286). SMB share, NATS access and
requirements as in [`../README.md`](../README.md); here the CA certificate is located at `/opt/vp/etc/nats-ca.pem`.

| File | Purpose |
|---|---|
| `install.sh` | idempotent installation (Homebrew, directories, binary, venv, plists) |
| `run-with-env.sh` | loads the env file and starts the service (launchd does not read env files) |
| `launchd/*.plist` | templates for encoder and hash worker (placeholders `@PREFIX@` etc. are set by `install.sh`) |
| `vp.env.example` | template for `/opt/vp/etc/vp.env`, placeholders only |

Layout on the Mac: `/opt/vp/{bin,etc,venv}`, encoder working directory `/var/lib/vp/encoder`
(**local SSD**, never on the share), logs `~/Library/Logs/vp/` (LaunchAgent) or `/var/log/vp/` (`--system`).

## Installation

```bash
git clone https://github.com/Tree4Free/video-pipeline && cd video-pipeline
# Variant A: encoder from CI artifact (vp-encoder-aarch64-apple-darwin)
deploy/macos/legacy/install.sh --encoder-binary ~/Downloads/vp-encoder
# Variant B: build locally (cargo build --release -p vp-encoder)
deploy/macos/legacy/install.sh
# Autostart at boot without login (LaunchDaemon, with sudo):
sudo deploy/macos/legacy/install.sh --system --encoder-binary ~/Downloads/vp-encoder
```

Options: `--no-brew`, `--no-hash-worker`, `--no-start`. The script creates `/opt/vp/etc/vp.env` and `vp-hash.env`
from the template (mode `0600`, only if not present) and then starts the services. **Then adjust both
files** (`VP_NATS_URL`, `VP_STORAGE_ROOT`, `VP_NATS_USER`, `VP_INSTANCE=macmini` → instance `encoder@macmini`).

**Secrets:** `VP_NATS_PASSWORD` is only in `/opt/vp/etc/*.env` (`chmod 600`, owner = service user), never in the repo.
The password must match the user's bcrypt hash in the NATS configuration on the NAS.

## Operation

```bash
D=gui/$(id -u)            # with --system: D=system
launchctl print $D/com.tree4free.vp.encoder | head   # status
launchctl kickstart -k $D/com.tree4free.vp.encoder   # (re)start after changing vp.env
launchctl bootout $D/com.tree4free.vp.encoder        # stop
tail -f ~/Library/Logs/vp/encoder.err.log            # logs (JSON; VP_LOG_FORMAT=pretty for reading)
# Log level: the encoder reads RUST_LOG, the hash worker (Python) VP_LOG_LEVEL
```

If it crashes, launchd restarts the service (`KeepAlive`, `ThrottleInterval` 10 s).

**Update:** pull the new state and run `install.sh` again (env files remain unchanged).
**Uninstallation:** [`../uninstall-launchd.sh`](../uninstall-launchd.sh).

## Hash worker for the initial backlog (venv)

`install.sh` sets it up; manually this corresponds to:

```bash
python3.13 -m venv /opt/vp/venv
/opt/vp/venv/bin/pip install --upgrade pip
/opt/vp/venv/bin/pip install './python/hash-service[hashing]'    # vpdq, pdqhash, faiss-cpu
cp deploy/macos/legacy/vp.env.example /opt/vp/etc/vp-hash.env && chmod 600 /opt/vp/etc/vp-hash.env   # VP_NATS_USER=hash-worker
```

- Start: `launchctl bootstrap $D ~/Library/LaunchAgents/com.tree4free.vp.hash-worker.plist`.
- Stop (after the initial backlog): `launchctl bootout $D/com.tree4free.vp.hash-worker`.
- Logs: `~/Library/Logs/vp/hash-worker.{out,err}.log`; the process runs `vp-hash-service worker`.
- Direct test without launchd: `VP_ENV_FILE=/opt/vp/etc/vp-hash.env /opt/vp/bin/run-with-env.sh /opt/vp/venv/bin/vp-hash-service worker`.
