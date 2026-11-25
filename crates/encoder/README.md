# vp-encoder

Design-Doc Abschnitt 6: holt Jobs aus `vp.encode.requested.<profil>`, kodiert im lokalen Arbeitsverzeichnis (SvtAv1EncApp, FFmpeg, xav als externe Prozesse), prüft per Dekodier-Durchlauf und legt das Ergebnis atomar in `staging/<id>/` ab. Läuft nativ auf dem Mac Mini (launchd), optional auf dem NAS.

## Aufbau (Issue #30)

| Modul | Inhalt |
|---|---|
| `profile` | Profile (`tool`: `svtav1-essential`, `ffmpeg`, `remux`, `xav`) und Encoder-Einstellungen (6.4/6.5) – vorläufig, wird auf die Typen aus #2 umgestellt |
| `probe` | Probe-Daten der Quelle – vorläufig, wird auf `ProbeInfo` aus #6 umgestellt |
| `plan` | reine Funktion `plan(profile, probe, config, io) -> EncodePlan` (Prozessliste, Stream-Mapping, Warnungen) |
| `mapping` | MP4-Regeln: `faststart`, `hvc1`, Audio (AAC/Opus kopieren, sonst umwandeln), Untertitel (`mov_text`, Bild-Untertitel verwerfen/Begleitdatei), MKV-Ausweichregel |
| `backend` | Trait `EncoderBackend` mit `svtav1-essential` (ffmpeg \| SvtAv1EncApp → IVF → Remux), `ffmpeg`, `remux` |
| `runner` | Ausführung: Pipes, Fortschritt (`-progress pipe:1`, SvtAv1EncApp-stderr), Abbruch, stderr-Auszug |
| `capabilities` | Erkennung über `ffmpeg -encoders` und `SvtAv1EncApp --version` |

Tests: `cargo test -p vp-encoder`. Kommandozeilen-Snapshots unter `tests/snapshots/`, nach gewollter Änderung mit `UPDATE_SNAPSHOTS=1` neu schreiben. Die Integrationstests mit echtem ffmpeg werden übersprungen, wenn ffmpeg fehlt – außer `VP_REQUIRE_FFMPEG` ist gesetzt (CI).
