# Encoder profile `av1-xav`

Status: issue #33. Source of this information: xav source code (commit `b4664ed3487e5df178ed4fd939d471c028b45232`,
"More film-grain params"), read in `src/main.rs`, `src/guide.txt`, `build.sh`, `build.rs`. **None of this was verified with a
running xav** (see "What was verified").

## Pinned version

xav has no release tags. Scripts and docs are pinned to the commit above. Switching is a deliberate change
with new snapshots (`UPDATE_SNAPSHOTS=1 cargo test -p vp-encoder --test snapshots`).

## Command line

```
xav [options] <INPUT> [<OUTPUT>]
```

| Option | Meaning | Use in the backend |
|---|---|---|
| `-w N` | Number of parallel encoder instances, default 1 | only if `workers` in the profile is a number; `auto` omits `-w` (= xav default 1) |
| `-t MIN-MAX` | Target quality as a range; the metric follows from the value (< 8 Butteraugli, 8–10 CVVDP, > 10 SSIMULACRA2) | only if `target_quality` is set; window around `target`: Butteraugli ±0.04, CVVDP ±0.0005, SSIMULACRA2 ±1 |
| `-p`, `-e`, `-b`, `-a`, `-s`, `-r`, `--hwdec`, `--scale` | Encoder parameters, encoder, buffer, audio, scene list, range, GPU decoding, scaling | not used (xav defaults) |

- Input only `yuv420p` (8 bit) or `yuv420p10le`; xav always encodes internally at 10 bit. RGB, 4:2:2, 4:4:4 and 12 bit are not
  supported. **Open:** sources in these formats fail in the `encode` step; a prior conversion is not part of #33.
- Output: **MKV** (`video.mkv` in the working directory; xav only accepts `.mkv`, with SVT-AV1 also `.webm`). Audio and subtitles
  are omitted by the step; they come from the original in the `mux` step via `crate::mapping` (`-c:v copy`, then MP4 or MKV).
- If `target_quality` is set and the metric is CVVDP, xav additionally requires a display file (`-d`). Passing it through
  is not part of #33; CVVDP profiles therefore fail at runtime for now. Target quality requires an xav build with vship (GPU).
- The target must lie within the metric's value range (e.g. CVVDP 8–10); otherwise `plan()` rejects the profile with `InvalidProfile`,
  because xav would otherwise silently choose a different metric.

## Progress

xav draws an interactive progress display with cursor movements (`src/progs.rs`), not a stable line format. The
`encode` step therefore has `ProgressSource::None` (end only); `mux` reports progress via `-progress pipe:1` as with the other backends.
Overall progress jumps from 0 to 95 % after the encode.

## Detecting the version

xav has no `--version`. `xav -h` ends with lines `XAV:  <version>  <date>`, `SVT-AV1:  …` (colored). `capabilities::detect`
reads the `XAV:` line without color codes into `Capabilities.xav_version`. The exact format depends on the build (`build.rs` fills
`XAV_V_XAV` from the Git state); the parser takes the rest of the line. If `xav` or the line is missing, `supports_profile` reports
`Werkzeug xav fehlt` (tool xav missing).

## Build

| Platform | Script | Status |
|---|---|---|
| Linux x86-64 (AVX2) | `deploy/linux/build-xav.sh` (calls the upstream `build.sh` with preset `static_notq essential`) | **not executed** |
| macOS/ARM | `deploy/macos/build-xav.sh` | **not executed, failure expected** |

**Linux:** The upstream `build.sh` installs packages with pacman/dnf (sudo), Rust nightly with `rust-src`, and clones dependencies
into `~/.local/src` (SVT-AV1-Essential, FFMS2, dav1d …). In the agent environment the call was rejected by the permission check
(unknown third-party script with package installation); this was not circumvented. Prerequisites according to the script: Linux x86-64 with AVX2,
Bash 5, `nasm`, `clang`/`lld`/`compiler-rt`, `cmake`, `ninja`, `meson`, `pkgconf`, `ffmpeg`.
**Verification step for the user:** `PREFIX=$HOME/.local deploy/linux/build-xav.sh`, then `xav -h` and encode a short file
(`xav in.mkv out.mkv`); enter the result below.

**macOS/ARM:** Expected to fail based on the source code: `build.sh` is Linux-only (`/proc/cpuinfo`, pacman/dnf, target
`x86_64-unknown-linux-gnu`), `build.rs` knows x86-64 assembly (`asm/`, NASM) and `src/platform/` only contains `linux.rs` and
`windows.rs`. The script `deploy/macos/build-xav.sh` nevertheless attempts a `cargo +nightly build` without vship/CUDA using
Homebrew packages; it is unverified. Not executable in the agent environment (Linux).
**Verification step for the user (Mac Mini):** run `deploy/macos/build-xav.sh`; on failure, enter the first error from
`build.log` here. If the build is not feasible without a fork, `av1-xav` stays on Linux/x86-64 (NAS) or drops out of the
benchmark (#35).

### Result on the Mac Mini / Linux

_Not yet entered._

## What was verified

- Verified (tests, locally): command-line and plan snapshots with fakes (no xav needed), version parser with a
  reconstructed help output, requirements (`xav` + `ffmpeg`), rejection of target values outside the metric range.
- Not verified: invoking a real xav, shape of the version line, progress, MKV output → `mux`, both builds.

## Open

- Whether `-w` without `-p "--lp N"` (SVT-internal parallelism) makes sense on the M6 is for the benchmark (#35) to determine; xav recommends
  `-w 2..3` with `--lp 4..5`. The profile does not know `-p`.
- Decode verification and VMAF run, as with the other backends, on the result after the mux (`verify`).
