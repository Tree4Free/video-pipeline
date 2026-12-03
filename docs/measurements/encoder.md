# Messprotokoll: Encoder (M4)

Referenz: Issue #35, Design-Doc 6.3, 6.7. Messung mit `vp-encoder bench`, Anleitung in
[`tools/bench-encoder/README.md`](../../tools/bench-encoder/README.md).

**Status:** Messung steht aus (vom Nutzer auf dem Mac Mini M6 durchzuführen).

## Umgebung

| | |
|---|---|
| Datum | (vom Nutzer nach der Messung) |
| Rechner / CPU / Kerne | (vom Nutzer nach der Messung) |
| macOS-Version | (vom Nutzer nach der Messung) |
| ffmpeg (mit `libvmaf`?) | (vom Nutzer nach der Messung) |
| SvtAv1EncApp (Essential) | (vom Nutzer nach der Messung) |
| xav | (vom Nutzer nach der Messung) |
| Git-Stand von `video-pipeline` | (vom Nutzer nach der Messung) |

## Testset

| Datei (anonymisiert) | Auflösung | Dauer | Quellcodec | Größe |
|---|---|---|---|---|
| (vom Nutzer nach der Messung) | | | | |

Auswahlkriterien: 10–20 Videos, gemischt nach Auflösung, Länge, Codec und Bewegung.

## Rohergebnisse

(Bericht von `vp-encoder bench` hier einfügen; die JSON-Datei am Issue anhängen.)

## Auswertung

- Durchsatz je `parallel_jobs`: (vom Nutzer nach der Messung)
- Abwägung Geschwindigkeit ↔ Dateigröße ↔ VMAF je Speed-Stufe: (vom Nutzer nach der Messung)
- SMB-Durchsatz im Vergleich zur Encoder-Geschwindigkeit (Engpass?): (vom Nutzer nach der Messung)
- Erstbestand (Design-Doc 6.7): erwartete Dauer in Tagen: (vom Nutzer nach der Messung)

## Entscheidung

| Punkt | Wert | Begründung |
|---|---|---|
| Standard-Speed Erstbestand | (vom Nutzer nach der Messung) | |
| Standard-Speed laufender Betrieb | (vom Nutzer nach der Messung) | |
| `parallel_jobs` (Default in `encoder.schema.json`, derzeit 3) | (vom Nutzer nach der Messung) | |
| xav einsetzen? | (vom Nutzer nach der Messung) | |
| `analyzer.encode_policy.min_bits_per_pixel` (Default in `analyzer.schema.json`, derzeit 0.05) | (vom Nutzer nach der Messung) | |

Nach der Entscheidung: Defaults in `schemas/config/encoder.schema.json` anpassen
(`tools/codegen.sh` ausführen, generierten Code einchecken) und Design-Doc 6.3/6.7 nachziehen.
