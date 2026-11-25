# vp-hash-service

Design-Doc 5.3/5.4. Ein Image, zwei Rollen:

- `worker`: zustandslos, holt Jobs aus `vp.hash.requested`, dekodiert (QSV / VideoToolbox / Software), berechnet PDQ-Frame-Hashes mit Ausdünnung und meldet `vp.video.hashed`.
- `matcher`: genau eine Instanz, hält den FAISS-Binärindex, sucht Kandidaten, berechnet vPDQ-Match-Werte, meldet `vp.match.completed`.

```bash
cd python/hash-service && pip install -e '.[dev]' && pytest
```

## Hashing (`hash_service.hashing`)

`compute_frame_hashes(path, config, hwaccel)` dekodiert per `ffmpeg` (QSV, VideoToolbox oder Software, `auto` wählt nach Plattform), wählt Frames exakt wie `vpdq` aus, hasht sie mit `pdqhash` und wendet Qualitätsfilter und Ausdünnung an. Scheitert die Hardware-Dekodierung, fällt es mit Warnung auf Software zurück. Der Datentyp `FrameHash` liegt in `hash_service.types`.

Abweichung zu `vpdq.computeHash` messen (benötigt das Extra `hashing`):

```bash
python -m hash_service.reference VIDEO [VIDEO ...] --hwaccel qsv
```

Tests mit echtem FFmpeg tragen den Marker `native` und werden ohne `ffmpeg` bzw. ohne `pip install -e '.[hashing]'` übersprungen (`vpdq` braucht zum Bauen die libav-Header, siehe CI-Job `python-native`).

## Runtime (`hash_service.runtime`, Issue #23)

NATS-Grundlagen, die Hash-Worker und Matcher gemeinsam nutzen und die sich wie das Rust-Gegenstück (`vp-common`) verhalten: `connect` (Env `VP_NATS_URL`, `VP_NATS_USER`, `VP_NATS_PASSWORD`, `VP_NATS_CA_FILE`), `build_envelope`/`Publisher` (generierte Modelle, `Nats-Msg-Id` = Event-ID), `decode`, `ensure_streams` (nur anlegen, nie ändern), `ConsumerSpec`/`ensure_consumer`/`run_consumer` (Ack/Nak/`in_progress`, Doppel-Schutz über `ProcessedStore`), `StorageRoot` (logische ↔ physische Pfade), `ConfigWatch` (KV `vp-config` → `hash-service`). Heartbeat, Pause/Resume, Shutdown und CLI folgen in #86.

Die Integrationstests (Marker `nats`) starten einen echten `nats-server` (`NATS_SERVER_BIN` oder `PATH`; ohne Binary übersprungen, mit `VP_REQUIRE_NATS_SERVER=1` Fehler).
