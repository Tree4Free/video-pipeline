# Calibration: test set generator and precision/recall evaluation

Tool for calibrating the duplicate thresholds (design doc 5.5, 13, 15). From source
videos it generates variants (re-encoded, scaled, cropped, with logo, trimmed, mirrored,
different frame rate) and negative pairs, hashes everything with the **real** hashing path
(`hash_service.hashing.compute_frame_hashes`) and evaluates it with the **real** matcher core
(`hash_service.matcher.Matcher.query`) over a grid of thresholds. The result is
`results.csv` and `report.md`. Basis for #29 (calibration with the existing collection).

## Prerequisites

- `ffmpeg` and `ffprobe` in `PATH`
- From the repo root directory: `pip install -e 'python/hash-service[dev]' pdqhash`
  (or the full `pip install -e 'python/hash-service[dev,hashing]'`; `vpdq` is not needed for this
  tool, it needs `pdqhash` and `faiss-cpu`)

## Quick test (CI smoke)

```bash
cd tools/calibration
python -m calibration run --smoke --out /tmp/calib
```

Generates 3 synthetic sources (20 s each, `lavfi`) and 3 "hard negatives" (same generator,
different parameters), 7 variants per source, and evaluates a small grid (8 combinations).
Runtime: about 20 s. The synthetic videos are no benchmark for the values; they only check
that the chain works.

## Procedure with the real collection (for #29)

1. **Copy or link** 20–50 representative videos into a directory (use locally
   only, do not check in or upload any of them). File names (without extension) must be unique.
2. Optionally a directory with hard negatives: similar-looking but different videos
   (same series/scene, different material). They go into the index, without variants.
3. Run:

   ```bash
   python -m calibration run --sources /path/sources --negatives /path/negatives \
       --out /path/result --grid grid.example.toml
   ```

The steps are also available individually: `synth` (synthetic sources), `generate` (variants +
`manifest.json`), `hash` (cache hashes), `evaluate` (evaluate grid). `evaluate` with a
different `--grid` does not rehash: the cache (`<out>/hashes/`) is keyed by the file's SHA-256 and
the `HashingConfig` (`--sample-interval`).

| Option | Meaning |
|---|---|
| `--sources`, `--negatives` | Directories with source videos / hard negatives |
| `--out` | Working and output directory |
| `--grid` | TOML with value lists, see `grid.example.toml` (the start value is always added) |
| `--variants` | TOML with `[[variant]]` (`name`, `ffmpeg_args`, `expected`) instead of the default variants |
| `--sample-interval` | Sampling interval of the hashing in seconds (default 1.0) |
| `--hwaccel` | Decoding, default `none` (reproducible) |

## Outputs

- `manifest.json`: all files with ID, path, source, variant, SHA-256, expectation
- `hashes/*.json`: frame hashes (cache)
- `results.csv`: one row per combination (parameters, TP/FP/FN, P/R/F1, typed P/R, recall per variant)
- `report.md`: environment, P/R table per parameter (other parameters at start value), top 10 by F1,
  detection rate per variant at the start value, false-positive pairs of the best combination

## Interpretation

- **Detected** = a variant is matched to its source (regardless of type). **Typed** =
  the type (`perceptual` / `partial`) is also correct.
- False positive = a variant is matched to another video (different source, hard negative)
  or a variant with expectation `none` is matched to its source.
- For a duplicate system, false-positive matches are worse than missed ones: first
  ensure precision close to 1.0, then maximize recall.
- `0/0` is reported as `n/a`, not as 0.
- **`hflip` is expected as `none`**: vPDQ/PDQ is not mirror-invariant. The row is deliberately
  listed separately in the report; a detection counts as a false positive. The expectation can be
  changed via `--variants`.
- Whether `crop80`/`logo` are detected is part of the measurement.

## Runtime

Hashing dominates (about 1–2 s per 20 s video at 1 s sampling, software decoding); the evaluation
itself takes seconds for small grids. With the cache, a new grid costs hardly any time.

## Tests

```bash
cd tools/calibration && ruff check . && ruff format --check . && pytest -rs
```

Tests with marker `native` need ffmpeg and `pdqhash`/`faiss` and are skipped otherwise.
