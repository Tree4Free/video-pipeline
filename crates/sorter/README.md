# vp-sorter

Design-Doc Abschnitt 7: leitet Künstler/Titel aus dem Dateinamen ab, legt in `library/<gruppe>/<Künstler>/<Titel>.mp4` ab, pflegt die Künstlerliste, verwaltet `_Unsortiert` und den Papierkorb.

## Bibliothek `naming`

`vp_sorter::naming` ist reine Logik ohne I/O (Design-Doc 7.1, 7.2 Schritte 1–5) und wird auch vom Catalog für den Live-Test der Namensregeln genutzt:

- `analyze(NameInput, &SorterConfig, &ArtistIndex) -> Outcome` – Normalisieren, Trennzeichen-Regel, Künstlerlisten-Regel, optional Elternordner-Hinweis
- `Outcome::Sorted { group, artist, title, rule, new_artist }` bzw. `Outcome::Unorganized { name }`
- `Outcome::target_path(&SorterConfig)` – logischer Zielpfad (`library/<gruppe>/<Künstler>/<Titel>.mp4`), alle Bestandteile bereinigt und auf `MAX_COMPONENT_BYTES` gekürzt
- `letter_group`, `sanitize_component`, `sanitize_file_name` als Bausteine

Kollisionen (Schritt 6) und das Verschieben (Schritt 7) übernimmt der Service, nicht diese Bibliothek.
