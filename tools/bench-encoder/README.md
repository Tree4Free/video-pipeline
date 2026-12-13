# Encoder benchmark (`vp-encoder bench`)

Measures on the Mac Mini (M6) which profiles, speed presets and `parallel_jobs` give the
best trade-off between throughput, file size and quality (design doc 6.3, 6.7).
The tool is part of `vp-encoder`; it needs neither NATS nor the media storage.

## Procedure

1. **Choose a test set:** 10–20 typical videos in **one** directory (local only, SSD),
   mixed by resolution (SD/HD/UHD), length (short to about 1 h), source codec (H.264,
   MPEG-4, HEVC …) and content (much/little motion). The tool never modifies the sources.
2. **Adjust the matrix:** copy `tools/bench-encoder/matrix.example.toml`. Comment out
   variants that should not be measured (e.g. `xav` when not installed).
3. **Build and run:**

   ```bash
   cargo build --release -p vp-encoder
   target/release/vp-encoder \
     --ffmpeg /opt/homebrew/bin/ffmpeg --svtav1 /usr/local/bin/SvtAv1EncApp \
     bench --videos ~/bench/videos --matrix ~/bench/matrix.toml \
     --out ~/bench/report.md --json ~/bench/report.json \
     --workdir ~/bench/work --storage /Volumes/media
   ```

   The tool paths (`--ffmpeg`, `--ffprobe`, `--svtav1`, `--xav`, or `VP_FFMPEG` etc.)
   go **before** `bench`. Optionally `--config <encoder.json>` for custom profiles.
4. **Store the result:** paste `report.md` into `docs/measurements/encoder.md` and fill in
   the decision. Keep `report.json` as an attachment on the issue.

## What is measured

- Per variant × `parallel_jobs`: all videos with at most that many concurrent encodes.
  **Total fps** = sum of frames / wall time, plus the multiple of real time.
- **Size** per run and relative to the source.
- **VMAF** (min/avg over three excerpts per video, as in verification) – once per
  variant, **after** the timing. Needs an ffmpeg with `libvmaf`; otherwise `n/a` and
  a note in the report.
- **Projection** of the initial backlog (`[library]` in the matrix) in days.
- With `--storage`: **SMB throughput** (copying the test videos to the share and back,
  MiB/s). The copies are placed in a separate temp directory and removed afterwards.
- Not measured: CPU time per process.

## Duration and notes

- Expect hours: variants × `parallel_jobs` values × total length of the test set.
  For practice, use a set with two short clips and `parallel_jobs = [1, 2]`.
- Do not start other heavy jobs on the Mac during the run (skews fps).
- Working directory and sources on the local SSD; use the share only for `--storage`.
- Failed videos are listed in the report under "Fehler" (errors) and do not count towards fps/size.
