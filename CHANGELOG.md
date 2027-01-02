# Changelog

## 0.2.0

AI agents, and ways to use them without leaving the game.

- MCP server `stopar-mcp`: AI agents can scan, read and search the game you have opened. The access is off until you turn
  it on in the window, and Stopar asks you before each change of the game
- You can let one agent change and freeze values by itself. That ends when you take it back, when the agent leaves and
  when the game ends
- Plugin for Claude Code with the server and a skill. The agent asks for the number you see, finds the value with you, and
  ends with a script in the table that you turn on again next time
- Search without leaving the game: you press `Home` when the value has changed and `End` when nothing has happened, and
  Stopar does a round after each. The keys count only in the game, and a wrong one can be taken back
- A strip above the game shows what the agent wants and how the search goes. `Delete` opens a line to write to the agent,
  for example the number you see now, and questions about values, which `Enter` allows and `Esc` refuses
- Agents can write Lua for keys, timers and several values at once. It runs only after a question in the window that shows
  the whole text and all it may do, each time, and apart from your own Lua. When it fails, the agent and the strip say so
- An agent can change and remove what it has added to the table, until you change, freeze or turn it on. `Ctrl Z` takes
  that back
- Addresses such as `engine.dll+10` also work in a library that the game loads later, for example with a map, and never
  lead to where it was before
- Lua can write values, but not code, in old 32-bit games in which all memory can run
- Scans take hexadecimal numbers such as `0x1EB46FB4`, for example to find what points to an address

Known limits:

- In old 32-bit games in which all memory can run, the strip and the permission in advance do not count: Stopar asks in the
  window about each change of a value by an agent.
- Scripts, bytes, code and the speed are allowed only in the window.
- The strip and the keys of the player do not work in games with a native Wayland window. Games in Proton normally run
  through XWayland, where they do.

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
