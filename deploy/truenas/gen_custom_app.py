#!/usr/bin/env python3
"""Erzeugt custom-app.yml aus custom-app.template.yml.

Die NATS-Konfiguration (deploy/nats/nats.conf) und das Init-Skript (init-storage.sh) werden als
`configs.content` eingebettet, damit die Custom-App aus einer einzigen Datei besteht. Compose
ersetzt `$VAR` auch in eingebettetem Inhalt; deshalb wird jedes `$` zu `$$` verdoppelt.

  python3 deploy/truenas/gen_custom_app.py           # schreibt custom-app.yml
  python3 deploy/truenas/gen_custom_app.py --check   # Exit 1, wenn custom-app.yml veraltet ist
"""

from __future__ import annotations

import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
TEMPLATE = HERE / "custom-app.template.yml"
OUTPUT = HERE / "custom-app.yml"
NATS_CONF = HERE.parent / "nats" / "nats.conf"
INIT_STORAGE = HERE / "init-storage.sh"

INDENT = (
    " " * 6
)  # `content: |` steht unter `configs.<name>` (4 Leerzeichen), Inhalt 2 weiter
HEADER = (
    "# GENERIERT aus custom-app.template.yml, deploy/nats/nats.conf und init-storage.sh -\n"
    "# nicht hier ändern, sondern die Quellen und dann `python3 gen_custom_app.py` ausführen.\n"
)


def embed(path: Path) -> str:
    """Datei als eingerückten YAML-Blockinhalt; `$` wird zu `$$` (Compose-Interpolation)."""
    lines = path.read_text(encoding="utf-8").rstrip("\n").split("\n")
    out = []
    for line in lines:
        line = line.replace("$", "$$")
        out.append(f"{INDENT}{line}" if line else "")
    return "\n".join(out)


def render() -> str:
    text = TEMPLATE.read_text(encoding="utf-8")
    for marker, path in (
        ("@@NATS_CONF@@", NATS_CONF),
        ("@@INIT_STORAGE@@", INIT_STORAGE),
    ):
        if marker not in text:
            raise SystemExit(f"Platzhalter {marker} fehlt in {TEMPLATE.name}")
        text = text.replace(marker, embed(path))
    return HEADER + text


def main(argv: list[str]) -> int:
    want = render()
    if "--check" in argv:
        have = OUTPUT.read_text(encoding="utf-8") if OUTPUT.exists() else ""
        if have != want:
            print(
                f"{OUTPUT.name} ist veraltet: python3 deploy/truenas/gen_custom_app.py",
                file=sys.stderr,
            )
            return 1
        return 0
    OUTPUT.write_text(want, encoding="utf-8")
    print(f"geschrieben: {OUTPUT}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
