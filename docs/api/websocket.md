# Live stream (WebSocket)

Endpoint: `GET /api/v1/ws` (WebSocket upgrade, same origin as the UI). See design doc 4.3 and 9.

## Connection and login

- The session is checked during the upgrade via the `vp_session` cookie; without a valid session the server responds with `401` and no upgrade takes place.
- If the session expires during the connection, the server sends an `error` message with `code: "session_expired"` and closes with close code `4401`.
- The server checks the `Origin` header against its own origin, i.e. against the request's `Host` header (protection against cross-site WebSocket hijacking); a foreign `Origin` is rejected with `403`. Requests without `Origin` (not a browser) are allowed. If the request is not a WebSocket handshake, the server responds with `426`.
- All messages are JSON text frames, UTF-8. Every message has a `type` field.

## Flow

1. The client connects. The server sends `hello`.
2. The client sends one or more `subscribe` messages with filters. Without a subscription the client receives nothing except `hello`, `pong` and `error`.
3. The server confirms each subscription with `subscribed` and then sends matching `event`, `heartbeat`, `progress` and `log` messages.
4. After a reconnect the client subscribes again and can catch up on missed persistent events with `since`.

## Client → Server

### `"subscribe"`

```json
{
  "type": "subscribe",
  "id": "sub-videos",
  "channels": ["events", "progress"],
  "filter": {
    "event_types": ["video.*", "encode.completed"],
    "video_ids": [4711],
    "correlation_ids": ["01JD7W0Q3Z5B8C2N4M6P9R1T3V"],
    "services": ["encoder"]
  },
  "since": "01JD7X3K9V5T2M8Q4R6W0YBNCE"
}
```

