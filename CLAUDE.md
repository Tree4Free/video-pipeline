# Video-Pipeline – working rules for agents

Single Rust service that ingests videos, detects duplicates with vPDQ perceptual hashes and files them into a library, with a server-rendered web UI and a public API for remote hash workers.
**[`docs/design-doc.md`](docs/design-doc.md) is authoritative.**

## Repository

| Path | Contents |
|---|---|
| `crates/vp-core` | Domain types, config, logical paths, naming helpers, ffprobe wrapper, event bus |
| `crates/vp-catalog` | SQLite schema, migrations, repositories, event log, persistent job queue |
| `crates/vp-hash-api` | Hash Worker API v1: protocol types, version rules, hash profiles, OpenAPI document; feature `hasher` hashes with video-hasher |
| `crates/vp-hasher` | Weighted dispatcher, local worker, result intake, server side of the Hash Worker API |
| `crates/vp-hash-worker` | Remote hash worker (library + binary) |
| `crates/vp-matcher` | Duplicate detection: FAISS index, vPDQ comparison, match job |
| `crates/vp-analyzer` | Inbox scan, ingest, probe job, rejects, duplicate step and decisions, quality comparison |
| `crates/vp-sorter` | Naming rules, remux to MP4, sort job (library moves), library import |
| `crates/vp-extensions` | Scriptable extensions (Rune): actions, timers, event hooks, HTTP and GraphQL ([guide](docs/extensions.md)) |
| `crates/vp-web` | Web UI: askama templates, htmx, SSE, Tailwind CSS (`tools/build-css.sh`) |
| `crates/vp-server` | The server binary: wiring, CLI, background tasks |
| `macos-app` | Menu bar app (SwiftUI) that bundles and supervises `vp-hash-worker` |
| `crates/build-info` | Build-script helper that embeds the git commit |
| `deploy/` | Container image (`deploy/docker/Dockerfile`), TrueNAS/Compose setup |
| `docs/` | Design doc and guides |

## Commands

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
```

## Workflow

- Branches: `feat/<name>`, `fix/<name>`, `doc/<name>`; PRs target `main`.
- PRs are merged automatically once CI is green.
- Hash Worker API changes: follow the versioning rules in [`docs/hash-worker-protocol.md`](docs/hash-worker-protocol.md), then regenerate the spec with `UPDATE_OPENAPI=1 cargo test -p vp-hash-api openapi` and check in `docs/api/hash-worker-v1.yaml`.
- Worker status lines (`vp-hash-worker --status-json`): regenerate the shared fixture with `UPDATE_FIXTURES=1 cargo test -p vp-hash-worker status` and update the app's parser and tests.
- UI changes: after editing templates, run `tools/build-css.sh` and check in `crates/vp-web/assets/app.css`.
- Database changes: append a migration in `crates/vp-catalog/src/schema.rs`; never edit a released one.

## Conventions

- **Paths in the database and the APIs are logical** (relative to `storage_root`, `/`-separated, NFC), never absolute.
- **Every job handler is idempotent**: the job queue delivers at least once.
- **The pipeline never deletes files.** Moving only via atomic `rename` within the storage root; "deleting" = moving to `trash/`. Final deletion only on an explicit purge.
- **External tools** (ffmpeg, ffprobe) are invoked as processes, not linked. Put them behind a trait so tests can fake them.
- Rust dependencies only via `[workspace.dependencies]` in the root `Cargo.toml`.
- Errors: `thiserror` in library crates, `anyhow` in binaries. Logs with `tracing`, structured.
- Everything in English: code, comments, commit messages, logs, docs, issues and PRs.
- No secrets in the repo.
