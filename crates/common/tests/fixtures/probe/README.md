# ffprobe-Fixtures

Ausgaben von `ffprobe -v error -print_format json -show_format -show_streams <datei>`
(ffmpeg 6.1) für per `ffmpeg` aus `testsrc2`/`sine` erzeugte Testdateien.
`format.filename` wurde auf den Dateinamen gekürzt.

| Datei | Inhalt |
|---|---|
| `h264_mp4.json` | H.264 8 Bit, 29,97 fps, 2× AAC (Stereo `deu`, Mono `eng`), `mov_text`-Untertitel |
| `hevc_10bit_hdr_mkv.json` | HEVC 10 Bit, BT.2020/PQ (HDR10), AC-3 5.1, SRT-Untertitel; **von Hand ergänzt:** PGS-Untertitel (Index 3, forced), weil `ffmpeg` Text- nicht in Bild-Untertitel umwandeln kann |
| `hevc_hdr10_mastering_mkv.json` | wie `hevc_10bit_hdr_mkv.json`, **von Hand ergänzt:** `side_data_list` mit „Mastering display metadata“ (BT.2020-Primärfarben, 0,005–1000 cd/m²) und „Content light level metadata“ (1000/400) im Format von ffprobe ≥ 4.x (Quelle: `libavutil/mastering_display_metadata`), kein echtes Material |
| `av1_mp4.json` | AV1 10 Bit (SVT-AV1), Opus |
| `vp9_webm.json` | VP9 8 Bit, Opus, WebM |
| `audio_only_m4a.json` | nur AAC, kein Videostream |
| `broken_mp4.stdout.json` / `broken_mp4.stderr.txt` | abgeschnittene MP4 (erste 3000 Byte): Exit-Code 1, leeres JSON, Fehlermeldung auf stderr |

Varianten (Dolby Vision, HLG, HDR10+, Cover-Art) erzeugen die Unit-Tests in
`src/probe.rs` aus diesen Fixtures, statt eigene Dateien abzulegen.
