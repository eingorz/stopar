# Stopar: specifikace v1

Nativní linuxový memory scanner a debugger pro singleplayer hry, nativní i přes Wine/Proton. Rust, licence MIT. Vzhled je v [design/](design/README.md).

**Rozsah v1:** skenování, tabulky `.CT`, freeze, pointer scan, disassembler, „find what writes/accesses", Auto Assembler, speedhack, malá podmnožina Lua pro skripty v tabulkách včetně základních oken. Navíc porovnání skupin snapshotů, vyřazení samovolně kolísajících adres a automatické dohledání base address a pointeru.
**Později:** MCP server pro AI agenty (hned po v1), Mono funkce, pokročilá Lua okna a zbytek Lua API, plný debugger, Structure Dissect, Mono/IL2CPP, trainery, ceserver, tabulky pro git diff.
**Nikdy:** DBVM, windowsový kernel driver, obcházení, vypínání anti-cheatu ani skrývání se před ním.

**Anti-cheat:** rozhoduje uživatel. U procesu se známým anti-cheatem Stopar před připojením jednou varuje, že hrozí ban účtu nebo pád hry a že je určený pro singleplayer. Uživatel může pokračovat a volbu si pro danou hru zapamatovat. Když přístup odmítne systém nebo anti-cheat, Stopar ukáže srozumitelnou chybu a skončí.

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
| `stopar-app` | společné příkazy a stav relace, bez závislosti na UI |
| `stopar-target` | procesy, mapy paměti, čtení a zápis, breakpointy, moduly PE a ELF |
| `stopar-asm` | disassembler (`iced-x86`, MIT), parser a překlad Auto Assembleru |
| `stopar-table` | `.CT`, bezztrátové úpravy |
| `stopar-inject` | alokace v cíli, hooky, speedhack payloady |
| `stopar-lua` | samostatný proces pro skripty z tabulek, bez přístupu k systému |
| `stopar-helper` | malý privilegovaný proces s úzkým protokolem |
| `stopar` | UI v GPUI |

**Jedna sada příkazů:** připojení, sken, výsledky, tabulka, disassembler i skripty jsou příkazy v `stopar-app`. Volá je okno, Lua a později MCP, takže logika je napsaná jednou. Každý příkaz nese původce (uživatel, Lua, později agent) a říká, jestli jen čte, zapisuje, nebo vkládá kód. Zápisy se ukládají do historie s původními bajty, aby šly vrátit.

Sken běží paralelně po blocích na pozadí, výsledky leží v `mmap` souborech a UI čte jen viditelné řádky. Soubory jsou komprimované (LZ4) a nemají jméno, takže je kernel uvolní i po pádu. Leží v `~/.cache/stopar`, výchozí limit je 16 GiB a 1 GiB na disku zůstává vždy volný. Když místo dochází, zahodí se nejstarší kroky a undo na ně už nejde. Keystone (GPL-2.0) nepoužijeme; Auto Assembler skládá instrukce přes `iced-x86`, textový parser je vlastní.

## Proton jako základ

- **Skutečný proces hry:** projdeme strom procesů launcheru (Steam, Heroic, Lutris) a vybereme ten, který má v paměti herní `.exe`. Pomocné procesy Wine a launcheru skryjeme; při nejasnosti nabídneme výběr.
- **Vlastní seznam modulů:** skládá se z `/proc/pid/maps`, PE hlaviček v paměti a seznamu loaderu v PEB, 32bit i 64bit. Nespoléhá na Windows API, které u 32bit her pod Wine vracelo prázdný seznam. Díky tomu funguje `game.exe+offset`.
- **Prázdný sken** nikdy neskončí jen nulou: UI řekne, kolik paměti se přečetlo, co selhalo, a navrhne jiný typ hodnoty.

## Práva ke čtení paměti

S `ptrace_scope=1` smí proces otevřít cizí paměť k zápisu jen svým potomkům, nebo s `CAP_SYS_PTRACE` v user namespace cíle.

