# Video-Pipeline – working rules for agents

Modular, event-driven video pipeline (ingest → hashing/duplicates → AV1/H.265 encoding → sorting into the library) with a web UI.
**[`docs/design-doc.md`](docs/design-doc.md) is authoritative.** Read the sections named in the issue before you start.

## Repository

| Path | Contents | Language |
|---|---|---|
| `schemas/` | JSON schemas for events, commands, config – single source of truth | JSON Schema |
| `crates/common` | Event envelope, NATS, config watch, heartbeat, path mapping | Rust |
| `crates/analyzer` | Inbox, ingest, probe, rejects, duplicate decision | Rust |
| `crates/encoder` | Encoding, decode check | Rust |
| `crates/sorter` | Library, artist list, trash | Rust |
| `crates/catalog` | SQLite, event log, REST/WS API, serves the web UI | Rust |
| `python/hash-service` | vPDQ hash worker and FAISS matcher | Python |
| `web/` | Web UI (SPA) | TypeScript |
| `macos-app/` | Native macOS menu bar app (SwiftUI), starts the encoder and hash worker as child processes | Swift |
| `deploy/` | Dockerfiles, TrueNAS compose, macOS guide/build scripts, NATS config | – |

## Commands

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
```

```bash
cd python/hash-service && pip install -e '.[dev]' && ruff check . && ruff format --check . && pytest
```

```bash
cd web && npm ci && npm run lint && npm run check && npm test && npm run build
```

```bash
# macOS only (Xcode 15+/Swift 5.9+, brew install swift-format)
cd macos-app && swift-format lint --strict --recursive Package.swift Sources Tests && swift test && scripts/build-app.sh
# Core module + tests also on Linux
cd macos-app && docker run --rm -v "$PWD/..:/src" -w /src/macos-app swift:5.10 swift test
```

After changes to `docs/api/openapi.yaml`, additionally run `npm run gen:api` in `web/` and check in `src/lib/api/schema.d.ts`.

After every schema change, run the codegen and check in the generated code (CI job `codegen` checks for drift; prerequisites: `pip install -e 'python/hash-service[dev]'` and Node ≥ 22). The script also generates `web/src/lib/events/types.gen.ts`; `npm run check` only checks this file (`npm run gen:event-types` writes it on its own):

```bash
tools/codegen.sh
```

## Workflow: plan → implement → review & merge

Three roles, each with a fixed model. An issue moves through the status labels in this order:

```
status:blocked → status:needs-plan → status:planned → status:in-progress → status:needs-review ⇄ status:changes-requested → (merge, issue closed)
```

| Label | Meaning | Who sets it |
|---|---|---|
| `status:blocked` | At least one "blocked by" issue is still open | Creation / coordinator |
| `status:needs-plan` | All blockers closed, a plan is missing | Reviewer after the merge (step R5), coordinator |
| `status:planned` | Plan is in the issue – **only now** may it be implemented | Planner |
| `status:in-progress` | An implementer is working on it | Implementer |
| `status:needs-review` | PR open, waiting for review | Implementer |
| `status:changes-requested` | Review requires rework | Reviewer |

### Role 1: Planner (model Opus, one instance)

Works on issues with `status:needs-plan`, one after another. Writes **no code**.

- **Plan buffer:** At most **4** issues may carry `status:planned` at the same time (issues in progress do not count). If the buffer is full, the planner ends its round. This keeps plans close to the current code on `main`.
- **Order:** issues on the critical path first, i.e. those with the most issues (directly and indirectly) blocked by them; on a tie, the lower wave from #53.

1. Read the issue, linked blocker PRs, the named sections in the design doc and the **current code on `main`**. A plan that ignores existing types and modules is worthless.
2. Post the plan as **one comment** in the issue, starting with `## Implementierungsplan` (template below). If a plan is revised later, edit this comment; do not create a second one.
3. `status:needs-plan` → `status:planned`.
4. If there are open questions only the user can decide: ask the question in the issue, set the label `needs-decision`, the status stays `status:needs-plan`.
5. If an issue is too large for one PR (rule of thumb: more than ~600 changed lines of production code), split it into smaller issues instead of writing a giant plan.

**Plan template** (stays German because issues are written in German):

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

### Role 2: Implementer (model Sonnet, at most 2 at a time)

Implements a plan. Only issues with `status:planned`.

