# Catalog-API

Vertrag zwischen Catalog-Service und Web-UI (Design-Doc 8.1, 9).

| Datei | Inhalt |
|---|---|
| [`openapi.yaml`](openapi.yaml) | REST-API, OpenAPI 3.1, Basis `/api/v1` |
| [`websocket.md`](websocket.md) | Live-Stream unter `/api/v1/ws`: Nachrichtenformat, Abo-Filter |
| [`tests/`](tests/) | Vertragsprüfungen (pytest) |
| [`redocly.yaml`](redocly.yaml) | Lint-Konfiguration für `redocly lint` |

## Prüfen

```bash
pip install -r docs/api/requirements.txt
openapi-spec-validator docs/api/openapi.yaml
pytest docs/api
npx @redocly/cli@1.34.5 lint --config docs/api/redocly.yaml docs/api/openapi.yaml
```

Die CI führt dieselben Schritte im Job `api` aus.

## Erweiterungen in `openapi.yaml`

| Erweiterung | Bedeutung |
|---|---|
| `x-ui-area` | UI-Bereich aus Design-Doc 9 (oder `Anmeldung`/`System`), auch als Liste |
| `x-nats-command` | `{subject, schema}` des NATS-Commands, das der Endpunkt auslöst; Antwort `202` mit `CommandAccepted` |
| `x-nats-event` | `{subject, schema}` des Events, das der Catalog selbst veröffentlicht (synchrone Antwort) |
| `x-nats-query` | Subject der Request/Reply-Abfrage (Schemas unter `schemas/queries/`), die der Catalog beantwortet bzw. stellt; Antwort synchron |
| `x-nats: none` | rein lesend bzw. nur Catalog-intern |
| `x-nats-pending` | Subject steht noch nicht im Event-Katalog 4.3; das genannte Issue ergänzt es |

Die Payload-Typen unter `components/schemas` sind vorläufig lokal definiert und werden nach dem Merge von #1 auf `schemas/defs/` umgestellt.

## Abdeckung der UI-Bereiche

`pytest docs/api` prüft, dass diese Tabelle und `openapi.yaml` übereinstimmen.

