#!/usr/bin/env python3
"""Generates the static mockups design/screens/*.html (standard library only)."""
import glob, html, os, re, struct
from pathlib import Path

HERE = Path(__file__).parent
ICONS = sorted(glob.glob(os.path.expanduser("~/.cargo/registry/src/*/gpui-kit-assets-1.2.0")))[0]

def icon(name, cls=""):
    path = next(Path(ICONS).rglob(f"{name}.svg"))
    inner = re.search(r"<svg[^>]*>(.*)</svg>", path.read_text(), re.S).group(1)
    inner = re.sub(r"\s+", " ", inner).strip()
    return (f'<svg class="i {cls}" viewBox="0 0 24 24" fill="none" stroke="currentColor" '
            f'stroke-linecap="round" stroke-linejoin="round">{inner}</svg>')

def mark():
    svg = (HERE / "logo/mark-dark.svg").read_text().strip()
    return svg.replace("<svg ", '<svg class="mark" ', 1).replace("<title>Stopar</title>", "")

def kbd(k): return f"<kbd>{k}</kbd>"
def cb(on=False, bad=False):
    return f'<span class="cb{" on" if on else ""}{" bad" if bad else ""}">{icon("check") if on else ""}</span>'
def mono(s, cls=""): return f'<span class="mono {cls}">{s}</span>'

GAME = "FMF2-Win64-Shipping.exe"
MOD = "FMF2"
OBJ = 0x1F4A86C2D80
HP = OBJ + 0x1A0

def title(active="Scan", proc=True):
    views = [("Scan", "crosshair"), ("Memory", "binary"), ("Pointers", "route")]
    tabs = "".join(
        f'<span class="tab {"on" if v == active else ""}{"" if proc else " off"}">{icon(i)}{v}</span>' for v, i in views)
    if proc:
        chip = (f'<div class="proc"><span class="dot"></span>{mono(GAME)}<span class="t3">48213</span>'
                f'<span class="t2">Proton, 64-bit</span>{icon("chevron-down", "t3")}</div>')
        speed = f'<span class="btn sm ghost">{icon("gauge")}Speed {mono("1.00×")}</span>'
    else:
        chip = f'<div class="proc t2">No process{icon("chevron-down", "t3")}</div>'
        speed = ""
    return (f'<header class="title"><span class="brand">{mark()}Stopar</span>{chip}<nav class="tabs">{tabs}</nav>'
            f'<span class="sp"></span>{speed}<div class="cmd">{icon("search")}<span class="sp">Go to address or command</span>{kbd("Ctrl K")}</div>'
            f'<div class="win"><span>{icon("minus")}</span><span>{icon("square")}</span><span>{icon("x")}</span></div></header>')

def status(keys, right=""):
    k = "".join(f"<span>{kbd(a)}{b}</span>" for a, b in keys)
    return f'<footer class="status">{k}<span class="sp"></span>{right}</footer>'

def page(name, body, css=""):
    out = (f'<!doctype html><html lang="en"><meta charset="utf-8"><title>Stopar: {name}</title>'
           f'<link rel="stylesheet" href="../style.css"><style>{css}</style><body>{body}</body></html>\n')
    (HERE / "screens" / f"{name}.html").write_text(out)

def table(cols, head, rows, cls=""):
    """rows: (classes, [cells]); a cell or header that starts with '>' is aligned to the right."""
    def cell(c): return f'<span class="r">{c[1:]}</span>' if c.startswith(">") else f"<span>{c}</span>"
    st = f'style="grid-template-columns:{cols}"'
    h = f'<div class="th {cls}" {st}>{"".join(map(cell, head))}</div>'
    return h + "".join(f'<div class="tr {c} {cls}" {st}>{"".join(map(cell, r))}</div>' for c, r in rows)

# ---------------------------------------------------------------- main screen

SCAN_ROWS = [  # address, value, previous, first, region
    (0x1F49C1187F4, "87", "100", "100", "heap"), (0x1F49C2A0B10, "87", "100", "100", "heap"),
    (0x1F49F7730C8, "87", "100", "100", "heap"), (0x1F4A1D04E60, "87", "100", "100", "heap"),
    (HP, "87", "100", "100", "heap"), (0x1F4A86C3518, "87", "100", "100", "heap"),
    (0x1F4A9002A94, "87", "100", "100", "heap"), (0x1F4B0E1C7A0, "86.4", "100", "100", "heap"),
    (0x1F4B0E1C7A4, "87", "100", "100", "heap"), (0x1F4B51D9038, "87", "100", "100", "heap"),
    (0x1F4C07FE2DC, "87", "100", "100", "heap"), (0x1F4C07FE330, "87", "100", "100", "heap"),
    (0x146B1C3A8, "87", "100", "100", "static"), (0x146B1C3B0, "87", "100", "100", "static"),
    (0x1F4C5510E48, "87", "100", "100", "heap"), (0x1F4C5510F08, "87", "100", "100", "heap"),
    (0x1F4C5A07714, "87", "100", "100", "heap"), (0x1F4C8D3B0E0, "87", "100", "100", "heap"),
]
def addr(a, cls=""):
    if 0x140000000 <= a < 0x150000000:
        return f'<span class="mono"><span class="t2">{MOD}</span><span class="ok">+{a - 0x140000000:X}</span></span>'
    h = f"{a:X}"
    return f'<span class="mono"><span class="t3">{h[:-6]}</span>{h[-6:]}</span>'
def thumb(top, height): return f'<i class="thumb" style="top:{top}px;height:{height}px"></i>'

def fbar(*items):
    chips = "".join(f'<span class="chk">{cb(on)}{t}{f" <span class=t3>{n}</span>" if n else ""}</span>' for t, n, on in items)
    return (f'<div class="fbar"><div class="in sm t3">{icon("list-filter")}Filter by address, value or module</div>{chips}</div>')

