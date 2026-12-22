# Migration from v1 to v2

Version 2 replaces the v1 services (catalog, analyzer, hash service, matcher, sorter, encoder
and NATS) with the single `vp-server` binary. The v1 catalog database is **not** migrated.
v2 reads what is on disk instead: every video in `library/` is imported with the artist and
title that its folder and file name give, then probed, hashed and checked for duplicates again.

What carries over and what does not:

| | Carried over |
|---|---|
| Videos in `library/` and their place | Yes, they stay where they are |
| Artists | Yes, one per artist folder |
| Artist aliases, the v1 artist list without videos | No, add them again under **Artists** |
| Hashes, duplicate decisions, exceptions | No, everything is hashed again |
| Event history, rejects, trash entries of v1 | No |
| Hash worker registrations and tokens | No, add the workers again |
| Encodes | Nothing to carry over (v1 did none) |

## 1. Before you start

1. **Finish open work in v1.** Resolve the waiting duplicates, retry or trash the rejects and let
   the inbox run empty. v2 only imports `library/`; files left in `work/`, `staging/`,
   `duplicates/` or `rejected/` are not picked up.
2. **Empty the v1 trash** if you no longer need it (v2 does not know the v1 trash entries and
   cannot purge them; it leaves them alone).
3. **Stop all v1 containers**, including NATS. Two pipelines must never work on the same
   storage root at the same time.
4. **Take a snapshot** of the videos dataset and keep a copy of the v1 `catalog.db`. The import
   changes no file content, but a snapshot makes a rollback trivial.

## 2. Set up v2

Point v2 at the **same storage root** as v1 (the folder with `inbox/`, `library/`, …), and at a
**new, empty data directory** for its own database:

```toml
storage_root = "/data"         # VP_STORAGE_ROOT
data_dir = "/config"           # VP_DATA_DIR, not the v1 catalog folder
listen = "0.0.0.0:8080"        # VP_LISTEN
```

Check the configuration once:

```bash
vp-server check
```

The naming rules of v2 are the v1 rules (letter groups by phone keypad plus `0-9`,
`_Unsortiert`, `_Ohne Künstler`). If you changed them in v1, set the same values under
**Settings → Naming and filing** before you import, because the import reads the folder names
with these settings.

## 3. Import the library

The easiest way is the web UI: **Settings → Library import**. **Preview** is the dry run below,
**Import library** the real import; both show the same report as the command line. The command
line works too (in the container: `docker exec -it <container> vp-server import …`).

First a dry run. It changes nothing and reports what it would do:

```bash
vp-server import --dry-run --verbose
```

It recognizes these places:

| Place | Becomes |
|---|---|
| `library/<group>/<Artist>/<Title>.<ext>` | Video of `<Artist>` with the title `<Title>`; `<Artist> - <Title>.<ext>` works too |
| `library/_Unsortiert/<name>.<ext>` | Unsorted video (shown under **Unsorted**) |
| `library/_Ohne Künstler/<title>.<ext>` | Video without an artist |

Everything else is listed as *skipped* with a reason, for example a video directly in
`library/` or one folder too deep. Move such files into one of the places above (or into the
inbox) and run the dry run again. Files that are not videos (covers, `.nfo`, …) are counted and
left alone. Which extensions count as videos is the inbox list under **Settings → Inbox and
probing**.

Then import for real:

```bash
vp-server import
```

The import

- creates the artists and one catalog entry per video with the status `IMPORTED`,
- never moves, renames or deletes a video, with one exception: names that are not Unicode NFC
  (macOS can write decomposed umlauts over SMB) are renamed in place to their NFC form,
  because all catalog paths are NFC; the report lists them,
- is idempotent: run it again after adding files or after an interruption, and it only adds
  what is not in the catalog yet.

It can run while the server is running or before you start it.

## 4. Let v2 process the library

Start the server (`vp-server serve`, or just `vp-server`). In the background it probes, hashes
and checks every imported video; the dashboard shows the queue. Imported videos differ from new
ones in three ways:

- They are kept even when they are shorter than the inbox minimum length.
- They are not remuxed or renamed: once checked, a video is `STORED` (or `UNORGANIZED` for
  `_Unsortiert`) at the path it already had.
- A duplicate found inside the library waits under **Duplicates** in place, not in
  `duplicates/`. *Discard* moves it to the trash, *Keep both* leaves both where they are,
  *Replace* moves the other one to the trash.

Files that cannot be read (broken, no video stream) are moved to `rejected/` and listed under
**Rejects**, like new files.

Hashing a large library takes a while (many hours for 10,000 videos of about 15 minutes). Add remote
hash workers (for example the Mac app) under **Hash workers** to share the load, and give them a
higher weight than the built-in worker, or disable the built-in worker so the NAS only matches.

## 5. Afterwards

- Work through **Duplicates** and **Unsorted**.
- Add aliases for artists that appear under several spellings, or merge them under
  **Artists** (merging moves the files into the folder of the remaining artist). To merge several at once,
  select them in the list and enter the new name.
- New files go into the inbox as before.

## Rollback

Stop v2 and start the v1 stack again with its old `catalog.db`. The import did not move any
file, so v1 finds its library as it left it. Names that the import renamed to NFC are listed in
its report. Videos that v2 filed from the inbox after the
migration are unknown to v1; with a snapshot from step 1 you can return to the exact state.
