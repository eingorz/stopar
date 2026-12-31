<h1><img src="docs/banner.png" alt="Stopar: open-source memory scanner and debugger for single-player Linux and Proton games" width="100%"></h1>

> [!IMPORTANT]
> **Early development.** Stopar can find, change and freeze values, find the code
> that writes them and pointer paths that last over restarts, edit `.CT` tables, run
> their Auto Assembler and Lua scripts, and make a game faster or slower. Windows made by
> Lua scripts are not part of version 1. Most tests run on a small test program.
> On two real games, one person has found values and what writes them. On one of them they
> also froze a value and changed the speed, on the other they used a script made from an
> instruction; nothing else has been tried there.
> There are no packages: you build it from source.

Stopar is a native memory scanner and debugger for single-player games on
Linux: find a value such as health, change or freeze it, and find the code that
writes it. It is written in Rust.

- **Open source.** All of it, under the MIT licence.
- **Opens `.CT` tables.** It loads Cheat Engine tables, uses what is supported,
  names what is not, and saves the file without losing data.
- **Proton from the start.** Finding the real game process, Windows modules and
  32-bit games under Wine is part of the core design.

## The window

![The main window: a finished value scan, its results, the address table with a frozen value and details of one address](docs/screens/01-main.png)

*Screenshot, with a test program running in Proton. Scan on the left, results in
the middle, the address table below. Entries that Stopar cannot use say why.*

![The memory view: disassembly with a jump to added code in amber, bytes below, and on the right the instruction that writes the health, registers and the script that is on](docs/screens/02-memory.png)

*Screenshot, with the test program in Proton. Stopar found the instruction that writes
the health and made a script from it. The script is on: the amber lines jump to its
code, and the health no longer falls.*

![The question before a script from a table runs: what it does on the left, its text on the right, a warning, and Keep it off as the default](docs/screens/08-script-consent.png)

*Screenshot. A script from somebody else is shown before it runs for the first time.*

![The question before Lua from a table runs: what the scripts use, what is blocked, their text, a warning, and Open without Lua as the default](docs/screens/08-lua-consent.png)

*Screenshot. Lua from a table runs only after you allow it. What the question does not
list, the scripts do not get.*

![Lua is running: Stop next to the name of the table, a script turned on by a key, and the output of Lua below the entries](docs/screens/10-lua-2-running.png)

*Screenshot, with the test program in Proton. The script keeps the health above 50, and
F9 turns on the entry No damage. Stop ends all of that at once.*

![A script wants to open a web page: the whole address, and Do not open as the default](docs/screens/11-menu-4-page.png)

*Screenshot. A script can ask to open a web page, but only you open it.*

![The speed of the game at 0.25: the dialog under its button in the title bar, with quick choices, a field for another speed, and what the game does with it](docs/screens/09-speed.png)

*Screenshot, with the test program in Proton at a quarter of its speed. Time in the game
never jumps and never goes back, not even when Stopar crashes.*

![Pointer paths: a guide on the left with the steps that are done, paths sorted by stability on the right, and the selected path step by step below](docs/screens/03-pointer-scan.png)

*Screenshot, after two restarts of the test program in Proton. Games put a value at
a new address each time they start; a pointer path finds it again. One command looks
for paths, then a guide leads through restarting the game, finding the value again
and removing the paths that broke.*

![Comparison of snapshots taken before and after an action](docs/screens/07-snapshots.png)

*Screenshot. Snapshots before and after taking damage leave two addresses: the
health as a float and as a whole number.*

![The start screen: recent tables on the left, running games on the right](docs/screens/05-start.png)

*Screenshot. Open a table, or pick a running game.*

Everything works from the keyboard: `Ctrl K` lists all commands. More pictures are
in [docs/screens](docs/screens).

## Build and run