def results():
    rows = []
    for i, (a, v, p, f, reg) in enumerate(SCAN_ROWS):
        c = "sel" if a == HP else "hov" if i == 6 else ""
        raw = struct.pack("<f", float(v))
        i32, i16 = struct.unpack("<i", raw)[0], struct.unpack("<h", raw[:2])[0]
        rows.append((c, [addr(a), ">" + mono(v, "chg" if v == "86.4" else ""), ">" + mono(p, "t2"), ">" + mono(f"{i32}", "t3"),
                         ">" + mono(str(i16), "t3"), ">" + mono(str(raw[0]), "t3"),
                         f'<span class="t3 wide pl">{"FMF2 .data" if reg == "static" else f"heap {a & ~0xFFFFF:X}"}</span>']))
    t = table("112px 56px 64px 88px 60px 40px minmax(0,1fr)", ["Address", ">Float", ">Previous", ">4 Bytes", ">2 Bytes", ">Byte", '<span class="wide pl">Region</span>'], rows)
    return (f'<section class="panel results"><div class="ph"><h2>Results</h2><span class="t2">214</span><span class="sp"></span>'
            f'<span class="btn sm ghost">Types{icon("chevron-down")}</span><span class="btn sm">Add to table</span></div>'
            f'{fbar(("Hide self-changing", "1,906", True), ("Static only", "2", False))}<div class="body">{t}{thumb(30, 44)}</div></section>')

def scan():
    hist = [("Exact 100", "2,418,902", ""), ("Unchanged for 5 s", "61,377", "t2"), ("Exact 87", "214", "")]
    h = "".join(f'<div class="hrow{" on" if i == 2 else ""}"><span class="t3 mono">{i+1}</span><span>{a}</span><span class="mono r t2">{n}</span></div>'
                for i, (a, n, _) in enumerate(hist))
    return f'''<section class="panel scan"><div class="ph"><h2>Scan</h2><span class="sp"></span><span class="btn sm ghost">New scan</span></div>
<div class="body pad scanform">
<div class="seg"><span class="on">Value</span><span>Snapshots</span><span>Bytes</span></div>
<div class="field"><label>Value</label><div class="in focus mono">87<span class="caret"></span></div></div>
<div class="two"><div class="field"><label>Compare</label><div class="in"><span class="sp">Exact value</span>{icon("chevron-down","t3")}</div></div>
<div class="field"><label>Type</label><div class="in"><span class="sp">Float</span>{icon("chevron-down","t3")}</div></div></div>
<div class="row"><span class="btn pri sp">Next scan{kbd("Enter")}</span><span class="btn">{icon("undo-2")}Undo</span></div>
<div class="field opts"><label>Memory</label><div class="checks"><span class="chk">{cb(True)}Writable</span><span class="chk">{cb()}Executable</span>
<span class="chk">{cb(True)}Aligned to 4</span></div></div>
<div class="field hist"><label>Steps</label><div class="steps">{h}</div></div>
</div></section>'''

def address_table():
    rows = [
        ("", 0, "group", "Player", "", "", "", ""),
        ("sel cur", 1, True, "Health", f"P {HP:X}", "Float", "87", "acc"),
        ("", 1, False, "Armor", f"P {OBJ+0x1A8:X}", "Float", "42.5", "chg"),
        ("hov", 1, False, "Madness", f"P {OBJ+0x1C4:X}", "Float", "18", ""),
        ("", 0, "group", "Weapons", "", "", "", ""),
        ("", 1, True, "Shotgun shells", f"P {0x1F4A9E51C48:X}", "4 Bytes", "24", "acc"),
        ("", 1, False, "Revolver rounds", f"P {0x1F4A9E51C88:X}", "4 Bytes", "6", ""),
        ("", 1, "script", "No reload", "", "Auto Assembler", "enabled", "t2"),
        ("", 1, "bad", "No recoil", "", "Auto Assembler", "Pattern not found in FMF2", "err"),
        ("", 0, False, "Save slot name", "??", "String[32]", "Unreadable", "err"),
        ("", 0, "bad", "Weapon menu", "", "Lua script", "Needs createMenuItem, not supported", "chg"),
    ]
    out = []
    for c, d, st, name, a, ty, v, vc in rows:
        pad = f'style="padding-left:{d*18}px"'
        if st == "group":
            out.append((c, ["", f'<span class="row m" {pad}>{icon("chevron-down","t3")}{name}</span>', "", "", ""])); continue
        box = cb(st in (True, "script"), st == "bad")
        ptr = a.startswith("P ")
        aa = (addr(int(a[2:], 16)) + ' <span class="t3">pointer</span>') if ptr else mono(a, "err")
        lock = icon("lock", "acc") if st is True else ""
        val = f'<span class="row" style="justify-content:flex-end">{lock}{mono(v, vc) if vc != "err" and ty not in ("Auto Assembler", "Lua script") else f"<span class={vc!r}>{v}</span>"}</span>'
        out.append((c, [box, f'<span {pad}><span style="padding-left:22px">{name}</span></span>', aa, f'<span class="t2">{ty}</span>', ">" + val]))
    t = table("14px minmax(150px,1fr) 170px 110px minmax(180px,.7fr)", ["", "Description", "Address", "Type", ">Value"], out)
    return (f'<section class="panel addrs"><div class="ph"><h2>Address table</h2><span class="t2">forgive-me-father-2.CT</span>'
            f'<span class="btn sm ghost chg">1 entry not supported</span><span class="t2 wide">Lua running</span><span class="btn sm ghost wide">{icon("square")}Stop</span><span class="sp"></span><span class="btn sm ghost">{icon("plus")}Add</span>'
            f'<span class="btn sm ghost">{icon("code")}Script</span><span class="btn sm">Save{kbd("Ctrl S")}</span></div><div class="body">{t}</div></section>')

def obj_bytes():
    b = bytearray(0x200)
    def put(o, f, *v): struct.pack_into("<" + f, b, o, *v)
    put(0, "Q", 0x144D8E2F0); put(8, "II", 0x43, 0x1A07F); put(0x10, "Q", 0x1F4A2C61200); put(0x18, "Q", 0x5C1A0)
    put(0x190, "Q", 0x1F4A71B0040); put(0x198, "ff", 600.0, 1.0)
    put(0x1A0, "ffff", 87.0, 100.0, 42.5, 100.0); put(0x1B0, "II", 3, 0); put(0x1B8, "Q", 0x1F4A9E51C00)
    put(0x1C0, "ffff", 0.25, 18.0, 100.0, 0.0); put(0x1D0, "Q", 0x1F4A86C3400); put(0x1D8, "iI", -1, 0x3F800000)
    put(0x1E0, "ffff", 1204.5, -388.25, 96.0, 1.0)
    return bytes(b)

