# Chaos-Tests

Robustheitstests (Issue #50, Design-Doc 13 und 15): Ein Service wird in einer bestimmten Phase hart beendet, NATS neu gestartet, das Netz zum Encoder getrennt oder `/data` für den Encoder gesperrt. Danach muss die Pipeline ohne Eingriff fertig werden. Die Tests nutzen den E2E-Stack (`tests/e2e/conftest.py`) und laufen **nur** mit dem Marker `chaos`:

```bash
pytest tests/e2e -m chaos -rs --durations=20
```

Ein normales `pytest tests/e2e` überspringt sie. In CI: `.github/workflows/chaos.yml` (Push auf `main`, Tags `v*`, manuell – nicht bei Pull Requests).

## Szenario-Matrix

Je Szenario werden drei Videos (60 s, 640×360) abgelegt: zwei eindeutige und eine neu kodierte Variante eines vorher gespeicherten Videos (Duplikatpfad). Sobald das erste Video die Phase erreicht, wird gestört; `kill` startet den Service nach 3 s wieder. Alle Videos müssen danach in einem Endzustand sein (`STORED`, `UNORGANIZED`, `DUPLICATE`, `REJECTED`, Timeout 5 min).

Die Tabelle wird von `test_matrix.py` gegen `matrix.py` geprüft (`render_table()`).

<!-- matrix:start -->
| ID | Störung | Ziel | Phase (Status) | Dauer |
|---|---|---|---|---|
| `kill-analyzer-ingest` | kill | `analyzer` | DISCOVERED / INGESTED | – |
| `kill-analyzer-probed` | kill | `analyzer` | PROBED | – |
| `kill-hash-worker` | kill | `hash-worker` | HASH_QUEUED | – |
| `kill-matcher` | kill | `matcher` | HASHED | – |
| `kill-encoder-encoding` | kill | `encoder` | ENCODING | – |
| `kill-encoder-verified` | kill | `encoder` | VERIFIED | – |
| `kill-sorter` | kill | `sorter` | VERIFIED | – |
| `kill-catalog` | kill | `catalog` | ENCODING | – |
| `restart-nats-encoding` | restart | `nats` | ENCODING | – |
| `restart-nats-hash-queued` | restart | `nats` | HASH_QUEUED | – |
| `disconnect-encoder` | disconnect | `encoder` | ENCODING | 30 s |
| `block-work` | block_data | `work` | ENCODING | 30 s |
<!-- matrix:end -->

## Invarianten (`invariants.py`)

- genau ein Video-Eintrag je Eingabe, genau ein Endzustand
- jede Datei am erwarteten Ort (`stored_path`, `duplicates/<id>`, `rejected/<id>`); keine Reste in `inbox/`, `work/<id>`, `staging/<id>`
- keine zwei Dateien in `library/` mit gleicher SHA-256
- keine doppelten Event-IDs, höchstens ein `sort.completed`, `encode.completed` höchstens einmal je `encode.requested`
- höchstens ein offener Duplikat-Fall je Paar

Bei einem Verstoß nennt die Meldung die Szenario-ID und die Zeitleisten; Service-Logs landen wie bei den E2E-Tests in `tests/e2e/.logs/`.

## Verhalten und Grenzen

- **Phase verpasst:** Sieht der Test das Video schon hinter der Zielphase, wird das Szenario mit `skip` („phase missed“) übersprungen und nicht als bestanden gewertet (`-rs` zeigt die Liste). Sehr kurze Phasen (`VERIFIED`) können zwischen zwei Abfragen (0,2 s) verschwinden.
- **Gesunder Stack nach jedem Szenario:** `compose up -d --wait`; schlägt das fehl, wird der Stack neu gestartet (`down`, `up`).
- **`block_data` ist eine Näherung:** `chmod 000` auf `work/` am Host. Die Container laufen als `VP_UID` (nicht root) und bekommen `EACCES` wie bei einer verschwundenen Freigabe. Als root auf dem Host wirkt das nicht, das Szenario wird dann übersprungen.
- **Nicht simuliert:** echte SMB-Trennung und Ruhezustand des Macs – manuelle Abnahme in M7.
- `kill` nutzt `compose kill -s SIGKILL`; `restart: unless-stopped` kann den Container vor dem expliziten `start` schon wiederbelebt haben (`start` ist dann wirkungslos).
- Die Tests löschen keine Medien; nur der temporäre Datenordner des Stacks wird verändert.
- Fehler, die ein Szenario findet, werden als Bug-Issue angelegt und das Szenario mit `pytest.mark.xfail(strict=True, reason="#<nr>")` markiert (Liste im PR).

## Ohne Docker prüfbar

`test_invariants.py`, `test_control.py` (Fake-`compose`/`docker`), `test_matrix.py`.
