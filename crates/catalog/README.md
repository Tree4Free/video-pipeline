# vp-catalog

Design-Doc Abschnitt 8: einziger Schreiber von `catalog.db` (SQLite, WAL), speichert alle Events, projiziert sie auf die Fachtabellen (Zustandsmaschine Abschnitt 10), stellt REST + WebSocket für die Web-UI bereit und liefert die gebaute UI aus (`axum`).

## Datenzugriffsschicht (`src/db/`)

- `db::open(path, readers)` öffnet `catalog.db` (WAL, `synchronous=NORMAL`, `foreign_keys=ON`, `busy_timeout` 5 s), führt die Migrationen aus und liefert
  - einen `Writer`: dedizierter Thread mit der einzigen Schreibverbindung; Aufträge kommen über einen Channel (`call`, `transaction`, `call_blocking`),
  - einen `Readers`-Pool mit schreibgeschützten Verbindungen (`read`, `read_blocking`).
- Migrationen: `src/db/migrations/NNNN_*.sql`, Version in `PRAGMA user_version`, jede Migration in einer eigenen Transaktion, idempotent. Migration 1 ist wörtlich das Schema aus Design-Doc 8.2; ein Test vergleicht beide.
- Repository-Funktionen je Tabelle (`events`, `videos`, `frames`, `duplicates`, `rejects`, `artists`, `sort_info`, `trash`) nehmen `&Connection` und laufen so im Writer, in einem Leser, in einer Transaktion oder im Test gegen eine In-Memory-DB.
- Paging/Filter: `videos::list` und `events::list` (Basis für Suche und Event-Log der UI), außerdem für Duplikate, Rejects, `sort_info` und Papierkorb. Zeitspalten sind RFC-3339-Text in UTC mit Millisekunden (`db::now_rfc3339`), damit Textvergleiche chronologisch sind.

### Messung: 1 Mio. `vpdq_frames`-Zeilen

Test `db::frames::tests::one_million_frames` (läuft in CI mit): 1.000 Videos × 1.000 Frames, Datei-DB mit WAL, eine Transaktion je Video.

```bash
cargo test -p vp-catalog --release --lib -- --nocapture one_million_frames
```

| Build | Einfügen | Zeilen/s | Dateigröße | voller Scan (`frames::for_each`) |
|---|---|---|---|---|
| Release | 1,2 s | ≈ 820.000 | 59,1 MiB (≈ 62 B/Zeile) | 0,25 s |
| Debug | 3,0 s | ≈ 340.000 | 59,1 MiB | 0,65 s |

Gemessen in einem Cloud-Container mit 4 vCPUs (nicht auf dem N95). Hochgerechnet: 9 Mio. Zeilen ≈ 530 MiB, 18 Mio. ≈ 1,1 GiB.

## HTTP-API und Web-UI (`src/api/`, `src/server/`)

Start: `vp-catalog` (Konfiguration über Flags oder Umgebungsvariablen).

