# Encoder-Profil `av1-xav`

Stand: Issue #33. Quelle der Angaben: Quelltext von xav (Commit `b4664ed3487e5df178ed4fd939d471c028b45232`,
„More film-grain params“), gelesen in `src/main.rs`, `src/guide.txt`, `build.sh`, `build.rs`. **Nichts davon wurde mit einem
laufenden xav geprüft** (siehe „Was geprüft wurde“).

## Festgelegte Version

xav hat keine Release-Tags. Skripte und Doku sind auf den Commit oben festgelegt. Ein Wechsel ist eine bewusste Änderung
mit neuen Snapshots (`UPDATE_SNAPSHOTS=1 cargo test -p vp-encoder --test snapshots`).

## Kommandozeile

```
xav [options] <INPUT> [<OUTPUT>]
```

| Option | Bedeutung | Verwendung im Backend |
|---|---|---|
| `-w N` | Anzahl paralleler Encoder-Instanzen, Standard 1 | nur, wenn `workers` im Profil eine Zahl ist; `auto` lässt `-w` weg (= xav-Standard 1) |
| `-t MIN-MAX` | Zielqualität als Bereich; Metrik ergibt sich aus dem Wert (< 8 Butteraugli, 8–10 CVVDP, > 10 SSIMULACRA2) | nur, wenn `target_quality` gesetzt ist; Fenster um `target`: Butteraugli ±0,04, CVVDP ±0,0005, SSIMULACRA2 ±1 |
| `-p`, `-e`, `-b`, `-a`, `-s`, `-r`, `--hwdec`, `--scale` | Encoder-Parameter, Encoder, Puffer, Audio, Szenenliste, Bereich, GPU-Dekodierung, Skalierung | nicht verwendet (xav-Standardwerte) |

- Eingabe nur `yuv420p` (8 Bit) oder `yuv420p10le`; xav kodiert intern immer 10 Bit. RGB, 4:2:2, 4:4:4 und 12 Bit werden nicht
  unterstützt. **Offen:** Quellen in diesen Formaten scheitern im Schritt `encode`; eine Vorab-Konvertierung gehört nicht zu #33.
- Ausgabe: **MKV** (`video.mkv` im Arbeitsverzeichnis; xav akzeptiert nur `.mkv`, mit SVT-AV1 auch `.webm`). Audio und Untertitel
  lässt der Schritt weg; sie kommen im Schritt `mux` über `crate::mapping` aus dem Original (`-c:v copy`, danach MP4 oder MKV).
- Ist `target_quality` gesetzt und die Metrik CVVDP, verlangt xav zusätzlich eine Display-Datei (`-d`). Das Weiterreichen
  gehört nicht zu #33; CVVDP-Profile scheitern deshalb vorerst im Lauf. Zielqualität braucht einen xav-Build mit vship (GPU).
- Das Ziel muss im Wertebereich der Metrik liegen (z. B. CVVDP 8–10); sonst weist `plan()` das Profil mit `InvalidProfile` ab,
  weil xav sonst stillschweigend eine andere Metrik wählt.

## Fortschritt

xav zeichnet eine interaktive Fortschrittsanzeige mit Cursorbewegungen (`src/progs.rs`), kein stabiles Zeilenformat. Der Schritt
`encode` hat deshalb `ProgressSource::None` (nur Ende); `mux` meldet Fortschritt über `-progress pipe:1` wie bei den anderen Backends.
Der Gesamtfortschritt springt nach dem Encode von 0 auf 95 %.

## Version erkennen

xav hat kein `--version`. `xav -h` endet mit Zeilen `XAV:  <version>  <datum>`, `SVT-AV1:  …` (farbig). `capabilities::detect`
liest die `XAV:`-Zeile ohne Farbcodes in `Capabilities.xav_version`. Das genaue Format hängt vom Build ab (`build.rs` füllt
`XAV_V_XAV` aus dem Git-Stand); der Parser nimmt den Rest der Zeile. Fehlt `xav` oder die Zeile, meldet `supports_profile`
`Werkzeug xav fehlt`.

## Build

| Plattform | Skript | Stand |
|---|---|---|
| Linux x86-64 (AVX2) | `deploy/linux/build-xav.sh` (ruft den upstream-`build.sh` mit Preset `static_notq essential`) | **nicht ausgeführt** |
| macOS/ARM | `deploy/macos/build-xav.sh` | **nicht ausgeführt, Fehlschlag zu erwarten** |

**Linux:** Der upstream-`build.sh` installiert Pakete mit pacman/dnf (sudo), Rust nightly mit `rust-src` und klont Abhängigkeiten
nach `~/.local/src` (SVT-AV1-Essential, FFMS2, dav1d …). In der Agent-Umgebung wurde der Aufruf von der Rechteprüfung abgelehnt
(unbekanntes Fremdskript mit Paketinstallation); er wurde nicht umgangen. Voraussetzung nach dem Skript: Linux x86-64 mit AVX2,
Bash 5, `nasm`, `clang`/`lld`/`compiler-rt`, `cmake`, `ninja`, `meson`, `pkgconf`, `ffmpeg`.
**Prüfschritt für den Nutzer:** `PREFIX=$HOME/.local deploy/linux/build-xav.sh`, danach `xav -h` und eine kurze Datei kodieren
(`xav in.mkv out.mkv`); Ergebnis unten eintragen.

**macOS/ARM:** Aus dem Quelltext erwartbar gescheitert: `build.sh` ist Linux-only (`/proc/cpuinfo`, pacman/dnf, Ziel
`x86_64-unknown-linux-gnu`), `build.rs` kennt x86-64-Assembler (`asm/`, NASM) und `src/platform/` enthält nur `linux.rs` und
`windows.rs`. Das Skript `deploy/macos/build-xav.sh` versucht trotzdem einen `cargo +nightly build` ohne vship/CUDA mit
Homebrew-Paketen; es ist ungeprüft. In der Agent-Umgebung (Linux) nicht ausführbar.
**Prüfschritt für den Nutzer (Mac Mini):** `deploy/macos/build-xav.sh` ausführen; bei Fehlschlag das erste Fehlerbild aus
`build.log` hier eintragen. Ist der Build nicht ohne Fork machbar, bleibt `av1-xav` auf Linux/x86-64 (NAS) oder fällt aus dem
Benchmark (#35) heraus.

### Ergebnis auf dem Mac Mini / Linux

_Noch nicht eingetragen._

## Was geprüft wurde

- Geprüft (Tests, lokal): Kommandozeilen- und Plan-Snapshots mit Attrappen (kein xav nötig), Versions-Parser mit einer
  nachgebauten Hilfeausgabe, Anforderungen (`xav` + `ffmpeg`), Ablehnung von Zielwerten außerhalb des Metrik-Bereichs.
- Nicht geprüft: Aufruf eines echten xav, Form der Versionszeile, Fortschritt, MKV-Ausgabe → `mux`, beide Builds.

## Offen

- Ob `-w` ohne `-p "--lp N"` (SVT-interne Parallelität) auf dem M6 sinnvoll ist, ist Sache des Benchmarks (#35); xav empfiehlt
  `-w 2..3` mit `--lp 4..5`. Das Profil kennt `-p` nicht.
- Dekodier-Prüfung und VMAF laufen wie bei den anderen Backends über das Ergebnis nach dem Mux (`verify`).
