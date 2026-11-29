# Encoder-Benchmark (`vp-encoder bench`)

Misst auf dem Mac Mini (M6), welche Profile, Speed-Stufen und `parallel_jobs` den
besten Kompromiss aus Durchsatz, Dateigröße und Qualität liefern (Design-Doc 6.3, 6.7).
Das Werkzeug ist Teil von `vp-encoder`; es braucht weder NATS noch die Medienablage.

## Ablauf

1. **Testset wählen:** 10–20 typische Videos in **ein** Verzeichnis (nur lokal, SSD),
   gemischt nach Auflösung (SD/HD/UHD), Länge (kurz bis ca. 1 h), Quellcodec (H.264,
   MPEG-4, HEVC …) und Inhalt (viel/wenig Bewegung). Das Werkzeug ändert die Quellen nie.
2. **Matrix anpassen:** `tools/bench-encoder/matrix.example.toml` kopieren. Varianten, die
   nicht gemessen werden sollen (z. B. `xav` ohne Installation), auskommentieren.
3. **Bauen und starten:**

   ```bash
   cargo build --release -p vp-encoder
   target/release/vp-encoder \
     --ffmpeg /opt/homebrew/bin/ffmpeg --svtav1 /usr/local/bin/SvtAv1EncApp \
     bench --videos ~/bench/videos --matrix ~/bench/matrix.toml \
     --out ~/bench/report.md --json ~/bench/report.json \
     --workdir ~/bench/work --storage /Volumes/media
   ```

   Die Werkzeugpfade (`--ffmpeg`, `--ffprobe`, `--svtav1`, `--xav`, oder `VP_FFMPEG` usw.)
   gehören **vor** `bench`. Optional `--config <encoder.json>` für eigene Profile.
4. **Ergebnis ablegen:** `report.md` in `docs/measurements/encoder.md` einfügen, die
   Entscheidung ausfüllen. `report.json` als Anhang am Issue aufbewahren.

## Was gemessen wird

- Je Variante × `parallel_jobs`: alle Videos mit höchstens so vielen gleichzeitigen Encodes.
  **Gesamt-fps** = Summe der Frames / Wandzeit, dazu das Vielfache der Echtzeit.
- **Größe** je Lauf und im Verhältnis zur Quelle.
- **VMAF** (min/Ø über drei Ausschnitte je Video, wie in der Verifikation) – einmal je
  Variante, **nach** der Zeitmessung. Braucht ein ffmpeg mit `libvmaf`; sonst `n/a` und
  ein Hinweis im Bericht.
- **Hochrechnung** des Erstbestands (`[library]` in der Matrix) in Tagen.
- Mit `--storage`: **SMB-Durchsatz** (Kopieren der Testvideos in die Freigabe und zurück,
  MiB/s). Die Kopien liegen in einem eigenen Temp-Verzeichnis und verschwinden danach.
- Nicht gemessen: CPU-Zeit je Prozess.

`skip_if_already_efficient` ist im Benchmark immer aus, damit auch HEVC/AV1-Quellen
wirklich kodiert werden.

## Dauer und Hinweise

- Rechne mit Stunden: Varianten × `parallel_jobs`-Werte × Gesamtlänge des Testsets.
  Zum Üben ein Set mit zwei kurzen Clips und `parallel_jobs = [1, 2]` nehmen.
- Während des Laufs keine anderen schweren Jobs auf dem Mac starten (verfälscht fps).
- Arbeitsverzeichnis und Quellen auf die lokale SSD; die Freigabe nur für `--storage`.
- Fehlgeschlagene Videos stehen im Bericht unter „Fehler“ und zählen nicht in fps/Größe.
