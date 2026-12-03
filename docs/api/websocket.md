# Live-Stream (WebSocket)

Endpunkt: `GET /api/v1/ws` (WebSocket-Upgrade, gleicher Ursprung wie die UI). Siehe Design-Doc 4.3 und 9.

## Verbindung und Anmeldung

- Die Sitzung wird beim Upgrade über das Cookie `vp_session` geprüft; ohne gültige Sitzung antwortet der Server mit `401` und es findet kein Upgrade statt.
- Läuft die Sitzung während der Verbindung ab, sendet der Server eine `error`-Nachricht mit `code: "session_expired"` und schließt mit Close-Code `4401`.
- Der Server prüft den `Origin`-Header gegen den eigenen Ursprung, also gegen den `Host`-Header der Anfrage (Schutz gegen Cross-Site-WebSocket-Hijacking); ein fremder `Origin` wird mit `403` abgelehnt. Anfragen ohne `Origin` (kein Browser) sind erlaubt. Ist die Anfrage kein WebSocket-Handshake, antwortet der Server mit `426`.
- Alle Nachrichten sind JSON-Textframes, UTF-8. Jede Nachricht hat ein Feld `type`.

## Ablauf

1. Client verbindet sich. Der Server sendet `hello`.
2. Client sendet ein oder mehrere `subscribe` mit Filtern. Ohne Abo erhält der Client nichts außer `hello`, `pong` und `error`.
3. Der Server bestätigt jedes Abo mit `subscribed` und sendet danach passende `event`-, `heartbeat`-, `progress`- und `log`-Nachrichten.
4. Nach einem Reconnect abonniert der Client neu und kann mit `since` verpasste persistente Events nachholen.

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

| Feld | Pflicht | Bedeutung |
|---|---|---|
| `id` | ja | Vom Client vergebene Abo-ID (1–64 Zeichen); erscheint in jeder zugestellten Nachricht unter `subscription`. Gleiche ID ersetzt ein bestehendes Abo. |
| `channels` | ja | Teilmenge von `events`, `heartbeats`, `progress`, `logs`. |
| `filter.event_types` | nein | Event-Typen ohne `vp.`-Präfix; `*` am Ende als Präfix-Platzhalter (`encode.*`). Wirkt auf `events` und `progress`, nicht auf `logs`. |
| `filter.video_ids` | nein | Nur Nachrichten zu diesen Videos. Wirkt auf `events`, `progress` und `logs` (dort gegen `log.video_id`; ist `null`, wenn das Video beim Speichern des Eintrags noch nicht bekannt war). |
| `filter.correlation_ids` | nein | Nur Nachrichten mit diesen Korrelations-IDs (z. B. Detailseite). Wirkt auf `events`, `progress` und `logs` (dort gegen `log.correlation_id`, die Video-ULID). Die Video-Detailseite sollte für Logs `correlation_ids` statt `video_ids` verwenden. |
| `filter.services` | nein | Nur Nachrichten von diesen Services (Teil von `source` vor dem `@`; bei `logs` der Service-Name des Eintrags). Wirkt auf alle Kanäle. |
| `filter.instance` | nein | Nur Logs dieser Instanz, genau `<service>@<host>` (1–128 Zeichen). Wirkt nur auf `logs`. |
| `filter.level` | nein | Mindestschwere eines Logs: `error`, `warn`, `info`, `debug` oder `trace`, Groß-/Kleinschreibung egal (`warn` lässt `ERROR` und `WARN` durch). Wirkt nur auf `logs`. |
| `filter.q` | nein | Text in Nachricht und Feldern eines Logs, Groß-/Kleinschreibung egal (höchstens 256 Zeichen; leer = kein Filter). Wirkt nur auf `logs`. |
| `since` | nein | ULID des zuletzt gesehenen Events. Der Server sendet zuerst alle passenden persistenten Events danach aus der Tabelle `events` (höchstens 1000, danach `error` mit `code: "replay_truncated"` – die UI lädt dann per REST nach) und anschließend live weiter. Gilt nur für den Kanal `events`; für `logs` gibt es kein Nachholen (per `GET /logs` nachladen). |

Mehrere Filterfelder werden UND-verknüpft, Werte innerhalb eines Feldes ODER-verknüpft. Fehlt `filter`, gilt alles im Kanal. Felder, die auf einen Kanal nicht wirken (z. B. `level` bei `events`), werden akzeptiert und dort ignoriert.

### `"unsubscribe"`

```json
{ "type": "unsubscribe", "id": "sub-videos" }
```

### `"ping"`

```json
{ "type": "ping", "nonce": "42" }
```

Der Server antwortet mit `{"type": "pong", "nonce": "42"}`. Zusätzlich sendet der Server alle 30 s WebSocket-Ping-Frames; antwortet der Client 60 s lang nicht, wird die Verbindung geschlossen.

## Server → Client

### `"hello"`

```json
{ "type": "hello", "server_time": "2026-11-23T19:44:12.381Z", "api_version": "0.1.0", "last_event_id": "01JD7X3K9V5T2M8Q4R6W0YBNCE" }
```

