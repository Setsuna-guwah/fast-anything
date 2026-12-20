"""Renders the fast-anything mark, wordmark, icon and social cards (Pillow, 4x supersampled).

The mark is an italic F made of three profiler bars; the short orange one is the hot 5%.
In the wordmark the mark is the first letter, and the rest is drawn from the outlines
below, so no font is needed for the name.

    python scripts/logo.py
"""

import re
import shutil
from pathlib import Path

from PIL import Image, ImageChops, ImageDraw, ImageFont

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "docs" / "assets"
SS = 4  # supersampling

INK, CREAM, ORANGE = (18, 18, 18), (243, 240, 231), (255, 106, 43)
DIM = (165, 161, 150)

SLANT, SHIFT = 0.25, 14.75  # every outline leans by x - SLANT * y + SHIFT
STROKE = 2  # outlines are filled and stroked in the same colour, with round joins

# The mark on a 64-unit grid, before the slant. The last bar is the accent.
BARS = ["M3 5H48V19H3Z", "M3 25H32V39H3Z", "M3 45H17V59H3Z"]

# Letter outlines before the slant; cap height runs from y 5 to y 59.
GLYPHS = {
    "A": "M0 59V11L6 5H36L42 11V59H28V42H14V59ZM14 17H28V30H14Z",
    "S": "M6 5H38V17H14V26H32L38 32V53L32 59H0V47H24V38H6L0 32V11Z",
    "T": "M0 5H38V17H26V59H12V17H0Z",
    "N": "M0 59V5H14L32 33V5H46V59H32L14 31V59Z",
    "Y": "M0 5H15L22 21L29 5H44L29 36V59H15V36Z",
    "H": "M0 5H14V26H30V5H44V59H30V38H14V59H0Z",
    "I": "M0 5H14V59H0Z",
    "G": "M6 5H42V17H14V47H28V40H22V28H42V53L36 59H6L0 53V11Z",
}
# (letter, x, accent): the mark takes x 3..48, then FAST, a small gap, and ANYTHING in the accent colour.
LAYOUT = [
    ("A", 53, False), ("S", 102, False), ("T", 146, False),
    ("A", 202, True), ("N", 252, True), ("Y", 304, True), ("T", 353, True),
    ("H", 398, True), ("I", 450, True), ("N", 472, True), ("G", 526, True),
]
WORD_W, WORD_H = 585, 64


def subpaths(d):
    """'M0 5H14V59H0Z' -> [[(x, y), ...], ...]; only absolute M, L, H, V and Z are used."""
    out, x, y, cmd = [], 0.0, 0.0, ""
    tokens = re.findall(r"[MLHVZ]|-?\d+(?:\.\d+)?", d)
    i = 0
    while i < len(tokens):
        t = tokens[i]
        if t in "MLHVZ":
            cmd = t
            i += 1
            if cmd == "Z":
                continue
        if cmd in "ML":
            x, y = float(tokens[i]), float(tokens[i + 1])
            i += 2
            if cmd == "M":
                out.append([])
                cmd = "L"
        elif cmd == "H":
            x = float(tokens[i])
            i += 1
        elif cmd == "V":
            y = float(tokens[i])
            i += 1
        out[-1].append((x, y))
    return out


def shape_mask(size, d, dx, scale, ox, oy):
    """Mask of one outline: slanted, even-odd filled, and thickened by the round stroke."""
    fill = Image.new("1", size, 0)
    edge = Image.new("L", size, 0)
    de = ImageDraw.Draw(edge)
    r = STROKE / 2 * scale
    for sub in subpaths(d):
        pts = [(ox + (x + dx - SLANT * y + SHIFT) * scale, oy + y * scale) for x, y in sub]
        one = Image.new("1", size, 0)
        ImageDraw.Draw(one).polygon(pts, fill=1)
        fill = ImageChops.logical_xor(fill, one)
        de.line(pts + [pts[0]], fill=255, width=max(1, round(2 * r)))
        for px, py in pts:
            de.ellipse([px - r, py - r, px + r, py + r], fill=255)
    return ImageChops.lighter(fill.convert("L"), edge)


