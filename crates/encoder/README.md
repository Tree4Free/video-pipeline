# vp-encoder

Design-Doc Abschnitt 6: holt Jobs aus `vp.encode.requested.<profil>`, kodiert im lokalen Arbeitsverzeichnis (SvtAv1EncApp, FFmpeg, xav als externe Prozesse), prüft per Dekodier-Durchlauf und legt das Ergebnis atomar in `staging/<id>/` ab. Läuft nativ auf dem Mac Mini (launchd), optional auf dem NAS.
