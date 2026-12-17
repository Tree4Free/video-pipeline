# Video-Pipeline

Takes in videos, detects duplicates via vPDQ perceptual hashing and files them into a library based on the file name. A web UI shows the pipeline, the duplicate decisions and the library. Hashing can be spread over several machines with remote hash workers.

- **Design:** [`docs/design-doc.md`](docs/design-doc.md)
- **Working rules:** [`CLAUDE.md`](CLAUDE.md)

Version 2 (a single Rust service) is being built on the `feat/v2` branch.

## Development

```bash
cargo test --workspace
```
