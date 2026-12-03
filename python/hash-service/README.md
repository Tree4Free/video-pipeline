# vp-hash-service

Design-Doc 5.3/5.4. Ein Image, zwei Rollen:

- `worker`: zustandslos, holt Jobs aus `vp.hash.requested`, dekodiert (QSV / VideoToolbox / Software), berechnet PDQ-Frame-Hashes mit Ausdünnung und meldet `vp.video.hashed`.
- `matcher`: genau eine Instanz, hält den FAISS-Binärindex, sucht Kandidaten, berechnet vPDQ-Match-Werte, meldet `vp.match.completed`.

```bash
cd python/hash-service && pip install -e '.[dev]' && pytest
```

Die Mac-App (`macos-app/`, #281) bündelt den Worker mit eingebettetem Python, aber ohne `vpdq` und `faiss-cpu` (nur `pdqhash`; Referenzwerkzeug und Matcher laufen nicht auf dem Mac).

## Hashing (`hash_service.hashing`)

`compute_frame_hashes(path, config, hwaccel)` dekodiert per `ffmpeg` (QSV, VideoToolbox oder Software, `auto` wählt nach Plattform), wählt Frames exakt wie `vpdq` aus, hasht sie mit `pdqhash` und wendet Qualitätsfilter und Ausdünnung an. Scheitert die Hardware-Dekodierung, fällt es mit Warnung auf Software zurück. Der Datentyp `FrameHash` liegt in `hash_service.types`.

Abweichung zu `vpdq.computeHash` messen (benötigt das Extra `hashing`):

```bash
python -m hash_service.reference VIDEO [VIDEO ...] --hwaccel qsv
```

Messbericht über einen Ordner (Abweichung und Durchsatz je Verfahren, Markdown und JSON; für den Quick-Sync-Test #26, Anleitung in [`docs/measurements/hashing.md`](../../docs/measurements/hashing.md)):

```bash
python -m hash_service.measure VIDEOS_DIR --methods qsv,none --out report.md --json report.json
```

Tests mit echtem FFmpeg tragen den Marker `native` und werden ohne `ffmpeg` bzw. ohne `pip install -e '.[hashing]'` übersprungen (`vpdq` braucht zum Bauen die libav-Header, siehe CI-Job `python-native`).

## Worker (`hash_service.worker`, Issue #25)

`python -m hash_service worker` (Env `VP_NATS_URL`, `VP_STORAGE_ROOT`) zieht je Instanz einen Job aus `vp.hash.requested` (Work-Queue `VP_HASH`, gemeinsamer Consumer `hash-worker-hash-requested`; skaliert wird über mehrere Instanzen), hasht im Thread (Event-Loop bleibt frei für `in_progress` und Heartbeat) und sendet `vp.video.hashed`. Passt die Frame-Liste nicht in eine Nachricht (`min(4 MiB, max_payload)`, 10 % Reserve), wird sie gleichmäßig in Teile mit `chunk {index, count}` aufgeteilt. `hash_method` nennt das tatsächlich genutzte Dekodierverfahren (z. B. `pdqhash-ffmpeg/0.2.9+none` nach Fallback). Datei fehlt → `vp.video.rejected` (`HASH_FAILED`) und `term`; Dekodierfehler → Retry, beim letzten Versuch `HASH_FAILED`. Nach teilweiser Zustellung werden alle Teile erneut gesendet; die Zusammenführung je `(video_id, chunk.index)` macht der Matcher (#136).

## Runtime (`hash_service.runtime`, Issue #23)

NATS-Grundlagen, die Hash-Worker und Matcher gemeinsam nutzen und die sich wie das Rust-Gegenstück (`vp-common`) verhalten: `connect` (Env `VP_NATS_URL`, `VP_NATS_USER`, `VP_NATS_PASSWORD`, `VP_NATS_CA_FILE`), `build_envelope`/`Publisher` (generierte Modelle, `Nats-Msg-Id` = Event-ID), `decode`, `ensure_streams` (nur anlegen, nie ändern), `ConsumerSpec`/`ensure_consumer`/`run_consumer` (Ack/Nak/`in_progress`, Doppel-Schutz über `ProcessedStore`), `StorageRoot` (logische ↔ physische Pfade), `ConfigWatch` (KV `vp-config` → `hash-service`). Heartbeat, Pause/Resume, Shutdown und CLI folgen in #86.

`VP_EXIT_WITH_PARENT=1` (auch `true`/`yes`/`on`; Standard aus, ungültige Werte brechen den Start ab) aktiviert die Überwachung des Elternprozesses (Mac-App, #277): Die Eltern-PID wird jede Sekunde geprüft, und sobald sie sich ändert (Elternprozess beendet, Prozess wurde an `init`/`launchd` übergeben), startet derselbe geordnete Shutdown wie bei SIGTERM (Log `parent process exited, shutting down`). Der Elternprozess muss den Dienst direkt oder per `exec` starten, nicht über eine weiterlaufende Shell; Start mit PPID 1 beendet sofort. Rust-Gegenstück: `vp_common::parent`.

**Log-Weiterleitung (`hash_service.runtime.logs`, #369):** Ein `logging.Handler` am Root-Logger maskiert jeden Eintrag (Feldnamen mit `password`/`token`/…, URL-Zugangsdaten, `Bearer`; Regeln wie `crates/common/src/telemetry/redact.rs`, gemeinsamer Testvektor `crates/common/tests/data/redact_cases.json`) und legt ihn in einen Ringpuffer (10 000 Einträge, bei Überlauf fällt der älteste weg und wird als `dropped` gezählt). `ServiceRuntime` sendet den Puffer höchstens einmal pro Sekunde als `log.batch` (höchstens 500 Einträge bzw. 256 KiB je Batch) auf `vp.log.batch.<service>`, solange NATS verbunden ist, mit eigenem Publisher ohne Status-Pipe. Ein Sendefehler verwirft den Batch und erzeugt je Ausfall genau eine Warnung; Logs von `nats*` und `hash_service.runtime.logs` werden nie weitergeleitet. Beim Beenden folgt ein begrenzter letzter Flush. `VP_LOG_FORWARD_LEVEL` (`off|error|warn|info|debug|trace`, Standard `info`) steuert das Mindestlevel unabhängig von `VP_LOG_LEVEL` (stderr); `off` schaltet die Weiterleitung ab. Logging blockiert nie.

Die Integrationstests (Marker `nats`) starten einen echten `nats-server` (`NATS_SERVER_BIN` oder `PATH`; ohne Binary übersprungen, mit `VP_REQUIRE_NATS_SERVER=1` Fehler).

## Matcher: Snapshot und Neuaufbau

- Snapshot (Verzeichnis `matcher/` mit `meta.json` und `.npy`-Dateien, Format v2, + `idmap.json`) liegt in `VP_STATE_DIR` (Standard `/state`), wird alle `VP_MATCHER_SNAPSHOT_INTERVAL_S` Sekunden (Standard 300, nur bei Änderung) und beim Shutdown geschrieben (atomar über temporäres Verzeichnis und Rename). Beim Laden wird `codes.npy` blockweise gelesen und in den Index eingefügt, damit keine zweite vollständige Kopie im RAM entsteht. Ein v1-Snapshot (`matcher.snapshot`) gilt als veraltet und führt zum Neuaufbau.
- Indextyp: `VP_MATCHER_INDEX` (Standard `multihash:16x16`, Alternative `hash:20`, siehe `hash_service.index`). Weicht der Snapshot vom konfigurierten Typ ab, wird neu aufgebaut. Ungültige Werte brechen den Start ab.
- Beim Start wird der Snapshot geladen und **immer** mit dem Catalog abgeglichen (`vp.catalog.hashes.export`, seitenweise). Fehlender oder defekter Snapshot = vollständiger Neuaufbau. Bis dahin meldet der Heartbeat `degraded`, und `vp.video.hashed` wird nicht verarbeitet.

**Build-Commit (#367):** `hash_service.build_info.commit()` liefert den Commit für das Heartbeat-Feld `commit`: zuerst die Datei `hash_service/BUILD_COMMIT` (schreibt das Dockerfile aus dem Build-Arg `VP_GIT_COMMIT` bzw. `macos-app/scripts/build-python.sh`; per `.gitignore` ausgeschlossen, per `artifacts` im Wheel), sonst `git` im Paketverzeichnis (Entwicklung), sonst `unknown`.

**Heartbeat-Status:** Priorität `stopping` > `starting` > `paused` > `degraded` > `running`, identisch zu Rust (`crates/common/README.md`). Ausgefallene Hintergrund-Tasks setzen sofort `degraded`.