| Možnost | Hodnocení |
|---|---|
| Přímý přístup | Projde u procesu v user namespace, který založil stejný uživatel. **Ověřeno u Protonu ve Steam Runtime**, 64 i 32bit, i pro ptrace. Běžný cizí proces a obyčejné Wine kernel odmítne. |
| **Polkit helper** | **Doporučeno.** Heslo jednou za relaci, práva drží jen malý proces, systém se nemění. |
| `cap_sys_ptrace` na binárce | Bez hesla, ale kdokoli pod stejným uživatelem může program zneužít ke čtení cizích procesů. |
| Spuštění hry přes `stopar run` | Bez roota, hra je potomek helperu. **Ověřeno** nativně i ve Wine. Nejde připojit k běžící hře a po konci helperu přístup zaniká. Když se hra spustí ve vlastním user namespace, zaniknout nemusí; přístup zvenku je ověřený, některé distribuce ale tyto namespace omezují. |
| `ptrace_scope=0` | Oslabí celý systém. Stopar to nikdy neudělá ani nenabídne. |

Postup: nejdřív zkusit přímý přístup, při odmítnutí nabídnout helper. Helper ověří, že cíl patří volajícímu uživateli a není chráněný (setuid, capabilities, zákaz dumpu), otevře `/proc/pid/mem` a předá file descriptor přes unix socket. Ptrace operace dělá vždy on; kde stačí přímý přístup, běží bez roota a bez hesla. Protokol má čtyři požadavky: otevřít, alokovat, přepsat nejvýš 32 bajtů, vrátit. UI nikdy neběží jako root.

Cesta s heslem přes `pkexec` **není připravená k použití**: kontrola helperu našla chyby, které ještě nejsou opravené. Testy na jednom stroji prošly, nativně 64bit a ve Wine 32bit: `STOPAR_TEST_PKEXEC=1 cargo test -p stopar-helper --test real -- privileged --test-threads=1` (dva dotazy na heslo).

## Breakpointy a injection

- **Find what writes/accesses:** hardware watchpoint přes `perf_event_open`, který hru nezastavuje. Kernel u něj vyžaduje jen právo ke čtení, Yama ho tedy neomezuje: **ověřeno**, funguje i na proces, jehož paměť otevřít nesmíme. Ukazuje adresu za instrukcí, předchozí se dohledá disassemblerem. Nejvýš 4 najednou, po 8 bajtech. Zápisy, které za program provede kernel, nevidí. Měřeno s `perf_event_paranoid=2`; přísnější hodnota bude nejspíš potřebovat helper. Záloha přes debug registry a ptrace zatím není napsaná.
- **Wine:** `wineserver` používá ptrace také a proces může mít jen jeden tracer. Proto se připojujeme krátce a hned odpojujeme.
- **Bezpečné odpojení:** tracer je helper, ne UI. Před každým zásahem si zapíše původní bajty a stav registrů. Při chybě, timeoutu nebo pádu UI vrátí bajty, vymaže debug registry, odpojí se a hru pustí dál. `perf` watchpointy zruší kernel sám. Pro pád samotného helperu drží záznam i hlídací proces. `PTRACE_O_EXITKILL` nepoužíváme. **Ověřeno** `kill -9` UI, helperu v šesti místech zásahu i procesu s watchpointem: program běží dál a kód je beze změny.
- **Osiřelé vlákno:** po smrti traceru kernel vlákna hned pustí, takže registry nejde vrátit včas. Syscall v cíli proto běží z kódu `syscall; jmp $`: vlákno v něm počká, než ho hlídací proces vrátí. Kód leží v nevyužitém konci stránky.
- **Pád helperu i hlídacího procesu najednou:** hotový hook zůstane zapsaný a program běží dál (ověřeno). Kdyby oba spadly uprostřed syscallu, jedno vlákno zůstane stát; to neověřujeme ani neřešíme.
- **32bit:** nové Wine (WoW64) spouští 32bit hru v 64bit procesu. Bitovost bereme z PE hlavičky a selektoru `CS`, ne z ELF. **Ověřeno** ve Wine i v Protonu.
- **Injection:** zastavit vlákna, spustit `mmap` v cíli, zapsat kód, přepsat instrukce a vlákna pustit. Kód alokujeme do ±2 GB od hooku, u 32bit pod 4 GB. U 64bit programu bylo volno hned před modulem, ve Wine i v Protonu. Když není, zbývá absolutní skok (14 bajtů, přesune víc instrukcí; ověřeno). Když nevyjde nic, skript se nezapne a řekne proč. Pokud vlákno stojí uvnitř přepisovaných bajtů, posuneme ho.
- **32bit pod Wine 11.23: `mmap` pod 4 GB nejde.** Wine si celé 4 GB rezervuje a cizí mapování uvnitř by časem přepsalo. Používáme proto zbytek 64kB bloku za trvale načteným modulem, kde Wine nealokuje. Je to jen pár stránek na celý program. Pro větší skripty musí krok 6 alokovat přes samotné Wine (`NtAllocateVirtualMemory` ve vlákně cíle). Zkoušený Proton volné místo má.
- **Syscall user dispatch** mají Wine i Proton zapnutý. Na dobu injection ho vypínáme přes `PTRACE_SET_SYSCALL_USER_DISPATCH_CONFIG` a pak vracíme. Je to pojistka: v testu prošla injection ve Wine i bez toho.

