# Changelog

## Unreleased

- MCP server `stopar-mcp`: AI agents can scan, read and search the game you have opened. The access is off until you turn
  it on in the window, and Stopar asks you before each change of the game
- Skill for agents in `skills/stopar`

## 0.1.0

First release.

- Value scan for numbers, text and byte patterns, with undo and comparison of snapshots
- Address table with groups, pointers, freezing and undo; opens and saves `.CT` files
- Pointer scan with a guide through restarts of the game
- Find what writes or accesses a value, disassembler, changes of code
- Auto Assembler for 64-bit and 32-bit code, also scripts made from an instruction
- Speed of the game from 0.1× to 10×
- Lua from tables in a sandbox, after consent
- Helper with a password for native games and plain Wine
- Package for Arch and an archive for other distributions

Known limits:

- No windows of Lua scripts, no Mono or IL2CPP, no breakpoints that stop the game.
- Games that read the CPU's time counter directly or take their time from a server keep their speed.
- Finding what writes a value needs hardware watchpoints, which many virtual machines do not have.
- Keys of scripts do not work in windows that run natively on Wayland.
