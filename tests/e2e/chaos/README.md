# Chaos tests

Robustness tests (issue #50, design doc 13 and 15): a service is killed hard in a specific phase, NATS is restarted, the network to the encoder is cut or `/data` is blocked for the encoder. Afterwards the pipeline must finish without intervention. The tests use the E2E stack (`tests/e2e/conftest.py`) and run **only** with the marker `chaos`:

```bash
pytest tests/e2e -m chaos -rs --durations=20
```

A normal `pytest tests/e2e` skips them. In CI: job `chaos` in `.github/workflows/e2e.yml` (push to `main`, tags `v*`, manual – not on pull requests); it uses the images built once by the job `images`.

## Scenario matrix

Per scenario three videos (60 s, 640×360) are dropped: two unique ones and a re-encoded variant of a previously stored video (duplicate path). From design v0.7 on, videos are stored first, encoding follows afterwards and is optional: `Titel 0` is **MPEG-4** so that the encode rule of the dev seed applies (`tests/e2e/README.md`, "Encode rules in the dev seed"); all other videos are H.264 and are not encoded. As soon as the first video reaches the phase, the disruption is triggered; `kill` restarts the service after 3 s. Afterwards all videos must be in a final state (`STORED`, `UNORGANIZED`, `DUPLICATE`, `REJECTED`), `Titel 0` additionally with `encode_status` `DONE` (timeout 10 min).

The phase lies on one of three axes. "Missed" (→ `skip`) means in each case: the video is already past the target phase.

| Axis | Phases | Missed if … |
|---|---|---|
| `status` | `DISCOVERED` … `SORT_QUEUED` (`phases.ORDER`) | status past it or final state |
| `encode` | `encode_status` `QUEUED`, `ENCODING` (`phases.ENCODE_ORDER`); before insertion into the library (`STORED`) the test keeps waiting | `encode_status` past it or `DONE`/`SKIPPED`/`FAILED`/`EXCLUDED`; video `DUPLICATE`/`REJECTED` |
| `event` | window after `verify.completed`, before `library.reencoded` arrives (sorter inserts, design doc 7.6) | `library.reencoded` is already in the timeline |

`HASH_QUEUED` is never reached in operation (design doc 10, "`HASH_QUEUED` in operation"); the hash scenarios therefore include `PROBED` as well, otherwise they would always be skipped.

The table is checked against `matrix.py` (`render_table()`) by `test_matrix.py`.

<!-- matrix:start -->
| ID | Fault | Target | Phase | Duration |
|---|---|---|---|---|
| `kill-analyzer-ingest` | kill | `analyzer` | status: DISCOVERED / INGESTED | – |
| `kill-analyzer-probed` | kill | `analyzer` | status: PROBED | – |
| `kill-hash-worker` | kill | `hash-worker` | status: PROBED / HASH_QUEUED | – |
| `kill-matcher` | kill | `matcher` | status: HASHED | – |
| `kill-sorter-store` | kill | `sorter` | status: SORT_QUEUED | – |
| `kill-sorter-apply` | kill | `sorter` | event: after `verify.completed` | – |
| `kill-encoder-queued` | kill | `encoder` | encode: QUEUED | – |
| `kill-encoder-encoding` | kill | `encoder` | encode: ENCODING | – |
| `kill-catalog` | kill | `catalog` | encode: ENCODING | – |
| `restart-nats-encoding` | restart | `nats` | encode: ENCODING | – |
| `restart-nats-hash-queued` | restart | `nats` | status: PROBED / HASH_QUEUED | – |
| `disconnect-encoder` | disconnect | `encoder` | encode: ENCODING | 30 s |
| `block-staging` | block_data | `staging` | encode: ENCODING | 30 s |
<!-- matrix:end -->

## Invariants (`invariants.py`)

- exactly one video entry per input, exactly one final state
- every file in the expected place (`stored_path`, `duplicates/<id>`, `rejected/<id>`); no media files left over in `inbox/`, `work/<id>`, `staging/<id>` (marker `*.json` files such as `ingest.json`, `sort.json` remain per design doc 6.8/7.2/7.6)
- library files of `STORED`/`UNORGANIZED` decode without errors (`media.decodes`)
- no two files in `library/` with the same SHA-256
- no duplicate event IDs, at most one `sort.completed`; `encode.completed` at most once per `encode.scheduled` or retry (`encode.failed`/`verify.failed` with `will_retry`); `encode.requested` does not reach the catalog
- at most one `library.reencoded` `applied` per `encode.scheduled`
- no data loss during insertion (design doc 7.6, crash between the two `rename` calls): the last `applied` path is `stored_path` and exists; the replaced library file is in the trash (`trash.added` `original`); a discarded result as `reject`
- `Titel 0` has `encode_status` `DONE` (nothing stuck in `QUEUED`/`ENCODING`, no `FAILED`)
- at most one open duplicate case per pair

On a violation, the message names the scenario ID and the timelines; service logs end up in `tests/e2e/.logs/` as with the E2E tests.

## Behavior and limits

- **Phase missed:** If the test sees the video already past the target phase, the scenario is skipped with `skip` ("phase missed") and not counted as passed (`-rs` shows the list). Very short phases (`QUEUED` with `parallel_jobs: 1`, the window after `verify.completed`) can vanish between two polls (0.2 s). If a scenario is practically never hit when catching up, it stays with this justification: skip is not passed.
- **`kill-sorter-apply`** hits the window between the two `rename` calls during insertion only by chance. The unit test `crates/sorter/src/library/tests.rs::reencode_resumes_after_crash_between_the_two_renames` covers this deterministically; the chaos scenario checks the result in the real stack (a dev fault hook in the sorter would be production code and is not part of #355).
- **`block-staging` instead of `block-work`:** From v0.7 on the encoder reads from `library/` and writes to `staging/<id>/`; for it, `work/` only contains the marker (if it is missing, the encoder carries on).
- **Healthy stack after each scenario:** `compose up -d --wait`; if that fails, the stack is restarted (`down`, `up`).
- **`block_data` is an approximation:** `chmod 000` on `work/` on the host. The containers run as `VP_UID` (not root) and get `EACCES` as with a vanished share. As root on the host this has no effect; the scenario is then skipped.
- **Not simulated:** real SMB disconnect and sleep of the Mac – manual acceptance in M7.
- `kill` uses `compose kill -s SIGKILL`; `restart: unless-stopped` may already have revived the container before the explicit `start` (`start` then has no effect).
- The tests do not delete any media; only the stack's temporary data folder is modified.
- Errors found by a scenario are filed as a bug issue and the scenario is marked with `pytest.mark.xfail(strict=True, reason="#<nr>")` (list in the PR).

## Testable without Docker

`test_invariants.py`, `test_control.py` (fake `compose`/`docker`), `test_matrix.py`, `test_phases.py`.
