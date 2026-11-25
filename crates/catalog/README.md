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
