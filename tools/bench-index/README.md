# bench-index – Skalierungsbenchmark des Matcher-Index

Füllt den Matcher-Index mit synthetischen Frame-Hashes (Szenen mit ähnlichen Folgeframes,
log-normal verteilte Videolängen, Ø 540 Hashes) und misst je Größe und Indextyp: Aufbauzeit,
RSS (nach Aufbau und Spitze), Snapshot-Größe und -Zeit, Ladezeit und RSS nach dem Laden (frischer
Prozess), Abfragezeit pro Video (p50/p95/max) und die Trefferquote gestörter Kopien.
Referenz: Issue #28, Design-Doc 5.4 und 15.

Indextypen (`--types`): alle laufen über den echten `hash_service.matcher.Matcher` mit einem
`IndexSpec` (`hash_service.index`). Die Aliase `multihash` (= `multihash:16x16`, Standard) und `hash`
(= `hash:20`) sowie beliebige Angaben wie `multihash:8x16`, `multihash:8x24` oder `hash:24`.

## Aufruf

```bash
pip install -e 'python/hash-service[dev]'
cd tools/bench-index
python -m bench_index --smoke --out /tmp/bench            # 2e5 Frames, 20 Abfragen, wenige Sekunden
python -m bench_index --sizes 5e6,10e6,20e6 --types multihash,hash --queries 200 --out out/
pytest                                                    # Tests (inkl. Smoke-Lauf)
```

Optionen: `--sizes`, `--types`, `--queries`, `--seed`, `--out`, `--workdir` (Zwischenablage der
Snapshots; braucht bei 20 Mio. Frames mehrere GB). Ergebnis: `results.json` und `report.md`.

Jeder Fall läuft in eigenen Prozessen (`spawn`): einer baut den Index und schreibt den Snapshot, ein
zweiter lädt ihn und misst die Abfragen. Wird ein Prozess vom OOM-Killer beendet oder löst
`MemoryError` aus, steht `OOM` in der Tabelle, und der Lauf geht weiter.

## Lauf mit Speicherlimit (Docker)

Das Image aus `deploy/docker/hash-service.Dockerfile` enthält `tools/` nicht; deshalb das Repo
mounten und `PYTHONPATH` setzen:

```bash
docker run --rm --memory=1536m --memory-swap=1536m -v "$PWD:/repo" -w /repo/tools/bench-index \
  -e PYTHONPATH=/repo/tools/bench-index --entrypoint python <hash-service-image> \
  -m bench_index --sizes 5e6,10e6,20e6 --out /repo/bench-out
```

`--memory-swap` gleich `--memory` verhindert, dass Swap das Limit verdeckt.

## Hinweise

- Der Benchmark nutzt den Bulk-Pfad `Matcher.add_arrays` (Arrays statt `FrameHash`-Objekten).
  Messungen ab dieser Version laufen ohne Objekt-Erzeugung; ältere Werte nutzten `Matcher.add`
  mit Objekten und sind nur eingeschränkt vergleichbar. Nur `Full query` erzeugt weiterhin
  Objekte, weil `Matcher.query` keinen Array-Pfad hat.
- „Candidates“ ist die FAISS-Kandidatenstufe (über `Matcher._candidate_hits`, bewusst privat
  genutzt); „Full query“ ist die echte `Matcher.query` inklusive exaktem Vergleich, für alle Typen.
- Der Snapshot wird mit `hash_service.snapshot` (Format v2) geschrieben und geladen; „Peak loaded“ ist
  die Spitze beim Laden und soll höchstens 10 % über dem RSS danach liegen.
- `ru_maxrss` ist die Spitze (Linux kB, macOS Byte); der aktuelle Stand kommt aus
  `/proc/self/statm`, sonst nur Linux; außerhalb von Linux wird die Spitze gemeldet.
