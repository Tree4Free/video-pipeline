# Writing extensions

Extensions connect the pipeline to other systems: they call HTTP and GraphQL APIs and attach
what they find to videos and artists. An extension is a [Rune](https://rune-rs.github.io/)
script plus optional files. The conventions are those of the source scripts of video-downloader.

An extension can declare

- **actions**: buttons in the web UI with parameters, for a video, an artist or neither,
- **timers**: functions that run at an interval or on a cron schedule,
- **hooks**: functions that run after a video or artist event,
- **schemas** for its settings and for the external data it stores.

## Files

```
/config/extensions/          VP_EXTENSIONS_DIR
  my-api/
    extension.rn             the script (required)
    config.schema.json       JSON schema of the settings
    video.schema.json        JSON schema of the external data of videos
    artist.schema.json       JSON schema of the external data of artists
    find_artist.graphql      any other file the script reads with assets::read()
```

The folder name is the extension id (lowercase letters, digits, `-`, `_`). It is also the key
of the external data, so renaming the folder separates the extension from its data.

Create an extension on the **Extensions** page (blank, or from one of the
[examples](../crates/vp-extensions/examples)) and edit its files there, or put a folder into the
extensions folder; changes are picked up within a few seconds. A new extension is off until you
switch it on. While the files have an error, the page shows it and the last version that worked
stays in use until the next restart.

**Delete extension** on the extension's page cancels its runs, then permanently removes its
folder, settings, runs and external data. If you remove the folder yourself, the rest stays
stored and is used again when the folder returns; **Delete the stored data** on its page
removes it. **Switch off** only stops the extension.

## `meta()`

`pub fn meta()` is required and returns an object. Unknown keys are an error.

| Key | Meaning |
|---|---|
| `name`, `description`, `version`, `author`, `homepage` | Shown in the UI |
| `user_agent` | User agent of HTTP requests |
| `timeout` | Longest duration of a run, e.g. `"30m"`. Default `"10m"` |
| `config_schema`, `video_schema`, `artist_schema` | A schema object, or the name of a JSON file. Without them the files above are used |
| `actions` | List of `#{ id, title, description, target, params, confirm, handler }`. `target` is `"global"` (default), `"video"` or `"artist"`. `params` is a schema or a file name, `confirm` a question to ask first |
| `timers` | List of `#{ id, title, every, handler }` or `#{ id, title, cron, handler }`. `every` is a duration of at least 10 s (`"15m"`, `"6h"`, `"1d"`), `cron` a cron expression in UTC (`"0 3 * * *"`) |
| `hooks` | Object of event → function name |

`handler` is the script function to call; without it, the function is named like the id (use
`_` instead of `-` in such ids).

```rune
pub fn meta() {
    #{
        name: "My API",
        actions: [#{ id: "lookup", title: "Look up", target: "artist" }],
        timers: [#{ id: "sync", every: "6h" }],
        hooks: #{ artist_added: "lookup", video_stored: "on_stored" },
    }
}
```

`type`, `enum` and `default` are Rune keywords and need quotes in inline schemas
(`"type": "object"`). JSON files avoid that and keep the order of the fields.

### Events

Videos: `video_ingested`, `video_imported`, `video_probed`, `video_rejected`, `hash_queued`,
`hash_started`, `video_hashed`, `video_unique`, `duplicate_detected`, `duplicate_resolved`,
`video_stored` (filed, also after it was moved by hand), `video_unorganized` (`suggested_artist`
when the file name has an artist that is not in the list) and
`video_trashed` (also for the original that a remux replaced).

Artists: `artist_added`, `artist_renamed` (`old_name`), `artist_aliases_changed`,
`artist_merged` (`merged_id`, `merged_name`, `merged_external`) and `artist_deleted`
(`external`). The last two carry the external data of the artist that no longer exists, so a
hook can still find it in the other system.

The library import raises events for every video: switch an extension off during a large import
if it should not call its API that often.

## Script functions

Every function gets one argument, `ctx`:

| Key | Meaning |
|---|---|
| `config` | Settings with defaults |
| `params` | Parameters of the action (empty object otherwise) |
| `event` | The event of a hook: `type`, `time`, `video_id` and the event's own fields |
| `video`, `artist` | What the run is about, or `None`. Hooks of a video also get its artist. They are read when the run starts and are `None` if they no longer exist |
| `state` | What the last run returned as `state` |
| `trigger` | `#{ kind, name }`: `action`, `timer` or `hook` |
| `extension_id`, `run_id`, `attempt` | |

A video has `id`, `status`, `origin`, `original_name`, `title`, `artist`, `path`, `sha256`,
`size_bytes`, `duration_s`, `probe`, `created_at` and `updated_at`; an artist `id`, `name` and
`aliases`. Both have `data` (the external data of this extension) and `external` (the data of all
extensions, keyed by extension id).

A function returns nothing, a message, or `#{ message, state }`, optionally in `Ok(..)`. `state`
is kept for the next run. `Err(..)` and every script error fail the run.

Good to know:

- JSON `null` and unset settings are `None`; other values are plain, not `Some(..)`:
  `match ctx.config.token { None => .., token => .. }`. Reading a key that does not exist is an
  error; `object.get("key")` returns an option.
- Rune moves values. Copy a text that you need again with `.clone()`, or use a template string.
- Runs of one extension never overlap, so `state` needs no locking. Different extensions run at
  the same time.
- A failed hook run is repeated twice, after 1 and 5 minutes, and runs again if the server
  stopped in the middle: hooks must cope with being called twice. Actions and timers run once.
- A timer that is due again while its last run is active is skipped.

## External data

Every extension owns one JSON object per video and artist. The video and artist pages show it as
a form built from the schema, where it can also be edited. Scripts write it with

| Function | |
|---|---|
| `catalog::set_video_data(id, object)`, `catalog::set_artist_data(id, object)` | Replaces the object |
| `catalog::update_video_data(id, object)`, `catalog::update_artist_data(id, object)` | Changes only the given keys; `None` removes a key |
| `catalog::remove_video_data(id)`, `catalog::remove_artist_data(id)` | Removes the object |
| `catalog::find_video(key, value)`, `catalog::find_artist(key, value)` | The first one on which this extension stored `value` under `key`, e.g. the id in the other system; or `None` |

Data that does not fit the schema is refused. `null` values are not stored. When artists are
merged, the data moves along unless the remaining artist already has data of that extension.

## Schemas and forms

Forms support texts (`format`: `password`, `uri`, `date`, `email`, `textarea`), numbers, booleans,
`enum`, `oneOf` with `const` and `title`, lists of texts or numbers (one per line) and nested
objects. Everything else is edited as JSON. `title`, `description`, `default`, `required` and
`readOnly` are used; JSON Forms UI schemas are not supported.

Use `"format": "password"` for tokens: the value is never sent to the browser again and is
replaced by `***` in logs and messages. It is stored unencrypted in the database.

## Host functions

All functions that can fail return a `Result`; use `?`.

| Module | Functions |
|---|---|
| `http` | `get(url)`, `get_json(url)`, `post_json(url, value)`; `request(#{ method, url, headers, query, json, form, body, timeout_secs })` returns `#{ status, ok, url, headers, body }` and does not fail on an error status. Cookies are kept during a run |
| `graphql` | `execute(#{ url, query, variables, operation_name, headers, timeout_secs })` runs a query or mutation and returns `data`; any GraphQL error fails. `request(..)` takes the same and returns `#{ status, data, errors, extensions }` for partial results |
| `catalog` | `video(id)`, `artist(id)`, `videos(#{ status, artist_id, search, limit, offset })`, `artists(#{ search, limit, offset })` (100 per page by default, at most 1000) and the functions for external data. Extensions cannot change titles or artists or move files |
| `json` | `parse(s)`, `stringify(v)`, `stringify_pretty(v)` |
| `time` | `now()`, `now_unix()`, `from_unix(i)`, `unix(s)`, `parse(s)`, `format(s, pattern)`, `add_seconds(s, n)`, `age_days(s)`; times are RFC 3339 texts in UTC |
| `url` | `join(base, rel)`, `encode(s)`, `query_param(url, key)`, `set_query_param(url, key, value)` |
| `regex` | `is_match(p, t)`, `find(p, t)`, `find_all(p, t)`, `captures(p, t)`, `replace_all(p, t, replacement)` |
| `assets` | `read(path)`, `read_json(path)`, relative to the extension's folder |
| `log` | `debug`, `info`, `warn`, `error`; shown on the page of the run |
| `util` | `sleep_ms(ms)`, `to_string(v)` |

### GraphQL

Keep the query in a file and pass values as variables:

```rune
pub fn lookup(ctx) {
    let data = graphql::execute(#{
        url: ctx.config.url,
        query: assets::read("find_artist.graphql")?,
        variables: #{ name: ctx.artist.name },
        headers: #{ authorization: `Bearer ${ctx.config.token}` },
    })?;
    match data.artist {
        None => Ok("Nothing found"),
        found => {
            catalog::update_artist_data(ctx.artist.id, #{ remote_id: found.id })?;
            Ok(`Found ${found.name}`)
        }
    }
}
```

## Runs

The **Extensions** page lists the latest runs; each has a page with its result, input and log.
The last 500 finished runs per extension are kept. Queued and running runs can be cancelled. A
script that computes without end is stopped, too.

## Security

Scripts have no access to files outside their folder and cannot start programs, but they can
reach every address the server can reach and read the whole catalog. The web UI has no login:
whoever can open it can also edit extensions, and an edited script can read the saved tokens.
Set `VP_EXTENSION_EDITOR=false` to create, change and delete extensions only through the
extensions folder.