def paint(img, shapes, scale, ox, oy):
    """shapes: [(outline, x offset, colour), ...], drawn onto an RGBA image at supersampled size."""
    for d, dx, colour in shapes:
        layer = Image.new("RGBA", img.size, colour + (255,))
        img.paste(layer, (0, 0), shape_mask(img.size, d, dx, scale, ox, oy))


def mark_shapes(main, accent=ORANGE):
    return [(BARS[0], 0, main), (BARS[1], 0, main), (BARS[2], 0, accent)]


def word_shapes(main, accent=ORANGE):
    return mark_shapes(main, accent) + [(GLYPHS[ch], x, accent if hot else main) for ch, x, hot in LAYOUT]


def draw_word(img, main, width, cx, cy):
    """The wordmark, `width` final pixels wide, centred on (cx, cy) of a supersampled image."""
    scale = width * SS / WORD_W
    paint(img, word_shapes(main), scale, cx * SS - WORD_W * scale / 2, cy * SS - WORD_H * scale / 2)


def finish(img):
    return img.resize((img.width // SS, img.height // SS), Image.LANCZOS)


def mark(size=512, main=CREAM):
    """The bare mark on a transparent square."""
    img = Image.new("RGBA", (size * SS, size * SS), (0, 0, 0, 0))
    paint(img, mark_shapes(main), size * SS / 64, 0, 0)
    return finish(img)


def icon(size=1024):
    """App icon: the mark on a dark rounded tile, transparent outside it."""
    S = size * SS
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    ImageDraw.Draw(img).rounded_rectangle([0, 0, S - 1, S - 1], radius=S * 14 / 64, fill=INK + (255,))
    k = S / 64
    paint(img, mark_shapes(CREAM), 0.7 * k, 9.4 * k, 9.6 * k)
    return finish(img)


def wordmark(main, width=1600, height=280):
    img = Image.new("RGBA", (width * SS, height * SS), (0, 0, 0, 0))
    draw_word(img, main, width - 80, width / 2, height / 2)
    return finish(img)


def font(names, size):
    for n in names:
        p = Path("C:/Windows/Fonts") / n
        if p.exists():
            return ImageFont.truetype(str(p), size)
    return ImageFont.load_default(size)


def centred(d, y, parts, f):
    """One centred line of [(text, colour), ...]."""
    x = (d.im.size[0] - sum(d.textlength(t, font=f) for t, _ in parts)) / 2
    for text, colour in parts:
        d.text((x, y), text, font=f, fill=colour, anchor="lm")
        x += d.textlength(text, font=f)


def card(width, height, word_w, lines):
    """A dark card: the wordmark, then centred lines of (y offset, size, bold, parts)."""
    img = Image.new("RGBA", (width * SS, height * SS), INK + (255,))
    top = height / 2 - lines[-1][0] / 2 + 20
    draw_word(img, CREAM, word_w, width / 2, top)
    img = finish(img)
    d = ImageDraw.Draw(img)
    for dy, size, is_bold, parts in lines:
        f = font(["segoeuib.ttf", "arialbd.ttf"] if is_bold else ["segoeui.ttf", "arial.ttf"], size)
        centred(d, top + dy, parts, f)
    return img.convert("RGB")


TAGLINE = [("Don't rewrite it in Rust. Rewrite the ", CREAM), ("5%", ORANGE), (" that's slow.", CREAM)]

if __name__ == "__main__":
    OUT.mkdir(parents=True, exist_ok=True)
    icon(1024).save(OUT / "logo.png")
    icon(256).save(OUT / "logo-256.png")
    mark(512).save(OUT / "mark.png")
    wordmark(CREAM).save(OUT / "wordmark.png")
    wordmark(INK).save(OUT / "wordmark-light.png")
    card(1280, 640, 860, [(120, 38, True, TAGLINE)]).save(OUT / "social.png")
    card(1200, 720, 820, [
        (125, 36, True, TAGLINE),
        (200, 24, False, [("Finds the hot functions · ports only those · checks them against real recorded calls", DIM)]),
        (262, 22, False, [("github.com/EL4CTEO/fast-anything  ·  npm i -g @el4cteo/fast-anything", DIM)]),
    ]).save(OUT / "post-card.png")
    shutil.copyfile(OUT / "logo.png", ROOT / ".claude-plugin" / "icon.png")
    print("ok")