def inspector():
    raw = obj_bytes()[0x1A0:0x1A8]
    i32 = struct.unpack("<i", raw[:4])[0]; dbl = struct.unpack("<d", raw)[0]
    kv = [("Float", "87", ""), ("4 Bytes", f"{i32:,}", ""), ("Double", f"{dbl:.6g}", ""), ("Hex", raw[:4].hex(" ").upper(), "")]
    k = "".join(f'<span class="t2">{a}</span>{mono(b, "r")}' for a, b, _ in kv)
    w = [("23A7F56", "movss [rdi+1A0], xmm0", "14"), ("23A7F6B", "mov [rdi+1A0], 0", "1"), ("2C40E1D", "movss [rbx+1A0], xmm1", "3")]
    wr = "".join(f'<div class="wr{" on" if i==0 else ""}"><div class="row">{mono(MOD+"+"+a,"t2")}<span class="sp"></span>{mono(n+"×","t2")}</div>{mono(ins)}</div>' for i, (a, ins, n) in enumerate(w))
    near = [("+1A0", "87", "Health"), ("+1A4", "100", ""), ("+1A8", "42.5", "Armor"), ("+1AC", "100", ""), ("+1C4", "18", "Madness")]
    nr = "".join(f'<div class="nr mono"><span class="t3">{o}</span><span>{v}</span><span class="t2 ui">{n}</span></div>' for o, v, n in near)
    acts = [("Find what writes", "F6"), ("Find what accesses", "F5"), ("Find pointer paths", "F7"), ("Open in memory view", "Ctrl B")]
    ac = "".join(f'<div class="act"><span>{a}</span><span class="sp"></span>{kbd(b)}</div>' for a, b in acts)
    return f'''<section class="panel insp"><div class="ph"><h2>Health</h2><span class="sp"></span>{mono(f"{HP:X}","t2")}</div>
<div class="body"><div class="sec kv">{k}</div>
<div class="sec"><div class="lab">Pointer path</div><div class="path mono"><span>{MOD}+6A1B240</span><span class="t2">+38 +2B0 +1A0</span></div>
<div class="row t2 small">{icon("check","ok")}Resolved after 3 restarts</div></div>
<div class="sec nop"><div class="lab row" style="padding:0 12px">Written by<span class="sp"></span><span class="t3">recording</span></div>{wr}</div>
<div class="sec"><div class="lab">Nearby floats</div>{nr}</div>
<div class="sec nop acts">{ac}</div></div></section>'''

MAIN_CSS = '''
.grid{grid-template:minmax(0,1.32fr) minmax(0,1fr)/300px minmax(0,1fr) 312px;grid-template-areas:"s r i" "a a i"}
.scan{grid-area:s}.results{grid-area:r}.addrs{grid-area:a}.insp{grid-area:i}
.scanform{display:flex;flex-direction:column;gap:12px}.two{display:grid;grid-template-columns:1.35fr 1fr;gap:8px}.two>*{min-width:0}
.btn.sp{flex:1}.checks{display:grid;grid-template-columns:1fr 1fr;gap:8px 6px;font-size:12.5px;white-space:nowrap}
.fbar{height:36px;flex:none;display:flex;align-items:center;gap:14px;padding:0 12px 0 8px;border-bottom:1px solid var(--line);white-space:nowrap}.fbar .in{flex:1;max-width:300px}.pl{padding-left:12px}.steps{border:1px solid var(--line);border-radius:5px;overflow:hidden}
.hrow{display:grid;grid-template-columns:14px 1fr auto;gap:8px;padding:0 9px;height:26px;align-items:center;font-size:12.5px;border-bottom:1px solid var(--row-line)}
.hrow:last-child{border:0}.hrow.on{background:var(--raised)}
.sec{padding:12px;border-bottom:1px solid var(--line)}.sec.nop{padding:12px 0 0}.lab{font-size:12px;color:var(--text-2);margin-bottom:8px}
.path{display:grid;gap:2px;margin-bottom:8px}.small{font-size:12px}
.wr{padding:7px 12px;border-top:1px solid var(--row-line);display:grid;gap:2px}.wr.on{background:var(--hover)}
.nr{display:grid;grid-template-columns:44px 64px 1fr;height:22px;align-items:center}.ui{font-family:Inter}.acts{padding:4px 0!important;border:0}.act{display:flex;align-items:center;height:30px;padding:0 12px}
@media(max-width:1240px){.grid{grid-template:minmax(0,1.25fr) minmax(0,1fr)/272px minmax(0,1fr);grid-template-areas:"s r" "a a"}.insp,.wide{display:none}}
@media(max-height:760px){.opts,.hist>label{display:none}.scanform{gap:10px}}
'''
MAIN_KEYS = [("Enter", "Next scan"), ("Space", "Freeze"), ("F6", "What writes"), ("F2", "Edit value")]
def main_body():
    return (title() + f'<main class="grid">{scan()}{results()}{inspector()}{address_table()}</main>'
            + status(MAIN_KEYS, '<span>Scanned 3.1 GB in 0.42 s</span>'))
page("01-main", main_body(), MAIN_CSS)

# ---------------------------------------------------------------- memory view

