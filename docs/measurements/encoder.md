# Measurement log: encoder (M4)

Reference: issue #35, design doc 6.3, 6.7. Measured with `vp-encoder bench`, instructions in
[`tools/bench-encoder/README.md`](../../tools/bench-encoder/README.md).

**Status:** measurement pending (to be carried out by the user on the Mac Mini M6).

## Environment

| | |
|---|---|
| Date | (by the user after the measurement) |
| Machine / CPU / cores | (by the user after the measurement) |
| macOS version | (by the user after the measurement) |
| ffmpeg (with `libvmaf`?) | (by the user after the measurement) |
| SvtAv1EncApp (Essential) | (by the user after the measurement) |
| xav | (by the user after the measurement) |
| Git revision of `video-pipeline` | (by the user after the measurement) |

## Test set

| File (anonymized) | Resolution | Duration | Source codec | Size |
|---|---|---|---|---|
| (by the user after the measurement) | | | | |

Selection criteria: 10–20 videos, mixed by resolution, length, codec and motion.

## Raw results

(Paste the report from `vp-encoder bench` here; attach the JSON file to the issue.)

## Evaluation

- Throughput per `parallel_jobs`: (by the user after the measurement)
- Trade-off speed ↔ file size ↔ VMAF per speed level: (by the user after the measurement)
- SMB throughput compared to encoder speed (bottleneck?): (by the user after the measurement)
- Initial backlog (design doc 6.7): expected duration in days: (by the user after the measurement)

## Decision

| Item | Value | Rationale |
|---|---|---|
| Default speed for initial backlog | (by the user after the measurement) | |
| Default speed for ongoing operation | (by the user after the measurement) | |
| `parallel_jobs` (default in `encoder.schema.json`, currently 3) | (by the user after the measurement) | |
| Use xav? | (by the user after the measurement) | |
| `analyzer.encode_policy.min_bits_per_pixel` (default in `analyzer.schema.json`, currently 0.05) | (by the user after the measurement) | |

After the decision: adjust the defaults in `schemas/config/encoder.schema.json`
(run `tools/codegen.sh`, check in the generated code) and update design doc 6.3/6.7 accordingly.