| Variable | Default | Bedeutung |
|---|---|---|
| `VP_CATALOG_BIND` | `127.0.0.1:8080` | Listen-Adresse. Bewusst nur Loopback als sicherer Standard; im Container gibt das Compose (#16) Port und LAN-Adresse des NAS gezielt frei. |
| `VP_CATALOG_DB` | `/data/catalog/catalog.db` | SQLite-Datei |
| `VP_CATALOG_WEB_DIR` | `web/dist` | gebaute Web-UI (`index.html` + Assets) |
| `VP_CATALOG_USER` | `admin` | Benutzername des einzigen Benutzers |
| `VP_CATALOG_PASSWORD_HASH` | – (**Pflicht**) | argon2-PHC-String; ohne gültigen Wert startet der Server nicht |
| `VP_CATALOG_SESSION_TTL_HOURS` | `12` | gleitende Sitzungsdauer |
| `VP_CATALOG_SECURE_COOKIE` | aus | `Secure`-Attribut am Cookie (nur hinter HTTPS; sonst LAN/HTTP) |

Passwort-Hash erzeugen: `printf '%s\n' 'mein Passwort' | vp-catalog hash-password`.

- Alle Pfade liegen unter `/api/v1` ([`docs/api/openapi.yaml`](../../docs/api/openapi.yaml)); nur `POST /auth/login` und `GET /health` sind öffentlich, alles andere (auch unbekannte Pfade) liefert ohne Sitzung `401`. Fehler sind `application/problem+json`.
- Sitzungen leben **im Speicher** (nur der SHA-256 des Tokens wird gehalten) und sind nach einem Neustart weg – bei einem einzigen Benutzer bewusst so. Cookie `vp_session`: `HttpOnly; SameSite=Strict; Path=/`.
- Login-Rate-Limit: 5 Fehlversuche je Client-IP in 60 s, danach `429` mit `Retry-After`.
- Die UI wird ohne Anmeldung ausgeliefert (die Login-Seite ist Teil der SPA); unbekannte Nicht-`/api`-Pfade liefern `index.html` (SPA-Fallback). Fehlt `web/dist`, antwortet der Server für die UI mit `503`, die API läuft trotzdem.
- Neue Bereiche: `fn routes() -> Router<AppState>` im eigenen Modul und in `api::router` einhängen. Contract-Tests nutzen `tests/support` (`OpenApi::validate_response`).

## Logs (`src/logs/`, `src/db/logs.rs`, `src/api/logs.rs`)

Der Catalog abonniert `vp.log.batch.>` (Core-NATS, #368) und speichert die weitergeleiteten Anwendungs-Logs aller Services in der Tabelle `logs` (Migration 7, keine Projektion).

- **Ingest** (`logs::run`): Batches, deren Subject-Suffix nicht zu `batch.service` passt, werden verworfen; `dropped > 0` erzeugt einen synthetischen WARN-Eintrag. Geschrieben wird gebündelt (500 ms oder 2.000 Einträge, eine Transaktion über den Writer, Sammelpuffer höchstens 20.000). Danach geht jeder neue Eintrag (`StoredLog`, inkl. INTEGER-`video_id`) auf den `LogBus` (`AppState.logs`) für den Live-Kanal (#376).
- **Keine Rückkopplung:** Die eigenen Logs des Catalog laufen über denselben Weg zurück. Der Pfad je Batch loggt deshalb nichts unterhalb von `warn`, Warnungen sind je Art auf eine pro Minute gedrosselt (Test `storing_batches_emits_no_log_records_itself`).
- **Aufbewahrung** (`logs::spawn_retention`): nach `CatalogConfig.logs` (`retention_days`, `max_rows`; Änderungen wirken ohne Neustart), beim Start nach 30 s, dann alle 10 min und nach einem Schub von mehr als `max_rows / 10` Einträgen; gelöscht wird in Blöcken zu 5.000 Zeilen, jeder eine eigene kurze Transaktion.
- **REST** `GET /api/v1/logs`: Filter und Keyset-Cursor (`ORDER BY ts DESC, id DESC`, kein `total`), siehe OpenAPI. `LogFilter::matches` bildet dieselbe Semantik im Speicher ab (für #376).

## NATS-Abfragen

Der Catalog beantwortet drei Core-NATS-Requests (Request/Reply ohne Umschlag, Schemas in `schemas/queries/`) über Queue-Group `catalog`, jeweils auf einer eigenen Leseverbindung (der Writer wird nicht blockiert):

| Subject | Zweck |
|---|---|
| `vp.catalog.hashes.export` | Frame-Hashes aller aktiven Videos, seitenweise |
| `vp.catalog.video.get` | Videozeile zu einer Video-ULID |
| `vp.catalog.artists.list` | Künstlerliste mit Aliassen |

- **Paging** (`hashes.export`): Keyset über `(video_id, frame_number)`; `next_cursor` ist opak, `null` = letzte Seite. Eine Seite enthält höchstens `max_frames` Frames (Default 20000, max. 40000). Ein Video kann über Seiten geteilt sein (`complete: false`). `exceptions` und `total_videos` kommen nur auf der ersten Seite. Ohne `include_inactive` fehlen Videos mit Status `REPLACED`, `DISCARDED` und `REJECTED`. Jede Antwort bleibt unter `MAX_REPLY_BYTES` (3,5 MB); sonst wird die Seite halbiert.
- **Konsistenz:** jede Seite ist eine eigene Lesetransaktion; Änderungen nach dem Export meldet `vp.video.hashed`.
- **Fehler:** Header `Nats-Service-Error` (Text) und `Nats-Service-Error-Code` (`400` ungültige Anfrage/Cursor, `404` unbekanntes Video, `500` intern), Body leer.
- Fachlogik als reine Funktionen auf `&Connection` in `vp_catalog::queries` (`hashes_export`, `video_get`, `artists_list`, `dispatch`).
