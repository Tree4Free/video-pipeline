#!/usr/bin/env python3
"""Draws the app icon, macos-app/Resources/AppIcon.icns, from the web UI's icon.

The motif is crates/vp-web/assets/icon.svg (64x64 grid: a frame behind a white video card
with a play triangle) placed on the macOS icon grid: an 824 px rounded square on a 1024 px
canvas with a soft shadow. Needs Pillow; run it after changing the web icon and check in the
result:

    python3 macos-app/scripts/make-icon.py
"""

from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter

SS = 4  # supersampling factor
SIZE = 1024 * SS
BODY = 824 * SS
INSET = (SIZE - BODY) // 2
RADIUS = round(185.4 * SS)
GRID = BODY / 64  # one unit of the 64x64 SVG grid

VIOLET_TOP = (139, 92, 246)  # #8b5cf6
VIOLET_BOTTOM = (109, 40, 217)  # #6d28d9
VIOLET = (124, 58, 237)  # #7c3aed, the web icon's fill
FRAME = (221, 214, 254)  # #ddd6fe
WHITE = (255, 255, 255)


def grid(x: float, y: float) -> tuple[float, float]:
    return INSET + x * GRID, INSET + y * GRID


def draw_icon() -> Image.Image:
    canvas = Image.new("RGBA", (SIZE, SIZE), (0, 0, 0, 0))

    # Shadow below the body.
    shadow = Image.new("L", (SIZE, SIZE), 0)
    ImageDraw.Draw(shadow).rounded_rectangle(
        (INSET, INSET + 12 * SS, INSET + BODY, INSET + BODY + 12 * SS), RADIUS, fill=90
    )
    shadow = shadow.resize((SIZE // 8, SIZE // 8)).filter(ImageFilter.GaussianBlur(3))
    shadow = shadow.resize((SIZE, SIZE), Image.BILINEAR)
    canvas.paste((0, 0, 0, 255), (0, 0), shadow)

    # Body: rounded square with a vertical violet gradient.
    gradient = Image.new("RGBA", (1, 256))
    for y in range(256):
        t = y / 255
        gradient.putpixel(
            (0, y),
            tuple(round(a + (b - a) * t) for a, b in zip(VIOLET_TOP, VIOLET_BOTTOM)) + (255,),
        )
    gradient = gradient.resize((BODY, BODY), Image.BILINEAR)
    mask = Image.new("L", (BODY, BODY), 0)
    ImageDraw.Draw(mask).rounded_rectangle((0, 0, BODY - 1, BODY - 1), RADIUS, fill=255)
    canvas.paste(gradient, (INSET, INSET), mask)

    draw = ImageDraw.Draw(canvas)
    # Frame behind the card: rect x=13 y=13 w=30 h=24 rx=5, stroke 3.
    draw.rounded_rectangle(
        (*grid(13, 13), *grid(43, 37)), 5 * GRID, outline=FRAME, width=round(3 * GRID)
    )
    # Card: rect x=21 y=23 w=30 h=24 rx=5.
    draw.rounded_rectangle((*grid(21, 23), *grid(51, 47)), 5 * GRID, fill=WHITE)
    # Play triangle: M32 29.5 v11 l9 -5.5 z.
    draw.polygon([grid(32, 29.5), grid(32, 40.5), grid(41, 35)], fill=VIOLET)

    return canvas.resize((1024, 1024), Image.LANCZOS)


def main() -> None:
    out = Path(__file__).resolve().parent.parent / "Resources" / "AppIcon.icns"
    icon = draw_icon()
    icon.save(out)  # Pillow writes all sizes from 16 to 1024 px
    print(f"Wrote {out}")


if __name__ == "__main__":
    main()