`last_event_id` ist das neueste persistierte Event; die UI kann es als Startpunkt für `since` merken.

### `"subscribed"`

```json
{ "type": "subscribed", "id": "sub-videos", "channels": ["events", "progress"] }
```

### `"event"` (Kanal `events`)

Jedes persistente Event aus dem Stream `VP_EVENTS`, nachdem der Catalog es gespeichert und projiziert hat. `event` ist der unveränderte Umschlag (Design-Doc 4.2, `schemas/envelope.schema.json`; in der OpenAPI-Datei `EventEnvelope`).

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

- `replay: true` kennzeichnet nachgeholte Events (`since`).
- `video` ist eine kleine Projektion, damit Listen ohne zusätzlichen REST-Aufruf aktualisiert werden können; fehlt, wenn das Event kein Video betrifft. `status` und `encode_status` (optionales Encoding, `NONE`, `QUEUED`, `ENCODING`, `DONE`, `SKIPPED`, `FAILED`, `EXCLUDED`) sind der Stand nach dem Event; `status_changed` und `encode_status_changed` sagen, ob dieses Event den jeweiligen Wert geändert hat (beim Nachholen mit `replay: true` immer `false`).
- Ergebnisse von Commands erkennt die UI daran, dass `event.causation_id` gleich der `command_id` aus der `202`-Antwort ist.
- Die Reihenfolge entspricht der Speicherreihenfolge (ULIDs aufsteigend). Zustellung ist „mindestens einmal“: die UI ignoriert bereits gesehene `event.id`.

### `"heartbeat"` (Kanal `heartbeats`)

Nicht persistent (`vp.service.heartbeat`, Design-Doc 4.3). Der Catalog reicht jeden Heartbeat durch; `instance` hat dieselbe Form wie `ServiceInstance` in der OpenAPI-Datei.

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

Bleiben Heartbeats einer Instanz länger als das eingestellte Zeitlimit aus, sendet der Server einmalig eine `heartbeat`-Nachricht mit `status: "offline"`.

### `"progress"` (Kanal `progress`)

Nicht persistent (`vp.encode.progress`). Der Server drosselt auf höchstens eine Nachricht pro Video und Sekunde. `progress` hat dieselbe Form wie `EncodeProgress` in der OpenAPI-Datei.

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

### `"log"` (Kanal `logs`)

Jeder Anwendungs-Log-Eintrag (Design-Doc 4.3, Log-Weiterleitung), nachdem der Catalog ihn gespeichert hat. `log` hat dieselbe Form wie `LogEntry` in der OpenAPI-Datei (`GET /logs`). Die Zustellung ist nur live und verlustbehaftet; es gibt kein Nachholen. Die Reihenfolge entspricht der Speicherreihenfolge, nicht zwingend `ts`.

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

### `"logs_dropped"` (Kanal `logs`)

Der Client hat Log-Einträge nicht schnell genug abgeholt; der Server hat sie übersprungen, statt die Verbindung zu schließen. Je Abo mit Kanal `logs` kommt eine Nachricht, danach geht es mit `log` weiter.

```json
{ "type": "logs_dropped", "subscription": "sub-logs", "count": 123 }
```

`count` ist die Zahl der übersprungenen Einträge vor dem Anwenden der Filter, also eine Obergrenze dessen, was dem Abo fehlt. Die UI zeigt einen Hinweis und kann die Lücke per `GET /logs` nachladen.

### `"pong"`

Antwort auf `ping`.

### `"error"`

```json
{ "type": "error", "code": "invalid_filter", "message": "unknown channel 'foo'", "ref": "sub-videos" }
```

| `code` | Bedeutung |
|---|---|
| `invalid_message` | Kein gültiges JSON oder unbekannter `type` |
| `invalid_filter` | Abo-Filter ungültig; `ref` = Abo-ID |
| `replay_truncated` | Nachholen per `since` abgebrochen; per REST (`GET /events`) nachladen |
| `slow_consumer` | Client liest zu langsam; der Server schließt danach mit Close-Code `4408` |
| `session_expired` | Sitzung abgelaufen; Close-Code `4401` |

## Close-Codes

| Code | Bedeutung | Verhalten der UI |
|---|---|---|
| `1000` | Normal | – |
| `1001` | Server fährt herunter | Reconnect mit Backoff |
| `4401` | Sitzung abgelaufen | zur Anmeldung |
| `4408` | Zu langsam | Reconnect mit Backoff, `since` verwenden |

## Empfohlene Abos je UI-Bereich

| Bereich | Kanäle | Filter |
|---|---|---|
| Dashboard | `events`, `progress` | – |
| Services | `heartbeats` | – |
| Videos (Liste) | `events` | `event_types: ["video.*"]` |
| Video-Detail | `events`, `progress` | `correlation_ids: [<id>]` |
| Duplikate | `events` | `event_types: ["video.duplicate_detected", "duplicate.*"]` |
| Event-Log (live) | `events` | wie die Suchfilter |
| Logs | `logs` | wie die Suchfilter (`services`, `instance`, `level`, `q`, `video_ids`, `correlation_ids`; ohne Zeitraum) |