ASM = """23A7F10|48 89 5C 24 08|mov|[rsp+08], rbx|
23A7F15|48 89 74 24 10|mov|[rsp+10], rsi|
23A7F1A|57|push|rdi|
23A7F1B|48 83 EC 30|sub|rsp, 30|
23A7F1F|48 89 CF|mov|rdi, rcx|
23A7F22|0F 29 74 24 20|movaps|[rsp+20], xmm6|
23A7F27|0F 28 F1|movaps|xmm6, xmm1|damage
23A7F2A|48 85 C9|test|rcx, rcx|
23A7F2D|74 55|je|FMF2+23A7F84|
23A7F2F|80 B9 B4 01 00 00 00|cmp|byte [rcx+1B4], 0|is dead
23A7F36|75 4C|jne|FMF2+23A7F84|
23A7F38|48 8B 01|mov|rax, [rcx]|
23A7F3B|FF 90 B0 07 00 00|call|[rax+7B0]|
23A7F41|84 C0|test|al, al|
23A7F43|74 3F|je|FMF2+23A7F84|
23A7F45|F3 0F 10 87 A0 01 00 00|movss|xmm0, [rdi+1A0]|
23A7F4D|0F 2F C6|comiss|xmm0, xmm6|
23A7F50|76 16|jbe|FMF2+23A7F68|
23A7F52|F3 0F 5C C6|subss|xmm0, xmm6|
23A7F56|F3 0F 11 87 A0 01 00 00|movss|[rdi+1A0], xmm0|writes Health
23A7F5E|48 89 F9|mov|rcx, rdi|
23A7F61|E8 D5 09 00 00|call|FMF2+23A893B|
23A7F66|EB 1C|jmp|FMF2+23A7F84|
23A7F68|0F 57 C0|xorps|xmm0, xmm0|
23A7F6B|C7 87 A0 01 00 00 00 00 00 00|mov|dword [rdi+1A0], 0|
23A7F75|C6 87 B4 01 00 00 01|mov|byte [rdi+1B4], 1|
23A7F7C|48 89 F9|mov|rcx, rdi|
23A7F7F|E8 18 0D 00 00|call|FMF2+23A8C9C|
23A7F84|48 8B 5C 24 40|mov|rbx, [rsp+40]|
23A7F89|48 8B 74 24 48|mov|rsi, [rsp+48]|""".splitlines()

def disasm():
    rh, rows, idx = 22, "", {}
    parsed = [l.split("|") for l in ASM]
    for i, p in enumerate(parsed): idx[p[0]] = i
    arrows, lane = "", 0
    for i, p in enumerate(parsed):
        m = re.fullmatch(r"FMF2\+([0-9A-F]+)", p[3])
        if p[2] in ("je", "jne", "jbe", "jmp") and m and m[1] in idx:
            j = idx[m[1]]; x = {8: 6, 10: 12, 14: 18, 17: 30, 22: 24}[i]
            y1, y2 = i * rh + 11, j * rh + 11
            col = "var(--text-2)" if i == 17 else "#4a4e57"
            arrows += f'<path d="M40 {y1}H{x}V{y2}H40" fill="none" stroke="{col}"/><path d="M36 {y2-3}l4 3l-4 3" fill="none" stroke="{col}"/>'
    for i, (a, by, op, args, com) in enumerate(parsed):
        cur = a == "23A7F56"
        args = html.escape(args)
        args = re.sub(r"(FMF2\+[0-9A-F]+)", r'<span class="acc">\1</span>', args)
        flow = "m" if op in ("call", "je", "jne", "jbe", "jmp") else ""
        rows += (f'<div class="dl{" sel" if cur else ""}"><span class="bp">{"<i></i>" if cur else ""}</span><span></span><span class="t2">{MOD}+{a}</span><span class="t3 by">{by}</span>'
                 f'<span class="{flow}">{op}</span><span class="ar">{args}</span><span class="com">{com}</span></div>')
    return f'<div class="dis mono"><svg class="arrows" width="44" height="{len(parsed)*rh}">{arrows}</svg>{rows}</div>'

def hexdump(lines=9):
    b, start = obj_bytes(), 0x180
    out = f'<div class="hx t3"><span>Address</span><span class="hb">{"".join(f"<i>{x:02X}</i>" for x in range(16))}</span><span>Text</span><span class="fl"><span class="r">Float +0</span><span class="r">+4</span><span class="r">+8</span><span class="r">+C</span></span></div>'
    for l in range(lines):
        o = start + l * 16
        chunk = b[o:o+16] if o + 16 <= len(b) else bytes(16)
        cells = "".join(f'<i class="{"hl" if 0x1A0 <= o+i < 0x1A4 else "chg" if 0x1A8 <= o+i < 0x1AC else "t3" if v == 0 else ""}">{v:02X}</i>' for i, v in enumerate(chunk))
        txt = html.escape("".join(chr(v) if 32 <= v < 127 else "." for v in chunk))
        fl = "".join(f'<span class="r {"t3" if v == 0 or abs(v) < 1e-3 or abs(v) > 1e7 or v != v else "chg" if o + 4*i == 0x1A8 else ""}">{"·" if v != v or abs(v) > 1e7 or 0 < abs(v) < 1e-3 else f"{v:g}"}</span>' for i, v in enumerate(struct.unpack("<4f", chunk)))
        out += f'<div class="hx"><span class="t2">{OBJ+o:X}</span><span class="hb">{cells}</span><span class="t2">{txt}</span><span class="fl">{fl}</span></div>'
    return f'<div class="mono hex">{out}</div>'

