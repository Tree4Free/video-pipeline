# Messprotokoll: Hashing (Quick Sync gegen `vpdq.computeHash`)

Referenz: Issue #26 (Messung, Nutzer) und #208 (Werkzeug), Design-Doc 5.3, 11.1 und 13. Werkzeug:
`python -m hash_service.measure` ([`measure.py`](../../python/hash-service/src/hash_service/measure.py)).

**Status:** Messung steht aus (#26, Nutzer auf dem NAS). Alle Felder „(vom Nutzer nach der Messung)“
sind **nicht gemessen**; im Repository liegen keine Messwerte.

## Zweck

Zwei Fragen für Design-Doc 5.3:

1. **Funktioniert Quick Sync im Hash-Worker-Container** (HEVC- und AV1-Dekodierung per `vainfo`), und wie viel
   schneller ist es als Software-Dekodierung?
2. **Wie weit weichen die Hashes des QSV-Pfads von `vpdq.computeHash` ab?** Alle Videos müssen mit
   demselben Verfahren gehasht werden; die Abweichung muss klar unter der Hamming-Toleranz des Matchers
   liegen (Startwert 31, Design-Doc 5.5).

## Ablauf auf TrueNAS (Nutzerschritte)

Alle Befehle auf dem NAS, im Verzeichnis mit `deploy/truenas/compose.yml` und der `.env`:

1. **`vainfo` prüfen:**

   ```bash
   docker compose -f deploy/truenas/compose.yml exec hash-worker vainfo
   ```

   Erwartet: Treiberzeile (`Driver version: Intel iHD …`) und Profile mit `VAEntrypointVLD`, mindestens
   `VAProfileHEVCMain` (HEVC) und `VAProfileAV1Profile0` (AV1). Fehlt etwas, den Befehl samt Ausgabe unten
   eintragen und nicht weiter messen.

2. **Testset bereitstellen:** 10 oder mehr Videos, gemischt nach Codec (H.264, HEVC, AV1, VP9), Auflösung und
   Länge, in einem Ordner unter `/data` (im Container nur lesbar gemountet), z. B. einem Unterordner der
   Inbox oder einem eigenen Ordner `/data/measure-hashing/`. Kurze Videos (1–5 Minuten) genügen.

3. **Messlauf** (Dauer: grob die Summe der Videolaufzeiten ÷ Echtzeitfaktor, bei 10 Videos meist Minuten):

   ```bash
   docker compose -f deploy/truenas/compose.yml exec hash-worker \
     python -m hash_service.measure /data/measure-hashing \
     --methods qsv,none --runs 1 --warmup \
     --out /tmp/report.md --json /tmp/report.json
   ```

   Der Hash-Worker läuft dabei weiter; Ergebnisse sind sauberer, wenn die Inbox währenddessen leer ist.
   `qsv` ohne Gerät erscheint als „fehlgeschlagen“ und wird **nicht** durch Software ersetzt.

4. **Ergebnis holen** (Container-ID mit `docker compose … ps -q hash-worker`):

   ```bash
   docker compose -f deploy/truenas/compose.yml cp hash-worker:/tmp/report.md ./report.md
   docker compose -f deploy/truenas/compose.yml cp hash-worker:/tmp/report.json ./report.json
   ```

5. **Eintragen:** `report.md` unten unter „Rohergebnisse“ einfügen, `report.json` an Issue #26 anhängen,
   Umgebung und Entscheidung ausfüllen, danach Design-Doc 5.3 nachtragen (siehe „Entscheidung“).

Optionen: `--interval` (Abtastintervall, Standard 1,0 s), `--tolerance` (Standard 31), `--runs N` (Mittel
über N Läufe), `--warmup` (ein verworfener Lauf je Verfahren, z. B. gegen Cache-Effekte).
Das Werkzeug beendet sich auch bei gefundenen Abweichungen mit Exit-Code 0.

## Lesehilfe zum Bericht

- **≈ fps** ist aus Dauer × Bildrate (ffprobe) geschätzt, nicht gezählt; verglichen werden Verfahren
  untereinander. **× Echtzeit** = Videodauer ÷ Wandzeit.
- **Wandzeit** enthält den Prozessstart von `ffmpeg` und das Hashing (`pdqhash`), nicht nur die
  Dekodierung. Die Zeile `vpdq` ist die Referenz (Software, ein Lauf je Video).
- **Einstufung:** „bitgleich“ (alle Hashes identisch), „unter Toleranz“ (max. Distanz ≤ Toleranz),
  „über Toleranz“, „Frame-Menge abweichend“ (andere Frame-Nummern als die Referenz).

## Umgebung

| | |
|---|---|
| Datum | (vom Nutzer nach der Messung) |
| NAS / CPU | (vom Nutzer nach der Messung) |
| TrueNAS-Version / Kernel | (vom Nutzer nach der Messung) |
| VA-API-Treiber (`vainfo`) | (vom Nutzer nach der Messung) |
| ffmpeg im Image | (vom Nutzer nach der Messung) |
| Git-Stand / Image-Version | (vom Nutzer nach der Messung) |

`vainfo`-Ausgabe: (vom Nutzer nach der Messung)

## Testset

| Datei (anonymisiert) | Codec | Auflösung | Dauer | Größe |
|---|---|---|---|---|
| (vom Nutzer nach der Messung) | | | | |

## Rohergebnisse

(Bericht von `hash_service.measure` hier einfügen; die JSON-Datei an Issue #26 anhängen.)

## Auswertung

- Durchsatz `qsv` gegenüber `none` (× Echtzeit): (vom Nutzer nach der Messung)
- Abweichung `qsv` und `none` zu `vpdq`: (vom Nutzer nach der Messung)
- Auffälligkeiten (Codecs mit Fehlern, `qsv` fehlgeschlagen): (vom Nutzer nach der Messung)

## Entscheidung

| Punkt | Wert | Begründung |
|---|---|---|
| Verfahren für alle Videos (Design-Doc 5.3) | (vom Nutzer nach der Messung) | |
| Hardware-Dekodierung im Betrieb (`qsv` oder `none`) | (vom Nutzer nach der Messung) | |
| Mac-Worker: gleiches Verfahren? | (vom Nutzer nach der Messung) | |

Nach der Entscheidung: Design-Doc 5.3 („Ob die Ergebnisse bitgleich zu `vpdq.computeHash` sind …“) mit
dem Ergebnis nachtragen und Issue #26 schließen.
