# End-to-end tests

Start the dev stack (`deploy/dev/compose.yml`, profile `pipeline`), put a generated test video into the inbox and check the result and event timeline via the catalog API (design doc 15).

## Scenarios

The `batch` fixture (`scenarios.py`) puts all independent inputs into the inbox at the same time; as soon as the originals are `STORED`, the re-encode and the excerpt follow. Since v0.7 a video is first stored (`STORED`) and optionally encoded afterwards; encoding scenarios therefore check `encode_status` (`NONE`, `QUEUED`, `ENCODING`, `DONE`, `SKIPPED`, `FAILED`, `EXCLUDED`). Each scenario has its own seeds and artists (prefix `E2E <scenario>`); the tests only wait for their own final state.

| File | State machine path |
|---|---|
| `test_stored.py` | unique video → `STORED` |
| `test_naming.py` | three naming schemes (`Artist - Title`, `Artist Title`, title only → `UNORGANIZED`) |
| `test_unorganized.py` | `UNORGANIZED` → assigned → `STORED`; `UNORGANIZED` → filed without an artist (`no_artist`) → `STORED` in `library/_Ohne Künstler/` |
| `test_duplicate.py` | `DUPLICATE` → accept (`REPLACED`, old file in trash) / discard (`DISCARDED`) / not a duplicate |
| `test_partial.py` | excerpt → `partial` → discard |
| `test_rejects.py` | `UNSUPPORTED_EXTENSION`, `PROBE_FAILED` (+ reject to trash), `TOO_SHORT` |
| `test_reject_retry.py` | `TOO_SHORT` → lower setting `probe.min_duration_s` → retry → `STORED`; the setting is restored afterwards |
| `test_sort_reject.py` | `sorter.unorganized_fallback: false` → unknown artist → `REJECTED` / `SORT_NO_RULE`, file in `rejected/<id>/`, original stays in `work/`; the setting is restored afterwards |
| `test_stage_rejects.py` | `HASH_FAILED` (see "Fault hooks") |
| `test_encode.py` | encode rule applies (first `STORED`, then replacement of the library file, original in trash); rule does not apply (`NONE`); manual encode (`POST /videos/encode`, `reencode_not_confirmed`); `NOT_SMALLER` → `SKIPPED` and requeue; `exclude`/`include`; confirmed re-encode (`confirm_reencode`) → `DONE → QUEUED`; retry of a `FAILED` encode with a different profile (`POST /videos/{id}/jobs/retry`) → `FAILED → QUEUED`; encode and verify errors → `encode_status` `FAILED`, video stays `STORED` |
| `test_remux.py` | MKV (H.264/AAC) → lossless remux to `.mp4` when storing, original in trash |
| `test_trash.py` | permanent deletion (#363): single entry (file gone, entry disappeared from `GET /trash`, `trash.purged` in the timeline) and "all" (`POST /trash/purge`, `trash/` empty except for `.index`) |
| `test_coverage.py` | runs last; derives the transitions of the video status (`TRANSITIONS`) and the encode status (`ENCODE_TRANSITIONS`) from the timelines and compares them with design doc 10 |

### Fault hooks (dev stack only, issue #181)

| Stage | Trigger | Safeguard |
|---|---|---|
| Hash (`HASH_FAILED`) | file name contains `__vpfault-hash__` | the hash worker evaluates the marker only with `VP_DEV_FAULTS=1` (`hash_service/devfaults.py`) |
| Encode (`encode.failed`, `encode_status` `FAILED`) | MPEG-4 video exactly 322 px wide (`ENCODE_FAIL`; `ENCODE_RETRY` uses the same hook) | no code hook: a profile rule in the analyzer seed selects the profile `test-broken` (invalid `preset`) in the encoder seed |
| Verify (`verify.failed`, `encode_status` `FAILED`) | MPEG-4 video, file name contains `__vpfault-verify__` | The encoder truncates its result to half before verification; only with Cargo feature `dev-faults` **and** `VP_DEV_FAULTS=1` (`crates/encoder/src/devfaults.rs`) |

`VP_DEV_FAULTS` and the build arg `CARGO_FEATURES: vp-encoder/dev-faults` are set only by `deploy/dev/compose.yml`; TrueNAS/macOS/Linux deployments and release images do not know them (guard tests in `test_config_seed.py`). Without the feature, the encoder binary does not contain the hook.

Since v0.7 encode and verify errors **no longer** lead to `REJECTED`: the library file stays valid, only `encode_status` becomes `FAILED` (design doc 10). The two fault hooks therefore need a video that the seed's encode rules want to encode at all (MPEG-4, see below); H.264 videos would never be encoded.

### Encode rules in the dev seed

`deploy/dev/config/analyzer.json` sets `encode_policy` to `mode: rules`, `min_size_mb: 0`, `min_bits_per_pixel: 0` and `skip_codecs: ["av1", "h264"]`. This way the codec alone decides: the normal H.264 test videos are not encoded automatically (little encoder load, no races with the duplicate and re-sorting scenarios), MPEG-4 videos (`make_video(..., vcodec="mpeg4")`) are. With the default values (`min_size_mb: 1024`) no test video would ever be encoded automatically. The profile `test-bloat` (`libx265`, `crf: 0`) produces a result that is larger than the source (it used SVT-AV1 with `crf: 1` before, but SVT-AV1 4.1 at `preset: 12` writes streams dav1d rejects as invalid): it triggers `NOT_SMALLER` (`encode_status` `SKIPPED`) and is only requested manually via `profile`.

### KNOWN_GAPS

Transitions that the dev stack cannot trigger are listed with a justification in `KNOWN_GAPS` (`test_coverage.py`): `DISCOVERED -> INGESTED` (only the download service sends `vp.file.available`, #52) and the two `HASH_QUEUED` transitions (`vp.hash.requested` does not reach the catalog, design doc 10).

### Runtime and CI

Goal: test run under 15 minutes (without image build). `.github/workflows/e2e.yml` runs on push to `main`, on tags `v*` and manually (`workflow_dispatch`), deliberately **not** on pull requests. Its job `images` builds the stack once and hands the images to the jobs `e2e` and `chaos` (`VP_E2E_NO_BUILD=1`). On failure, `tests/e2e/.logs/` is uploaded as an artifact.

Robustness tests (disruptions such as `kill -9`, NATS restart, network disconnect) live in `chaos/` and run only with `-m chaos`: [chaos/README.md](chaos/README.md).

## Prerequisites

- Docker with the Compose plugin and a running daemon (BuildKit)
- `ffmpeg` and `ffprobe` on the host (generate the test videos)
- Python ≥ 3.12: `pip install -r tests/e2e/requirements.txt`

If Docker or ffmpeg is missing, the stack tests are skipped. With `VP_REQUIRE_DOCKER=1` they fail instead (for CI).

## Running

```bash
pytest tests/e2e
```

The `stack` fixture builds the images (`up -d --build --wait`), uses a temporary data folder and free ports, and tears the stack down at the end with `down -v`. The first run builds all images (Rust, SVT-AV1, hash service) and takes correspondingly long (the BuildKit cache speeds up subsequent runs); the scenario itself should run in under 5 minutes.

Against an already running stack:

```bash
docker compose -f deploy/dev/compose.yml --profile pipeline up -d --build --wait
VP_E2E_URL=http://127.0.0.1:8080/api/v1 VP_E2E_DATA_DIR=deploy/dev/data pytest tests/e2e
```

The stack must be fresh (the test creates the artist "Künstler A"). `VP_E2E_DATA_DIR` is the folder mounted as `/data` in the stack; it must be writable for the host user (`VP_UID`/`VP_GID` in `deploy/dev/.env`).

## Testable without Docker

- `test_config_seed.py`: the seed files in `deploy/dev/config/` conform to `schemas/config/*.schema.json`
- `test_media.py`: test video generation and variants (needs only ffmpeg)
- `test_coverage.py::test_derive_path_without_stack` and `test_derive_encode_path_*`: derivation of the status paths (video and encode status)

## Troubleshooting and cleanup

- On failure, the logs of all services are in `tests/e2e/.logs/compose.log` (not checked in).
- If a stack is left over after an abort: `docker compose -p vp-e2e down -v`.
- The pipeline does not delete files; the temporary data folder is under the pytest temp directory and is cleaned up by pytest.

## Building blocks for further scenarios

Fixtures `stack`, `api`, `data_dir`, `batch`, `restore_settings`; helpers `media.make_video(path, seconds=, size=, seed=, vcodec=)`, `media.video_codec(path)`, `inbox.drop(src, data_dir, name)`, `Api.wait_for_status(name, {"STORED"}, timeout)`, `Api.wait_for_encode_status(video_id, {"DONE"}, timeout)`, `Api.select_encode(ids, "queue")`, `Api.retry_job(video_id, profile=)`, `Api.trash_for(video_id, kind)`, `Api.timeline(video_id)`, `Api.wait_for(...)`, `duplicates_for`/`resolve_duplicate`, `rejects_for`/`retry_reject`/`trash_reject`, `assign_unsorted`, `trash`, `get_setting`/`put_setting`; media `reencode`, `trim`, `corrupt`, `with_extension`.

The profiles `test-fast` (libsvtav1, preset 12) and `test-bloat` come from `deploy/dev/config/encoder.json`; analyzer values (short stability time, minimum duration 2 s) from `analyzer.json`.
