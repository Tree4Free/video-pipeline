# Kalibrierung: Testset-Generator und Precision/Recall-Auswertung

Werkzeug zur Kalibrierung der Duplikat-Schwellwerte (Design-Doc 5.5, 13, 15). Es erzeugt aus
Quellvideos Varianten (neu kodiert, skaliert, beschnitten, mit Logo, gekürzt, gespiegelt,
andere Framerate) und Negativpaare, hasht alles mit dem **echten** Hashing-Pfad
(`hash_service.hashing.compute_frame_hashes`) und wertet es mit dem **echten** Matcher-Kern
(`hash_service.matcher.Matcher.query`) über ein Raster von Schwellwerten aus. Ergebnis sind
`results.csv` und `report.md`. Grundlage für #29 (Kalibrierung mit dem Bestand).

## Voraussetzungen

- `ffmpeg` und `ffprobe` im `PATH`
- Aus dem Repo-Wurzelverzeichnis: `pip install -e 'python/hash-service[dev]' pdqhash`
  (oder vollständig `pip install -e 'python/hash-service[dev,hashing]'`; `vpdq` wird für dieses
  Werkzeug nicht benötigt, es braucht `pdqhash` und `faiss-cpu`)

## Schnelltest (CI-Smoke)

```bash
cd tools/calibration
python -m calibration run --smoke --out /tmp/calib
```

Erzeugt 3 synthetische Quellen (je 20 s, `lavfi`) und 3 „Hard Negatives“ (gleicher Generator,
andere Parameter), 7 Varianten je Quelle, wertet ein kleines Raster (8 Kombinationen) aus.
Laufzeit: ca. 20 s. Die synthetischen Videos sind kein Maßstab für die Werte, sie prüfen nur,
dass die Kette funktioniert.

## Ablauf mit dem echten Bestand (für #29)

1. 20–50 repräsentative Videos in ein Verzeichnis **kopieren oder verlinken** (nur lokal
   verwenden, nichts davon einchecken oder hochladen). Dateinamen (ohne Endung) müssen eindeutig sein.
2. Optional ein Verzeichnis mit Hard Negatives: ähnlich aussehende, aber verschiedene Videos
   (gleiche Serie/Szene, anderes Material). Sie kommen in den Index, ohne Varianten.
3. Ausführen:

   ```bash
   python -m calibration run --sources /pfad/quellen --negatives /pfad/negative \
       --out /pfad/ergebnis --grid grid.example.toml
   ```

Die Schritte gibt es auch einzeln: `synth` (synthetische Quellen), `generate` (Varianten +
`manifest.json`), `hash` (Hashes cachen), `evaluate` (Raster auswerten). `evaluate` mit einem
anderen `--grid` hasht nicht neu: der Cache (`<out>/hashes/`) ist über SHA-256 der Datei und
die `HashingConfig` (`--sample-interval`) geschlüsselt.

| Option | Bedeutung |
|---|---|
| `--sources`, `--negatives` | Verzeichnisse mit Quellvideos / Hard Negatives |
| `--out` | Arbeits- und Ausgabeverzeichnis |
| `--grid` | TOML mit Wertelisten, siehe `grid.example.toml` (Startwert wird immer ergänzt) |
| `--variants` | TOML mit `[[variant]]` (`name`, `ffmpeg_args`, `expected`) statt der Standardvarianten |
| `--sample-interval` | Abtastintervall des Hashings in Sekunden (Vorgabe 1.0) |
| `--hwaccel` | Dekodierung, Vorgabe `none` (reproduzierbar) |

## Ausgaben

- `manifest.json`: alle Dateien mit ID, Pfad, Quelle, Variante, SHA-256, Erwartung
- `hashes/*.json`: Frame-Hashes (Cache)
- `results.csv`: eine Zeile je Kombination (Parameter, TP/FP/FN, P/R/F1, typisierte P/R, Recall je Variante)
- `report.md`: Umgebung, P/R-Tabelle je Parameter (übrige Parameter auf Startwert), Top 10 nach F1,
  Erkennungsrate je Variante beim Startwert, falsch-positive Paare der besten Kombination

## Interpretation

- **Erkannt** = eine Variante wird ihrer Quelle zugeordnet (egal welcher Typ). **Typisiert** =
  zusätzlich stimmt der Typ (`perceptual` / `partial`).
- Falsch positiv = Variante wird einem anderen Video zugeordnet (andere Quelle, Hard Negative)
  oder einer Variante mit Erwartung `none` wird ihre Quelle zugeordnet.
- Für ein Duplikat-System sind falsch-positive Treffer schlimmer als verpasste: zuerst
  Precision nahe 1.0 sicherstellen, dann den Recall maximieren.
- `0/0` wird als `n/a` ausgewiesen, nicht als 0.
- **`hflip` wird als `none` erwartet**: vPDQ/PDQ ist nicht spiegelinvariant. Die Zeile steht im
  Bericht bewusst separat; eine Erkennung zählt als falsch positiv. Die Erwartung lässt sich
  über `--variants` ändern.
- Ob `crop80`/`logo` erkannt werden, ist Teil der Messung.

## Laufzeit

Hashing dominiert (ca. 1–2 s je 20-s-Video bei 1 s Abtastung, Software-Dekodierung); die Auswertung
selbst dauert bei kleinen Rastern Sekunden. Mit Cache kostet ein neues Raster kaum Zeit.

## Tests

```bash
cd tools/calibration && ruff check . && ruff format --check . && pytest -rs
```

Tests mit Marker `native` brauchen ffmpeg und `pdqhash`/`faiss` und werden sonst übersprungen.
