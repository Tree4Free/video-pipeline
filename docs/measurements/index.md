# Measurement log: matcher index (scaling)

Reference: issue #28, RAM budget 1.5 GB for the matcher index. Measured in v1 with the Python
tool `tools/bench-index/` (removed in v2; see the git history).

**Status:** a run on a developer machine (cloud container) is available; the run on the N95 is pending
(human, issue #29).

## Environment

| | |
|---|---|
| CPU | Intel Xeon @ 2.1 GHz, 4 threads |
| RAM | 15.7 GiB (no Docker limit, see "Not verified") |
| OS / Python | Linux 6.18, Python 3.13 |
| numpy / faiss | 2.5.3 / 1.16.0 |
| Invocation | `python -m bench_index --out out/` (sizes 5/10/20 M, 200 queries, seed 1) |
| Index parameters | `multihash`: `Matcher()` default (16 × 16 bits); `hash`: `IndexBinaryHash(256, 20)` |

Synthetic data: videos avg. 540 hashes (log-normal), scenes with 2–12 flipped bits between
consecutive frames. According to the design doc, 10,000 videos correspond to roughly 5.4 M frames, the reserve of 20,000
videos to roughly 10.8 M.

## Results

RSS in MB. "Loaded" is a fresh process after loading the snapshot; query times in ms
(p50 / p95 / max) per video over 200 queries (100 perturbed copies, 100 new videos).

| Frames | Type | Build [s] | RSS build (peak) | Snapshot | Load [s] | RSS loaded | Candidate stage | Full query | Hits / false hits |
|---|---|---|---|---|---|---|---|---|---|
| 5 M | multihash | 15.6 | 1395 (1457) | 421 | 1.9 | 1230 (peak 1985) | 9.3 / 15.5 / 30.0 | 10.4 / 60.5 / 85.0 | 100 % / 0 % |
| 5 M | hash | 2.8 | 454 (454) | 229 | 0.6 | 371 | 0.2 / 0.4 / 7.3 | – | 100 % / 0 % |
| 10 M | multihash | 31.6 | 2696 (2824) | 856 | 4.7 | 2408 (peak 3948) | 19.8 / 26.0 / 70.8 | 18.3 / 23.5 / 98.9 | 100 % / 0 % |
| 10 M | hash | 5.3 | 790 (790) | 439 | 0.8 | 582 | 0.3 / 0.3 / 8.2 | – | 100 % / 0 % |
| 20 M | multihash | 72.7 | 5346 (5620) | 1745 | 10.9 | 4801 (peak 7985) | 37.2 / 60.9 / 202.3 | 35.0 / 46.0 / 164.0 | 100 % / 0 % |
| 20 M | hash | 11.3 | 1510 (1510) | 858 | 0.9 | 1002 | 0.3 / 0.4 / 9.5 | – | 100 % / 0 % |

Snapshot in MB (file or directory). "Full query" = real `Matcher.query` including exact
comparison; measured only for `multihash`.

## Assessment against the 1.5 GB budget

- **`multihash` with the default parameters (16 × 16 bits) clearly exceeds the budget:** already
  at 5 M frames (≈ 10,000 videos) the RSS is ≈ 1.2–1.4 GB, at 10 M (reserve)
  ≈ 2.4 GB. That is a multiple of the raw data (160 MB and 320 MB respectively) and contradicts the assumption
  "below 1 GB for 10,000 videos" in design doc 5.4. Loading produces a peak of ≈ 2 GB
  (5 M), i.e. above the Docker limit.
- **`hash` (`IndexBinaryHash`, 20 bits) stays within budget:** 371 MB at 5 M, 582 MB at 10 M,
  1.0 GB at 20 M frames; build and query are many times faster. The hit rate for
  perturbed copies is also 100 % with this synthetic data.
- Caveats: the data is synthetic (false alarms and hits on real material can only be assessed by
  calibration #27). For the `hash` type only the candidate stage was measured, not the
  exact comparison. `multihash` was not measured with smaller `nhash`/`bits_per_hash`.
- **Recommendation for #29:** consider `IndexBinaryHash` as the default or measure `multihash` with fewer
  sub-hashes; decide based on the N95 values.

## Run with snapshot v2 and pluggable index (#189)

Environment as above (cloud container, **not** the N95), 5 M frames, 100 queries, seed 1. The
benchmark now uses the real `Matcher` with `IndexSpec` for all types (`--types multihash,hash,
multihash:8x16,multihash:8x24`) and thus the real snapshot loading (format v2: directory with `.npy`
files, `codes.npy` inserted into the index in blocks of 1 M frames each). The types `hash` and
`multihash:*` go through the same query; "Full query" is therefore also measured for `hash`.
RSS in MB.

| Type | Build [s] | RSS build (peak) | Snapshot | Load [s] | RSS loaded (peak) | Peak / loaded | Candidate stage p50/p95/max [ms] | Full query p50/p95/max [ms] | Hits / false hits |
|---|---|---|---|---|---|---|---|---|---|
| multihash:16x16 (default) | 8.3 | 1457 (1523) | 206 | 7.3 | 1476 (1521) | 1.03 | 17.0 / 20.7 / 27.4 | 17.8 / 22.2 / 24.2 | 100 % / 0 % |
| hash:20 | 2.6 | 671 (716) | 206 | 2.3 | 693 (738) | 1.06 | 0.3 / 0.4 / 7.0 | 1.0 / 2.2 / 4.3 | 100 % / 0 % |
| multihash:8x16 | 4.5 | 877 (975) | 206 | 3.5 | 896 (941) | 1.05 | 6.8 / 8.4 / 16.2 | 7.5 / 10.2 / 12.7 | 100 % / 0 % |
| multihash:8x24 | 19.4 | 2470 (2474) | 206 | 19.2 | 2495 (2540) | 1.02 | 0.6 / 0.7 / 7.1 | 1.0 / 2.5 / 4.0 | 100 % / 0 % |

- **Peak during loading:** at most 6 % above the RSS afterwards (previously ≈ 60 % for `multihash` 16 × 16:
  1230 → 1985 MB according to the table above). The criterion from #189 (≤ 10 %) is met in the cloud container.
  A first variant with `mmap` was at 14 % because mapped pages count towards `ru_maxrss`; that is why
  data is read in blocks.
- **Overall RSS:** for `hash:20` 693 MB here instead of 371 MB in the measurement above; the difference
  is probably due to the own code storage (`uint8[n, 32]`, 160 MB) and the ID array that
  `HashIndex` now keeps as in production (previously only index and `int32` labels); the cause was not measured separately. All
  values in this section were measured under the same conditions with the real matcher; the values
  above remain reference values for the candidate stage alone.
- **Snapshot size:** 206 MB for all types (codes, IDs, qualities); previously 421 MB (`multihash`),
  because the FAISS index was stored as well.
- The index (type and parameters) is no longer fixed. **Which type becomes the default is decided by #29**
  with the N95 values and the calibration (#27); this run does not change the default
  (`multihash:16x16`) and only shows how the alternatives perform in the cloud container. On real
  material the hit rate may turn out differently than with the synthetic data.
- Not measured: 10 and 20 M frames, run under a Docker limit (`--memory=1536m`), N95.

## Scaled sample (#75)

Environment as above (cloud container with 4 threads, **not** the N95), 5 M frames, 100 queries with
**3600 frames** each, seed 1. Command: `python -m bench_index --sizes 5e6 --queries 100 --types
multihash,hash --query-frames 3600` (baseline additionally with `--fixed-sample`). Half of the
queries contain a perturbed excerpt of an existing video (at most 360 frames = 10 %, at a
random position), the other half consists of new frames. New sample: `max(64, min(⌈n/4⌉,
1024))` = 900 frames at 3600; baseline: fixed 64.

| Type | Sample | Candidate stage p50/p95/max [ms] | Full query p50/p95/max [ms] | Excerpt found / false hits |
|---|---|---|---|---|
| multihash:16x16 | scaled | 136.1 / 174.5 / 194.1 | 156.9 / 233.5 / 299.5 | 100 % / 0 % |
| multihash:16x16 | fixed 64 (baseline) | 18.8 / 23.5 / 34.4 | (see note) | 0 % / 0 % |
| hash:20 | scaled | 3.2 / 4.9 / 14.7 | 7.8 / 12.9 / 22.1 | 100 % / 0 % |
| hash:20 | fixed 64 (baseline) | 0.4 / 0.5 / 7.4 | (see note) | 0 % / 0 % |

- **Budget** (full query p95 ≤ 1 s at 5 M frames, sequential matcher): met in the cloud container,
  `multihash` 233.5 ms, `hash` 12.9 ms. `SAMPLE_MAX` stays at 1024. For the default query
  (avg. 540 frames) nothing changes, because the sample there has ≤ 135 frames.
- **Effect:** with a fixed sample, an excerpt of at most 10 % in 3600 frames is never found as a candidate
  in this measurement (0 %), with a scaled one always (100 %). The candidate stage costs
  about 7 times as much for `multihash` (136 instead of 19 ms p50); for `hash` it stays in the single-digit
  millisecond range.
- **Note on the baseline:** `--fixed-sample` only changes the benchmark's candidate stage. The
  "Full query" column still uses the real (scaling) matcher and is therefore not meaningful for the
  baseline and omitted here.
- **False hits:** 0 % for 50 purely new 3600-frame queries on synthetic, random hashes.
  This says nothing about real material; the false-alarm assessment belongs to #29.
- **Limits of the measurement:** only this cloud container, not the N95; synthetic data; one run
  per row (no spread over multiple runs); 10 and 20 M frames and queries with more than
  3600 frames not measured. **No** N95 values are claimed.

## Open items

- [ ] **Run on the N95** (human, #29): `python -m bench_index` as in the README, plus with
  `docker run --memory=1536m` (command in `tools/bench-index/README.md`).
- [ ] The run under Docker with a memory limit was not carried out here (no Docker in the
  container); the limit behavior (`OOM` entry) is only covered by a test with a simulated child
  process.
- [x] `Matcher.add_arrays` as a bulk path without `FrameHash` objects (#187). Measurements from this
  version on run without object creation; existing values still come from `Matcher.add`.
