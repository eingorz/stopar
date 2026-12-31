# Stopar: specifikace v1

Nativní linuxový memory scanner a debugger pro singleplayer hry, nativní i přes Wine/Proton. Rust, licence MIT. Vzhled je v [design/](design/README.md).

**Rozsah v1:** skenování, tabulky `.CT`, freeze, pointer scan, disassembler, „find what writes/accesses", Auto Assembler, speedhack. Navíc porovnání skupin snapshotů, vyřazení samovolně kolísajících adres a automatické dohledání base address a pointeru.
**Později:** Lua API, plný debugger, Structure Dissect, Mono/IL2CPP, trainery, ceserver, tabulky pro git diff.
**Nikdy:** DBVM, windowsový kernel driver, obcházení anti-cheatu. Proces se známým anti-cheatem Stopar neotevře.

**Priority z průzkumu stížností:** nástroj se musí spustit, najít hodnotu pod Protonem a nikdy nezmrazit hru. Nativní Cheat Engine pro Linux už existuje (uzavřený trial), Stopar se proto liší otevřeným kódem, podporou `.CT` a Protonem v základu.

**Hotovo, když:**
1. `cargo test` projde postup od skenu po injection a speedhack na testovacím programu, nativně i přes Wine.
2. Tabulka `.CT` z Cheat Enginu se otevře, funguje a uloží beze ztráty dat.
3. Stejný postup jde naklikat v UI na Forgive Me Father 2 přes Proton, doložený screenshoty.

## UI: GPUI

Doporučuji `gpui-kit` 1.2.0 (longbridge, dříve gpui-component), který připíná `gpui` 0.3.0. Oba mají licenci Apache-2.0, slučitelnou s MIT; ve stromu závislostí není GPL.

[Spike](spikes/gpui/README.md) na tomto stroji běží nativně na Waylandu a RTX 5070 Ti: 100 000 řádků, filtr, zkratky, asi 205 MB RAM. Medián byl 5,55 ms na snímek ve třech bězích (180 Hz) a 16,69 ms v posledním (60 Hz); příčinu rozdílu jsem neověřil, nejspíš jiný monitor. Omezení: API se rychle mění (tři vydání gpui-kit za prosinec), proto verze připínáme přesně. Okno bez focusu má výchozí limit 30 fps. Záloha je `egui` (MIT/Apache-2.0), snazší, ale s horší typografií.

## Architektura

| Crate | Obsah |
|---|---|
| `stopar-core` | sken, snapshoty, pointer scan, typy hodnot; bez UI a bez syscallů |
| `stopar-target` | procesy, mapy paměti, čtení a zápis, breakpointy, moduly PE a ELF |
| `stopar-asm` | disassembler (`iced-x86`, MIT), parser a překlad Auto Assembleru |
| `stopar-table` | `.CT`, bezztrátové úpravy |
| `stopar-inject` | alokace v cíli, hooky, speedhack payloady |
| `stopar-helper` | malý privilegovaný proces s úzkým protokolem |
| `stopar` | UI v GPUI |

Sken běží paralelně po blocích na pozadí, výsledky leží v `mmap` souborech a UI čte jen viditelné řádky. Keystone (GPL-2.0) nepoužijeme; Auto Assembler skládá instrukce přes `iced-x86`, textový parser je vlastní.

## Proton jako základ

- **Skutečný proces hry:** projdeme strom procesů launcheru (Steam, Heroic, Lutris) a vybereme ten, který má v paměti herní `.exe`. Pomocné procesy Wine a launcheru skryjeme; při nejasnosti nabídneme výběr.
- **Vlastní seznam modulů:** skládá se z `/proc/pid/maps`, PE hlaviček v paměti a seznamu loaderu v PEB, 32bit i 64bit. Nespoléhá na Windows API, které u 32bit her pod Wine vracelo prázdný seznam. Díky tomu funguje `game.exe+offset`.
- **Prázdný sken** nikdy neskončí jen nulou: UI řekne, kolik paměti se přečetlo, co selhalo, a navrhne jiný typ hodnoty.

## Práva ke čtení paměti

S `ptrace_scope=1` smí proces otevřít cizí paměť k zápisu jen svým potomkům, nebo s `CAP_SYS_PTRACE` v user namespace cíle.

| Možnost | Hodnocení |
|---|---|
| Přímý přístup | Podle zdrojáků kernelu projde u procesu v user namespace, který založil stejný uživatel. To má být případ Protonu ve Steam Runtime. **Neověřeno.** |
| **Polkit helper** | **Doporučeno.** Heslo jednou za relaci, práva drží jen malý proces, systém se nemění. |
| `cap_sys_ptrace` na binárce | Bez hesla, ale kdokoli pod stejným uživatelem může program zneužít ke čtení cizích procesů. |
| Spuštění hry přes `stopar run` | Bez roota, hra je potomek. Dobrá alternativa přes Steam launch options, nejde připojit k běžící hře. |
| `ptrace_scope=0` | Oslabí celý systém. Stopar to nikdy neudělá ani nenabídne. |

Postup: nejdřív zkusit přímý přístup, při `EPERM` nabídnout helper. Helper ověří, že cíl patří volajícímu uživateli, otevře `/proc/pid/mem` a předá file descriptor přes unix socket. Ptrace operace dělá sám. UI nikdy neběží jako root.

## Breakpointy a injection

