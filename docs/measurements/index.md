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

## Lauf mit Snapshot v2 und austauschbarem Index (#189)

Umgebung wie oben (Cloud-Container, **nicht** der N95), 5 Mio. Frames, 100 Abfragen, Seed 1. Der
Benchmark nutzt jetzt für alle Typen den echten `Matcher` mit `IndexSpec` (`--types multihash,hash,
multihash:8x16,multihash:8x24`) und damit das echte Snapshot-Laden (Format v2: Verzeichnis mit `.npy`-
Dateien, `codes.npy` blockweise zu je 1 Mio. Frames in den Index eingefügt). Die Typen `hash` und
`multihash:*` laufen durch dieselbe Abfrage; „Volle Abfrage“ ist daher auch für `hash` gemessen.
RSS in MB.

| Typ | Aufbau [s] | RSS Aufbau (Spitze) | Snapshot | Laden [s] | RSS geladen (Spitze) | Spitze / geladen | Kandidatenstufe p50/p95/max [ms] | Volle Abfrage p50/p95/max [ms] | Treffer / Fehltreffer |
|---|---|---|---|---|---|---|---|---|---|
| multihash:16x16 (Standard) | 8,3 | 1457 (1523) | 206 | 7,3 | 1476 (1521) | 1,03 | 17,0 / 20,7 / 27,4 | 17,8 / 22,2 / 24,2 | 100 % / 0 % |
| hash:20 | 2,6 | 671 (716) | 206 | 2,3 | 693 (738) | 1,06 | 0,3 / 0,4 / 7,0 | 1,0 / 2,2 / 4,3 | 100 % / 0 % |
| multihash:8x16 | 4,5 | 877 (975) | 206 | 3,5 | 896 (941) | 1,05 | 6,8 / 8,4 / 16,2 | 7,5 / 10,2 / 12,7 | 100 % / 0 % |
| multihash:8x24 | 19,4 | 2470 (2474) | 206 | 19,2 | 2495 (2540) | 1,02 | 0,6 / 0,7 / 7,1 | 1,0 / 2,5 / 4,0 | 100 % / 0 % |

- **Spitze beim Laden:** höchstens 6 % über dem RSS danach (vorher ≈ 60 % bei `multihash` 16 × 16:
  1230 → 1985 MB laut Tabelle oben). Das Kriterium aus #189 (≤ 10 %) ist im Cloud-Container erfüllt.
  Eine erste Variante mit `mmap` lag bei 14 %, weil gemappte Seiten in `ru_maxrss` zählen; darum wird
  blockweise gelesen.
- **RSS insgesamt:** bei `hash:20` hier 693 MB statt 371 MB in der Messung oben; der Unterschied
  dürfte von der eigenen Code-Ablage (`uint8[n, 32]`, 160 MB) und dem ID-Array kommen, das
  `HashIndex` jetzt wie im Betrieb führt (vorher nur Index und `int32`-Labels); die Ursache ist nicht einzeln gemessen. Alle
  Werte dieses Abschnitts sind unter denselben Bedingungen mit dem echten Matcher gemessen; die Werte
  oben bleiben Vergleichsgrößen für die Kandidatenstufe allein.
- **Snapshot-Größe:** 206 MB für alle Typen (Codes, IDs, Qualitäten); vorher 421 MB (`multihash`),
  weil der FAISS-Index mit gespeichert wurde.