def memory():
    hits = [("sel cur", "23A7F56", "movss [rdi+1A0], xmm0", "14"), ("", "23A7F6B", "mov [rdi+1A0], 0", "1"), ("", "2C40E1D", "movss [rbx+1A0], xmm1", "3")]
    ht = table("96px minmax(0,1fr) 34px", ["Address", "Instruction", ">Hits"],
               [(c, [mono("+" + a, "t2"), mono(i), ">" + mono(n)]) for c, a, i, n in hits])
    regs = [("rax", "1"), ("rbx", "1F4A71B0040"), ("rcx", f"{OBJ:X}"), ("rdx", "0"), ("rsi", "1F4C5510E00"), ("rdi", f"{OBJ:X}"), ("rbp", "8FF1D0"), ("rsp", "8FF0A0"),
            ("r8", "2"), ("r9", "1F4A9E51C00"), ("r10", "0"), ("r11", "246"), ("r12", "0"), ("r13", "1F4A2C61200"), ("r14", "FFFFFFFF"), ("r15", "0")]
    rg = "".join(f'<span class="t3">{a}</span><span class="{"acc" if a == "rdi" else "t3" if b == "0" else ""}">{b}</span>' for a, b in regs)
    K = lambda x: f'<span class="acc">{x}</span>'
    C = lambda x: f'<span class="t3">{x}</span>'
    code = [K("[ENABLE]"), f'{K("aobscanmodule")}(hit,$process,F30F5CC6F30F1187)', f'{K("alloc")}(mem, 64, hit)', f'{K("registersymbol")}(hit)', "",
            "mem:", f'  xorps xmm6, xmm6   {C("// no damage")}', "  subss xmm0, xmm6", "  movss [rdi+1A0], xmm0", "  jmp back", "", "hit:", "  jmp mem", "  nop 7", "back:", "", K("[DISABLE]"), "hit:", "  db F3 0F 5C C6 F3 0F 11 87 A0 01 00 00"]
    sc = "".join(f'<div><span class="t3 ln">{i+1}</span>{l}</div>' for i, l in enumerate(code))
    return (title("Memory") + f'''<main class="grid">
<section class="panel dp"><div class="ph"><h2>Disassembly</h2><div class="in sm mono" style="width:210px">{MOD}+23A7F56</div><span class="sp"></span>
<span class="btn sm ghost">{icon("code")}Assemble{kbd("Ctrl A")}</span><span class="btn sm">Create script{kbd("Ctrl I")}</span></div><div class="body">{disasm()}</div></section>
<section class="panel hits"><div class="ph"><h2>Writes to Health</h2><span class="t2">18 hits</span><span class="sp"></span><span class="btn sm">Stop</span></div><div class="body">{ht}</div></section>
<section class="panel regs"><div class="ph"><h2>Registers</h2><span class="t2 only-s">Script</span><span class="sp"></span><span class="t3">thread 48260</span></div><div class="body pad mono"><div class="rg">{rg}</div>
<div class="rg one"><span class="t3">xmm0</span><span>87</span><span class="t3">xmm6</span><span>13</span></div></div></section>
<section class="panel scr"><div class="ph"><h2>Script</h2><span class="t2">No damage</span><span class="sp"></span><span class="btn sm pri">Enable{kbd("Ctrl Enter")}</span></div><div class="body mono code">{sc}</div></section>
<section class="panel hexp"><div class="ph"><h2>Memory</h2><div class="in sm mono" style="width:130px">{OBJ+0x180:X}</div><span class="t3">heap, read/write</span><span class="sp"></span>
<span class="btn sm ghost">Bytes and floats{icon("chevron-down")}</span></div><div class="body">{hexdump()}</div></section></main>'''
            + status([("G", "Go to address"), ("F9", "Breakpoint"), ("Alt ←", "Back"), ("Ctrl E", "Edit bytes")], "<span>Reading live</span>"))
page("02-memory", memory(), '''
.grid{grid-template:minmax(0,1fr) minmax(0,1fr) 256px/minmax(0,1fr) 372px;grid-template-areas:"d h" "d r" "d s" "x s"}.scr{grid-area:s}.code{padding:8px 0;white-space:pre;line-height:19px}.ln{display:inline-block;width:32px;text-align:right;margin-right:12px}.only-s{display:none}
.dp{grid-area:d}.hits{grid-area:h}.regs{grid-area:r}.hexp{grid-area:x}.grid{grid-template-rows:140px 286px minmax(0,1fr) 258px}
.dis{position:relative}.arrows{position:absolute;left:24px;top:0}
.dl{display:grid;grid-template-columns:14px 44px 108px 218px 60px 190px minmax(0,1fr);column-gap:8px;height:22px;align-items:center;padding-left:8px;white-space:nowrap}
.dl>*{overflow:hidden;text-overflow:ellipsis}.dl.sel{background:var(--selected)}.com{color:var(--text-2);font-family:Inter}.bp i{display:block;width:8px;height:8px;border-radius:4px;background:var(--error);margin:0 auto}
.rg{display:grid;grid-template-columns:34px 1fr 34px 1fr;gap:5px 8px}.rg.one{margin-top:12px;padding-top:12px;border-top:1px solid var(--line)}
.hx{display:grid;grid-template-columns:92px 400px 122px minmax(0,1fr);gap:16px;height:22px;align-items:center;padding:0 12px}.hb{display:grid;grid-template-columns:repeat(16,1fr)}.hb i{font-style:normal;text-align:center}.hb i:nth-child(8){margin-right:6px}
.fl{display:grid;grid-template-columns:repeat(4,1fr);gap:8px}.hl{background:var(--accent);color:var(--accent-ink)}
@media(max-width:1240px){.grid{grid-template-areas:"d h" "d r" "x r";grid-template-columns:minmax(0,1fr) 300px;grid-template-rows:140px minmax(0,1fr) 180px}.scr,.fl{display:none}.only-s{display:inline}.hx{grid-template-columns:92px 400px 122px}.hits .th,.hits .tr{column-gap:8px;grid-template-columns:62px minmax(0,1fr) 26px!important}.dl{grid-template-columns:14px 44px 104px 56px 190px minmax(0,1fr)}.by{display:none}.dis{margin-top:-220px}.rg{grid-template-columns:34px 1fr}.rg.one{display:none}}
''')

# ---------------------------------------------------------------- pointer scan

