# Changelog

## 0.1.0

First release.

- **Value scan** for integers, floats, text and byte patterns, with undo, a filter for values that change on their
  own, and comparison of snapshots before and after an action.
- **Address table** with groups, pointers, freezing and undo. It opens and saves `.CT` files of Cheat Engine and
  keeps what it cannot use.
- **Pointer scan** with a guide through restarts of the game. When there are too many paths, it says why and offers ways
  to make the search smaller. Libraries of the system are left out unless asked for.
- **Find what writes or accesses a value,** with a disassembler, a view of bytes and changes of code.
- **Auto Assembler** for 64-bit and 32-bit code, also scripts made from an instruction.
- **Speed of the game** from 0.1× to 10×.
- **Lua from tables** in a sandbox, after consent: memory, entries, timers, keys, a menu and web pages.
- **Helper** for native games and plain Wine, which needs a password. Games in Proton work without it.
- A package for Arch and an archive built on Ubuntu 24.04.

Known limits:

- Used on two real games through Proton, by one person on one computer (GNOME on Wayland, NVIDIA). A native game, Lua
  and tables made in Cheat Engine were not tried on a real game.
- The helper was tested through `pkexec`, but not installed with its policy.
- The automatic pointer search did not lead to a lasting path on a real game; one with chosen settings did.
- No windows of Lua scripts, no Mono or IL2CPP, no breakpoints that stop the game.
- When the speed is turned off before the game has cancelled a thread, one that still waits in the code of Stopar and is
  cancelled later does not clean up fully.
- Games that read the CPU's time counter directly or take their time from a server keep their speed.
