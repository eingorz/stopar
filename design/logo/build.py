#!/usr/bin/env python3
"""The Stopar mark: color variants, logotypes and the app icon. The text is Inter SemiBold (OFL) converted to curves."""
from pathlib import Path
from fontTools.ttLib import TTFont
from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.pens.transformPen import TransformPen

HERE = Path(__file__).parent
ASSETS = HERE / "../../assets"
# (main color, accent)
PAL = {"dark": ("#e4e5e8", "#82b7dc"), "light": ("#0b0c0d", "#2b6a94"), "mono": ("currentColor", "currentColor")}
# A grid of 32: all edges lie on even coordinates, so on whole pixels at 16 px.
POINTER, VALUE = "M2 20h10v10H2zM4 18V6h10v4H8v8z", "M16 2h14v14H16z"

def word(x, base, size):
    font = TTFont(ASSETS / "fonts/Inter-SemiBold.ttf")
    gs, cmap, k = font.getGlyphSet(), font.getBestCmap(), size / font["head"].unitsPerEm
    pen = SVGPathPen(gs, lambda v: f"{v:.2f}".rstrip("0").rstrip("."))
    for ch in "Stopar":
        gs[cmap[ord(ch)]].draw(TransformPen(pen, (k, 0, 0, -k, x, base)))
        x += gs[cmap[ord(ch)]].width * k
    return pen.getCommands(), x

WORD, WIDTH = word(42, 25, 25)

def mark(pal):
    text, accent = PAL[pal]
    return f'<path fill="{text}" d="{POINTER}"/><path fill="{accent}" d="{VALUE}"/>'

def svg(width, height, body):
    return f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {height}"><title>Stopar</title>{body}</svg>\n'

for pal, (text, _) in PAL.items():
    (HERE / f"mark-{pal}.svg").write_text(svg(32, 32, mark(pal)))
    (HERE / f"logotype-{pal}.svg").write_text(svg(round(WIDTH + 2), 32, f'{mark(pal)}<path fill="{text}" d="{WORD}"/>'))

# App icon: the mark enlarged 2.5 times on a dark tile; the edge keeps its shape visible on dark surfaces.
(ASSETS / "icon.svg").write_text(svg(128, 128,
    '<rect x="5" y="5" width="118" height="118" rx="22" fill="#121315" stroke="#363940" stroke-width="2"/>'
    f'<g transform="translate(24 24) scale(2.5)">{mark("dark")}</g>'))
