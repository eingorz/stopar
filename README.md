<h1><img src="docs/banner.png" alt="Stopar: open-source memory scanner and debugger for single-player Linux and Proton games" width="100%"></h1>

[![CI](https://github.com/eingorz/stopar/actions/workflows/ci.yml/badge.svg)](https://github.com/eingorz/stopar/actions/workflows/ci.yml)

Stopar finds values such as health in the memory of a single-player game, changes or freezes them, and
finds the code that writes them. It is a native Linux program in Rust, made for Proton from the start.

> [!NOTE]
> This is an early version, 0.1.0.

![The main window: scan, results, address table and details of one address](docs/screens/01-main.png)

*Scan on the left, results in the middle, the address table below.*

## Features

- **Value scan:** numbers, text and byte patterns, exact, by range, by change or unknown
- **Address table:** groups, pointers, freezing and undo
- **Pointer scan:** a guide leads you through restarts to a path that lasts
- **Find what writes or accesses** a value, without stopping the game
- **Memory view:** disassembler and bytes, both can be edited
- **Auto Assembler:** 64-bit and 32-bit scripts, with the original code back when they are turned off
- **Speed control:** from 0.1× to 10×
- **Lua from tables:** in a sandbox, only after you allow it
- **`.CT` files:** opens tables of Cheat Engine and keeps the parts it cannot use

## Install

You need Linux on x86-64 and a graphics card with Vulkan.

**Arch Linux:**

```sh
git clone https://github.com/eingorz/stopar
cd stopar/packaging && makepkg -si
```

**Archive:** unpack it from the [releases](https://github.com/eingorz/stopar/releases) and start `./stopar`. It needs
glibc 2.39, `libxcb`, `libxkbcommon` and `libxkbcommon-x11`.

**From source:** you need Rust 1.101, GCC, `pkg-config` and the development files of `fontconfig`, `libxcb`,
`libxkbcommon` and `libxkbcommon-x11`.

```sh
git clone https://github.com/eingorz/stopar
cd stopar && cargo build --release
./target/release/stopar
```

## Quick start

1. Start a game, press `Ctrl P` in Stopar and pick it.
2. Type the number the game shows, choose its type and press `Enter`.
3. Change it in the game, type the new number and press `Enter`. Repeat until few addresses are left.
4. Press `Alt 2` for the results and `Enter` to add one to the table.
5. In the table (`Alt 3`), `F2` changes the value and `Space` freezes it. `Ctrl K` lists all commands.

![The memory view: disassembly, bytes, the instruction that writes the health, registers and a script](docs/screens/02-memory.png)

*The instruction that writes the health, and a script made from it.*

![The pointer guide: five addresses that hold the ammunition, 28 paths lead to one of them](docs/screens/12-real-game-pointers.png)

*Half-Life MMod after a restart: 28 of 22,067 pointer paths still lead to the ammunition.*

## Good to know

- Games in Proton need no password. Native games and plain Wine need the [helper](packaging/README.md), which asks for one.
- Stopar is for single-player games. It does not get around anti-cheat, and using it with one may get you banned.
- Scripts from tables can run anything in the game, with the rights of your account. Turn on only those from people you trust.
- Windows made by Lua, Mono, IL2CPP and breakpoints that stop the game are not supported yet.

## Roadmap

Next is an MCP server for AI agents, then the [rest of the way to 1.0.0](SPEC.md#roadmap).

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

The helper makes every change to the code of the game. The window, Lua and later MCP use the same commands.

## Licence

[MIT](LICENSE). The fonts [Inter](assets/fonts/Inter-LICENSE.txt) and [JetBrains Mono](assets/fonts/JetBrainsMono-OFL.txt)
are under the OFL 1.1, the icons are from [Lucide](design/LICENSE-LUCIDE.txt).

Stopar is an independent project, not affiliated with or endorsed by Cheat Engine, Valve or the makers of any game named here.
