# Messprotokoll: Matcher-Index (Skalierung)

Referenz: Issue #28, Design-Doc 5.4 (RAM-Budget 1,5 GB) und 15. Werkzeug:
[`tools/bench-index/`](../../tools/bench-index/README.md).

**Status:** Lauf auf einem Entwicklerrechner (Cloud-Container) vorhanden; Lauf auf dem N95 steht aus
(Mensch, Issue #29).

## Umgebung

| | |
|---|---|
| CPU | Intel Xeon @ 2,1 GHz, 4 Threads |
| RAM | 15,7 GiB (kein Docker-Limit, siehe „Nicht verifiziert“) |
| OS / Python | Linux 6.18, Python 3.13 |
| numpy / faiss | 2.5.3 / 1.16.0 |
| Aufruf | `python -m bench_index --out out/` (Größen 5/10/20 Mio., 200 Abfragen, Seed 1) |
| Indexparameter | `multihash`: `Matcher()`-Standard (16 × 16 Bit); `hash`: `IndexBinaryHash(256, 20)` |

Synthetische Daten: Videos Ø 540 Hashes (log-normal), Szenen mit 2–12 gekippten Bits zwischen
Folgeframes. 10.000 Videos entsprechen laut Design-Doc rund 5,4 Mio. Frames, die Reserve von 20.000
Videos rund 10,8 Mio.

## Ergebnisse

RSS in MB. „Geladen“ ist ein frischer Prozess nach dem Laden des Snapshots; Abfragezeiten in ms
(p50 / p95 / max) je Video über 200 Abfragen (100 gestörte Kopien, 100 neue Videos).

| Frames | Typ | Aufbau [s] | RSS Aufbau (Spitze) | Snapshot | Laden [s] | RSS geladen | Kandidatenstufe | Volle Abfrage | Treffer / Fehltreffer |
|---|---|---|---|---|---|---|---|---|---|
| 5 Mio. | multihash | 15,6 | 1395 (1457) | 421 | 1,9 | 1230 (Spitze 1985) | 9,3 / 15,5 / 30,0 | 10,4 / 60,5 / 85,0 | 100 % / 0 % |
| 5 Mio. | hash | 2,8 | 454 (454) | 229 | 0,6 | 371 | 0,2 / 0,4 / 7,3 | – | 100 % / 0 % |
| 10 Mio. | multihash | 31,6 | 2696 (2824) | 856 | 4,7 | 2408 (Spitze 3948) | 19,8 / 26,0 / 70,8 | 18,3 / 23,5 / 98,9 | 100 % / 0 % |
| 10 Mio. | hash | 5,3 | 790 (790) | 439 | 0,8 | 582 | 0,3 / 0,3 / 8,2 | – | 100 % / 0 % |
| 20 Mio. | multihash | 72,7 | 5346 (5620) | 1745 | 10,9 | 4801 (Spitze 7985) | 37,2 / 60,9 / 202,3 | 35,0 / 46,0 / 164,0 | 100 % / 0 % |
| 20 Mio. | hash | 11,3 | 1510 (1510) | 858 | 0,9 | 1002 | 0,3 / 0,4 / 9,5 | – | 100 % / 0 % |

Snapshot in MB (Datei bzw. Verzeichnis). „Volle Abfrage“ = echte `Matcher.query` inklusive exaktem
Vergleich; nur für `multihash` gemessen.

## Bewertung gegen das Budget von 1,5 GB

- **`multihash` mit den Standardparametern (16 × 16 Bit) überschreitet das Budget deutlich:** schon
  bei 5 Mio. Frames (≈ 10.000 Videos) liegt der RSS bei ≈ 1,2–1,4 GB, bei 10 Mio. (Reserve) bei
  ≈ 2,4 GB. Das ist ein Vielfaches der Rohdaten (160 MB bzw. 320 MB) und widerspricht der Annahme
  „unter 1 GB bei 10.000 Videos“ in Design-Doc 5.4. Beim Laden entsteht eine Spitze von ≈ 2 GB
  (5 Mio.), also über dem Docker-Limit.
- **`hash` (`IndexBinaryHash`, 20 Bit) bleibt im Budget:** 371 MB bei 5 Mio., 582 MB bei 10 Mio.,
  1,0 GB bei 20 Mio. Frames; Aufbau und Abfrage sind um ein Vielfaches schneller. Die Trefferquote
  gestörter Kopien liegt bei diesen synthetischen Daten ebenfalls bei 100 %.
- Vorbehalte: Die Daten sind synthetisch (Fehlalarme und Treffer auf echtem Material kann erst die
  Kalibrierung #27 beurteilen). Beim `hash`-Typ wurde nur die Kandidatenstufe gemessen, nicht der
  exakte Vergleich. `multihash` wurde nicht mit kleineren `nhash`/`bits_per_hash` gemessen.
- **Empfehlung für #29:** `IndexBinaryHash` als Standard erwägen oder `multihash` mit weniger
  Teil-Hashes messen; Entscheidung mit den N95-Werten treffen.

## Offene Punkte

- [ ] **Lauf auf dem N95** (Mensch, #29): `python -m bench_index` wie in der README, dazu mit
  `docker run --memory=1536m` (Befehl in `tools/bench-index/README.md`).
- [ ] Der Lauf unter Docker mit Speicherlimit wurde hier nicht ausgeführt (kein Docker im
  Container); das Limit-Verhalten (`OOM`-Eintrag) ist nur per Test mit simuliertem Kindprozess
  abgedeckt.
- [x] `Matcher.add_arrays` als Bulk-Pfad ohne `FrameHash`-Objekte (#187). Messungen ab dieser
  Version laufen ohne Objekt-Erzeugung; vorhandene Werte stammen noch aus `Matcher.add`.