1. Comment "Übernommen" ("taken over"), set `status:in-progress`.
2. **Branch:** `issue-<nr>-<kurzname>` from current `main`.
3. **Implement the plan.** If the implementation deviates from the plan, justify it in the PR. If the plan cannot be implemented, comment in the issue, set `status:needs-plan` and stop – do not re-plan yourself.
4. **Sub-agents:** at most **2** per implementer, e.g. for research or tests. Sub-agents may **not** start further agents (no recursion); tell them so explicitly in their assignment.
5. Run all commands from "Commands" for the affected area locally. Merge current `main` before the PR.
6. **PR:** title `[#<nr>] <Titel>`, body following `.github/pull_request_template.md`, `Closes #<nr>`, acceptance criteria from the plan checked off. Set `status:needs-review`, subscribe to the PR, address review comments and CI failures.
7. Anything noticed outside the scope → new issue (with `status:blocked` or `status:needs-plan`), do not fix it along the way.

### Role 3: Reviewer & merger (model Opus, one instance)

Reviews PRs with `status:needs-review`, one after another, and **merges on its own** when everything is in order.

1. Check against the **acceptance criteria of the plan**, the acceptance criteria of the issue and the review checklist in the PR template. Run the local checks yourself.
2. Findings as a GitHub review with comments at file:line. Real defects → "request changes", `status:changes-requested`; minor issues non-blocking.
3. **Merge conditions (all):** all acceptance criteria met, all CI checks green on the current PR head, no merge conflicts, no open blocking findings.
4. **Merge:** squash merge (`gh api -X PUT repos/Tree4Free/video-pipeline/pulls/<nr>/merge -f merge_method=squash`). If `main` has changed since the last CI run, first have the implementer merge `main` and wait for CI.
5. **After the merge:** The issue is closed via `Closes #…`. The action `.github/workflows/unblock.yml` then automatically moves dependent issues from `status:blocked` to `status:needs-plan`. Briefly check that this happened; new issues need a section `## Blockiert durch` with `#<nr>` references for this.
6. Non-blocking remarks that create work → create a follow-up issue.

### Coordinator (main session)

Starts the agents within these limits: one planner, at most two implementers, one reviewer. Keeps the labels consistent and reports the status to the user.

**Watchdog check-in** (every 30–60 minutes while work is ongoing):
1. Resume agents that stopped at the usage limit or with an error.
2. Report issues with `status:in-progress` or `status:needs-review` without activity for more than 2 hours, or nudge the responsible agent.
3. Fill free slots: start the planner if issues carry `status:needs-plan` and the plan buffer is not full; implementers for `status:planned` issues (at most 2); reviewer if PRs carry `status:needs-review`.
4. Report issues with `needs-decision` to the user.

### Changing interfaces

If a schema or a `common` API used by other issues has to be changed, create a separate small issue/PR for it first – do not hide it in the feature PR.

### New issues

Template `.github/ISSUE_TEMPLATE/task.yml`. New issues get `status:needs-plan`, or `status:blocked` if they depend on open issues. Always write dependencies into the issue text as a section `## Blockiert durch` with a list `- #<nr>` – automatic unblocking depends on it (the heading stays German because issues are written in German).

Overview and waves: tracking issue #53 (roadmap).

## Conventions

- **Events only via the generated types from `schemas/`** – no hand-written message structures. Subjects and event catalog: design doc 4.3.
- **Paths in events are logical** (relative to `storage_root`), never absolute (design doc 3.3).
- **Every handler is idempotent** ("at least once" delivery) and remembers processed event IDs.
- **The pipeline never deletes files.** Moving only via atomic `rename` within `/data`; "deleting" = moving to `trash/`. Final deletion happens only via `vp.trash.purge`.
- **External tools** (ffmpeg, ffprobe, SvtAv1EncApp, xav) are invoked as processes, not linked as libraries. Mock them in tests behind a trait/interface.
- Rust dependencies only via `[workspace.dependencies]` in the root `Cargo.toml`.
- Errors: `thiserror` in library modules, `anyhow` in `main`. Logs with `tracing`, structured.
- Code, identifiers, comments, commit messages, log messages and documentation in English; issues and PRs in German.
- Agents think and work internally in English. Replies and status reports: precise and short (result, blockers, next step – no retrospectives).
- No secrets in the repo.
