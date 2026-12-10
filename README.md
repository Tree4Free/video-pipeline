# Video-Pipeline

Modulare, eventgesteuerte Pipeline, die Videos automatisch übernimmt, Duplikate per vPDQ-Wahrnehmungs-Hash erkennt, platzsparend nach AV1 (bzw. H.265) kodiert, das Ergebnis per Dekodier-Durchlauf prüft und anhand des Dateinamens in eine Bibliothek einsortiert. Eine Web-UI überwacht und konfiguriert alles und dient zur Entscheidung über Duplikate.

- **Design:** [`docs/design-doc.md`](docs/design-doc.md)
- **Arbeitsregeln (Agenten & Menschen):** [`CLAUDE.md`](CLAUDE.md)
- **Installation auf TrueNAS Scale:** [Betriebshandbuch, Abschnitt 2](docs/operations.md#2-installation-nas-truenas-scale) (Schritt für Schritt); Compose-Stack und Dateien: [`deploy/truenas/README.md`](deploy/truenas/README.md)
- **Dateiberechtigungen auf TrueNAS (Datasets, Benutzer `apps`, SMB, ACLs):** [`docs/truenas-permissions.md`](docs/truenas-permissions.md)
- **Aufgaben:** GitHub-Issues, gegliedert nach Meilensteinen M1–M7, Übersicht mit Parallelisierungs-Wellen im [Roadmap-Issue #53](https://github.com/Tree4Free/video-pipeline/issues/53)

## Architektur in Kürze

```
Web-UI ──REST/WS──▶ Catalog (Rust, SQLite, Event-Log)
                         │
═══════════════ NATS JetStream (Events, Work-Queues, Config-KV) ═══════════════
     │                │                    │                  │
 Analyzer (Rust)  Hash-Service (Py)   Encoder (Rust)     Sorter (Rust)
 Ingest/Probe/    Worker n× / Matcher  AV1/H.265 +        Bibliothek,
 Entscheidung     (FAISS)              Decode-Check       Künstler, Papierkorb
```

NAS (TrueNAS Scale, Intel N95): Broker, Catalog, Web-UI, Analyzer, Hash-Service, Sorter.
Mac Mini (M6): Encoder nativ, beim Erstbestand zusätzlich Hash-Worker.

## Entwicklung

```bash
cargo test --workspace
```

```bash
cd python/hash-service && pip install -e '.[dev]' && pytest
```