| Field | Required | Meaning |
|---|---|---|
| `id` | yes | Subscription ID assigned by the client (1–64 characters); appears in every delivered message under `subscription`. The same ID replaces an existing subscription. |
| `channels` | yes | Subset of `events`, `heartbeats`, `progress`, `logs`. |
| `filter.event_types` | no | Event types without the `vp.` prefix; `*` at the end as a prefix wildcard (`encode.*`). Applies to `events` and `progress`, not to `logs`. |
| `filter.video_ids` | no | Only messages for these videos. Applies to `events`, `progress` and `logs` (there against `log.video_id`; this is `null` if the video was not yet known when the entry was stored). |
| `filter.correlation_ids` | no | Only messages with these correlation IDs (e.g. detail page). Applies to `events`, `progress` and `logs` (there against `log.correlation_id`, the video ULID). The video detail page should use `correlation_ids` instead of `video_ids` for logs. |
| `filter.services` | no | Only messages from these services (part of `source` before the `@`; for `logs` the entry's service name). Applies to all channels. |
| `filter.instance` | no | Only logs of this instance, exactly `<service>@<host>` (1–128 characters). Applies only to `logs`. |
| `filter.level` | no | Minimum severity of a log: `error`, `warn`, `info`, `debug` or `trace`, case-insensitive (`warn` lets `ERROR` and `WARN` through). Applies only to `logs`. |
| `filter.q` | no | Text in a log's message and fields, case-insensitive (at most 256 characters; empty = no filter). Applies only to `logs`. |
| `since` | no | ULID of the last event seen. The server first sends all matching persistent events after it from the `events` table (at most 1000, then `error` with `code: "replay_truncated"` – the UI then loads the rest via REST) and then continues live. Applies only to the `events` channel; there is no catch-up for `logs` (load via `GET /logs`). |

Multiple filter fields are combined with AND, values within a field with OR. If `filter` is missing, everything in the channel applies. Fields that do not apply to a channel (e.g. `level` for `events`) are accepted and ignored there.

### `"unsubscribe"`

```json
{ "type": "unsubscribe", "id": "sub-videos" }
```

### `"ping"`

```json
{ "type": "ping", "nonce": "42" }
```

The server responds with `{"type": "pong", "nonce": "42"}`. In addition, the server sends WebSocket ping frames every 30 s; if the client does not respond for 60 s, the connection is closed.

## Server → Client

### `"hello"`

```json
{ "type": "hello", "server_time": "2026-11-23T19:44:12.381Z", "api_version": "0.1.0", "last_event_id": "01JD7X3K9V5T2M8Q4R6W0YBNCE" }
```

`last_event_id` is the newest persisted event; the UI can remember it as the starting point for `since`.

### `"subscribed"`

```json
{ "type": "subscribed", "id": "sub-videos", "channels": ["events", "progress"] }
```

### `"event"` (channel `events`)

Every persistent event from the `VP_EVENTS` stream, after the catalog has stored and projected it. `event` is the unchanged envelope (design doc 4.2, `schemas/envelope.schema.json`; `EventEnvelope` in the OpenAPI file).

```json
{
  "type": "event",
  "subscription": "sub-videos",
  "replay": false,
  "event": {
    "id": "01JD7X3K9V5T2M8Q4R6W0YBNCE",
    "type": "video.hashed",
    "version": 1,
    "source": "hash-worker@nas-01",
    "time": "2026-11-23T19:44:12.381Z",
    "subject": "video/4711",
    "correlation_id": "01JD7W0Q3Z5B8C2N4M6P9R1T3V",
    "causation_id": "01JD7X1A2B3C4D5E6F7G8H9J0K",
    "data": { }
  },
  "video": {
    "id": 4711,
    "status": "HASHED",
    "status_changed": true,
    "encode_status": "NONE",
    "encode_status_changed": false
  }
}
```

- `replay: true` marks caught-up events (`since`).
- `video` is a small projection so that lists can be updated without an additional REST call; missing if the event does not concern a video. `status` and `encode_status` (optional encoding, `NONE`, `QUEUED`, `ENCODING`, `DONE`, `SKIPPED`, `FAILED`, `EXCLUDED`) are the state after the event; `status_changed` and `encode_status_changed` indicate whether this event changed the respective value (always `false` when catching up with `replay: true`).
- The UI recognizes command results by `event.causation_id` being equal to the `command_id` from the `202` response.
- The order matches the storage order (ascending ULIDs). Delivery is "at least once": the UI ignores `event.id` values it has already seen.

### `"heartbeat"` (channel `heartbeats`)

Not persistent (`vp.service.heartbeat`, design doc 4.3). The catalog passes every heartbeat through; `instance` has the same shape as `ServiceInstance` in the OpenAPI file.

```json
{
  "type": "heartbeat",
  "subscription": "sub-services",
  "instance": {
    "instance": "encoder@macmini",
    "service": "encoder",
    "host": "macmini",
    "version": "0.1.0",
    "commit": "584f36312ab4",
    "status": "online",
    "status_detail": null,
    "paused": false,
    "pausable": true,
    "last_heartbeat_at": "2026-11-23T19:44:12.381Z",
    "capabilities": { "platform": "aarch64-apple-darwin", "profiles": ["av1-svt-essential", "hevc-videotoolbox"], "hwaccel": ["videotoolbox"], "parallel_jobs": 3 },
    "load": { "active_jobs": 2, "max_jobs": 3 }
  }
}
```

If an instance's heartbeats are absent for longer than the configured timeout, the server sends a single `heartbeat` message with `status: "offline"`.

### `"progress"` (channel `progress`)

Not persistent (`vp.encode.progress`). The server throttles to at most one message per video per second. `progress` has the same shape as `EncodeProgress` in the OpenAPI file.

```json
{
  "type": "progress",
  "subscription": "sub-dashboard",
  "event_type": "encode.progress",
  "progress": {
    "video_id": 4711,
    "original_name": "Lena Muster - Sommerlied.mkv",
    "profile": "av1-svt-essential",
    "instance": "encoder@macmini",
    "percent": 42.5,
    "fps": 38.2,
    "speed": 1.27,
    "eta_s": 512,
    "started_at": "2026-11-23T19:30:00Z"
  }
}
```

### `"log"` (channel `logs`)

Every application log entry (design doc 4.3, log forwarding), after the catalog has stored it. `log` has the same shape as `LogEntry` in the OpenAPI file (`GET /logs`). Delivery is live-only and lossy; there is no catch-up. The order matches the storage order, not necessarily `ts`.

```json
{
  "type": "log",
  "subscription": "sub-logs",
  "log": {
    "id": 90211,
    "ts": "2026-11-23T19:44:12.381Z",
    "service": "encoder",
    "instance": "encoder@macmini",
    "level": "WARN",
    "target": "vp_encoder::runner",
    "message": "ffmpeg stalled, retrying",
    "fields": { "attempt": 2 },
    "correlation_id": "01JD7W0Q3Z5B8C2N4M6P9R1T3V",
    "video_id": 4711
  }
}
```

### `"logs_dropped"` (channel `logs`)

The client did not fetch log entries fast enough; the server skipped them instead of closing the connection. One message arrives per subscription with channel `logs`, after which `log` messages continue.

```json
{ "type": "logs_dropped", "subscription": "sub-logs", "count": 123 }
```

`count` is the number of skipped entries before filters are applied, i.e. an upper bound on what the subscription is missing. The UI shows a notice and can fill the gap via `GET /logs`.

### `"pong"`

Response to `ping`.

### `"error"`

```json
{ "type": "error", "code": "invalid_filter", "message": "unknown channel 'foo'", "ref": "sub-videos" }
```

| `code` | Meaning |
|---|---|
| `invalid_message` | Not valid JSON or unknown `type` |
| `invalid_filter` | Subscription filter invalid; `ref` = subscription ID |
| `replay_truncated` | Catch-up via `since` aborted; load the rest via REST (`GET /events`) |
| `slow_consumer` | Client reads too slowly; the server then closes with close code `4408` |
| `session_expired` | Session expired; close code `4401` |

## Close codes

| Code | Meaning | UI behavior |
|---|---|---|
| `1000` | Normal | – |
| `1001` | Server shutting down | Reconnect with backoff |
| `4401` | Session expired | to the login page (**Anmeldung**) |
| `4408` | Too slow | Reconnect with backoff, use `since` |

## Recommended subscriptions per UI area

| Area | Channels | Filter |
|---|---|---|
| Dashboard | `events`, `progress` | – |
| Services | `heartbeats` | – |
| Videos (list) | `events` | `event_types: ["video.*"]` |
| Video detail | `events`, `progress` | `correlation_ids: [<id>]` |
| Duplikate | `events` | `event_types: ["video.duplicate_detected", "duplicate.*"]` |
| Event-Log (live) | `events` | same as the search filters |
| Logs | `logs` | same as the search filters (`services`, `instance`, `level`, `q`, `video_ids`, `correlation_ids`; without time range) |
