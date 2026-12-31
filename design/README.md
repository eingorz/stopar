# Návrh UI

`screens/*.html` jsou statické mockupy, `png/` jejich snímky v 1440×900 a 1100×700. `./shots.sh` vše přegeneruje (Python, Firefox; ikony Lucide bere z cargo cache po sestavení spiku). Data jsou smyšlená. UI je anglicky.

| Obrazovka | Co ukazuje |
|---|---|
| 01-main | sken, výsledky s filtrem a více typy hodnoty vedle sebe, tabulka adres, detail |
| 02-memory | disassembler, zápisy, registry, Auto Assembler, hex |
| 03-pointer-scan | průvodce: sken, restart hry, vyřazení neplatných, řazení podle stability |
| 04-process-picker | výběr procesu a stav přístupu |
| 05-empty | start bez procesu, dvě cesty: otevřít tabulku nebo najít hodnotu |
| 08-lua-consent | dotaz před spuštěním Lua z tabulky, výchozí je bez Lua |
| 06-command-palette, 07-snapshots | navíc: příkazy a porovnání skupin snapshotů |

Vše je v jednom okně s panely, které si pamatuje rozložení. Barvy mají pevný význam: modrá je focus, výběr, hlavní akce a freeze; jantarová změna nebo varování; červená chyba a breakpoint; zelená statická adresa a stav v pořádku. Vybraný řádek v panelu bez focusu je šedý. Pod 1240 px se skryje detail adresy a hledání se zmenší na ikonu.

Prvky odpovídají GPUI: `DataTable`, `Input`, `Select`, `Checkbox`, `Dialog`, `Command`, `Kbd`, grid layout. Vlastní kreslení potřebuje disassembler se šipkami skoků a hex view. Písma Inter a JetBrains Mono (OFL) jsou v `assets/fonts`.

`logo/` obsahuje čtyři varianty loga (A až D), přehled je v `logo/overview.png`. Přegeneruje je `logo/build.py` (potřebuje fontTools).