def pointers():
    paths = [("6A1B240", "38 2B0 1A0", "3/3", HP, 1), ("6A1B240", "38 2B8 0 1A0", "3/3", HP, 0), ("69F07C8", "0 A0 338 1A0", "3/3", HP, 0),
             ("69F07C8", "0 A0 338 250 -30", "3/3", HP, 0), ("6A40118", "118 38 2B0 1A0", "3/3", HP, 0), ("6A40118", "118 38 2B8 0 1A0", "3/3", HP, 0),
             ("6C7D9E0", "10 48 2A0 1A0", "2/3", 0, 0), ("6C7D9E0", "10 50 8 2A0 1A0", "2/3", 0, 0), ("66B2F58", "78 20 1F8 1A0", "2/3", 0, 0),
             ("66B2F58", "78 20 1F8 A8 F8", "1/3", 0, 0), ("6D01A30", "8 C0 18 2B0 1A0", "1/3", 0, 0), ("6D01A30", "8 C8 0 2B0 1A0", "1/3", 0, 0)]
    import random; rnd = random.Random(7)
    good = [p for p in paths if p[2] == "3/3"]
    for k in range(20):
        o = [rnd.choice("8 10 18 20 28 38 40 58 A0 C0 118 1F8 250".split()) for _ in range(rnd.choice([1, 2, 3]))] + ["2B0", "1A0"]
        good.append((f"{0x66B2F58 + rnd.randrange(0, 0x65E000, 8):X}", " ".join(o), "3/3", HP, 0))
    rows = []
    for i, (b, o, _, a, cur) in enumerate(good):
        off = o.split(); pct = 100 if i < 9 else 100 - (i - 8) * 2
        rows.append(("sel cur" if cur else "hov" if i == 3 else "", [addr(0x140000000 + int(b, 16))] + [mono(off[k] if k < len(off) else "") for k in range(5)]
                     + [">" + mono(f"{pct} %", "" if pct == 100 else "t2"), '<span class="pl">' + addr(a) + "</span>", mono("87")]))
    t = table("104px repeat(5,52px) 60px 122px minmax(0,1fr)", ["Base", "Offset 1", "Offset 2", "Offset 3", "Offset 4", "Offset 5", ">Stable", '<span class="pl">Points to</span>', "Value"], rows)
    chain = [(f"{MOD}+6A1B240", "1F4A2C60E80", "+38"), ("1F4A2C60EB8", "1F4A71AFC10", "+2B0"), ("1F4A71AFEC0", f"{OBJ:X}", "+1A0"), (f"{HP:X}", "87", "")]
    ch = ""
    for i, (a, v, o) in enumerate(chain):
        last = not o
        ch += f'<div class="node{" last" if last else ""}"><div class="mono t2">{a}</div><div class="mono">{"= " if last else ""}{v}</div></div>'
        if o: ch += f'<div class="hop mono">{o}{icon("arrow-right","t3")}</div>'
    steps = [("done", "Scan for paths", "214,903 found"), ("done", "Restart the game", "new process 48213"), ("done", "Find Health again", f"{HP:X}"), ("done", "Remove broken paths", "412 left")]
    ss = "".join(f'<div class="step"><span class="num">{icon("check")}</span><span>{a}</span><span class="t2 {"mono" if n[0] == "1" and "F4" in n else ""}">{n}</span></div>' for _, a, n in steps)
    past = [("Restart 1", "6,118 left"), ("Restart 2", "931 left"), ("Restart 3", "412 left")]
    ps = "".join(f'<div class="hrow"><span></span><span>{a}</span><span class="t2">{n}</span></div>' for a, n in past)
    return title("Pointers") + f'''<main class="grid">
<section class="panel cfg"><div class="ph"><h2>Find pointer paths</h2><span class="sp"></span><span class="btn sm ghost">Start over</span></div>
<div class="body"><div class="tgt row"><span class="m">Health</span><span class="sp"></span>{mono(f"{HP:X}","t2")}</div>{ss}
<div class="past"><div class="steps">{ps}</div></div></div>
<div class="pf form"><div class="t2">Restart once more to drop unstable paths. Stopar notices the new process and asks for the new address.</div>
<span class="btn pri focusb">I will restart the game{kbd("Enter")}</span><span class="btn">Use the best path</span></div></section>
<section class="panel res"><div class="ph"><h2>Paths</h2><span class="t2">412</span><span class="t3">most stable first</span><span class="sp"></span><span class="btn sm">Add to table</span></div>
{fbar(("Up to 3 offsets", "38", False), ("Show removed", "214,491", False))}<div class="body">{t}{thumb(30, 36)}</div></section>
<section class="panel chain"><div class="ph"><h2>Selected path</h2><span class="sp"></span><span class="t2">Led to Health after 3 of 3 restarts</span></div><div class="body chainb">{ch}</div></section>
</main>''' + status([("Enter", "Continue"), ("Tab", "Next panel"), ("Ctrl T", "Add path to table")], "<span>9.8 M pointers mapped in 1.9 s</span>")
page("03-pointer-scan", pointers(), '''
.grid{grid-template:minmax(0,1fr) 108px/300px minmax(0,1fr);grid-template-areas:"c r" "c h"}.cfg{grid-area:c}
.tgt{height:40px;padding:0 12px;border-bottom:1px solid var(--line)}.step{display:grid;grid-template-columns:18px 1fr auto;gap:10px;align-items:center;height:36px;padding:0 12px}
.num{width:18px;height:18px;border-radius:9px;border:1px solid var(--ok);color:var(--ok);display:grid;place-items:center}.num svg.i{width:10px;height:10px;stroke-width:3}
.past{padding:8px 12px}.steps{border:1px solid var(--line);border-radius:5px;overflow:hidden}.hrow{display:grid;grid-template-columns:17px 1fr auto;gap:0 10px;height:28px;align-items:center;padding:0 9px 0 0;border-bottom:1px solid var(--row-line)}.hrow:last-child{border:0}
.fbar{height:36px;flex:none;display:flex;align-items:center;gap:14px;padding:0 12px 0 8px;border-bottom:1px solid var(--line);white-space:nowrap}.fbar .in{flex:1;max-width:300px}.pl{padding-left:12px}
.focusb{outline:1px solid var(--text);outline-offset:1px}.res{grid-area:r}.chain{grid-area:h}
.form{display:flex;flex-direction:column;gap:12px}.pf.form{padding:12px;gap:10px}.two{display:grid;grid-template-columns:1fr 1fr;gap:8px}.btn.sp{flex:1}
.sess{padding:9px 12px;border-bottom:1px solid var(--row-line);display:grid;gap:2px}.sess .mono{padding-left:22px}
.chainb{display:flex;align-items:center;padding:0 12px;gap:10px}.node{border:1px solid var(--line-strong);border-radius:5px;padding:6px 10px;background:var(--raised);white-space:nowrap}.node.last{border-color:var(--accent)}
.hop{display:flex;align-items:center;gap:6px;color:var(--text-2)}
@media(max-width:1240px){.chainb{gap:6px}.node{padding:6px 7px}.node .mono,.hop{font-size:11px}}
''')

# ---------------------------------------------------------------- process picker and empty state

