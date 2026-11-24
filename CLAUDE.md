# Video-Pipeline – Arbeitsregeln für Agenten

Modulare, eventgesteuerte Video-Pipeline (Ingest → Hashing/Duplikate → AV1/H.265-Encoding → Einsortierung) mit Web-UI.
**Maßgeblich ist [`docs/design-doc.md`](docs/design-doc.md).** Lies die im Issue genannten Abschnitte, bevor du anfängst.

## Repository

| Pfad | Inhalt | Sprache |
|---|---|---|
| `schemas/` | JSON-Schemas für Events, Commands, Config – einzige Quelle der Wahrheit | JSON Schema |
| `crates/common` | Event-Umschlag, NATS, Config-Watch, Heartbeat, Pfad-Mapping | Rust |
| `crates/analyzer` | Inbox, Ingest, Probe, Rejects, Duplikat-Entscheidung | Rust |
| `crates/encoder` | Encoding, Dekodier-Prüfung | Rust |
| `crates/sorter` | Bibliothek, Künstlerliste, Papierkorb | Rust |
| `crates/catalog` | SQLite, Event-Log, REST/WS-API, liefert Web-UI aus | Rust |
| `python/hash-service` | vPDQ-Hash-Worker und FAISS-Matcher | Python |
| `web/` | Web-UI (SPA) | TypeScript |
| `deploy/` | Dockerfiles, TrueNAS-Compose, launchd, NATS-Config | – |

## Befehle

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
```

```bash
cd python/hash-service && pip install -e '.[dev]' && ruff check . && ruff format --check . && pytest
```

## Workflow: ein Issue = ein Agent = ein PR

1. **Issue wählen:** nur Issues mit `status:ready` (Label-Filter auf GitHub), deren „Blockiert durch“-Issues geschlossen sind. Kommentiere „Übernommen“ und setze `status:in-progress`.
2. **Branch:** `issue-<nr>-<kurzname>` von aktuellem `main`.
3. **Umsetzen:** nur den Umfang des Issues. Was dir außerhalb auffällt → neues Issue, nicht miterledigen.
4. **PR:** Titel `[#<nr>] <Titel>`, Body nach `.github/pull_request_template.md`, `Closes #<nr>`. Label `status:needs-review` setzen.
5. **Review durch einen anderen Agenten:** prüft gegen die Akzeptanzkriterien und die Review-Checkliste im PR-Template, kommentiert konkret (Datei:Zeile). Ergebnis: Approve oder „Changes requested“ (`status:changes-requested`). Der Autor-Agent arbeitet nach, bis der Reviewer zustimmt. Gemergt wird von einem Menschen.
6. **Nach dem Merge:** Prüfe die im Issue unter „Blockiert“ genannten Issues. Sind alle ihre Blocker geschlossen, setze dort `status:ready` (statt `status:blocked`). Übersicht und Wellen: Tracking-Issue #53 (Roadmap).
7. **Schnittstellen ändern:** Muss ein Schema oder eine `common`-API geändert werden, die andere Issues nutzen, dafür ein eigenes kleines PR zuerst – nicht im Feature-PR verstecken.

## Konventionen

- **Events nur über die generierten Typen aus `schemas/`** – keine handgeschriebenen Nachrichtenstrukturen. Subjects und Event-Katalog: Design-Doc 4.3.
- **Pfade in Events sind logisch** (relativ zu `storage_root`), nie absolut (Design-Doc 3.3).
- **Jeder Handler ist idempotent** (Zustellung „mindestens einmal“), merkt sich verarbeitete Event-IDs.
- **Die Pipeline löscht nie Dateien.** Verschieben nur per atomarem `rename` innerhalb von `/data`; „Löschen“ = nach `trash/`. Endgültig gelöscht wird nur über `vp.trash.purge`.
- **Externe Werkzeuge** (ffmpeg, ffprobe, SvtAv1EncApp, xav) als Prozesse aufrufen, nicht als Bibliothek linken. In Tests hinter einem Trait/Interface mocken.
- Rust-Abhängigkeiten nur über `[workspace.dependencies]` im Wurzel-`Cargo.toml`.
- Fehler: `thiserror` in Bibliotheksmodulen, `anyhow` in `main`. Logs mit `tracing`, strukturiert.
- Code und Bezeichner Englisch; Doku, Issues und PRs Deutsch.
- Keine Secrets im Repo.
