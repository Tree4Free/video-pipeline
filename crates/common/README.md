# vp-common

Shared building blocks of all Rust services (design doc 3.4): event envelope, NATS/JetStream connection, config watch on `vp-config`, heartbeat, path mapping (`storage_root`), logging.

## Service runtime (`runtime`, `heartbeat`, `pause`)

All Rust services start via `Runtime::start(ServiceInfo, RuntimeArgs)` and end with
`run_until_shutdown()`. Sequence: connect to NATS → ensure streams (`CreateOnly`, catalog:
`CreateOrUpdate`) → check `storage_root` → map SIGTERM/SIGINT to `shutdown` →
start heartbeat and pause/resume consumer. On exit, a final heartbeat with
`stopping` is sent, after which the connection is flushed.

**Shutdown (#299):** Every NATS-dependent step is time-limited so that the process ends even
without a reachable server: final heartbeat 2 s, task joins 5 s each, final flush 2 s,
flush after core publish 5 s (`Publisher::with_flush_timeout`). Skipped steps are logged as
warnings. As a last resort, a hard deadline of 20 s after the first
SIGTERM/SIGINT (or loss of the parent process) terminates the process with exit code 1; a second
signal terminates immediately. A clean shutdown ends with exit code 0.

| Variable | Meaning | Default |
|---|---|---|
| `VP_NATS_URL` | NATS server | `nats://127.0.0.1:4222` |
| `VP_NATS_USER`, `VP_NATS_PASSWORD` | Credentials (only together) | – |
| `VP_NATS_CA_FILE` | CA certificate for `tls://` | – |
| `VP_STORAGE_ROOT` | Root of the media storage | – |
| `VP_INSTANCE` | Host part of the instance name `<service>@<host>` | `HOSTNAME`, `/etc/hostname` |
| `VP_HEARTBEAT_INTERVAL_S` | Heartbeat interval | `10` |
| `VP_EXIT_WITH_PARENT` | With `1`/`true`: orderly shutdown (like SIGTERM) as soon as the parent process ends (Mac app, design doc 11.2). The parent PID is checked every second; the parent process must start the service directly (or via `exec`). Start with PPID 1 → immediate shutdown. Invalid values abort the start | off |

**Heartbeat:** status priority `stopping` > `starting` > `paused` > `degraded` > `running`.
`status_detail` only for `degraded` (`Runtime::health().set_degraded(Some(grund))`),
`load.active_jobs` counts `Runtime::job_guard()`.

**Pause/resume:** `vp.service.pause`/`vp.service.resume` apply to the instance if `service`
matches and `instance` is missing or equals `<service>@<host>`. The command sets the status and
immediately triggers a heartbeat. Consumers that use `run_consumer_gated` with `Runtime::pause_gate()`
do not start new messages during the pause; running handlers are finished.
**The pause applies only at runtime** – after a restart the instance runs again.
