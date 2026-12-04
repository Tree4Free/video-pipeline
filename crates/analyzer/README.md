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

### Inbox: NFD-Namen, Wiederholung, Diagnose (#362)

- macOS liefert Dateinamen über SMB zerlegt (NFD). Der Ingest normalisiert den logischen Pfad
  (`source_path`, `original_name`, `inbox_relpath`) nach NFC, merkt sich den Pfad auf der Platte
  aber in `source_fs_relpath` und benutzt ihn für das `rename`. Die Datei wird nicht umbenannt.
- Die Inbox-Schleife (`inbox::run_inbox_loop`) wiederholt fehlgeschlagene Übernahmen mit
  `DEFER_BACKOFF` (30 s, 120 s, 600 s, danach 600 s), statt die Datei bis zum Neustart liegen
  zu lassen. Wartende Dateien stehen im Heartbeat (`degraded`).
- Logs: Vollscan-Zusammenfassung (`inbox full scan`, `info` bei Änderungen, sonst `debug`),
  ignorierte Dateien mit Grund (`debug`), nicht lesbare Ordner (`warn`), Ausfall des Watchers
  (`error` und `degraded`).

### Große Inbox-Stapel (#412)

Der Ingest läuft bewusst seriell (SHA-256 und `rename` sind I/O-gebunden); gedrosselt wird über den
begrenzten Zulauf (Kanal mit Gegendruck auf den Watcher), höchstens einen Wiederholungsversuch je
Schleifendurchlauf und Backoff mit Jitter (±20 %).

- Je fehlgeschlagenem Versuch eine Zeile `inbox ingest failed, will retry` mit `kind` und `error`
  (Ursachenkette); höchstens 5 je 60-s-Fenster (plus die erste je neuer `kind`), danach nur Zähler.
- Pro Fenster eine Zusammenfassung `inbox ingest failures in the last window`
  (`failed`, `suppressed`, `top_kind`, `top_cause`, `example`) und, solange Arbeit ansteht,
  `inbox progress` (`done`, `rejected`, `deferred`, `pending_retry`, `failed_permanent`).
- NATS-Ausfall (`kind = nats`): Die Inbox pausiert (`inbox paused: NATS publish failing`), nimmt
  keine neuen Dateien und macht keine Versuche; nach Ablauf der Wartezeit genau ein Probeversuch.
- `degraded`: `inbox_retry` nennt die letzte Ursache; dauerhafte Fehler (ungültiger Name/Pfad,
  zu große Nachricht) werden nicht wiederholt und stehen unter `inbox_failed`.
- Meldet der Watcher eine Datei erneut, deren Marker noch in `Created` steht, wird dieser Marker
  wiederverwendet (kein zweiter Marker).

### Rechtefehler in der Inbox (#418)

`EPERM`/`EACCES` bei `rename`/`create_dir_all` (typisch: ein vom Mac per SMB angelegter Inbox-Unterordner, in dem
die Gruppe des Dienstes nichts verschieben darf; OpenZFS meldet das als `EPERM`) sind eine eigene Fehlerklasse
(`IngestError::Permission`, `kind = permission`) mit Diagnose in `ingest::perm`.

- Je Operation/Ordner/Errno genau eine Zeile `inbox ingest blocked by file permissions` (Erinnerung frühestens nach 1 h) mit
  `op`, `from`, `to`, `errno`, `file_*`, `parent`, `parent_uid/gid/mode/acl`, `target_parent_mode`, `process_uid/gid/groups`, `hint`,
  `retry_in_s`; keine `will retry`-Zeilen.
- `degraded`-Grund `inbox_permission` (Anzahl Dateien/Ordner, Beispiel mit Besitzer, Modus und Hinweis); `inbox_retry`
  zählt nur die übrigen Einträge. Nach Erfolg verschwindet der Grund (`inbox permission problem resolved`).
- Wiederholung mit `permission_backoff` (Produktion 60 s, 300 s, 600 s, ±20 % Jitter) **ohne Versuchsgrenze**: gedeckelt wird das
  Intervall, nicht die Zahl, damit eine Rechtekorrektur ohne Neustart greift. Geht eine Datei durch, werden die übrigen Dateien
  desselben Ordners vorgezogen.
- Abhilfe: `deploy/truenas/README.md`, Abschnitt „Inbox-Rechte (SMB)“.

### Eine Instanz

Beim Start wird `work/.analyzer.lock` exklusiv per `flock` gesperrt; ist sie belegt, bricht der Analyzer mit Fehlermeldung ab. Nur lokales Dateisystem (NAS), nicht SMB/NFS.

### Konfiguration

`inbox.extensions` und `probe.min_duration_s` wirken sofort für neue Dateien; `inbox.stability_period_s`, `full_scan_interval_s` und `cleanup_empty_dirs_after_s` erst nach einem Neustart.