| Bereich | Endpunkte | NATS |
|---|---|---|
| **Anmeldung** | `POST /auth/login`, `POST /auth/logout`, `GET /auth/session` | – |
| **Dashboard** | `GET /dashboard` (inkl. `encode_queues`); mögliche Einsparung: `GET /encode/preview`; Hängende Jobs: `POST /videos/{video_id}/jobs/retry`, `POST /videos/{video_id}/jobs/cancel`; live über `GET /ws` | `vp.job.retry`, `vp.job.cancel` |
| **Services** | `GET /services`, `GET /services/{instance}`, `POST /services/{instance}/pause`, `POST /services/{instance}/resume`; Heartbeats live über `/ws` | `vp.service.pause`, `vp.service.resume` (#1) |
| **Videos** | `GET /videos` (Filter u. a. nach `encode_status`, Größe, Codec, Bits pro Pixel), `GET /videos/{video_id}`, `GET /videos/{video_id}/events` (Zeitleiste), `GET /videos/{video_id}/thumbnail`, `POST /videos/encode` (Kodieren auswählen/ausschließen), `POST /videos/{video_id}/rename` (gespeichertes Video umbenennen); Jobs siehe Dashboard | `vp.encode.select`, `vp.library.rename` |
| **Duplikate** | `GET /duplicates`, `GET /duplicates/{duplicate_id}`, `POST /duplicates/{duplicate_id}/resolve`, `POST /duplicates/recheck`; Vorschaubilder über `/videos/{video_id}/thumbnail` | `vp.duplicate.resolve`, `vp.matcher.recheck` (Abfrage) |
| **Rejects** | `GET /rejects`, `GET /rejects/{reject_id}`, `POST /rejects/{reject_id}/retry`, `POST /rejects/{reject_id}/trash` | `vp.job.retry`, `vp.reject.trash` (#62) |
| **Unsortiert** | `GET /unsorted`, `GET /unsorted/suggestions`, `POST /unsorted/suggestions/confirm`, `POST /unsorted/{video_id}/assign` | `vp.sort.assign` |
| **Künstler** | `GET /artists`, `POST /artists`, `GET /artists/{artist_id}`, `PATCH /artists/{artist_id}`, `DELETE /artists/{artist_id}`, `POST /artists/{artist_id}/aliases`, `DELETE /artists/{artist_id}/aliases/{alias}`, `POST /artists/{artist_id}/merge`, `GET /artists/prerun`, `POST /artists/prerun`, `POST /artists/import` | Events `vp.artist.added`, `vp.artist.renamed`, `vp.artist.merged`, `vp.artist.removed` (#62), `vp.artist.alias_added` (#62), `vp.artist.alias_removed` (#62); Commands `vp.artist.prerun`, `vp.artist.import` (#1) |
| **Papierkorb** | `GET /trash` (mit Gesamtgröße), `GET /trash/summary`, `POST /trash/{trash_id}/restore`, `POST /trash/{trash_id}/purge`, `POST /trash/purge` | `vp.trash.restore`, `vp.trash.purge` |
| **Einstellungen** | `GET /settings`, `GET /settings/{key}`, `PUT /settings/{key}`, `GET /settings/{key}/history`, `GET /settings/{key}/history/{revision}`, `POST /settings/{key}/history/{revision}/restore`, `POST /settings/sorter/test` (Live-Test), `GET /encode/preview` (Regelvorschau auf den Bestand); „Regeln auf Bestand anwenden“: `POST /videos/encode` | Event `vp.config.changed`, Command `vp.encode.select` |
| **Event-Log** | `GET /events`, `GET /events/{event_id}`; live über `/ws` | – |
| **Logs** | `GET /logs` (Filter: Service, Instanz, Level, Zeitraum, Text, Video; Keyset-Cursor); live über `/ws`, Kanal `logs` | – |
| **System** | `GET /health`, `GET /ws` | – |

## Commands und Ergebnisse

Ein Command-Endpunkt antwortet sofort mit `202` und `command_id`. Die UI erkennt das Ergebnis im Live-Stream am Event, dessen `causation_id` gleich `command_id` ist (siehe [`websocket.md`](websocket.md)).

| Endpunkt | Command | Erwartetes Folge-Event |
|---|---|---|
| `POST /services/{instance}/pause` / `resume` | `vp.service.pause` / `vp.service.resume` | nächster Heartbeat mit `paused` |
| `POST /videos/{video_id}/jobs/retry`, `POST /rejects/{reject_id}/retry` | `vp.job.retry` | Event der wiederholten Stufe |
| `POST /videos/{video_id}/jobs/cancel` | `vp.job.cancel` | `vp.encode.failed` bzw. Statuswechsel |
| `POST /videos/encode` | `vp.encode.select` (je Video) | `queue`: `vp.encode.scheduled` des Analyzers; `exclude`/`include`: Statuswechsel `EXCLUDED`/`NONE` (vom Catalog projiziert) |
| `POST /duplicates/{duplicate_id}/resolve` | `vp.duplicate.resolve` | `vp.encode.requested.*`, `vp.trash.added` o. ä. |
| `POST /rejects/{reject_id}/trash` | `vp.reject.trash` | `vp.trash.added` |
| `POST /unsorted/{video_id}/assign`, `POST /unsorted/suggestions/confirm` | `vp.sort.assign` | `vp.sort.completed` |
| `POST /artists/prerun` | `vp.artist.prerun` | `vp.artist.prerun_completed` |
| `POST /artists/import` | `vp.artist.import` | `vp.artist.added` je Künstler |
| `POST /trash/{trash_id}/restore` | `vp.trash.restore` | `vp.trash.restored` |
| `POST /trash/{trash_id}/purge`, `POST /trash/purge` | `vp.trash.purge` | `vp.trash.purged` |

## Encode-Regeln und Auswahl

`GET /encode/preview` und die Filter von `GET /videos` bzw. `POST /videos/encode` bilden die Regeln `analyzer.encode_policy` (Design-Doc 6.8) als SQL-Abfrage über die Videotabelle nach. Der Analyzer wertet dieselben Regeln einzeln je Datei aus (`vp_analyzer::encode_policy::evaluate`); die Semantik ist identisch:

| Regel | Auswertung |
|---|---|
| `mode: off` | trifft nichts (Vorschau: `count` 0, `filter` `null`) |
| `min_size_mb` | in MiB; Grenze inklusiv (`Größe >= min`); `0` = keine Bedingung; Größe der aktuellen Datei (Ergebnis, sonst Quelle) |
| `skip_codecs` | ohne Beachtung der Groß-/Kleinschreibung; ein unbekannter Codec wird nicht übersprungen; leere Liste = keine Bedingung |
| `min_bits_per_pixel` | Videobitrate / (Breite × Höhe × fps), Grenze inklusiv; unbekannte Werte (Bitrate oder fps fehlt, Breite/Höhe/fps 0) treffen nie, außer bei Grenze `0` |

Es zählen nur Bibliotheksvideos (`STORED`, `UNORGANIZED`) mit `encode_status` `NONE`. **Abweichung:** Der Analyzer misst Bits pro Pixel an der Probe der abgelegten Datei, der Catalog an den Quelldaten (`src_*`); der Videostream wird beim Ablegen verlustfrei umgepackt, der Unterschied ist höchstens der Container-Overhead der Gesamtbitrate (unter 1 %).

`POST /videos/encode` sendet je geeignetem Video ein `vp.encode.select` (höchstens 10 000 je Aufruf) und meldet übersprungene Videos mit Grund in `skipped`; mit `Idempotency-Key` liefert eine Wiederholung dieselbe Antwort ohne neue Commands. Scheitert NATS mitten im Aufruf (`503`), sind die ersten Commands schon gesendet; eine Wiederholung ist unkritisch (`exclude`/`include` sind idempotent, `queue` überspringt bereits eingereihte Videos).
