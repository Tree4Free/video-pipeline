# vp-encoder

Design doc section 6: fetches jobs from `vp.encode.requested.<profil>`, encodes in the local working directory (SvtAv1EncApp, FFmpeg, xav as external processes), verifies with a decode pass, and places the result atomically in `staging/<id>/`. Runs natively on the Mac Mini (launchd), optionally on the NAS.

## Structure (issue #30)

| Module | Contents |
|---|---|
| `profile` | Profiles (`tool`: `svtav1-essential`, `ffmpeg`, `xav`) and encoder settings (6.4/6.5) – provisional, will be switched to the types from #2 |
| `probe` | Probe data of the source – provisional, will be switched to `ProbeInfo` from #6 |
| `plan` | pure function `plan(profile, probe, config, io) -> EncodePlan` (process list, stream mapping, warnings) |
| `mapping` | MP4 rules: `faststart`, `hvc1`, audio (copy AAC/Opus, otherwise convert), subtitles (`mov_text`, drop image subtitles/sidecar file), MKV fallback rule |
| `backend` | trait `EncoderBackend` with `svtav1-essential` (ffmpeg \| SvtAv1EncApp → IVF → remux), `ffmpeg`, `xav` |
| `runner` | execution: pipes, progress (`-progress pipe:1`, SvtAv1EncApp stderr), cancellation, stderr excerpt |
| `capabilities` | detection via `ffmpeg -encoders` and `SvtAv1EncApp --version` |

Tests: `cargo test -p vp-encoder`. Command-line snapshots under `tests/snapshots/`; after an intended change, rewrite them with `UPDATE_SNAPSHOTS=1`. The integration tests with real ffmpeg are skipped if ffmpeg is missing – unless `VP_REQUIRE_FFMPEG` is set (CI).
