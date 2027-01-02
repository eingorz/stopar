# Changelog

## Unreleased

- MCP server `stopar-mcp`: AI agents can scan, read and search the game you have opened. The access is off until you turn
  it on in the window, and Stopar asks you before each change of the game
- Search without leaving the game: you press `Home` when the value has changed and `End` when nothing has happened, and
  Stopar does a round after each. The keys count only in the game, and a wrong one can be taken back
- A strip above the game shows what the agent wants, how the search goes, and what the agent says. `Delete` opens a line to
  write to it and questions about values, which `Enter` allows and `Esc` refuses. While you write, the game gets no key.
  Questions about scripts, bytes, code and the speed are only in the window
- Agents can write Lua for keys, timers and several values at once. It runs only after a question in the window that shows
  the whole text and all it may do, each time, in the sandbox and apart from your own Lua
- You can let one agent change and freeze values by itself. That ends when you take it back, when the agent leaves and
  when the game ends
- A number you write to the agent in the middle of a search is used in that search
- Plugin for Claude Code with the MCP server and a skill. The agent asks for the number you see, finds the value with you,
  and ends with a script in the table that you turn on again next time
- Addresses such as `engine.dll+10` also work in a library that the game loads later, for example with a map, and never lead
  to where it was before
- Lua can write values in old 32-bit games in which all memory can run, and still not their code. The question before Lua
  runs says what that means
- An agent can change and remove what it has added to the table, until you change, freeze or turn it on. `Ctrl Z` takes each
  of that back
- An agent can count the places of a pattern of bytes in a library, without changing the scan
- Scans take hexadecimal numbers such as `0x1EB46FB4`, for example to find what points to an address. Too large ones are an
  error
- When Lua of an agent fails, the agent hears of it at once, and the strip above the game says so too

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