## Speedhack

Hook zdrojů času vrací `základ + (skutečný − základ) × rychlost`. Při změně rychlosti se základ přepočítá, takže čas neskočí ani necouvne.
- **Wine:** `QueryPerformanceCounter`, `GetTickCount`, `GetTickCount64`, `timeGetTime` v PE modulech.
- **Nativně:** `clock_gettime`, `gettimeofday` a spánkové funkce v libc i vDSO.
- Hry čtoucí přímo `rdtsc` nebo řízené serverem ovlivnit nepůjdou.

## Formát `.CT`

XML s kořenem `CheatTable`: vnořené `CheatEntry`, `AssemblerScript`, `LuaScript`, `Structures`, `UserdefinedSymbols`, `CheatCodes`, `Comments`. Offsety jsou hex; poslední uvedený se aplikuje první, což odpovídá veřejné tabulce AssaultHook.

Původní soubor držíme jako bajty a k položkám si pamatujeme rozsahy. Uložení přepíše jen změněné hodnoty, takže neznámé elementy, pořadí, odsazení i konce řádků zůstanou. Test: otevřít a uložit bez úprav dá bajtově stejný soubor. **Nepodporované části:** po načtení se ukáže souhrn, například „10 z 11 položek funguje, 1 volá `createMenuItem`". Každá dotčená položka má vlastní důvod a nejde zapnout. Nic se nepřeskočí potichu a uložením se nic neztratí.

## Lua ve v1

Spouští se tabulkový `LuaScript` a bloky `{$lua}` ve skriptech. Seznam vychází z funkcí, které volá 100 veřejných tabulek s Lua:

| Oblast | Funkce |
|---|---|
| Paměť | `read*` a `write*` pro `Integer`, `SmallInteger`, `Qword`, `Float`, `Double`, `Bytes`, `String`, `Pointer` |
| Adresy | `getAddress`, `getAddressSafe`, `AOBScan`, `AOBScanUnique`, `registerSymbol`, `unregisterSymbol`, `errorOnLookupFailure` |
| Proces | `openProcess` (i `OpenProcess`), `getProcessIDFromProcessName`, `getOpenedProcessID`, `getProcesslist`, `getAutoAttachList`, `targetIs64Bit` |
| Tabulka | `getAddressList`, hledání záznamu podle popisu a ID; `Active`, `Value`, `Address`, `CurrentAddress`, `Type`, `OnActivate`, `OnDeactivate` |
| Akce | `autoAssemble`, `speedhack_setSpeed`, `createTimer`, `createHotkey`, `sleep`, `showMessage`, `messageDialog`, `print`, `getCEVersion` |
| Starší názvy | `addresslist_*`, `memoryrecord_*`, `timer_*`, `strings_*`, `stringlist_*`, `object_destroy` pro stejné operace |

