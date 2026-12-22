# Video-Pipeline

Takes in videos, detects duplicates via vPDQ perceptual hashing and files them into a library based on the file name. A web UI shows the pipeline, the duplicate decisions and the library. Hashing can be spread over several machines with remote hash workers.

- **Design:** [`docs/design-doc.md`](docs/design-doc.md)
- **Working rules:** [`CLAUDE.md`](CLAUDE.md)
- **Coming from v1:** [`docs/migration-v1-to-v2.md`](docs/migration-v1-to-v2.md)
- **Install (TrueNAS, Docker):** [`deploy/truenas/README.md`](deploy/truenas/README.md)
- **Extensions (scripts for external APIs):** [`docs/extensions.md`](docs/extensions.md)
- **Operations (configuration, permissions, backups):** [`docs/operations.md`](docs/operations.md)

Version 2 is a single Rust service. Version 1 (NATS, Python hash service, encoder) is in the git
history of `main` before the v2 merge.

## Development

FAISS (used by `vp-server`) is compiled from source during the build. It needs cmake, a C++
compiler, BLAS, LAPACK and GNU OpenMP, so the server is built on Linux (Debian/Ubuntu:
`apt install cmake g++ libopenblas-dev liblapack-dev`). `vp-hash-worker` does not use FAISS and
builds on macOS too.

```bash
cargo test --workspace
```
