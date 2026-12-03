# Chaos-Tests

Robustheitstests (Issue #50, Design-Doc 13 und 15): Ein Service wird in einer bestimmten Phase hart beendet, NATS neu gestartet, das Netz zum Encoder getrennt oder `/data` für den Encoder gesperrt. Danach muss die Pipeline ohne Eingriff fertig werden. Die Tests nutzen den E2E-Stack (`tests/e2e/conftest.py`) und laufen **nur** mit dem Marker `chaos`:

```bash
pytest tests/e2e -m chaos -rs --durations=20
```

Ein normales `pytest tests/e2e` überspringt sie. In CI: `.github/workflows/chaos.yml` (Push auf `main`, Tags `v*`, manuell – nicht bei Pull Requests).

## Szenario-Matrix

Je Szenario werden drei Videos (60 s, 640×360) abgelegt: zwei eindeutige und eine neu kodierte Variante eines vorher gespeicherten Videos (Duplikatpfad). Ab Design v0.7 wird zuerst abgelegt, das Encoding folgt danach und ist optional: `Titel 0` ist **MPEG-4**, damit die Encode-Regel des Dev-Seeds greift (`tests/e2e/README.md`, „Encode-Regeln im Dev-Seed“); alle anderen Videos sind H.264 und werden nicht kodiert. Sobald das erste Video die Phase erreicht, wird gestört; `kill` startet den Service nach 3 s wieder. Alle Videos müssen danach in einem Endzustand sein (`STORED`, `UNORGANIZED`, `DUPLICATE`, `REJECTED`), `Titel 0` zusätzlich mit `encode_status` `DONE` (Timeout 10 min).

Die Phase liegt auf einer von drei Achsen. „Verpasst“ (→ `skip`) heißt jeweils: das Video ist schon hinter der Zielphase.

| Achse | Phasen | Verpasst, wenn … |
|---|---|---|
| `status` | `DISCOVERED` … `SORT_QUEUED` (`phases.ORDER`) | Status dahinter oder Endzustand |
| `encode` | `encode_status` `QUEUED`, `ENCODING` (`phases.ENCODE_ORDER`); vor dem Einsetzen in die Bibliothek (`STORED`) wird weiter gewartet | `encode_status` dahinter oder `DONE`/`SKIPPED`/`FAILED`/`EXCLUDED`; Video `DUPLICATE`/`REJECTED` |
| `event` | Fenster nach `verify.completed`, bevor `library.reencoded` da ist (Sorter setzt ein, Design-Doc 7.6) | `library.reencoded` steht schon in der Zeitleiste |

`HASH_QUEUED` wird im Betrieb nie erreicht (Design-Doc 10, „`HASH_QUEUED` im Betrieb“); die Hash-Szenarien nehmen darum `PROBED` mit hinzu, sonst würden sie immer übersprungen.

Die Tabelle wird von `test_matrix.py` gegen `matrix.py` geprüft (`render_table()`).

<!-- matrix:start -->
| ID | Störung | Ziel | Phase | Dauer |
|---|---|---|---|---|
| `kill-analyzer-ingest` | kill | `analyzer` | status: DISCOVERED / INGESTED | – |
| `kill-analyzer-probed` | kill | `analyzer` | status: PROBED | – |
| `kill-hash-worker` | kill | `hash-worker` | status: PROBED / HASH_QUEUED | – |
| `kill-matcher` | kill | `matcher` | status: HASHED | – |
| `kill-sorter-store` | kill | `sorter` | status: SORT_QUEUED | – |
| `kill-sorter-apply` | kill | `sorter` | event: nach `verify.completed` | – |
| `kill-encoder-queued` | kill | `encoder` | encode: QUEUED | – |
| `kill-encoder-encoding` | kill | `encoder` | encode: ENCODING | – |
| `kill-catalog` | kill | `catalog` | encode: ENCODING | – |
| `restart-nats-encoding` | restart | `nats` | encode: ENCODING | – |
| `restart-nats-hash-queued` | restart | `nats` | status: PROBED / HASH_QUEUED | – |
| `disconnect-encoder` | disconnect | `encoder` | encode: ENCODING | 30 s |
| `block-staging` | block_data | `staging` | encode: ENCODING | 30 s |
<!-- matrix:end -->

## Invarianten (`invariants.py`)

- genau ein Video-Eintrag je Eingabe, genau ein Endzustand
- jede Datei am erwarteten Ort (`stored_path`, `duplicates/<id>`, `rejected/<id>`); keine Mediendateien als Reste in `inbox/`, `work/<id>`, `staging/<id>` (Marker `*.json` wie `ingest.json`, `sort.json` bleiben laut Design-Doc 6.8/7.2/7.6 bestehen)
- Bibliotheksdateien von `STORED`/`UNORGANIZED` lassen sich fehlerfrei dekodieren (`media.decodes`)
- keine zwei Dateien in `library/` mit gleicher SHA-256
- keine doppelten Event-IDs, höchstens ein `sort.completed`; `encode.completed` höchstens einmal je `encode.scheduled` bzw. Retry (`encode.failed`/`verify.failed` mit `will_retry`); `encode.requested` erreicht den Catalog nicht
- höchstens ein `library.reencoded` `applied` je `encode.scheduled`
- kein Datenverlust beim Einsetzen (Design-Doc 7.6, Absturz zwischen den beiden `rename`): letzter `applied`-Pfad ist `stored_path` und existiert; die ersetzte Bibliotheksdatei liegt im Papierkorb (`trash.added` `original`); ein verworfenes Ergebnis als `reject`
- `Titel 0` hat `encode_status` `DONE` (nichts hängt in `QUEUED`/`ENCODING`, kein `FAILED`)
- höchstens ein offener Duplikat-Fall je Paar

Bei einem Verstoß nennt die Meldung die Szenario-ID und die Zeitleisten; Service-Logs landen wie bei den E2E-Tests in `tests/e2e/.logs/`.

## Verhalten und Grenzen

- **Phase verpasst:** Sieht der Test das Video schon hinter der Zielphase, wird das Szenario mit `skip` („phase missed“) übersprungen und nicht als bestanden gewertet (`-rs` zeigt die Liste). Sehr kurze Phasen (`QUEUED` bei `parallel_jobs: 1`, das Fenster nach `verify.completed`) können zwischen zwei Abfragen (0,2 s) verschwinden. Ist ein Szenario beim Nachholen praktisch nie zu treffen, bleibt es mit dieser Begründung stehen: Skip ist nicht bestanden.
- **`kill-sorter-apply`** trifft das Fenster zwischen den beiden `rename` beim Einsetzen nur zufällig. Deterministisch deckt das der Unit-Test `crates/sorter/src/library/tests.rs::reencode_resumes_after_crash_between_the_two_renames` ab; das Chaos-Szenario prüft das Ergebnis im echten Stack (ein Dev-Fehlerhaken im Sorter wäre Produktivcode und ist nicht Teil von #355).
- **`block-staging` statt `block-work`:** Ab v0.7 liest der Encoder aus `library/` und schreibt nach `staging/<id>/`; `work/` enthält für ihn nur noch den Marker (fehlt er, macht der Encoder weiter).
- **CI:** Der Workflow `chaos.yml` ist derzeit pausiert (#96).
- **Gesunder Stack nach jedem Szenario:** `compose up -d --wait`; schlägt das fehl, wird der Stack neu gestartet (`down`, `up`).
- **`block_data` ist eine Näherung:** `chmod 000` auf `work/` am Host. Die Container laufen als `VP_UID` (nicht root) und bekommen `EACCES` wie bei einer verschwundenen Freigabe. Als root auf dem Host wirkt das nicht, das Szenario wird dann übersprungen.
- **Nicht simuliert:** echte SMB-Trennung und Ruhezustand des Macs – manuelle Abnahme in M7.
- `kill` nutzt `compose kill -s SIGKILL`; `restart: unless-stopped` kann den Container vor dem expliziten `start` schon wiederbelebt haben (`start` ist dann wirkungslos).
- Die Tests löschen keine Medien; nur der temporäre Datenordner des Stacks wird verändert.
- Fehler, die ein Szenario findet, werden als Bug-Issue angelegt und das Szenario mit `pytest.mark.xfail(strict=True, reason="#<nr>")` markiert (Liste im PR).

## Ohne Docker prüfbar

`test_invariants.py`, `test_control.py` (Fake-`compose`/`docker`), `test_matrix.py`, `test_phases.py`.