**Nepodporované volání** skončí chybou s názvem funkce, řádkem a dotčenou položkou, například „`createMenuItem` (řádek 12): Stopar neumí menu z Lua". Zastaví se jen daný skript. Známá jména ohlásíme už po načtení tabulky.

### Základní okna

Ze 100 tabulek má 48 okno uložené v elementu `<Forms>` a jen 7 ho tvoří kódem. V1 proto umí obojí. Obsah `<Forms>` je binární formulář Lazarus (`TPF0`) v raw deflate, zapsaný jako hex nebo Ascii85; všech 50 oken ze vzorku se podařilo přečíst.

| Co | Podpora ve v1 (v závorce počet tabulek s prvkem v `<Forms>`) |
|---|---|
| Prvky | Form (42), Button (26), Label (22), ComboBox (12), Panel (9), Edit (8), Image (7), Splitter jako pevná mezera (5), TrackBar (3), ToggleBox (3), ProgressBar (3), CheckBox (3), ListBox (3), GroupBox (2), Memo (1), Timer (1) |
| Vlastnosti | `Caption`, `Text`, `Left`, `Top`, `Width`, `Height`, `ClientWidth`, `ClientHeight`, `Align`, `Anchors`, `Visible`, `Enabled`, `TabOrder`, `Items`, `ItemIndex`, `Checked`, `Min`, `Max`, `Position`, `ReadOnly`, `MaxLength`, `Picture`, `Stretch` |
| Události | `OnClick` (tlačítko 25), `OnClose`, `OnChange`, `OnDblClick`, `OnSelect`, `OnTimer` |
| Funkce | `create*` pro uvedené prvky, `show`, `hide`, `close`, `closeCE` (ukončí jen skript), `getProperty`, `setProperty`, `component_findComponentByName`, starší `form_*`, `control_*`, `listbox_*`, `combobox_*` |

Barvy, písma a styl okrajů se ignorují, okno má vzhled Stoparu. Nepodporovaný prvek nebo událost skončí chybou se jménem a místem. Mimo v1 zůstává menu, kreslení přes `Canvas`, `TreeView`, `ListView` a formuláře trainerů (`TTrainerForm`, 7 tabulek).

- **Kreslení:** `stopar-lua` posílá jen popis okna a dostává události. Kreslí ho Stopar přes GPUI. Popis má limit počtu prvků, velikosti a obrázků.
- **Zavření:** horní lištu kreslí Stopar a skript ji nezmění. Zavřít a „Stop script" fungují i při zaseknutém skriptu; `OnClose` zavření nezabrání.
- **Proti napodobení:** okno má vždy pruh „Script window" s názvem tabulky, nikdy není modální, nepřekryje dotaz na souhlas ani jiný dialog Stoparu a nedostane jeho focus. Dotaz na souhlas se kreslí v hlavním okně, kam skript kreslit nemůže. Totéž platí pro `showMessage` a `messageDialog`.

### Odhad pokrytí

Ze 100 tabulek by Lua proběhla celá odhadem u **56**, bez oken u 31. Počítalo se staticky: skript nesmí volat žádnou globální funkci mimo seznam a jeho `<Forms>` nesmí mít prvek nebo událost mimo seznam. Nic se nespouštělo, u metod objektů se kontroloval jen výčet známých nepodporovaných a Auto Assembler se nehodnotil, takže jde spíš o horní odhad. Vzorek je zkreslený: 11 repozitářů a 71 tabulek z jediného z nich.

**Knihovna:** `mlua` 0.12 (MIT) s přibalenou Lua 5.3 (MIT). Cheat Engine má v repozitáři Lua 5.3.0 a knihovny `lua53-64.dll`; verzi v nejnovějším uzavřeném vydání jsem neověřil. Luau má vlastní sandbox, ale nemá 64bit integer čísla a bitové operátory z 5.3, které skripty s adresami potřebují. `piccolo` nemá vydání od června 2024.