- Der Index (Typ und Parameter) ist nicht mehr fest. **Welcher Typ Standard wird, entscheidet #29**
  mit den N95-Werten und der Kalibrierung (#27); dieser Lauf ändert die Vorgabe nicht
  (`multihash:16x16`) und zeigt nur, wie die Alternativen im Cloud-Container abschneiden. Auf echtem
  Material kann die Trefferquote anders ausfallen als bei den synthetischen Daten.
- Nicht gemessen: 10 und 20 Mio. Frames, Lauf unter Docker-Limit (`--memory=1536m`), N95.

## Skalierte Stichprobe (#75)

Umgebung wie oben (Cloud-Container mit 4 Threads, **nicht** der N95), 5 Mio. Frames, 100 Abfragen mit
je **3600 Frames**, Seed 1. Befehl: `python -m bench_index --sizes 5e6 --queries 100 --types
multihash,hash --query-frames 3600` (Basislinie zusätzlich mit `--fixed-sample`). Die Hälfte der
Abfragen enthält einen gestörten Ausschnitt eines Bestandsvideos (höchstens 360 Frames = 10 %, an
zufälliger Position), die andere Hälfte besteht aus neuen Frames. Stichprobe neu: `max(64, min(⌈n/4⌉,
1024))` = 900 Frames bei 3600; Basislinie: fest 64.

| Typ | Stichprobe | Kandidatenstufe p50/p95/max [ms] | Volle Abfrage p50/p95/max [ms] | Ausschnitt gefunden / Fehltreffer |
|---|---|---|---|---|
| multihash:16x16 | skaliert | 136,1 / 174,5 / 194,1 | 156,9 / 233,5 / 299,5 | 100 % / 0 % |
| multihash:16x16 | fest 64 (Basislinie) | 18,8 / 23,5 / 34,4 | (siehe Hinweis) | 0 % / 0 % |
| hash:20 | skaliert | 3,2 / 4,9 / 14,7 | 7,8 / 12,9 / 22,1 | 100 % / 0 % |
| hash:20 | fest 64 (Basislinie) | 0,4 / 0,5 / 7,4 | (siehe Hinweis) | 0 % / 0 % |

- **Budget** (volle Abfrage p95 ≤ 1 s bei 5 Mio. Frames, sequenzieller Matcher): im Cloud-Container
  erfüllt, `multihash` 233,5 ms, `hash` 12,9 ms. `SAMPLE_MAX` bleibt bei 1024. Bei der Standard-Abfrage
  (Ø 540 Frames) ändert sich nichts, weil die Stichprobe dort ≤ 135 Frames hat.
- **Wirkung:** Mit fester Stichprobe wird ein Ausschnitt von höchstens 10 % in 3600 Frames in dieser
  Messung nie als Kandidat gefunden (0 %), mit skalierter immer (100 %). Die Kandidatenstufe kostet
  bei `multihash` etwa das 7-Fache (136 statt 19 ms p50), bei `hash` bleibt sie im einstelligen
  Millisekundenbereich.
- **Hinweis zur Basislinie:** `--fixed-sample` ändert nur die Kandidatenstufe des Benchmarks. Die
  Spalte „Volle Abfrage“ nutzt weiterhin den echten (skalierenden) Matcher und ist daher für die
  Basislinie nicht aussagekräftig und hier weggelassen.
- **Fehltreffer:** 0 % bei 50 rein neuen 3600-Frame-Abfragen auf synthetischen, zufälligen Hashes.
  Das sagt nichts über echtes Material; die Fehlalarm-Bewertung gehört zu #29.
- **Grenzen der Messung:** nur dieser Cloud-Container, nicht der N95; synthetische Daten; ein Lauf
  je Zeile (keine Streuung über mehrere Läufe); 10 und 20 Mio. Frames und Abfragen mit mehr als
  3600 Frames nicht gemessen. Es werden **keine** N95-Werte behauptet.

## Offene Punkte

- [ ] **Lauf auf dem N95** (Mensch, #29): `python -m bench_index` wie in der README, dazu mit
  `docker run --memory=1536m` (Befehl in `tools/bench-index/README.md`).
- [ ] Der Lauf unter Docker mit Speicherlimit wurde hier nicht ausgeführt (kein Docker im
  Container); das Limit-Verhalten (`OOM`-Eintrag) ist nur per Test mit simuliertem Kindprozess
  abgedeckt.
- [x] `Matcher.add_arrays` als Bulk-Pfad ohne `FrameHash`-Objekte (#187). Messungen ab dieser
  Version laufen ohne Objekt-Erzeugung; vorhandene Werte stammen noch aus `Matcher.add`.