- **Find what writes/accesses:** hardware watchpoint přes `perf_event_open`, který hru nezastavuje. Kernel u něj vyžaduje jen právo ke čtení, Yama ho tedy neomezuje. Ukazuje adresu za instrukcí, předchozí se dohledá disassemblerem. Nejvýš 4 najednou, po 8 bajtech. Záloha jsou debug registry přes ptrace.
- **Wine:** `wineserver` používá ptrace také a proces může mít jen jeden tracer. Proto se připojujeme krátce a hned odpojujeme.
- **Bezpečné odpojení:** tracer je helper, ne UI. Před každým zásahem si zapíše původní bajty a stav registrů. Při chybě, timeoutu nebo pádu UI vrátí bajty, vymaže debug registry, odpojí se a hru pustí dál. `perf` watchpointy zruší kernel sám. Pro pád samotného helperu drží záznam i hlídací proces. `PTRACE_O_EXITKILL` nepoužíváme. Test: `kill -9` UI i helperu během breakpointu, program musí běžet dál.
- **32bit:** nové Wine (WoW64) spouští 32bit hru v 64bit procesu. Bitovost bereme z PE hlavičky a selektoru `CS`, ne z ELF.
- **Injection:** zastavit vlákna, spustit `mmap` v cíli, zapsat kód, přepsat instrukce a vlákna pustit. Kód alokujeme do ±2 GB od hooku, u 32bit pod 4 GB. Na nových verzích Wine nemusí být u modulu volno. Pak zkusíme nevyužité místo v modulu, potom absolutní skok (14 bajtů, přesune víc instrukcí). Když nevyjde nic, skript se nezapne a řekne proč. Pokud vlákno stojí uvnitř přepisovaných bajtů, posuneme ho.
- **Riziko:** Wine může zachytávat syscally přes syscall user dispatch. Na dobu injection ho vypneme přes `PTRACE_SET_SYSCALL_USER_DISPATCH_CONFIG`.

## Speedhack

Hook zdrojů času vrací `základ + (skutečný − základ) × rychlost`. Při změně rychlosti se základ přepočítá, takže čas neskočí ani necouvne.
- **Wine:** `QueryPerformanceCounter`, `GetTickCount`, `GetTickCount64`, `timeGetTime` v PE modulech.
- **Nativně:** `clock_gettime`, `gettimeofday` a spánkové funkce v libc i vDSO.
- Hry čtoucí přímo `rdtsc` nebo řízené serverem ovlivnit nepůjdou.

## Formát `.CT`

XML s kořenem `CheatTable`: vnořené `CheatEntry`, `AssemblerScript`, `LuaScript`, `Structures`, `UserdefinedSymbols`, `CheatCodes`, `Comments`. Offsety jsou hex; poslední uvedený se aplikuje první, což odpovídá veřejné tabulce AssaultHook.

Původní soubor držíme jako bajty a k položkám si pamatujeme rozsahy. Uložení přepíše jen změněné hodnoty, takže neznámé elementy, pořadí, odsazení i konce řádků zůstanou. Test: otevřít a uložit bez úprav dá bajtově stejný soubor. Lua ve v1 zachováme, ale nespustíme.

**Nepodporované části:** po načtení se ukáže souhrn, například „9 z 11 položek funguje, 2 potřebují Lua". Každá dotčená položka má vlastní důvod a nejde zapnout. Nic se nepřeskočí potichu a uložením se nic neztratí.

## Testovací programy

Malý program se známými hodnotami: HP jako int a float, pointer chain, kolísající hodnota, funkce s damage a měření času. Varianty: Linux 64bit, Windows 64bit a 32bit. Obě PE varianty tu sestaví `winegcc` bez instalace dalších balíčků (sestavení ověřeno, běh ne). Wine testy mají vlastní dočasný `WINEPREFIX`. Tabulky `.CT` potřebujeme také uložené přímo z Cheat Enginu.

## Pořadí kroků

1. Testovací programy, `stopar-target`, přímý přístup a helper. **Nejdřív ověřit práva, `perf` watchpoint a injection pod Wine, 64 i 32bit.**
2. Sken, filtr kolísání, skupiny snapshotů.
3. UI: výběr procesu, sken, výsledky, tabulka, freeze; `.CT`.
4. Pointer scan, hledání base address, porovnání po restartu.
5. Disassembler, hex view, find what writes/accesses.
6. Auto Assembler, injection, speedhack.
7. Průchod na Forgive Me Father 2, screenshoty, README.

## Hlavní rizika

| Riziko | Co s ním |
|---|---|
| Práva u Protonu nefungují podle očekávání | ověřit v kroku 1, jinak helper pro všechny |
| Injection rozbije Wine proces | testy na 64 i 32bit, vrácení původních bajtů |
| Dialekt Auto Assembleru je široký | v1 podporuje vypsanou podmnožinu, jinak jasná chyba |
| GPUI změní API | přesné verze, UI oddělené od jádra |
| Snapshoty zaberou moc místa | jen zapisovatelná paměť, komprese, limit |

## K rozhodnutí: Lua ve v1

V rozboru 151 veřejných tabulek z GitHubu používá Lua 42 %, vlastní Lua formulář 7 %. **Schválený rozsah v1 Lua neobsahuje**, takže část tabulek nebude fungovat celá.

**Možná malá podmnožina:** bloky `{$lua}` ve skriptech a tabulkový `LuaScript`, s funkcemi pro čtení a zápis paměti, `getAddress`, `AOBScan`, práci s položkami tabulky, `autoAssemble`, časovače a hotkeys. Bez formulářů, Mono, debuggeru, souborů, sítě a spouštění programů. Kandidát je `mlua` (MIT), stav jsem neověřoval.

**Rizika:** cizí skript běží s přístupem k paměti hry, takže potřebuje sandbox, limit času a souhlas před spuštěním. API Cheat Enginu je velké a podmnožina nepokryje všechny tabulky; kolik z těch 42 % by spustila, nevíme.

**Doporučení:** nechat v1 beze změny. Po kroku 6 změřit na vzorku tabulek, které funkce chybějí nejčastěji, a podle toho rozhodnout.
