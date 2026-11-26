# vp-analyzer

Design-Doc Abschnitt 5 (Rust-Teil): rekursiver Inbox-Watcher, Ingest nach `work/<id>/`, `ffprobe`, SHA-256, Rejects, nach `vp.match.completed` Entscheidung *neu / Duplikat* inkl. Qualitätsvergleich (5.7) und Verschieben der Datei. Läuft in genau einer Instanz auf dem NAS.

## Ingest-Ablauf (`ingest`, #20)

Quellen: stabile Dateien aus dem Inbox-Watcher (Herkunft `manual`) und `vp.file.available` (z. B. Download-Service).
Je Datei, strikt nacheinander:

1. neue Video-ID (ULID) vergeben, Marker `work/<id>/ingest.json` anlegen,
2. atomares `rename` nach `work/<id>/original.<ext>` (Endung klein) – nie Kopieren+Löschen; liegt die Quelle auf einem anderen Dateisystem, ist das ein Fehler und der Heartbeat wird `degraded`,
3. Endungsprüfung: unbekannt → `rejected/<id>/`, `vp.video.rejected` (`UNSUPPORTED_EXTENSION`), **kein** `video.ingested`,
4. SHA-256 streamend → `vp.video.ingested`,
5. `ffprobe` → `vp.video.probed` und `vp.hash.requested`, oder Reject (`TOO_SHORT`, `NO_VIDEO_STREAM`, `PROBE_FAILED`) mit Verschieben nach `rejected/<id>/`. Ist `ffprobe` nicht startbar (Defer), bleibt die Datei in `work/`, der Heartbeat ist `degraded`, und die Probe wird nach 30 s, 2 min, dann alle 10 min wiederholt.

`correlation_id` ist die Video-ID, `causation_id` verkettet `file.available → ingested → probed → hash.requested` (bzw. `→ rejected`). Alle Pfade in Events sind logisch.

### Marker und Wiederanlauf

`ingest.json` hält Stufe (`created → moved → ingested → probed → done`, bzw. `rejecting → rejected`) und den **vorab gebauten Umschlag** des nächsten Events (`pending`). Reihenfolge: Umschlag speichern → senden → Stufe weiterschalten. Beim Start setzt `resume_all` alle unfertigen Ingests fort (vor Watcher und Consumer) und sendet `pending` mit **derselben Event-ID** erneut (JetStream-Dedupe, Catalog dedupliziert über die Event-ID). Ein erneutes `file.available` mit bekannter Event-ID legt kein zweites Video an. Dateien werden nie gelöscht; bei Rejects bleibt der Marker in `work/<id>/` liegen.

### Eine Instanz

Beim Start wird `work/.analyzer.lock` exklusiv per `flock` gesperrt; ist sie belegt, bricht der Analyzer mit Fehlermeldung ab. Nur lokales Dateisystem (NAS), nicht SMB/NFS.

### Konfiguration

`inbox.extensions` und `probe.min_duration_s` wirken sofort für neue Dateien; `inbox.stability_period_s`, `full_scan_interval_s` und `cleanup_empty_dirs_after_s` erst nach einem Neustart.