You need Linux on x86-64, a graphics card with Vulkan, Rust 1.101, GCC,
`pkg-config` and the development files of `fontconfig`, `libxcb`, `libxkbcommon` and
`libxkbcommon-x11`. On Arch these are the packages `gcc`, `pkgconf`, `fontconfig`,
`libxcb`, `libxkbcommon` and `libxkbcommon-x11`; other distributions have not been
tried.

```sh
cargo build --release                                # the window and its helper
cargo run --release                                  # the window
cargo run --release -- my-table.CT                   # with a table
cargo run --release -p stopar --example test_game    # a test program to try it on
```

The first build takes a few minutes. Proton games can be opened directly. Native
games and plain Wine need the [helper](packaging/README.md), which asks for a
password.

The window is tested under X11. On Wayland it has been used on one computer, with
GNOME and an NVIDIA card, also with two real games; scaling, the clipboard, file dialogs and dropping a file
**have not been checked there** one by one. At start the window prints which of
them it runs on.

## Status and roadmap

Steps 1 to 8 are done.

What works:

- **Value scan:** first and next scans with undo, for integers of 1 to 8 bytes,
  floats, text, byte patterns with wildcards, or all numeric types at once.
  Comparisons cover exact, bigger, smaller, between, unknown initial value,
  increased, decreased, by how much, changed and unchanged. `87` also finds a
  float of 86.7.
- **Self-changing values:** results that change without the player doing anything
  can be hidden and shown again.
- **Snapshot groups:** take snapshots before and after an action, and keep
  addresses that are the same within each group and differ between them.
- **Address table:** groups, pointers (`game.exe+offset` and offsets), freezing,
  and undo for edits and written values. An address that cannot be read says why.
- **Pointer scan:** from a selected address to its paths with one command
  (`Ctrl B`). Stopar tries longer and longer paths by itself; the number and size of
  offsets, negative ones and the module can also be set. Stopar notices when the game
  runs again, suggests which address is the value, because most paths lead there, and
  removes the paths that do not. The paths stay on the disk for the next time. An
  instruction found with `F5` or `F6` gives the exact last offset.
- **What writes, what accesses:** `F6` and `F5` list the instructions that work with a
  value, how often, and the registers at the last hit. The game is not stopped, and
  threads that start later are watched too. Where the instruction is not certain, the
  window says so.
- **Memory view:** disassembly for 64-bit and 32-bit code with names from the table,
  bytes with text and values, live, with a way back and forward. Bytes can be edited
  and undone. Code is changed by the helper while the game stands still, and is put
  back when Stopar ends.