PROCS = [("sel cur", GAME, "Forgive Me Father 2", "Proton, 64-bit", "48213", "4.2 GB", "Ready", "ok"),
         ("", "SIGNALIS.exe", "SIGNALIS", "Proton, 64-bit", "51877", "1.1 GB", "Ready", "ok"),
         ("", "game.exe", "Mafia II", "Wine, 32-bit", "52340", "812 MB", "Needs access", "chg"),
         ("", "hl2_linux", "Half-Life MMod", "Native, 32-bit", "53102", "640 MB", "Needs access", "chg"),
         ("", "example-online.exe", "Example Online", "Proton, 64-bit", "53988", "3.0 GB", "Anti-cheat, ban risk", "chg")]
def picker():
    rows = [(c, [f'<span class="nm"><span class="m">{t}</span> {mono(e,"t3")}</span>', f'<span class="t2">{k}</span>', ">" + mono(p, "t2"), ">" + mono(m, "t2"), f'<span class="{sc}">{s}</span>'])
            for c, e, t, k, p, m, s, sc in PROCS]
    t = table("minmax(0,1fr) 104px 48px 58px 176px", ["Process", "Runtime", ">PID", ">Memory", "Access"], rows)
    return f'''<div class="scrim"></div><div class="dlg pick"><div class="ph big">{icon("search","t3")}<span class="caret" style="margin:0 -7px 0 0"></span><span class="t3">Search by game, file or PID</span><span class="sp"></span></div>
<div class="row filt"><div class="seg" style="width:250px"><span class="on">Games</span><span>Windows</span><span>All</span></div><span class="sp"></span><span class="t3">5 of 412 processes</span></div>
{t}<div class="sp"></div><div class="pf row"><span class="t2">Opening attaches without pausing the game.</span><span class="sp"></span><span class="btn">Cancel{kbd("Esc")}</span><span class="btn pri">Open{kbd("Enter")}</span></div></div>'''
PICK_CSS = '''.pick{width:760px;height:372px;top:120px}.ph.big{height:46px}.ph.big .caret{margin:0}.filt{padding:8px 12px;border-bottom:1px solid var(--line)}.pick .tr{height:32px}.dim{color:var(--text-3)}'''

def empty_body():
    games = "".join(f'<div class="g{" sel cur tr" if i == 0 else ""}"><div><div class="m">{t}</div><div class="mono t3">{e}</div></div><span class="t2">{k}</span><span class="{sc}">{s}</span></div>'
                    for i, (_, e, t, k, p, m, s, sc) in enumerate(PROCS[:4]))
    rec = [("forgive-me-father-2.CT", "Today 21:20", "11 entries, game is running"), ("signalis.CT", "28 Dec", "14 entries, game is running"), ("mafia2-money.CT", "12 Dec", "3 entries, game is running"), ("sprawl.CT", "2 Dec", "22 entries")]
    rc = "".join(f'<div class="g two"><div><div class="mono">{a}</div><div class="t3">{n}</div></div><span class="t2">{d}</span></div>' for a, d, n in rec)
    return title("", False) + f'''<main class="grid">
<section class="panel rt"><div class="ph"><h2>I have a cheat table</h2></div><div class="body">{rc}</div>
<div class="pf row"><span class="t2">Or drop a .CT file here.</span><span class="sp"></span><span class="btn">{icon("folder")}Open table{kbd("Ctrl O")}</span></div></section>
<section class="panel gm"><div class="ph"><h2>I want to find a value</h2><span class="sp"></span><span class="t3">launchers hidden</span></div><div class="body">{games}</div>
<div class="pf row"><span class="btn ghost" style="margin-left:-7px">All processes{kbd("Ctrl P")}</span><span class="sp"></span><span class="btn pri">Start scanning{kbd("Enter")}</span></div></section>
<section class="panel ac"><div class="acb row">{icon("triangle-alert","chg")}<span>Native and plain Wine games need your password, because the system keeps programs from reading each other.</span><span class="sp"></span><span class="btn sm">Allow for this session</span></div></section>
</main>''' + status([("↑ ↓", "Select"), ("Tab", "Other panel"), ("Enter", "Open"), ("Ctrl K", "Commands")])
page("04-process-picker", main_body() + picker(), MAIN_CSS + PICK_CSS)
page("05-empty", empty_body(), '''
.grid{flex:none;width:min(1060px,100%);margin:auto;grid-template:auto auto/minmax(0,1fr) minmax(0,1.25fr);grid-template-areas:"t g" "a a"}.gm{grid-area:g}.rt{grid-area:t}.ac{grid-area:a}
.g{display:grid;grid-template-columns:minmax(0,1fr) 104px 96px;gap:12px;align-items:center;height:52px;padding:0 12px;border-bottom:1px solid var(--row-line)}.g:last-child{border:0}.g.two{grid-template-columns:minmax(0,1fr) auto}
.acb{height:44px;padding:0 8px 0 12px}
''')

# ---------------------------------------------------------------- command palette (extra)

def palette():
    items = [("Find what writes to Health", "Debugger", "F6"), ("Find what accesses Health", "Debugger", "F5"), ("Find pointer paths to Health", "Pointers", "F7"),
             ("Find code pattern", "Scan", "Ctrl Shift F"), ("Find text in memory", "Scan", "")]
    it = "".join(f'<div class="pi{" sel cur tr" if i == 0 else ""}"><span>{a.replace("Find", "<b>Find</b>").replace("find", "<b>find</b>")}</span><span class="t3">{g}</span><span class="sp"></span>{kbd(k) if k else ""}</div>' for i, (a, g, k) in enumerate(items))
    return f'''<div class="scrim"></div><div class="dlg pal"><div class="ph big">{icon("search","t3")}<span>find</span><span class="caret" style="margin-left:-7px"></span></div>{it}</div>'''
page("06-command-palette", main_body() + palette(), MAIN_CSS + '''.pal{width:600px;top:96px;padding-bottom:6px}.ph.big{height:46px;margin-bottom:6px}
.pi{display:flex!important;align-items:center;gap:10px;height:34px!important;padding:0 12px}.pi b{font-weight:600;color:var(--accent)}''')

# ---------------------------------------------------------------- snapshot groups (extra)

