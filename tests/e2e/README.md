# Ende-zu-Ende-Tests

Starten den Dev-Stack (`deploy/dev/compose.yml`, Profil `pipeline`), legen ein erzeugtes Testvideo in die Inbox und prüfen Ergebnis und Event-Zeitleiste über die Catalog-API (Design-Doc 15).

Szenarien: `test_stored.py` – eindeutiges Video → `STORED` (Datei in `library/`, Inbox leer, Zeitleiste vollständig). Weitere Pfade der Zustandsmaschine und der CI-Job: Issue #173.

## Voraussetzungen

- Docker mit Compose-Plugin und laufendem Daemon (BuildKit)
- `ffmpeg` und `ffprobe` auf dem Host (erzeugen die Testvideos)
- Python ≥ 3.12: `pip install -r tests/e2e/requirements.txt`

Fehlt Docker oder ffmpeg, werden die Stack-Tests übersprungen. Mit `VP_REQUIRE_DOCKER=1` schlagen sie stattdessen fehl (für CI).

## Ausführen

```bash
pytest tests/e2e
```

Die Fixture `stack` baut die Images (`up -d --build --wait`), nutzt einen temporären Datenordner und freie Ports und baut den Stack am Ende mit `down -v` ab. Der erste Lauf baut alle Images (Rust, SVT-AV1, Hash-Service) und dauert entsprechend lange (BuildKit-Cache beschleunigt Folgeläufe); das Szenario selbst soll unter 5 Minuten laufen.

Gegen einen bereits laufenden Stack:

```bash
docker compose -f deploy/dev/compose.yml --profile pipeline up -d --build --wait
VP_E2E_URL=http://127.0.0.1:8080/api/v1 VP_E2E_DATA_DIR=deploy/dev/data pytest tests/e2e
```

Der Stack muss frisch sein (der Test legt den Künstler „Künstler A“ an). `VP_E2E_DATA_DIR` ist der Ordner, der im Stack als `/data` eingebunden ist; er muss für den Host-Benutzer beschreibbar sein (`VP_UID`/`VP_GID` in `deploy/dev/.env`).

## Ohne Docker prüfbar

- `test_config_seed.py`: die Seed-Dateien in `deploy/dev/config/` entsprechen `schemas/config/*.schema.json`
- `test_media.py`: Testvideo-Erzeugung (braucht nur ffmpeg)

## Fehlersuche und Aufräumen

- Bei Fehlern liegen die Logs aller Services in `tests/e2e/.logs/compose.log` (nicht eingecheckt).
- Bleibt nach einem Abbruch ein Stack übrig: `docker compose -p vp-e2e down -v`.
- Die Pipeline löscht keine Dateien; der temporäre Datenordner liegt unter dem pytest-Temp-Verzeichnis und wird von pytest aufgeräumt.

## Bausteine für weitere Szenarien

Fixtures `stack`, `api`, `data_dir`; Helfer `media.make_video(path, seconds=, size=, seed=)`, `inbox.drop(src, data_dir, name)`, `Api.wait_for_status(name, {"STORED"}, timeout)`, `Api.timeline(video_id)`.

Das Profil `test-fast` (libsvtav1, Preset 12) kommt aus `deploy/dev/config/encoder.json`; Analyzer-Werte (kurze Stabilitätszeit, Mindestdauer 2 s) aus `analyzer.json`.
