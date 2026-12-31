#!/usr/bin/env python3
"""Ručně psané znaky, z nich barevné varianty SVG, logotypy a přehled. Text je Inter SemiBold (OFL) převedený na křivky."""
from pathlib import Path
from fontTools.ttLib import TTFont
from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.pens.transformPen import TransformPen

HERE = Path(__file__).parent
# (hlavní barva, akcent)
PAL = {"dark": ("#e4e5e8", "#82b7dc"), "light": ("#0b0c0d", "#2b6a94"), "mono": ("currentColor", "currentColor")}
# Mřížka 32: všechny rovné hrany B, C a D leží na sudých souřadnicích, tedy na celých pixelech v 16 px.
MARKS = {
    "a": ("Track", "M14 2C7 7 3 14 3 21c0 6 3 9 6.5 9 3 0 4.500-2.500 4.500-6 0-4-2-7-2-11 0-4 1-7 2-11z",
          "M18 2c7 5 11 12 11 19 0 6-3 9-6.500 9-3 0-4.500-2.500-4.500-6 0-4 2-7 2-11 0-4-1-7-2-11z"),
    "b": ("Pointer", "M2 20h10v10H2zM4 18V6h10v4H8v8z", "M16 2h14v14H16z"),
    "c": ("Found value", "M4 4h4v4H4zM14 4h4v4h-4zM24 4h4v4h-4zM4 14h4v4H4zM4 24h4v4H4z", "M14 14h14v14H14z"),
    "d": ("Brackets", "M4 2h18v4H8v8h6v4H4z", "M28 30H10v-4h14v-8h-6v-4h10z"),
}

def word(x, base, size):
    font = TTFont(HERE / "../../assets/fonts/Inter-SemiBold.ttf")
    gs, cmap, k = font.getGlyphSet(), font.getBestCmap(), size / font["head"].unitsPerEm
    pen = SVGPathPen(gs, lambda v: f"{v:.2f}".rstrip("0").rstrip("."))
    for ch in "Stopar":
        gs[cmap[ord(ch)]].draw(TransformPen(pen, (k, 0, 0, -k, x, base)))
        x += gs[cmap[ord(ch)]].width * k
    return pen.getCommands(), x

WORD, WIDTH = word(42, 25, 25)

def inner(v, pal):
    t, a = PAL[pal]
    return f'<path fill="{t}" d="{MARKS[v][1]}"/><path fill="{a}" d="{MARKS[v][2]}"/>'

def svg(v, pal, size=None, logotype=False):
    w = round(WIDTH + 2) if logotype else 32
    dim = f' width="{size * w / 32:g}" height="{size}"' if size else ""
    text = f'<path fill="{PAL[pal][0]}" d="{WORD}"/>' if logotype else ""
    return f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} 32"{dim}><title>Stopar</title>{inner(v, pal)}{text}</svg>'

for v in MARKS:
    for pal in PAL:
        (HERE / f"{v}-{pal}.svg").write_text(svg(v, pal) + "\n")
        (HERE / f"{v}-logotype-{pal}.svg").write_text(svg(v, pal, logotype=True) + "\n")

def cell(v, pal, light):
    sizes = "".join(svg(v, pal, n) for n in ((256, 64, 32, 16) if pal != "mono" else (64, 32, 16)))
    return f'<div class="c {"l" if light else ""}">{sizes}</div>'

rows = ""
for v, (name, *_) in MARKS.items():
    bar = (f'<div class="bar">{svg(v, "dark", 16)}<b>Stopar</b><span class="chip"><i></i>FMF2-Win64-Shipping.exe</span>'
           f'<span class="tab on">Scan</span><span class="tab">Memory</span><span class="tab">Pointers</span></div>')
    rows += (f'<section><h2>{v.upper()} <span>{name}</span></h2><div class="g">{cell(v, "dark", 0)}{cell(v, "light", 1)}'
             f'<div class="s"><div class="two">{cell(v, "mono", 0)}{cell(v, "mono", 1)}</div>'
             f'<div class="two"><div class="c">{svg(v, "dark", 40, True)}</div><div class="c l">{svg(v, "light", 40, True)}</div></div>{bar}</div></div></section>')
(HERE / "overview.html").write_text(f'''<!doctype html><meta charset="utf-8"><title>Stopar: logo</title><link rel="stylesheet" href="../style.css"><style>
html,body{{height:auto;overflow:visible}}body{{display:block;padding:20px 24px}}section{{margin-bottom:20px}}h2{{font:600 15px/22px Inter;margin-bottom:8px}}h2 span{{color:var(--text-2);font-weight:400}}
.g{{display:grid;grid-template-columns:460px 460px 1fr;gap:8px}}.c{{border:1px solid var(--line);border-radius:6px;background:#0b0c0d;color:#fff;display:flex;align-items:center;justify-content:center;gap:24px;padding:16px;min-width:0}}.c.l{{background:#fff;color:#000;border-color:#fff}}
.s{{display:grid;gap:8px;grid-template-rows:1fr 1fr 44px}}.two{{display:grid;grid-template-columns:1fr 1fr;gap:8px}}
.bar{{display:flex;align-items:center;gap:8px;border:1px solid var(--line);border-radius:6px;padding:0 12px;background:var(--bg)}}.bar b{{font-weight:600;margin-right:6px}}.chip{{display:flex;align-items:center;gap:8px;border:1px solid var(--line);border-radius:5px;height:28px;padding:0 8px;font:12px JBM;background:var(--panel)}}.chip i{{width:6px;height:6px;border-radius:3px;background:var(--ok)}}
svg{{flex:none;display:block}}</style>{rows}''')
