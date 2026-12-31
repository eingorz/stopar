<h1><img src="docs/banner.png" alt="Stopar: open-source memory scanner and debugger for single-player Linux and Proton games" width="100%"></h1>

[![CI](https://github.com/eingorz/stopar/actions/workflows/ci.yml/badge.svg)](https://github.com/eingorz/stopar/actions/workflows/ci.yml)

Stopar finds values such as health in the memory of a single-player game, changes or freezes
them, and finds the code that writes them. It is a native Linux program in Rust, made for Proton
from the start, and it opens the `.CT` tables of Cheat Engine.

> [!IMPORTANT]
> **This is 0.1.0, a first release.** One person has used it on two real games through Proton, on
> one computer. Everything else was tested on small programs made for the purpose.
> See [what was tried](#what-was-tried).

![The main window: a finished value scan, its results, the address table with a frozen value and details of one address](docs/screens/01-main.png)

*A test program running in Proton. Scan on the left, results in the middle, the address table
below. Entries that Stopar cannot use say why.*

## Install

You need Linux on x86-64 and a graphics card with Vulkan.

**Arch Linux, as a package:**

```sh
git clone https://github.com/eingorz/stopar
cd stopar/packaging
makepkg -si
```

It builds the current source and installs the window, a menu entry, and the helper that Stopar needs
for some games.

**Other distributions, as an archive:** download it from the
[releases](https://github.com/eingorz/stopar/releases), unpack it and start `./stopar`. It is built on
Ubuntu 24.04, so it needs glibc 2.39 or newer, `libxcb`, `libxkbcommon` and `libxkbcommon-x11`.

**From source:** you need Rust 1.101, GCC, `pkg-config` and the development files of `fontconfig`,
`libxcb`, `libxkbcommon` and `libxkbcommon-x11`.

```sh
git clone https://github.com/eingorz/stopar
cd stopar
cargo build --release
./target/release/stopar
```

| Without installing the helper | |
|---|---|
| Games in Proton | Stopar works; the system lets it access them directly |
| Native games, plain Wine | with the usual system settings, Stopar cannot open them |

The package installs the helper. For the archive and a build from source, two commands
[install it](packaging/README.md). It asks for an administrator's password for each game.

## Your first value in two minutes

1. Start a game and then Stopar. Press `Ctrl P` and pick the game.
2. Type the number the game shows, such as 87 ammunition, choose its type and press `Enter`. If you do not
   know the type, choose "All types".
3. Fire a shot, type the new number and press `Enter` again. Repeat it until few addresses are left.
4. Press `Alt 2` to go to the results and `Enter` to add the right one to the table below.
5. In the table (`Alt 3`), `F2` changes the value and `Space` freezes it.

The address is different after the next start of the game. `Ctrl B` looks for a pointer path that finds
the value again and leads you through the restart. `Ctrl S` saves the table, `Ctrl K` lists all commands.

To try it without a game, run `cargo run --release -p stopar --example test_game`: a harmless program with a
health of 100.

## What it can do

- **Find values** by exact number, range, change or unknown value, as integers, floats, text or bytes.
  Values that change on their own can be hidden, and snapshots before and after an action compared.
- **Freeze and change them** in an address table with groups and pointers. Edits can be undone.
- **Find pointer paths** that last over restarts, with a guide through the restarts.
- **Find what writes or accesses a value** (`F6`, `F5`) without stopping the game, and read the code in a
  disassembler.
- **Run Auto Assembler scripts,** 64-bit and 32-bit, from tables or made from an instruction (`Ctrl I`). The
  original code comes back when a script is turned off, and also after a crash of Stopar.
- **Change the speed** of the game from 0.1× to 10×.
- **Run Lua from tables** in a sandbox, after you have seen what the scripts use and allowed it.
- **Keep `.CT` files intact:** a table without edits is saved byte for byte, and what Stopar cannot use stays in it.

What exactly is supported is in the [specification](SPEC.md).

![The memory view: disassembly with a jump to added code in amber, bytes below, and on the right the instruction that writes the health, registers and the script that is on](docs/screens/02-memory.png)

*The test program again. Stopar found the instruction that writes the health and made a script from it. The
script is on, and the health no longer falls.*

![Pointer guide on a real game: 28 of 22,067 paths lead to one of five addresses that hold the ammunition](docs/screens/12-real-game-pointers.png)

*A real game, Half-Life MMod through Proton. After the first restart, 28 of 22,067 paths lead to one of the
five addresses with the right value. Taken with an older version.*

![The question before Lua from a table runs: what the scripts use, what is blocked, their text, a warning, and Open without Lua as the default](docs/screens/08-lua-consent.png)

*Lua from a table runs only after you allow it. What the question does not list, the scripts do not get.*

More pictures, all from the test program, are in [docs/screens](docs/screens).

## What does not work

- Windows made by Lua scripts, Mono and IL2CPP, and [parts of the Lua API](SPEC.md#lua). A script that needs them
  stops with the name of the function and the line. Of 442 public tables with Lua, 133 use only what Stopar has;
  this was counted from their text, none of them was run.
- Breakpoints that stop the game.
- The speed of games that read the CPU's time counter directly or take their time from a server. Sound keeps
  its pace.
- Finding what writes a value where the processor's watchpoints are missing, as in many virtual machines, or
  forbidden by the system (`perf_event_paranoid` above 2).
- Keys of scripts in windows that run natively on Wayland.

## What was tried

One person, one computer: CachyOS, GNOME on Wayland, an NVIDIA card, games through Proton. Nothing was measured there.

| Game | What worked |
|---|---|
| Forgive Me Father 2, 64-bit | finding the ammunition, changing and freezing it, finding what writes it, changing the speed |
| Half-Life MMod, 32-bit | finding the ammunition and what writes it; a script made from that instruction, turned on and off; a script that remembers the address of the player at a shot, and a table entry `[name]+504` on top of it; a pointer scan over two restarts; saving the table, restarting the game and Stopar, and opening it again with the right values |

The pointer scan used 5 offsets up to 1000 (hexadecimal) from the main module. It found 22,067 paths, and 28 were
left after the first and also after the second restart. A first search with all modules and negative offsets
stopped at the limit of 5 million paths, and the automatic one did not lead to a path that lasts.

The helper with a password was tested through the real `pkexec` with a 64-bit native and a 32-bit Wine program.

**Not tried:** Lua and tables made in Cheat Engine on a real game, a native game, the installed helper with its
policy, and any other computer. On Wayland, scaling, the clipboard, file dialogs and dropping a file were not checked
one by one.

`cargo test` runs the whole way on test programs, 64-bit and 32-bit, natively, in Wine and in Proton. CI covers only
the native 64-bit part. [What the tests check and what was measured](SPEC.md#tests-and-measurements).

## Safety

- **Made for single-player.** Stopar does not bypass, disable or hide from anti-cheat. If a process has a known
  one, Stopar warns that the account may be banned, and leaves the choice to you.
- **The window never runs as root.** Only the small helper does, for a moment: it switches back to your user and
  keeps the permission to debug processes, for one game. System-wide protection stays as it is.
- **Scripts from tables are untrusted.** Stopar shows them before they run. Lua is in a sandbox, but code that a
  script adds to the game can do anything your account can. Turn on only scripts from people you trust.
- **After a crash of Stopar** the game goes on, changed code is restored and frozen values are released. Only
  the code for the speed stays until the game ends, at the real pace.
- **Reviews:** the helper, the scripts and the sandbox were read by independent reviewers and what they found is
  fixed or named as a limit. Nobody independent has checked the last fixes.

[The details](SPEC.md#rights-to-read-memory) are in the specification.

## Roadmap

1.0.0 is for the whole planned set of features. This release has the first part. What comes next, without dates:

1. An MCP server for AI agents, local and read only by default; it asks before every write
2. A script that remembers an address by itself, made from an instruction found with `F6`
3. Basic windows of Lua scripts
4. A full debugger
5. Structure Dissect with a filter for differences
6. Mono and IL2CPP
7. The rest of the Lua API
8. Trainers
9. ceserver
10. Tables that work well with git diff

DBVM, a Windows kernel driver and getting around anti-cheat stay out. Changes are listed in the
[changelog](CHANGELOG.md).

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

## Licence

Stopar is MIT licensed, see [LICENSE](LICENSE). The bundled fonts are under the
SIL Open Font License 1.1: [Inter](assets/fonts/Inter-LICENSE.txt) and
[JetBrains Mono](assets/fonts/JetBrainsMono-OFL.txt). Hinting was removed from the
Inter files, because it distorts small text. Icons are from [Lucide](design/LICENSE-LUCIDE.txt).
The package and the archive contain the licences of all libraries in the programs; none of them is GPL.

Stopar is an independent project. It is not affiliated with or endorsed by Cheat
Engine, Valve or the makers of any game named here.
