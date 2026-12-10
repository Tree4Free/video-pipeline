# vp-sorter

Design doc section 7: derives artist/title from the file name, stores in `library/<gruppe>/<Künstler>/<Titel>.mp4`, maintains the artist list, manages `_Unsortiert` and the trash.

## Library `naming`

`vp_sorter::naming` is pure logic without I/O (design doc 7.1, 7.2 steps 1–5) and is also used by the catalog for the live test of the naming rules:

- `analyze(NameInput, &SorterConfig, &ArtistIndex) -> Outcome` – normalization, separator rule, artist list rule, optional parent folder hint
- `Outcome::Sorted { group, artist, title, rule, new_artist }` or `Outcome::Unorganized { name }`
- `Outcome::target_path(&SorterConfig)` – logical target path (`library/<gruppe>/<Künstler>/<Titel>.mp4`), all components sanitized and truncated to `MAX_COMPONENT_BYTES`
- `letter_group`, `sanitize_component`, `sanitize_file_name` as building blocks

Collisions (step 6) and moving (step 7) are handled by the service, not by this library.

## Renaming and strict names (design doc 7.3)

- `vp.library.rename` → `vp.library.moved` with `reason: rename`: renames a video already filed into the library; folder, artist and extension stay. The title is normalized to NFC, but never silently sanitized and never given a ` (2)` suffix (`vp_common::naming::check_file_stem`). Rejection as `vp.sort.failed` with code `invalid_name`, `target_exists` (including case and NFD variants; the same file does not count) or `not_in_library`; the event ID of the rejection is derived from the command ID. If the name is already the current one, nothing happens. Idempotency via the sort marker (`moves[..].strict`), consumer `sorter-library-rename` under the serialization lock.
- `vp.sort.assign` with `strict_name: true` uses the same rules (`invalid_name`/`target_exists` instead of sanitizing or suffixing); without the flag the previous behavior remains.

## Pre-run `prerun` (design doc 7.2, 15)

- `vp.artist.prerun` → `vp.artist.prerun_completed`: recursive name scan of the inbox (path from the command, default `inbox`; names only, nothing is moved, extensions as in `inbox.extensions`, hidden files ignored). Result: candidates (separator rule) with count, `known` and examples, plus `unorganized_forecast`, the number of files that end up in `_Unsortiert` after importing all candidates. `causation_id` = command ID; the event ID is derived from it, so a redelivery does not produce a second event. At most `MAX_CANDIDATES` (20,000) candidates; the most frequent are kept.
- `vp.artist.import` → per new artist `vp.artist.added` with `source: import` (event ID per entry derived from the command ID). Known artists are skipped. Aliases for existing artists are published by the catalog itself as `vp.artist.alias_added` (the sorter is not a producer for this).
- Library: `vp_sorter::prerun::{scan, analyze_prerun, PrerunReport}`; the forecast uses `naming::analyze` and therefore matches the actual sorting.
- CLI without NATS: `vp-sorter prerun (--dir <DIR> | --names <DATEI>) [--artists <txt|json>] [--config <sorter.json>] [--json]`.

## Remux to MP4 (design doc 7.5)

`vp_sorter::remux` losslessly repackages videos from `work/<id>/` into MP4 before storing them, if the source probe allows it, and otherwise stores the original in its original container (warning `REMUX_SKIPPED`/`REMUX_FAILED`, never a reject):

- `decide(&ProbeInfo, ext, remux_to_mp4) -> RemuxDecision` – pure decision according to table 7.5 (`NotNeeded`, `Disabled`, `Remux(RemuxSpec)`, `Keep { reason }`); missing optional probe fields are treated as unknown.
- `RemuxTools` – `ffmpeg`/`ffprobe` behind a trait (`FfmpegTools` starts processes, tests use a fake). `ToolError::Unavailable` (tool cannot be started) leads to redelivery, `ToolError::Failed` to `REMUX_FAILED`.
- `remux_and_check` – remux to `staging/<id>/remux.mp4.part`, structure check (`check_structure`), packet pass, SHA-256.
- Binary paths: `--ffmpeg`/`VP_FFMPEG` and `--ffprobe`/`VP_FFPROBE` (default: `PATH`). The image is `runtime-ffmpeg`.
- The sort marker (`remux`, `Stage::Remuxed`) makes every step repeatable; an integration test with real `ffmpeg` is in `tests/remux_ffmpeg.rs` (skipped without `ffmpeg`, mandatory with `VP_REQUIRE_FFMPEG`).
