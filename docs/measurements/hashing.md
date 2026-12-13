# Measurement log: hashing (Quick Sync vs. `vpdq.computeHash`)

Reference: issue #26 (measurement, user) and #208 (tool), design doc 5.3, 11.1 and 13. Tool:
`python -m hash_service.measure` ([`measure.py`](../../python/hash-service/src/hash_service/measure.py)).

**Status:** measurement pending (#26, user on the NAS). All fields "(by the user after the measurement)"
are **not measured**; the repository contains no measured values.

## Purpose

Two questions for design doc 5.3:

1. **Does Quick Sync work in the hash-worker container** (HEVC and AV1 decoding via `vainfo`), and how much
   faster is it than software decoding?
2. **How far do the hashes of the QSV path deviate from `vpdq.computeHash`?** All videos must be hashed with
   the same method; the deviation must be clearly below the matcher's Hamming tolerance
   (initial value 31, design doc 5.5).

## Procedure on TrueNAS (user steps)

All commands on the NAS, in the directory containing `deploy/truenas/compose.yml` and the `.env`:

1. **Check `vainfo`:**

   ```bash
   docker compose -f deploy/truenas/compose.yml exec hash-worker vainfo
   ```

   Expected: a driver line (`Driver version: Intel iHD …`) and profiles with `VAEntrypointVLD`, at least
   `VAProfileHEVCMain` (HEVC) and `VAProfileAV1Profile0` (AV1). If anything is missing, enter the command and its output
   below and do not continue measuring.

2. **Provide a test set:** 10 or more videos, mixed by codec (H.264, HEVC, AV1, VP9), resolution and
   length, in a folder under `/data` (mounted read-only in the container), e.g. a subfolder of the
   inbox or a dedicated folder `/data/measure-hashing/`. Short videos (1–5 minutes) are enough.

3. **Measurement run** (duration: roughly the sum of the video durations ÷ realtime factor, usually minutes for 10 videos):

   ```bash
   docker compose -f deploy/truenas/compose.yml exec hash-worker \
     python -m hash_service.measure /data/measure-hashing \
     --methods qsv,none --runs 1 --warmup \
     --out /tmp/report.md --json /tmp/report.json
   ```

   The hash worker keeps running meanwhile; results are cleaner if the inbox is empty during the run.
   `qsv` without a device appears as „fehlgeschlagen“ (failed) and is **not** replaced by software.

4. **Fetch the results** (container ID via `docker compose … ps -q hash-worker`):

   ```bash
   docker compose -f deploy/truenas/compose.yml cp hash-worker:/tmp/report.md ./report.md
   docker compose -f deploy/truenas/compose.yml cp hash-worker:/tmp/report.json ./report.json
   ```

5. **Record:** paste `report.md` below under "Raw results", attach `report.json` to issue #26,
   fill in environment and decision, then update design doc 5.3 (see "Decision").

Options: `--interval` (sampling interval, default 1.0 s), `--tolerance` (default 31), `--runs N` (mean
over N runs), `--warmup` (one discarded run per method, e.g. against cache effects).
The tool also exits with exit code 0 when deviations are found.

## Reading the report

- **≈ fps** is estimated from duration × frame rate (ffprobe), not counted; methods are compared
  with each other. **× Echtzeit** (× realtime) = video duration ÷ wall-clock time.
- **Wandzeit** (wall-clock time) includes the `ffmpeg` process start and the hashing (`pdqhash`), not just
  decoding. The `vpdq` row is the reference (software, one run per video).
- **Classification:** „bitgleich“ (bit-identical: all hashes identical), „unter Toleranz“ (below tolerance: max. distance ≤ tolerance),
  „über Toleranz“ (above tolerance), „Frame-Menge abweichend“ (frame set differs: different frame numbers than the reference).

## Environment

| | |
|---|---|
| Date | (by the user after the measurement) |
| NAS / CPU | (by the user after the measurement) |
| TrueNAS version / kernel | (by the user after the measurement) |
| VA-API driver (`vainfo`) | (by the user after the measurement) |
| ffmpeg in the image | (by the user after the measurement) |
| Git revision / image version | (by the user after the measurement) |

`vainfo` output: (by the user after the measurement)

## Test set

| File (anonymized) | Codec | Resolution | Duration | Size |
|---|---|---|---|---|
| (by the user after the measurement) | | | | |

## Raw results

(Paste the report from `hash_service.measure` here; attach the JSON file to issue #26.)

## Evaluation

- Throughput of `qsv` compared to `none` (× realtime): (by the user after the measurement)
- Deviation of `qsv` and `none` from `vpdq`: (by the user after the measurement)
- Anomalies (codecs with errors, `qsv` failed): (by the user after the measurement)

## Decision

| Item | Value | Rationale |
|---|---|---|
| Method for all videos (design doc 5.3) | (by the user after the measurement) | |
| Hardware decoding in operation (`qsv` or `none`) | (by the user after the measurement) | |
| Mac worker: same method? | (by the user after the measurement) | |

After the decision: update design doc 5.3 ("Whether the results are bit-identical to `vpdq.computeHash` …") with
the result and close issue #26.
