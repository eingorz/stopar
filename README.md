<h1><img src="docs/banner.png" alt="Stopar: open-source memory scanner and debugger for single-player Linux and Proton games" width="100%"></h1>

> [!IMPORTANT]
> **There is no usable program yet.** Stopar is in early development: access to
> processes and the value scanner exist as tested libraries, but there is no
> window and nothing to install. The images on this page are UI designs with
> sample data, not screenshots of a running program.

Stopar will be a native memory scanner and debugger for single-player games on
Linux: find a value such as health, change or freeze it, and find the code that
writes it. It is written in Rust.

- **Open source.** All of it, under the MIT licence.
- **Made to open `.CT` tables.** The goal is to load Cheat Engine tables, run what
  is supported, name what is not, and save the file without losing data.
- **Proton from the start.** Finding the real game process, Windows modules and
  32-bit games under Wine is part of the core design.

## Planned interface

![Design of the main window: a value scan, its results, the address table and details of one address](design/png/01-main-1440x900.png)

*Design, sample data. Scan on the left, results in the middle, the address table
below. Entries that Stopar cannot run say why.*

![Design of the memory view: disassembly, instructions that write an address, registers, a script and a hex view](design/png/02-memory-1440x900.png)

*Design, sample data. The code that writes a value, next to the script that
changes it.*

![Design of the pointer scan: steps on the left, pointer paths sorted by stability on the right](design/png/03-pointer-scan-1440x900.png)

*Design, sample data. Pointer paths, sorted by how many game restarts they
survived.*

More screens are in [design/png](design/png).

## Status and roadmap

Steps 1 and 2 are done. The password-protected helper was reworked after a review
and has yet to be tested again with a real password, see
[Safety and limits](#safety-and-limits).

What works, so far only as commands for the future window:

- **Value scan:** first and next scans with undo, for integers of 1 to 8 bytes,
  floats, text, byte patterns with wildcards, or all numeric types at once.
  Comparisons cover exact, bigger, smaller, between, unknown initial value,
  increased, decreased, by how much, changed and unchanged. `87` also finds a
  float of 86.7.
- **Self-changing values:** results that change without the player doing anything
  can be hidden and shown again.
- **Snapshot groups:** take snapshots before and after an action, and keep
  addresses that are the same within each group and differ between them.
- **The game keeps running** during a scan. Memory that disappears meanwhile is
  skipped and reported.

`cargo test` compares scans with a slow reference implementation on random data.
It also checks these things on small programs built for the purpose, 64-bit and
32-bit, running natively, under Wine and under Proton:

- the scans, filters and snapshots above
- reading and writing memory, and listing ELF and Windows modules
- finding the game process behind a launcher (Wine and Proton)
- a hardware watchpoint that reports the writing instruction without stopping
  the program
- a simple code hook, and restoring the original bytes
- the program keeps running after Stopar's processes are killed mid-operation
- the helper gives up root and refuses protected processes (native and Wine, the
  refusals native only; root is simulated in a user namespace)

With the default `ptrace_scope=1`, a Proton program could be opened directly. A
plain Wine or native program could not, unless Stopar started it. 32-bit programs
under Wine 11 have room for only a few pages of injected code so far. No real game
has been tested yet. Tests that cannot run on a machine are listed as ignored,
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

Version 1 is planned in this order:

1. ~~Test programs, access to game memory, and checks of watchpoints and code
   injection under Wine~~
2. ~~Value scan, filter for values that change on their own, snapshot comparison~~
3. Main window, address table, freezing values, `.CT` files
4. Pointer scan
5. Disassembler, hex view, "find what writes" and "find what accesses"
6. Auto Assembler scripts, code injection, speedhack
7. Lua scripts from tables, in a sandbox
8. Basic windows created by those scripts
9. A full run on a real Proton game

An MCP server for AI agents is planned after version 1. It would run locally,
read only by default, and ask before every write.

The full plan is in [SPEC.md](SPEC.md).

## Planned architecture

```mermaid
flowchart TD
    ui["Window (GPUI)"] --> app
    lua["Lua scripts, separate process"] --> app
    app["Shared commands and session"] --> core["Scan, snapshots, pointers"]
    app --> table[".CT tables"]
    app --> asm["Disassembler, Auto Assembler"]
    app --> inject["Code injection, speedhack"]
    app --> target["Processes and memory"]
    inject -- "always, for ptrace" --> helper["Helper process"]
    target -. "opens memory if access is denied" .-> helper
```

The helper makes every change to the game's code. It needs a password only if the
system denies direct access to the game.

The window and the scripts are to use the same commands. Each write is to be
recorded with the original bytes, so that it can be undone.

## Safety and limits

These are design rules for version 1:

- **Made for single-player.** Stopar will not bypass, disable or hide from
  anti-cheat, and there is no Windows kernel driver. If a process has a known
  anti-cheat, Stopar will warn once that the account may be banned or the game may
  crash, and leave the choice to you. If access is refused, it will say so and
  stop.
- **The window never runs as root.** If the system denies access to a game, a
  small helper asks for a password. System-wide protection stays as it is.
- **The helper keeps one right.** After the password it switches back to your user
  and keeps only the permission to debug processes. It serves one game, so each
  attached game needs the password again. It refuses programs of other users and
  programs that protect themselves, such as `ssh-agent`.
- **The password path is not verified yet.** The findings of a review are fixed and
  tested without a password. A test through the real `pkexec` and with an
  [installed helper](packaging/README.md) is still missing.
- **Table scripts are untrusted.** Lua will run only after consent, without access
  to files or the network. Code that a script injects into the game is outside
  that sandbox and can do anything your account can, so only open tables from
  people you trust.
- **Some games are out of reach.** The speedhack will not affect games that read
  the CPU's time counter directly or take their time from a server.

## Licence

Stopar is MIT licensed, see [LICENSE](LICENSE). The bundled fonts are under the
SIL Open Font License 1.1: [Inter](assets/fonts/Inter-LICENSE.txt) and
[JetBrains Mono](assets/fonts/JetBrainsMono-OFL.txt). Icons in the designs are
from [Lucide](design/LICENSE-LUCIDE.txt).

Stopar is an independent project. It is not affiliated with or endorsed by Cheat
Engine, Valve or the makers of any game named here.