- **Auto Assembler:** scripts from tables or your own, 64-bit and 32-bit, with colors
  and mistakes at their lines. `Ctrl I` makes one from an instruction. A script is
  checked as a whole before anything is written, all its changes happen at once, and
  the original bytes come back together, also after a crash of Stopar. The
  [supported part](SPEC.md#auto-assembler) of the language is listed; anything else is
  an error with its line.
- **Speed of the game:** from 0.1× to 10×, with `Alt S`, `Alt +`, `Alt -`, and `Alt 0` for
  the real pace. It works for games that ask Windows or Linux for the time; if a game does
  not, Stopar says so after three seconds. Waits follow the speed too, so they do not get
  stuck. "Turn off" lets time return to the real one without a jump and then puts the
  original code back. [How it works](SPEC.md#speedhack).
- **Lua from tables:** the script of the table, `{$lua}` and `luacall` in Auto Assembler,
  timers, keys, messages, a menu of their own, and the usual [functions](SPEC.md#lua-in-v1) for memory,
  addresses and entries. Lua runs in a process of its own without files, network and
  other programs. "Stop" also ends a script that is stuck, together with its timers, keys,
  frozen values and scripts. A function that does not exist here ends the script with its
  name and line. Windows and Mono are not supported.
- **Web pages from scripts:** a script can ask to open one. Stopar shows the whole address and
  opens it only after you agree; programs and files are refused.
- **Keys of scripts** work in the game under X11. On Wayland they should work in games that
  run through XWayland, as Proton games usually do, but that has **not been tried**. Letters
  and digits without Ctrl or Alt work only in the window of Stopar, so that a script cannot
  read what you type. A script learns whether a key is held down only for keys that the
  question has shown. The window says which case it is.
- **`.CT` files:** an edit changes only the bytes of that value. Forms and
  anything unknown stay in the file. A table without edits is saved byte for byte.
- **Results:** live values as several types side by side, a filter, and a list that
  stays quick with millions of rows.
- **The game keeps running** during a scan. Memory that disappears meanwhile is
  skipped and reported.

`cargo test` compares scans with a slow reference implementation on random data, and
pointer scans on 400 random graphs with cycles and negative offsets.
It also checks these things on small programs built for the purpose, 64-bit and
32-bit, running natively, under Wine and under Proton:

- the scans, filters and snapshots above
- the whole way: find a value, add it to the table, freeze it, save the table and
  open it again after a restart
- pointer paths over three restarts with another layout of memory each time, also
  after a restart of Stopar, and from a saved table after one more
- frozen values are released when Stopar is killed
- reading and writing memory, and listing ELF and Windows modules
- finding the game process behind a launcher (Wine and Proton)
- finding what writes and accesses a value: the right instructions and exact counts
  for several threads, also short-lived ones, block copies and calls; the watchpoints
  are gone after `kill -9` of Stopar
- the disassembler, also against `objdump` on the test programs and the C library, and
  on random bytes
- changing code and taking it back
- the assembler: 181,000 instructions translated back from their text, and damaged scripts
- scripts turned on and off under a running thread, two at once, with mistakes, and with
  `kill -9` of Stopar and its helper at random moments
- the speed of the game by every clock at 0.25×, 0.5×, 2×, 5× and back at 1×; time that
  never goes back while many threads read it and change the speed; and `kill -9` of Stopar
  and its helper, after which the program goes on at its real pace
- Lua on the test programs: all types of values, patterns, names, scripts turned on and off,
  timers, the speed, stopping it in the middle, and `kill -9` of its process and of Stopar
- the sandbox of Lua from the inside: files, network, programs, bytecode, endless loops,
  and scripts that take all memory; damaged and random messages from both sides
- a simple code hook, and restoring the original bytes
- the program keeps running after Stopar's processes are killed mid-operation
- the helper gives up root and refuses protected processes (native and Wine, the
  refusals native only; root is simulated in a user namespace)

With the default `ptrace_scope=1`, a Proton program could be opened directly. A
plain Wine or native program could not, unless Stopar started it.

Two real games have been tried through Proton, by one person on one computer (GNOME on
Wayland, NVIDIA). In Forgive Me Father 2, finding the ammunition, changing and freezing it,
finding what writes it, and the speed control worked. In Half-Life MMod, a 32-bit game,
finding the ammunition, finding what writes it, and a script made from that instruction
worked: it was turned on and off, and the game went on. Nothing was measured. The
pointer scan over a restart, saving and opening a table, Lua, and tables from Cheat Engine
have **not been confirmed on a real game**. Of 215 scripts in 160 public tables, 171 can be read and
translated; most of the others need Lua. Of 442 public tables with Lua from 244 repositories, 133 (30 %)
only use what Stopar has; many of the others work in part. None of them was run, and tables
from forums are not in the sample. Tests that cannot run on a machine are listed as ignored,
with the reason.

### Scan speed

| Scan of 1 GB | Results | Time, s | Peak RAM, MB | Results on disk, MB |
|---|---|---|---|---|
| 4 Bytes, first scan: exact 100 | 164 thousand | 0.033 (0.032–0.033) | 16 | 1 |
| 4 Bytes, next scan: exact 100 | 164 thousand | 0.012 (0.011–0.012) | 18 | 1 |
| All types, first scan: exact 100 | 1.8 million | 0.075 (0.075–0.077) | 16 | 11 |
| All types, next scan: exact 100 | 1.8 million | 0.065 (0.065–0.066) | 27 | 11 |
| 4 Bytes, first scan: unknown value | 271 million | 0.128 (0.127–0.320) | 16 | 470 |
| 4 Bytes, next scan: unchanged | 271 million | 0.185 (0.185–0.513) | 17 | 470 |
| Snapshot | – | 0.450 (0.334–0.582) | 17 | 470 |

Median of 7 runs with the lowest and highest time; RAM is the highest of all runs.
Measured with 8 threads on an AMD Ryzen 7 9800X3D with 32 GB of RAM, Linux 7.4 and
btrfs on an NVMe drive. The scanned program is a native test program with 1.08 GB
of writable memory: 40 % zeros, 25 % small integers, 20 % floats and 15 % random
bytes. Temporary files are compressed, and their size depends on the content. The
times end when the data is handed to the system, not when it reaches the drive.
Real games will differ. To repeat it:
`cargo run --release -p stopar-app --example scan_bench`.

### Pointer scan speed

| Search in 1.2 GB with 24 million pointers | Paths | Time, s | Peak RAM, MB | Peak disk, MB |
|---|---|---|---|---|
| Automatic | 65 thousand | 0.62 (0.61–0.63) | 829 | 167 |
| Up to 4 offsets, each up to 400 | 2 | 0.14 (0.14–0.14) | 11 | 166 |
| Up to 5 offsets, each up to 1000 | 65 thousand | 0.52 (0.52–0.54) | 829 | 167 |
| Up to 5 offsets, each up to 4000 | 5 million, the limit | 1.25 (1.23–1.28) | 1067 | 210 |
| Check of 5 million paths after a restart | 5 million | 0.62 (0.61–0.63) | 102 | 87 |

Median of 5 runs with the lowest and highest time, on the same computer. Offsets are
hexadecimal. The test program has 8 million objects of 96 bytes with three pointers
each and 64 static pointers; the pointers of a real game are arranged differently.
RAM is limited to 2 GiB and to a quarter of what is free; with less of it, long paths
are left out and the window says so. To repeat it:
`cargo run --release -p stopar-app --example pointer_bench`.

### Cost of watching a value

| Writes a second | Speed of the program while watched | Part of the time watched |
|---|---|---|
| 1044 million | 98.8 % (98.2–98.8) | 1.5 % |
| 1 million | 98.8 % (98.8–99.0) | 2.6 % |
| 10 thousand | 99.0 % (98.9–99.0) | all |
| 1 thousand | 99.9 % (99.8–99.9) | all |

Median of 7 runs with the lowest and highest, on the same computer, for one native
thread that computes at full speed. Each access costs the game about a microsecond.
Above about 10,000 a second, Stopar watches only a part of the time and says that the
counts are not complete. To repeat it:
`cargo run --release -p stopar-app --example watch_bench`.

Version 1 is planned in this order:

1. ~~Test programs, access to game memory, and checks of watchpoints and code
   injection under Wine~~
2. ~~Value scan, filter for values that change on their own, snapshot comparison~~
3. ~~Main window, address table, freezing values, `.CT` files~~
4. ~~Pointer scan, checks of paths after a restart~~
5. ~~Disassembler, hex view, "find what writes" and "find what accesses"~~
6. ~~Auto Assembler scripts, code injection, speedhack~~
7. ~~Lua scripts from tables, in a sandbox~~
8. ~~A menu, held keys and web pages for those scripts~~
9. A full run on real Proton games (begun)

Windows of Lua scripts come after version 1: they would complete only 18 more of the 442
tables. An MCP server for AI agents is planned after version 1 too. It would run locally,
read only by default, and ask before every write.

The full plan is in [SPEC.md](SPEC.md).

## Architecture

```mermaid
flowchart TD
    ui["Window (GPUI)"] --> app
    lua["Lua scripts, separate process"] --> app
    app["Shared commands and session"] --> core["Scan, snapshots, pointers"]
    app --> table[".CT tables"]
    app --> asm["Disassembler, Auto Assembler"]
    app --> inject["Code injection, speedhack"]
    app --> target["Processes, memory, watchpoints"]
    inject -- "always, for ptrace" --> helper["Helper process"]
    target -. "opens memory if access is denied" .-> helper
```

The helper makes every change to the game's code. It needs a password only if the
system denies direct access to the game.

The window and Lua scripts use the same commands; the process with Lua cannot reach the game
or the helper itself. Each write is
recorded with the original bytes, so that it can be undone.

## Safety and limits

Rules for version 1:

- **Made for single-player.** Stopar will not bypass, disable or hide from
  anti-cheat, and there is no Windows kernel driver. If a process has a known
  anti-cheat, Stopar warns before attaching that the account may be banned or the
  game may crash, and leaves the choice to you. If access is refused, it says so
  and stops.
- **The window never runs as root.** If the system denies access to a game, a
  small helper asks for a password. System-wide protection stays as it is.
- **The helper keeps one right.** After the password it switches back to your user
  and keeps only the permission to debug processes. It serves one game, so each
  attached game needs the password again. It refuses programs of other users and
  programs that protect themselves, such as `ssh-agent`.
- **The password path is verified on one machine only:** through the real `pkexec`
  with a 64-bit native and a 32-bit Wine program. An
  [installed helper](packaging/README.md) with its policy has not been tested.
- **The helper was reviewed, its newest changes were not.** The changes for Auto Assembler
  were checked by an independent reading, and what it found is fixed. These fixes and
  the speedhack were checked the same way. Nobody has checked the fixes that followed.
- **Table scripts are untrusted.** Stopar shows a script from a table before it is
  turned on for the first time, and again after any change of it. Code that a script
  adds to the game can do anything your account can, so turn on only scripts from
  people you trust.
- **Lua asks first.** The question lists what the scripts can do, and Stopar refuses them
  everything else. The default is to open the table without Lua, and a changed file asks
  again. If the system does not allow the sandbox (it needs Landlock and seccomp), Lua does
  not run and Stopar says why.
- **The sandbox does not cover the game.** A script that may add code to the game can do
  anything your account can through it. An independent reading found no way out of
  the sandbox and 18 other mistakes. A second one of the fixes found 8 more, 3 of them in
  what the question promises. All are fixed or named as limits in the
  [specification](SPEC.md#lua-in-v1), but **nobody independent has checked the last fixes**.
- **Watching a value needs the processor.** It has 4 watchpoints of 8 bytes, and a value
  that is not aligned takes more of them. They do not exist in many virtual machines,
  and a system with `perf_event_paranoid` above 2 forbids them; Stopar says so and does
  not change the setting. Writes that the kernel makes for the game are not seen.
- **The speed control stays in the game when Stopar disappears.** After a crash of Stopar,
  the game goes back to its real pace within three seconds, but the code stays until the
  game ends: without it, a game that is ahead would see time go back. A new Stopar can
  take it out.
- **Some games are out of reach.** The speed does not change for games that read the CPU's
  time counter directly or take their time from a server, and sound keeps its pace. Native
  games with the C library built in are refused.

## Licence

Stopar is MIT licensed, see [LICENSE](LICENSE). The bundled fonts are under the
SIL Open Font License 1.1: [Inter](assets/fonts/Inter-LICENSE.txt) and
[JetBrains Mono](assets/fonts/JetBrainsMono-OFL.txt). Hinting was removed from the
Inter files, because it distorts small text. Icons are from [Lucide](design/LICENSE-LUCIDE.txt).

Stopar is an independent project. It is not affiliated with or endorsed by Cheat
Engine, Valve or the makers of any game named here.
