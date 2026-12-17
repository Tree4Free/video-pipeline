# Video-Pipeline – working rules for agents

Single Rust service that ingests videos, detects duplicates with vPDQ perceptual hashes and files them into a library, with a server-rendered web UI and a public API for remote hash workers.
**[`docs/design-doc.md`](docs/design-doc.md) is authoritative.** Version 2 is being built on the `feat/v2` integration branch.

## Repository

| Path | Contents |
|---|---|
| `crates/vp-core` | Domain types, config, logical paths, naming helpers, ffprobe wrapper, event bus |
| `crates/vp-catalog` | SQLite schema, migrations, repositories, event log, persistent job queue |
| `crates/build-info` | Build-script helper that embeds the git commit |
| `docs/` | Design doc and guides |

## Commands

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
```

## Workflow

- Branches: `feat/<name>`, `fix/<name>`, `doc/<name>`. During the rewrite, phase PRs target `feat/v2`.
- PRs are merged automatically once CI is green.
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
