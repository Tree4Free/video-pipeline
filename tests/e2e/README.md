# Ende-zu-Ende-Tests

Starten den Dev-Stack (`deploy/dev/compose.yml`, Profil `pipeline`), legen ein erzeugtes Testvideo in die Inbox und prüfen Ergebnis und Event-Zeitleiste über die Catalog-API (Design-Doc 15).

## Szenarien

Die Fixture `batch` (`scenarios.py`) legt alle unabhängigen Eingaben gleichzeitig in die Inbox; sobald die Originale `STORED` sind, folgen Neukodierung und Ausschnitt. Seit v0.7 wird ein Video zuerst abgelegt (`STORED`) und danach optional kodiert; Szenarien zum Kodieren prüfen darum `encode_status` (`NONE`, `QUEUED`, `ENCODING`, `DONE`, `SKIPPED`, `FAILED`, `EXCLUDED`). Jedes Szenario hat eigene Seeds und Künstler (Präfix `E2E <Szenario>`); die Tests warten nur auf ihren Endzustand.

| Datei | Pfad der Zustandsmaschine |
|---|---|
| `test_stored.py` | eindeutiges Video → `STORED` |
| `test_naming.py` | drei Namensschemata (`Künstler - Titel`, `Künstler Titel`, nur Titel → `UNORGANIZED`) |
| `test_unorganized.py` | `UNORGANIZED` → zugeordnet → `STORED` |
| `test_duplicate.py` | `DUPLICATE` → übernehmen (`REPLACED`, alte Datei im Papierkorb) / verwerfen (`DISCARDED`) / kein Duplikat |
| `test_partial.py` | Ausschnitt → `partial` → verwerfen |
| `test_rejects.py` | `UNSUPPORTED_EXTENSION`, `PROBE_FAILED` (+ Reject in den Papierkorb), `TOO_SHORT` |
| `test_reject_retry.py` | `TOO_SHORT` → Einstellung `probe.min_duration_s` senken → Retry → `STORED`; Einstellung wird danach wiederhergestellt |
| `test_sort_reject.py` | `sorter.unorganized_fallback: false` → unbekannter Künstler → `REJECTED` / `SORT_NO_RULE`, Datei in `rejected/<id>/`, Original bleibt in `work/`; Einstellung wird danach wiederhergestellt |
| `test_stage_rejects.py` | `HASH_FAILED` (siehe „Fehlerhaken“) |
| `test_encode.py` | Encode-Regel greift (erst `STORED`, dann Ersetzen der Bibliotheksdatei, Original im Papierkorb); Regel greift nicht (`NONE`); manuell kodieren (`POST /videos/encode`, `reencode_not_confirmed`); `NOT_SMALLER` → `SKIPPED` und erneut einreihen; `exclude`/`include`; bestätigtes Neu-Kodieren (`confirm_reencode`) → `DONE → QUEUED`; Retry eines `FAILED`-Encodes mit anderem Profil (`POST /videos/{id}/jobs/retry`) → `FAILED → QUEUED`; Encode- und Verify-Fehler → `encode_status` `FAILED`, Video bleibt `STORED` |
| `test_remux.py` | MKV (H.264/AAC) → verlustfreier Remux nach `.mp4` beim Ablegen, Original im Papierkorb |
| `test_trash.py` | endgültiges Löschen (#363): einzelner Eintrag (Datei weg, Eintrag aus `GET /trash` verschwunden, `trash.purged` in der Zeitleiste) und „Alle“ (`POST /trash/purge`, `trash/` leer bis auf `.index`) |
| `test_coverage.py` | läuft zuletzt; leitet aus den Zeitleisten die Übergänge des Video-Status (`TRANSITIONS`) und des Encode-Status (`ENCODE_TRANSITIONS`) ab und vergleicht sie mit Design-Doc 10 |

### Fehlerhaken (nur Dev-Stack, Issue #181)

| Stufe | Auslöser | Absicherung |
|---|---|---|
| Hash (`HASH_FAILED`) | Dateiname enthält `__vpfault-hash__` | Hash-Worker wertet den Marker nur mit `VP_DEV_FAULTS=1` aus (`hash_service/devfaults.py`) |
| Encode (`encode.failed`, `encode_status` `FAILED`) | MPEG-4-Video mit genau 322 px Breite (`ENCODE_FAIL`; `ENCODE_RETRY` nutzt denselben Haken) | kein Code-Haken: Profilregel im Analyzer-Seed wählt das Profil `test-broken` (ungültiges `preset`) im Encoder-Seed |
| Verify (`verify.failed`, `encode_status` `FAILED`) | MPEG-4-Video, Dateiname enthält `__vpfault-verify__` | Der Encoder kürzt sein Ergebnis vor der Prüfung auf die Hälfte; nur mit Cargo-Feature `dev-faults` **und** `VP_DEV_FAULTS=1` (`crates/encoder/src/devfaults.rs`) |

`VP_DEV_FAULTS` und das Build-Arg `CARGO_FEATURES: dev-faults` setzt nur `deploy/dev/compose.yml`; TrueNAS-/macOS-/Linux-Deployments und Release-Images kennen sie nicht (Guard-Tests in `test_config_seed.py`). Ohne Feature enthält das Encoder-Binary den Haken nicht.

Seit v0.7 führen Encode- und Verify-Fehler **nicht** mehr zu `REJECTED`: Die Bibliotheksdatei bleibt gültig, nur `encode_status` wird `FAILED` (Design-Doc 10). Die beiden Fehlerhaken brauchen darum ein Video, das die Encode-Regeln des Seeds überhaupt kodieren wollen (MPEG-4, siehe unten); H.264-Videos würden nie kodiert.

### Encode-Regeln im Dev-Seed

`deploy/dev/config/analyzer.json` setzt `encode_policy` auf `mode: rules`, `min_size_mb: 0`, `min_bits_per_pixel: 0` und `skip_codecs: ["av1", "h264"]`. Damit entscheidet allein der Codec: Die normalen H.264-Testvideos werden nicht automatisch kodiert (wenig Encoder-Last, keine Rennen mit den Duplikat- und Nachsortier-Szenarien), MPEG-4-Videos (`make_video(..., vcodec="mpeg4")`) schon. Mit den Standardwerten (`min_size_mb: 1024`) würde nie ein Testvideo automatisch kodiert. Das Profil `test-bloat` (`crf: 1`) liefert ein Ergebnis, das größer ist als die Quelle: Es löst `NOT_SMALLER` (`encode_status` `SKIPPED`) aus und wird nur manuell per `profile` angefordert.

### KNOWN_GAPS

Übergänge, die der Dev-Stack nicht auslösen kann, stehen mit Begründung in `KNOWN_GAPS` (`test_coverage.py`): derzeit leer.

### Laufzeit und CI

Ziel: Testlauf unter 15 Minuten (ohne Image-Build). `.github/workflows/e2e.yml` läuft bei Push auf `main`, bei Tags `v*` und manuell (`workflow_dispatch`), bewusst **nicht** bei Pull Requests. Bei Fehlern werden `tests/e2e/.logs/` als Artefakt hochgeladen. Die Laufzeit des gesamten Stack-Laufs ist noch nicht gemessen (kein Docker-Daemon in der Entwicklungsumgebung).

Robustheitstests (Störungen wie `kill -9`, NATS-Neustart, Netztrennung) liegen in `chaos/` und laufen nur mit `-m chaos`: [chaos/README.md](chaos/README.md).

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
- `test_media.py`: Testvideo-Erzeugung und Varianten (braucht nur ffmpeg)
- `test_coverage.py::test_derive_path_without_stack` und `test_derive_encode_path_*`: Ableitung der Statuspfade (Video- und Encode-Status)

## Fehlersuche und Aufräumen

- Bei Fehlern liegen die Logs aller Services in `tests/e2e/.logs/compose.log` (nicht eingecheckt).
- Bleibt nach einem Abbruch ein Stack übrig: `docker compose -p vp-e2e down -v`.
- Die Pipeline löscht keine Dateien; der temporäre Datenordner liegt unter dem pytest-Temp-Verzeichnis und wird von pytest aufgeräumt.

## Bausteine für weitere Szenarien

Fixtures `stack`, `api`, `data_dir`, `batch`, `restore_settings`; Helfer `media.make_video(path, seconds=, size=, seed=, vcodec=)`, `media.video_codec(path)`, `inbox.drop(src, data_dir, name)`, `Api.wait_for_status(name, {"STORED"}, timeout)`, `Api.wait_for_encode_status(video_id, {"DONE"}, timeout)`, `Api.select_encode(ids, "queue")`, `Api.retry_job(video_id, profile=)`, `Api.trash_for(video_id, kind)`, `Api.timeline(video_id)`, `Api.wait_for(...)`, `duplicates_for`/`resolve_duplicate`, `rejects_for`/`retry_reject`/`trash_reject`, `assign_unsorted`, `trash`, `get_setting`/`put_setting`; Medien `reencode`, `trim`, `corrupt`, `with_extension`.

Die Profile `test-fast` (libsvtav1, Preset 12) und `test-bloat` kommen aus `deploy/dev/config/encoder.json`; Analyzer-Werte (kurze Stabilitätszeit, Mindestdauer 2 s) aus `analyzer.json`.