def snapshots():
    def grp(name, note, snaps, on):
        r = "".join(f'<div class="hrow"><span class="t3 mono">{i+1}</span><span>{t}</span><span class="mono t2">{z}</span></div>' for i, (t, z) in enumerate(snaps))
        return f'<div class="field"><label class="row"><span class="m" style="color:var(--text)">{name}</span><span>{note}</span><span class="sp"></span>{kbd("Ctrl 1" if on else "Ctrl 2")}</label><div class="steps">{r}</div></div>'
    form = f'''<section class="panel scan"><div class="ph"><h2>Scan</h2><span class="sp"></span><span class="btn sm ghost">New scan</span></div><div class="body pad scanform">
<div class="seg"><span>Value</span><span class="on">Snapshots</span><span>Bytes</span></div>
{grp("Before", "not hit yet", [("21:31:04", "1.2 GB"), ("21:31:09", "1.2 GB"), ("21:31:15", "1.2 GB")], True)}
{grp("After", "took damage", [("21:31:22", "1.2 GB"), ("21:31:27", "1.2 GB")], False)}
<div class="field"><label>Keep addresses that are</label><div class="in"><span class="sp">Same in group, lower after</span>{icon("chevron-down","t3")}</div></div>
<div class="row"><span class="btn pri sp">Compare{kbd("Enter")}</span><span class="btn">{icon("undo-2")}Undo</span></div></div></section>'''
    data = [(HP, "100", "87"), (0x1F4A86C3518, "100", "87"), (0x1F4B0E1C7A4, "100", "87"), (0x146B1C3A8, "100", "87"), (0x1F4C5510E48, "1", "0.87"), (0x1F4C5510F08, "1", "0.87"),
            (0x1F4C8D3B0E0, "250", "237"), (0x1F49F20C4D8, "4", "3"), (0x1F4A1D90B14, "0.5", "0.435"), (0x1F4D00718F0, "320", "278.4")]
    rows = [("sel" if a == HP else "", [addr(a)] + [">" + mono(b, "t2")] * 3 + [">" + mono(c)] * 2 + [f'<span class="t2" style="padding-left:16px">{n}</span>'])
            for (a, b, c), n in zip(data, ["Health", "", "", "", "same value as a fraction", "same value as a fraction", "", "", "", ""])]
    t = table("112px 62px 62px 62px 62px 62px minmax(0,1fr)", ["Address", ">Before 1", ">Before 2", ">Before 3", ">After 1", ">After 2", '<span style="padding-left:16px">Note</span>'], rows)
    res = (f'<section class="panel results"><div class="ph"><h2>Results</h2><span class="t2">10</span><span class="t3 wide">48,112 changed within a group</span><span class="sp"></span>'
           f'<span class="btn sm">Add to table</span></div><div class="body">{t}</div></section>')
    return title() + f'<main class="grid">{form}{res}{inspector()}{address_table()}</main>' + status([("Ctrl 1", "Snapshot before"), ("Ctrl 2", "Snapshot after"), ("Enter", "Compare")], "<span>5 snapshots, 1.9 GB on disk</span>")
page("07-snapshots", snapshots(), MAIN_CSS + ".scanform .field>label{white-space:nowrap}@media(max-height:760px){.grid{grid-template-rows:398px minmax(0,1fr)}}")

# ---------------------------------------------------------------- consent to Lua from a table

def consent():
    K = lambda x: f'<span class="acc">{x}</span>'
    code = [f'{K("getAutoAttachList")}().add("{GAME}")', f'local list = {K("getAddressList")}()', "", f'local t = {K("createTimer")}(nil)', "t.Interval = 200", "t.OnTimer = function()",
            '  local hp = list.getMemoryRecordByDescription("Health")', f'  if {K("readFloat")}(hp.CurrentAddress) &lt; 20 then', f'    {K("writeFloat")}(hp.CurrentAddress, 100)', "  end", "end"]
    sc = "".join(f'<div><span class="t3 ln">{i+1}</span>{l}</div>' for i, l in enumerate(code))
    uses = [("Reads and writes game memory", "readFloat, writeFloat"), ("Adds code to the game", "autoAssemble"), ("Runs repeatedly", "createTimer"), ("Attaches to a process", "getAutoAttachList")]
    us = "".join(f'<div class="use"><span>{a}</span><span class="mono t3">{b}</span></div>' for a, b in uses)
    return f'''<div class="scrim"></div><div class="dlg ask"><div class="ph big"><h2>Run Lua scripts from this table?</h2><span class="sp"></span><span class="mono t2">forgive-me-father-2.CT</span></div>
<div class="cols"><div class="uses"><div class="lab">What the scripts use</div>{us}
<div class="lab" style="margin-top:14px">Blocked</div><div class="t2">Files, network and system commands</div></div>
<div class="src"><div class="row lab"><span>Table script</span><span class="sp"></span><span class="t3">1 of 2</span>{icon("chevron-right","t3")}</div><div class="mono code">{sc}</div></div></div>
<div class="warn row">{icon("triangle-alert","chg")}<span>Code added to the game is not blocked. It can do anything your account can, so run only tables you trust.</span></div>
<div class="pf row"><span class="chk">{cb()}Remember until the file changes</span><span class="sp"></span><span class="btn">Run scripts</span><span class="btn pri">Open without Lua{kbd("Enter")}</span></div></div>'''
page("08-lua-consent", main_body().replace("Lua running", "Lua not running").replace(f'<span class="btn sm ghost wide">{icon("square")}Stop</span>', "") + consent(), MAIN_CSS + '''.ask{width:820px;top:120px}.ph.big{height:46px;padding-right:14px}
.cols{display:grid;grid-template-columns:300px minmax(0,1fr)}.uses{padding:12px;border-right:1px solid var(--line)}.use{display:grid;gap:1px;padding:6px 0}.src{padding:12px 0 12px 12px;min-width:0}.src .lab{padding-right:12px}
.code{white-space:pre;line-height:19px;overflow:hidden}.ln{display:inline-block;width:18px;text-align:right;margin-right:12px}.warn{border-top:1px solid var(--line);padding:10px 12px}''')
