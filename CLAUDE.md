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

## Workflow: Planen → Implementieren → Review & Merge

Drei Rollen, jede mit festem Modell. Ein Issue durchläuft die Status-Labels in dieser Reihenfolge:

```
status:blocked → status:needs-plan → status:planned → status:in-progress → status:needs-review ⇄ status:changes-requested → (Merge, Issue geschlossen)
```

| Label | Bedeutung | Wer setzt es |
|---|---|---|
| `status:blocked` | Mindestens ein „Blockiert durch“-Issue ist noch offen | Anlage / Koordinator |
| `status:needs-plan` | Alle Blocker geschlossen, es fehlt ein Plan | Reviewer nach dem Merge (Schritt R5), Koordinator |
| `status:planned` | Plan steht im Issue – **erst jetzt** darf implementiert werden | Planer |
| `status:in-progress` | Ein Implementierer arbeitet daran | Implementierer |
| `status:needs-review` | PR offen, wartet auf Review | Implementierer |
| `status:changes-requested` | Review verlangt Nacharbeit | Reviewer |

### Rolle 1: Planer (Modell Opus, eine Instanz)

Bearbeitet alle Issues mit `status:needs-plan`, eines nach dem anderen. Schreibt **keinen Code**.

1. Issue, verlinkte Blocker-PRs, die genannten Abschnitte im Design-Doc und den **aktuellen Code auf `main`** lesen. Ein Plan, der vorhandene Typen und Module ignoriert, ist wertlos.
2. Den Plan als **einen Kommentar** im Issue posten, beginnend mit `## Implementierungsplan` (Vorlage unten). Wird ein Plan später überarbeitet, diesen Kommentar bearbeiten, keinen zweiten anlegen.
3. `status:needs-plan` → `status:planned`.
4. Sind Fragen offen, die nur der Nutzer entscheiden kann: Frage im Issue stellen, Label `needs-decision` setzen, Status bleibt `status:needs-plan`.
5. Ist ein Issue zu groß für einen PR (Faustregel: mehr als ~600 geänderte Zeilen Produktivcode), in kleinere Issues aufteilen, statt einen Riesenplan zu schreiben.

**Vorlage für den Plan:**

```markdown
## Implementierungsplan

**Ziel:** ein Satz.

### Schritte
1. … (Datei/Modul, was genau, welche vorhandenen Typen/Funktionen werden genutzt)

### Schnittstellen
Öffentliche Typen/Funktionen/Events mit Signatur, die andere Issues nutzen werden.

### Abnahmekriterien
- [ ] konkret prüfbar, z. B. „Test `x::y` deckt Fall Z ab“, „`cargo test -p vp-catalog` grün“, „Event `vp.video.probed` validiert gegen Schema“
- [ ] Alle Akzeptanzkriterien aus der Issue-Beschreibung (ggf. präzisiert)
- [ ] CI grün

### Tests
Welche Tests in welcher Datei, inkl. Fehlerfälle.

### Nicht Teil dieses Issues
…

### Risiken / offene Punkte
…
```

### Rolle 2: Implementierer (Modell Sonnet, höchstens 2 gleichzeitig)

Setzt einen Plan um. Nur Issues mit `status:planned`.

1. Kommentiere „Übernommen“, setze `status:in-progress`.
2. **Branch:** `issue-<nr>-<kurzname>` von aktuellem `main`.
3. **Plan umsetzen.** Weicht die Umsetzung vom Plan ab, im PR begründen. Ist der Plan nicht umsetzbar, im Issue kommentieren, `status:needs-plan` setzen und aufhören – nicht selbst neu planen.
4. **Sub-Agenten:** höchstens **2** pro Implementierer, z. B. für Recherche oder Tests. Sub-Agenten dürfen **keine** weiteren Agenten starten (keine Rekursion); sag ihnen das im Auftrag ausdrücklich.
5. Lokal alle Befehle aus „Befehle“ für den betroffenen Bereich ausführen. Vor dem PR aktuellen `main` mergen.
6. **PR:** Titel `[#<nr>] <Titel>`, Body nach `.github/pull_request_template.md`, `Closes #<nr>`, Abnahmekriterien aus dem Plan abgehakt. `status:needs-review` setzen, PR abonnieren, Review-Anmerkungen und CI-Fehler nacharbeiten.
7. Was außerhalb des Umfangs auffällt → neues Issue (mit `status:blocked` oder `status:needs-plan`), nicht miterledigen.

### Rolle 3: Reviewer & Merger (Modell Opus, eine Instanz)

Reviewt PRs mit `status:needs-review`, einen nach dem anderen, und **merged selbstständig**, wenn alles passt.

1. Prüfe gegen die **Abnahmekriterien des Plans**, die Akzeptanzkriterien des Issues und die Review-Checkliste im PR-Template. Lokale Prüfungen selbst ausführen.
2. Befunde als GitHub-Review mit Kommentaren an Datei:Zeile. Echte Mängel → „Änderungen nötig“, `status:changes-requested`; Kleinigkeiten nicht blockierend.
3. **Merge-Bedingungen (alle):** alle Abnahmekriterien erfüllt, alle CI-Checks am aktuellen PR-Head grün, keine Merge-Konflikte, keine offenen blockierenden Befunde.
4. **Merge:** Squash-Merge (`gh api -X PUT repos/Tree4Free/video-pipeline/pulls/<nr>/merge -f merge_method=squash`). Hat sich `main` seit dem letzten CI-Lauf geändert, erst den Implementierer `main` mergen lassen und CI abwarten.
5. **Nach dem Merge:** Issue ist geschlossen (über `Closes #…`). Für jedes Issue unter „Blockiert“: Sind alle seine Blocker geschlossen → `status:blocked` durch `status:needs-plan` ersetzen.
6. Nicht blockierende Hinweise, die Arbeit erzeugen → Folge-Issue anlegen.

### Koordinator (Haupt-Session)

Startet die Agenten nach diesen Grenzen: ein Planer, höchstens zwei Implementierer, ein Reviewer. Hält die Labels konsistent und meldet den Stand an den Nutzer.

### Schnittstellen ändern

Muss ein Schema oder eine `common`-API geändert werden, die andere Issues nutzen, dafür ein eigenes kleines Issue/PR zuerst – nicht im Feature-PR verstecken.

Übersicht und Wellen: Tracking-Issue #53 (Roadmap).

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
