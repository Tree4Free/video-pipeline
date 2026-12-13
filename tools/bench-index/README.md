# bench-index – scaling benchmark of the matcher index

Fills the matcher index with synthetic frame hashes (scenes with similar consecutive frames,
log-normally distributed video lengths, avg 540 hashes) and measures per size and index type: build time,
RSS (after build and peak), snapshot size and time, load time and RSS after loading (fresh
process), query time per video (p50/p95/max) and the hit rate of perturbed copies.
Reference: issue #28, design doc 5.4 and 15.

Index types (`--types`): all run through the real `hash_service.matcher.Matcher` with an
`IndexSpec` (`hash_service.index`). The aliases `multihash` (= `multihash:16x16`, default) and `hash`
(= `hash:20`) as well as arbitrary specs such as `multihash:8x16`, `multihash:8x24` or `hash:24`.

## Usage

```bash
pip install -e 'python/hash-service[dev]'
cd tools/bench-index
python -m bench_index --smoke --out /tmp/bench            # 2e5 frames, 20 queries, a few seconds
python -m bench_index --sizes 5e6,10e6,20e6 --types multihash,hash --queries 200 --out out/
pytest                                                    # tests (incl. smoke run)
```

Options: `--sizes`, `--types`, `--queries`, `--seed`, `--out`, `--workdir` (scratch storage for the
snapshots; needs several GB at 20 million frames). Result: `results.json` and `report.md`.

Each case runs in its own processes (`spawn`): one builds the index and writes the snapshot, a
second loads it and measures the queries. If a process is killed by the OOM killer or raises
`MemoryError`, the table shows `OOM`, and the run continues.

## Run with memory limit (Docker)

The image from `deploy/docker/hash-service.Dockerfile` does not contain `tools/`; therefore mount the repo
and set `PYTHONPATH`:

```bash
docker run --rm --memory=1536m --memory-swap=1536m -v "$PWD:/repo" -w /repo/tools/bench-index \
  -e PYTHONPATH=/repo/tools/bench-index --entrypoint python <hash-service-image> \
  -m bench_index --sizes 5e6,10e6,20e6 --out /repo/bench-out
```

Setting `--memory-swap` equal to `--memory` prevents swap from masking the limit.

## Notes

- The benchmark uses the bulk path `Matcher.add_arrays` (arrays instead of `FrameHash` objects).
  Measurements from this version on run without object creation; older values used `Matcher.add`
  with objects and are only partially comparable. Only `Full query` still creates
  objects, because `Matcher.query` has no array path.
- "Candidates" is the FAISS candidate stage (via `Matcher._candidate_hits`, deliberately used
  although private); "Full query" is the real `Matcher.query` including exact comparison, for all types.
- The snapshot is written and loaded with `hash_service.snapshot` (format v2); "Peak loaded" is
  the peak during loading and should be at most 10 % above the RSS afterwards.
- `ru_maxrss` is the peak (Linux kB, macOS bytes); the current value comes from
  `/proc/self/statm` (Linux only); outside Linux the peak is reported.