**Bezpečnost:** Lua z tabulky je cizí kód.
- Nic se nespustí bez souhlasu. Dotaz ukáže kód a co skript používá. Souhlas platí pro přesný obsah souboru, po změně se ptáme znovu. Výchozí volba je otevřít tabulku bez Lua.
- Skript běží v samostatném procesu bez souborů, sítě a spouštění programů (`seccomp`, Landlock). K dispozici je `string`, `table`, `math`, `utf8`, `coroutine` a z `os` jen `clock`, `time`, `date`. Chybí `io`, `debug`, `package`, `dofile` a načítání bytecode.
- Skript jde kdykoli zastavit. Nejdřív přes hook v Lua, a když nereaguje, ukončením procesu. Paměť je omezená. Zastavení zruší i timery a hotkeys.
- **Co sandbox neomezí:** zápis do paměti hry a Auto Assembler. Skript tak může hru shodit nebo do ní vložit kód, který běží s právy uživatele, včetně přístupu k souborům a síti. Dotaz to říká přímo; tabulky je potřeba otevírat jen od lidí, kterým uživatel věří.

## Po v1: MCP server

V1 pro něj připraví jen společné příkazy. Neobsahuje MCP server ani jeho závislosti.

- Běží jen lokálně a vidí jen proces, který uživatel vybral v okně.
- Standardně jen čte. Každý zápis a injection potvrzuje uživatel v okně.
- Akce agenta jsou v historii a zápisy jdou vrátit. U injection se vrátí původní bajty, ne to, co vložený kód mezitím ve hře udělal.

## Testovací programy

Malý program se známými hodnotami: HP jako int a float, pointer chain, kolísající hodnota, funkce s damage a měření času. Varianty: Linux 64bit a 32bit, Windows 64bit a 32bit. Obě PE varianty sestaví `winegcc` bez dalších balíčků, se sekcemi zarovnanými na 512 B jako u her a bez konzole. Wine testy mají vlastní dočasný `WINEPREFIX`. Proton testy pouštějí kopii nainstalovaného Protonu ve Steam Runtime s dočasným prefixem, bez klienta Steam. Co na daném počítači nejde spustit, je ve výpisu `ignored` s důvodem. Tabulky `.CT` potřebujeme také uložené přímo z Cheat Enginu.

## Výsledky kroku 1

Změřeno na kernelu 7.4, AMD Zen 5, `ptrace_scope=1`, Wine 11.23 a Proton Experimental 11.0-100 se Steam Linux Runtime 4. Každá buňka platí pro 64 i 32bit; spustí je `cargo test`.

| Ověření | Nativně | Wine | Proton |
|---|---|---|---|
| Přístup k vlastnímu potomkovi | ano | ano | ano |
| Přístup z cizího procesu téhož uživatele | **ne** | **ne** | **ano** |
| Totéž, když program běží ve vlastním user namespace | ano | ano | je tak vždy |
| Čtení, zápis, moduly ELF a PE, bitovost | ano | ano | ano |
| Nalezení hry za launcherem | – | ano | ano |
| `perf` watchpoint, i z procesu bez přístupu k paměti | ano | ano | ano |
| Alokace, hook, vrácení bajtů, program běží dál | ano | ano, u 32bit jen pár stránek | ano |
| `kill -9` helperu, UI a watchpointu | běží dál | běží dál | běží dál |
| Helper s heslem přes `pkexec` (není připravený k použití) | ano, jen 64bit | ano, jen 32bit | není potřeba |

**Neověřeno:** skutečná hra, Proton spuštěný klientem Steam, jiné verze Protonu a runtime, Steam ve Flatpaku, CPU Intel, jiné distribuce a souběh s aplikací, kterou právě ladí `wineserver`.

## Výsledky kroku 2

