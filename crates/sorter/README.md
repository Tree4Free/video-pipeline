# vp-sorter

Design-Doc Abschnitt 7: leitet Künstler/Titel aus dem Dateinamen ab, legt in `library/<gruppe>/<Künstler>/<Titel>.mp4` ab, pflegt die Künstlerliste, verwaltet `_Unsortiert` und den Papierkorb.

## Bibliothek `naming`

`vp_sorter::naming` ist reine Logik ohne I/O (Design-Doc 7.1, 7.2 Schritte 1–5) und wird auch vom Catalog für den Live-Test der Namensregeln genutzt:

- `analyze(NameInput, &SorterConfig, &ArtistIndex) -> Outcome` – Normalisieren, Trennzeichen-Regel, Künstlerlisten-Regel, optional Elternordner-Hinweis
- `Outcome::Sorted { group, artist, title, rule, new_artist }` bzw. `Outcome::Unorganized { name }`
- `Outcome::target_path(&SorterConfig)` – logischer Zielpfad (`library/<gruppe>/<Künstler>/<Titel>.mp4`), alle Bestandteile bereinigt und auf `MAX_COMPONENT_BYTES` gekürzt
- `letter_group`, `sanitize_component`, `sanitize_file_name` als Bausteine

Kollisionen (Schritt 6) und das Verschieben (Schritt 7) übernimmt der Service, nicht diese Bibliothek.

## Vorlauf `prerun` (Design-Doc 7.2, 15)

- `vp.artist.prerun` → `vp.artist.prerun_completed`: rekursiver Namensscan der Inbox (Pfad aus dem Command, Standard `inbox`; nur Namen, nichts wird verschoben, Endungen wie `inbox.extensions`, versteckte Dateien ignoriert). Ergebnis: Kandidaten (Trennzeichen-Regel) mit Anzahl, `known` und Beispielen sowie `unorganized_forecast`, die Zahl der Dateien, die nach Import aller Kandidaten in `_Unsortiert` landen. `causation_id` = Command-ID; die Event-ID ist daraus abgeleitet, eine erneute Zustellung erzeugt daher kein zweites Event. Höchstens `MAX_CANDIDATES` (20 000) Kandidaten, die häufigsten bleiben.
- `vp.artist.import` → je neuem Künstler `vp.artist.added` mit `source: import` (Event-ID je Eintrag aus der Command-ID abgeleitet). Bekannte Künstler werden übersprungen. Aliasse zu Bestandskünstlern veröffentlicht der Catalog selbst als `vp.artist.alias_added` (der Sorter ist dafür kein Producer).
- Bibliothek: `vp_sorter::prerun::{scan, analyze_prerun, PrerunReport}`; die Prognose nutzt `naming::analyze` und stimmt deshalb mit der echten Sortierung überein.
- CLI ohne NATS: `vp-sorter prerun (--dir <DIR> | --names <DATEI>) [--artists <txt|json>] [--config <sorter.json>] [--json]`.

## Remux nach MP4 (Design-Doc 7.5)

`vp_sorter::remux` packt Videos aus `work/<id>/` vor der Ablage verlustfrei nach MP4 um, wenn die Quell-Probe es erlaubt, und legt sonst das Original im Originalcontainer ab (Warnung `REMUX_SKIPPED`/`REMUX_FAILED`, nie ein Reject):

- `decide(&ProbeInfo, ext, remux_to_mp4) -> RemuxDecision` – reine Entscheidung nach Tabelle 7.5 (`NotNeeded`, `Disabled`, `Remux(RemuxSpec)`, `Keep { reason }`); fehlende optionale Probe-Felder gelten als unbekannt.
- `RemuxTools` – `ffmpeg`/`ffprobe` hinter einem Trait (`FfmpegTools` startet Prozesse, Tests nutzen eine Attrappe). `ToolError::Unavailable` (Werkzeug nicht startbar) führt zur Neuzustellung, `ToolError::Failed` zu `REMUX_FAILED`.
- `remux_and_check` – Remux nach `staging/<id>/remux.mp4.part`, Strukturprüfung (`check_structure`), Paket-Durchlauf, SHA-256.
- Binärpfade: `--ffmpeg`/`VP_FFMPEG` und `--ffprobe`/`VP_FFPROBE` (Standard: `PATH`). Das Image ist `runtime-ffmpeg`.
- Der Sort-Marker (`remux`, `Stage::Remuxed`) macht jeden Schritt wiederholbar; ein Integrationstest mit echtem `ffmpeg` liegt in `tests/remux_ffmpeg.rs` (ohne `ffmpeg` übersprungen, mit `VP_REQUIRE_FFMPEG` Pflicht).
