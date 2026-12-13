# Video-Pipeline

Modular, event-driven pipeline that automatically takes in videos, detects duplicates via vPDQ perceptual hashing, encodes space-efficiently to AV1 (or H.265), verifies the result with a decode pass, and files it into a library based on the file name. A web UI monitors and configures everything and is used to decide on duplicates.

- **Design:** [`docs/design-doc.md`](docs/design-doc.md)
- **Working rules (agents & humans):** [`CLAUDE.md`](CLAUDE.md)
- **Installation on TrueNAS Scale:** [operations manual, section 2](docs/operations.md#2-nas-installation-truenas-scale) (step by step); compose stack and files: [`deploy/truenas/README.md`](deploy/truenas/README.md)
- **File permissions on TrueNAS (datasets, user `apps`, SMB, ACLs):** [`docs/truenas-permissions.md`](docs/truenas-permissions.md)
- **Tasks:** GitHub issues, organized by milestones M1–M7, overview with parallelization waves in the [roadmap issue #53](https://github.com/Tree4Free/video-pipeline/issues/53)

## Architecture at a glance

```
Web-UI ──REST/WS──▶ Catalog (Rust, SQLite, Event-Log)
                         │
═══════════════ NATS JetStream (Events, Work-Queues, Config-KV) ═══════════════
     │                │                    │                  │
 Analyzer (Rust)  Hash-Service (Py)   Encoder (Rust)     Sorter (Rust)
 Ingest/Probe/    Worker n× / Matcher  AV1/H.265 +        Library,
 Decision         (FAISS)              Decode-Check       Artists, Trash
```

NAS (TrueNAS Scale, Intel N95): broker, catalog, web UI, analyzer, hash service, sorter.
Mac Mini (M6): encoder natively, plus hash workers during the initial backlog.

## Development

```bash
cargo test --workspace
```

```bash
cd python/hash-service && pip install -e '.[dev]' && pytest
```