Příkazy skenu jsou v `stopar-app`, okno zatím není. `cargo test` porovnává sken s pomalou referenční implementací na náhodných datech a ověřuje ho na testovacích programech nativně, ve Wine i v Protonu, 64 i 32bit. Naměřené časy jsou v [README](README.md#scan-speed).

- **Hra běží dál:** sken nepoužívá ptrace, jen čte `/proc/pid/mem` na polovině vláken CPU s nižší prioritou. Data tedy nejsou z jednoho okamžiku.
- **Zmizelá paměť:** `/proc/pid/mem` čte i mapování bez práv, a to jako nuly. Wine na ně mění uvolněnou paměť, proto se čte jen to, co je podle `/proc/pid/maps` na začátku skenu čitelné. Souhrn říká, kolik bajtů se přečetlo, kolik ne a kolik výsledků kvůli tomu odpadlo.
- **Oblasti:** výchozí je zapisovatelná paměť. Mapování zařízení z `/dev` se nečtou nikdy, čtení registrů grafické karty může mít vedlejší účinky.
- **Zarovnání:** podle typu, nejvýš 4; jde změnit na mocninu dvou do 4096.
- **Celá čísla:** bajt se bere jako bez znaménka, delší typy se znaménkem. Přesná hodnota přijme obojí a zadané číslo mimo rozsah znaménko přepne.
- **Floaty:** `87` najde 86,5 až 87,5, další možnosti jsou useknutí a přesná shoda. Subnormální floaty se u první a druhé možnosti přeskočí, jsou to skoro vždy malá celá čísla.
- **All:** číselné typy, do kterých se hodnota vejde. Text a pole bajtů mají vlastní typ, nejvýš 4096 bajtů.
- **Filtr kolísání:** výsledky se po zvolenou dobu kontrolují každých 100 ms. Označené se skryjí, další sken je počítá dál, takže jdou znovu zobrazit. Změnu, která se mezi dvěma kontrolami vrátí, filtr nevidí.
- **Skupiny snapshotů:** jen číselné typy; vztah jiná, vyšší nebo nižší hodnota po akci.
- **Prázdný sken:** výsledek nese návrh, co zkusit dál (všechny typy, bez zarovnání, i nezapisovatelnou paměť).

**Neověřeno:** skutečná hra, paměť větší než zhruba 1 GB, jiný CPU a pomalý disk. CI na GitHubu má jen 64bit nativní testy a zatím neproběhlo.

## Pořadí kroků

1. **Hotovo:** testovací programy, základ `stopar-app`, `stopar-target`, přímý přístup a helper. Zbývá opravit nálezy z kontroly helperu.
2. **Hotovo:** sken, filtr kolísání, skupiny snapshotů.
3. UI: výběr procesu, sken, výsledky, tabulka, freeze; `.CT`.
4. Pointer scan, hledání base address, porovnání po restartu.
5. Disassembler, hex view, find what writes/accesses.
6. Auto Assembler, injection, speedhack. Nejdřív alokace přes Wine pro 32bit programy.
7. Lua: proces se sandboxem, souhlas, funkce ze seznamu; testy úniku a zastavení nekonečné smyčky.
8. Základní Lua okna: čtení `<Forms>`, prvky a události, testy zavření a napodobení dialogu.
9. Průchod na Forgive Me Father 2, screenshoty, README.

## Hlavní rizika

| Riziko | Co s ním |
|---|---|
| Práva u Protonu nefungují podle očekávání | ověřeno, přímý přístup projde; u obyčejného Wine je potřeba helper nebo `stopar run` |
| Injection rozbije Wine proces | ověřeno na testovacích programech 64 i 32bit; na skutečné hře v kroku 9 |
| 32bit program pod Wine nemá místo pro větší kód | alokace přes Wine v kroku 6, jinak jasná chyba |
| Dialekt Auto Assembleru je široký | v1 podporuje vypsanou podmnožinu, jinak jasná chyba |
| Lua nepokryje všechny tabulky | jasná chyba, měření na větším a pestřejším vzorku před krokem 7 |
| Okna vypadají jinak než v Cheat Enginu | rozměry a rozložení dodržet, styl ne; porovnat na oknech ze vzorku |
| Skript napodobí dialog Stoparu | vlastní lišta, označení a zákaz modálních oken |
| Cizí skript přes hru obejde sandbox | varování v dotazu, výchozí volba bez Lua |
| GPUI změní API | přesné verze, UI oddělené od jádra |
| Snapshoty zaberou moc místa | jen zapisovatelná paměť, komprese, limit |
