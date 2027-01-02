# Stopar: specification of 0.2.0

A native Linux memory scanner and debugger for single-player games, both native and through Wine/Proton. Rust, MIT licence. The look is in [design/](design/README.md).

**Scope of 0.1.0,** to which 0.2.0 adds [AI agents](#ai-agents): scanning, `.CT` tables, freezing, pointer scan, disassembler, "find what writes/accesses", Auto Assembler, speedhack, a subset of Lua for scripts in tables. In addition, comparison of snapshot groups, exclusion of addresses that change on their own, and automatic search for the base address and pointer.
**Later:** see the [roadmap](#roadmap) to 1.0.0.
**Never:** DBVM, a Windows kernel driver, bypassing or disabling anti-cheat, or hiding from it.

**Anti-cheat:** the user decides. For a process with a known anti-cheat, Stopar warns once before attaching that the account may be banned or the game may crash, and that Stopar is meant for single-player. The user can continue and have the choice remembered for that game. If the system or the anti-cheat denies access, Stopar shows a clear error and stops.

**Priorities from a survey of complaints:** the tool must start, find a value under Proton and never freeze the game. A native Cheat Engine for Linux already exists (a closed trial), so Stopar differs by open source code, support for `.CT` and Proton as a basic feature.

**Goals of 0.1.0, and what came of them:**
1. `cargo test` passes the whole path from a scan to injection and speedhack on a test program, natively and through Wine. **Done.**
2. A `.CT` table from Cheat Engine opens, works and saves without losing data. 160 public tables open and save byte for byte; what Stopar cannot use in them is named.
3. The same path can be clicked through in the UI on a real game through Proton. **Done.**

## Roadmap

1.0.0 means that all of this is done. There are no dates.

1. **Done in 0.2.0:** an [MCP server](#ai-agents) for AI agents
2. A script that remembers an address by itself, made from an instruction found with `F6`
3. Basic [windows of Lua scripts](#later-lua-windows)
4. A full debugger
5. Structure Dissect with a filter for differences
6. Mono and IL2CPP
7. The rest of the Lua API
8. Trainers
9. ceserver
10. Tables that work well with git diff

## UI: GPUI

I recommend `gpui-kit` 1.2.0 (longbridge, formerly gpui-component), which pins `gpui` 0.3.0. Both are under Apache-2.0, which is compatible with MIT; there is no GPL in the dependency tree.

The [spike](spikes/gpui/README.md) on this machine runs natively on Wayland and an RTX 5070 Ti: 100,000 rows, a filter, shortcuts, about 205 MB of RAM. The median was 5.55 ms per frame in three runs (180 Hz) and 16.69 ms in the last one (60 Hz); I did not verify the cause of the difference, most likely another monitor. Limitations: the API changes quickly (three releases of gpui-kit in December), so versions are pinned exactly. A window without focus is limited to 30 fps by default. The fallback is `egui` (MIT/Apache-2.0), which is easier but has worse typography.

## Architecture

A diagram is in the [README](README.md#architecture).

The helper makes every change to the game's code. It needs a password only if the
system denies direct access to the game.

The window, Lua scripts and AI agents use the same commands; the process with Lua and
`stopar-mcp` cannot reach the game or the helper themselves. Each write is
recorded with the original bytes, so that it can be undone.

| Crate | Contents |
|---|---|
| `stopar-core` | scan, snapshots, pointer scan, value types; no UI and no syscalls |
| `stopar-app` | shared commands and session state, independent of the UI |
| `stopar-target` | processes, memory maps, reading and writing, breakpoints, PE and ELF modules |
| `stopar-asm` | disassembler (`iced-x86`, MIT), which instruction touched memory, the parser and translation of Auto Assembler |
| `stopar-table` | `.CT`, lossless edits |
| `stopar-inject` | the code that changes the speed of time in a game (C, built for 64-bit and 32-bit) and the same computation in Rust; allocation in the target and jumps are in `stopar-helper` |
| `stopar-lua` | the process with Lua, without access to the system, its protocol, and what is known about functions |
| `stopar-helper` | a small privileged process with a narrow protocol |
| `stopar-agent` | what agents may ask for: the tools, the messages and the unix socket |
| `stopar-mcp` | MCP server over standard input and output, which passes calls on to the window |
| `stopar` | UI in GPUI |

**One set of commands:** attaching, scanning, results, the table, the disassembler and scripts are commands in `stopar-app`. The window, Lua and agents call them, so the logic is written once. Each command carries its origin (user, Lua, agent) and says whether it only reads, writes, or injects code. Writes are stored in a history with the original bytes, so that they can be undone.

A scan runs in parallel over blocks in the background, results lie in `mmap` files and the UI reads only the visible rows. The files are compressed (LZ4) and have no name, so the kernel frees them even after a crash. They lie in `~/.cache/stopar`, the default limit is 16 GiB, and 1 GiB on the disk always stays free. When space runs out, the oldest steps are dropped and undo can no longer return to them. We will not use Keystone (GPL-2.0); Auto Assembler builds instructions through `iced-x86`, the text parser is our own.

## Proton as a basis

- **The real game process:** we walk the process tree of the launcher (Steam, Heroic, Lutris) and pick the process that has the game's `.exe` in memory. Helper processes of Wine and the launcher are hidden; when in doubt, we offer a choice.
- **Our own list of modules:** it is put together from `/proc/pid/maps`, PE headers in memory and the loader list in the PEB, 32-bit and 64-bit. It does not rely on the Windows API, which returned an empty list for 32-bit games under Wine. This is what makes `game.exe+offset` work.
- **Libraries that come and go:** many games load a library only with a map, and unload it again. Names of modules are translated the same way everywhere: for agents, the table, pointers, scripts, Lua and the labels of results. Whoever asks for one address gets the modules as they are at that moment. What is drawn again and again reads the list at most every two seconds, and only if the maps of the process have changed. Before a module is used, its first bytes are compared with those that were found, so an address in a library that is gone or was loaded elsewhere is never used, not even for a moment. The same goes for a name that a script has given to an address in it.
- **An empty scan** never ends with just a zero: the UI says how much memory was read and what failed, and suggests another value type.

## Rights to read memory

With `ptrace_scope=1`, a process may open the memory of others for writing only for its descendants, or with `CAP_SYS_PTRACE` in the user namespace of the target.

| Option | Assessment |
|---|---|
| Direct access | Works for a process in a user namespace created by the same user. **Verified for Proton in the Steam Runtime**, 64-bit and 32-bit, for ptrace as well. The kernel denies access to an ordinary unrelated process and to plain Wine. |
| **Polkit helper** | **Recommended.** Password once for each attached game, only a small process holds the rights, the system does not change. |
| `cap_sys_ptrace` on the binary | No password, but anyone under the same user can misuse the program to read other processes. |
| Starting the game through `stopar run` | No root, the game is a descendant of the helper. **Verified** natively and in Wine. It cannot attach to a running game, and access ends with the helper. If the game starts in its own user namespace, access need not end; access from outside is verified, but some distributions restrict these namespaces. |
| `ptrace_scope=0` | Weakens the whole system. Stopar will never do or offer this. |

Procedure: try direct access first and offer the helper if it is denied. The helper checks that the target belongs to the calling user and is not protected, opens `/proc/pid/mem` and passes the file descriptor through a unix socket. It always performs the ptrace operations; where direct access is enough, it runs without root and without a password. The protocol has six requests: open, allocate, free what it allocated, replace bytes in up to 512 places at once (1 kB in one place, 8 kB together), revert, and keep, which leaves a patch in the program for good. Only the speedhack uses the last one. The UI never runs as root.

**The helper with a password:**

- **What runs as root:** only `/usr/lib/stopar/stopar-helper`, started through `/usr/bin/pkexec`. The path is fixed in the code, and the file and all directories above it must belong to root and be writable only by root. Only the user can ask for the helper, not a script. The polkit policy and the installation are in [packaging](packaging/README.md).
- **Giving up root:** before it does anything else, the helper switches to the UID, GID and groups of the user and keeps only `CAP_SYS_PTRACE`. It empties the bounding set, sets `no_new_privs` and disables its own dumps.
- **One helper, one game:** the password is needed once for each attached game, not once per session. A helper that accepted more targets would turn one password into access to all programs of the user for as long as it runs.
- **Order:** the helper opens a pidfd and the `/proc/PID` directory, checks the owner, stops the process, checks again and only then opens its memory. These descriptors stay open, so a reused PID or an `exec` never leads it to another program. The watchdog gets the same descriptors.
- **Refused:** a process in which any UID or GID differs from the user's, one with capabilities, one that disabled dumps, and one in a user namespace that somebody else created.

**Verified** without a password as root of a separate user namespace, natively and in Wine, 64-bit and 32-bit; the refusals natively only. After these changes, the path through the real `pkexec` was **verified on one machine**, native 64-bit and Wine 32-bit. The installed helper with its policy is **not verified yet**. The changes of the helper for Auto Assembler were checked by an independent reading and its findings are fixed; these fixes and the changes for the speedhack were checked the same way, and the fixes that followed were not. Two password prompts: `STOPAR_TEST_PKEXEC=1 cargo test -p stopar-helper --test real -- privileged --test-threads=1`.

## Breakpoints and injection

- **Find what writes/accesses:** a hardware watchpoint through `perf_event_open`, which does not stop the game. The kernel requires only the right to read for it, so Yama does not restrict it: **verified**, it works even on a process whose memory we may not open. The kernel reports the address behind the instruction, `stopar-asm` finds the one that made the access, see the results of step 5. At most 4 at a time, 8 bytes each. It does not see writes that the kernel makes for the program. It needs `perf_event_paranoid` of at most 2. **There is no fallback** through debug registers and ptrace: each hit would stop the game, a crash of the tracer would leave the registers set, and `wineserver` needs ptrace as well. Where `perf` is not available, Stopar says so.
- **Wine:** `wineserver` uses ptrace as well, and a process can have only one tracer. So we attach briefly and detach right away.
- **Safe detaching:** the tracer is the helper, not the UI. Before each intervention it records the original bytes and the state of registers. After an error, a timeout or a crash of the UI it restores the bytes, clears the debug registers, detaches and lets the game run on. The kernel removes `perf` watchpoints itself. For a crash of the helper itself, a watchdog process also holds the record. We do not use `PTRACE_O_EXITKILL`. **Verified** with `kill -9` of the UI, of the helper at seven points of an intervention, and of a process with a watchpoint: the program runs on and the code is unchanged. If one part cannot be restored, the others still are, and what remains is reported.
- **Patches:** one patch can have many places; all of them are replaced and restored together, or none is. Two active patches must not overlap. Bytes are replaced and restored only when no thread stands inside them or will return there, judged by the addresses on its stack; otherwise the helper lets the game run for a moment and tries again for up to half a second. Then the patch stays whole and the helper reports it. The searches of the stacks together hold the game for about 0.2 s at most, and before the next attempt it runs for at least as long as it stood; what could not be searched counts as in use. Memory of a script stays when its patch could not be restored whole. When one place cannot be restored, the others still are, and a place that is no longer in the program counts as restored.
- **Orphaned thread:** after the death of the tracer the kernel releases the threads at once, so registers cannot be restored in time. A syscall in the target therefore runs from the code `syscall; jmp $`: the thread waits in it until the watchdog restores it. The code lies in the unused end of a page.
- **Crash of the helper and the watchdog at once:** a finished hook stays written and the program runs on (verified). If both crashed in the middle of a syscall, one thread would stay stuck; we neither verify nor handle this.
- **32-bit:** new Wine (WoW64) runs a 32-bit game in a 64-bit process. We take the bitness from the PE header and the `CS` selector, not from ELF. **Verified** in Wine and in Proton.
- **Injection:** stop the threads, run `mmap` in the target, write the code, replace the instructions and let the threads go. We allocate code within ±2 GB of the hook, for 32-bit below 4 GB. For a 64-bit program there was free space right before the module, in Wine and in Proton. If there is none, an absolute jump remains (14 bytes, moves more instructions; verified). If nothing works, the script does not turn on and says why. If a thread stands inside the replaced bytes, we move it.
- **32-bit under Wine 11.23: `mmap` below 4 GB is not possible.** Wine reserves the whole 4 GB and would eventually overwrite a foreign mapping inside. So Wine itself allocates, 1 MB at a time. The helper puts a small piece of code (the gate) into the rest of the 64 kB block behind a module that is never unloaded, where Wine does not allocate. It sends a thread there that saves all registers, calls `NtAllocateVirtualMemory`, restores them and jumps back. Only a thread in 32-bit code is sent, never one inside Wine, where it could hold a lock. If all threads wait in Wine, as in a game in the background, the address where they go on in 32-bit code is replaced, and the first one to wake up does the work. The thread returns on its own, so a crash of the helper leaves nothing behind but the gate, and the next helper frees threads that would still go through it. The address that Wine returns is checked before it is used. **Verified** in Wine, also with a program that takes all of its addresses and with `kill -9` at both moments. The Proton we tried has free space and does not need this.
- **Freeing:** memory of a script is freed only when no thread runs in it and no stack holds an address in it. If the code contains a call, it always stays, because a function may return there from a stack we do not see (fibers).
- **Syscall user dispatch** is enabled in both Wine and Proton. We turn it off during injection through `PTRACE_SET_SYSCALL_USER_DISPATCH_CONFIG` and then restore it. It is a safeguard: in a test, injection in Wine worked without it as well.

## Auto Assembler

Our own parser and translation in `stopar-asm`, 64-bit and 32-bit. What is supported follows from the scripts of public tables, counted in the results of step 6. Anything else is an error with a line; nothing is skipped.

| Area | Supported |
|---|---|
| Parts | `[ENABLE]`, `[DISABLE]`; lines before the first one belong to both; comments `//`, `/* */`, `{ }`; `{$asm}`, `{$strict}` |
| Memory | `alloc(name,size,near)`, `globalalloc`, `dealloc(name)`, `dealloc(*)`; at most 1 MB each and together for one script |
| Names | `label`, also without a declaration, `@@:` with `@f` and `@b`, `define`, `registersymbol`, `unregistersymbol(name)` and `(*)` |
| Searching | `aobscan`, `aobscanmodule`, `aobscanregion`, with `?`, `??`, `*`, `x` and halves such as `4?`; there must be exactly one place |
| Checking and reading | `assert`, `readmem`, `reassemble` |
| Data | `db`, `dw`, `dd`, `dq` with hexadecimal numbers, `#10`, `(int)`, `(float)`, `(double)`, texts and names; `resb` to `resq`, `align`, `nop N` |
| Addresses | `game.exe+10`, `"my game.exe"+10`, `$process`, `[pointer]+8`, symbols; `+`, `-`, `*` |
| Instructions | all that `iced-x86` knows except AVX-512; a missing size means 4 bytes, for `push`, `pop`, `call` and `jmp` a pointer; `short`, `near` and `far` |

- **Lua:** `{$lua}`, `luacall` and commands added by `registerAutoAssemblerCommand`, see [Lua](#lua).
- **Not supported:** `{$c}`, `createthread`, `include`, `loadlibrary`, `fullaccess`, structures, sections as addresses (`game.exe.text`), functions of modules by name.
- **`createthread` was refused on purpose:** two of the 79 tables with scripts use it. A crash of the new thread would end the game, its code could not be taken back, and memory it runs in could never be freed.
- **Jumps** are as short as they can be. In 64-bit code, one that does not reach becomes 14 bytes. Memory without `near` goes next to the first code the script changes, so 5 bytes are enough.
- **Checked before anything is written:** the whole script is translated for made-up addresses of its memory. Replaced code has to end where an instruction ends, and jumps back have to lead to the start of one.
- **All or nothing:** memory is filled first, then the helper replaces all bytes while the game stands still. When a script is turned off, the original bytes come back and are compared. What `[DISABLE]` writes to memory for values is written too; if it would leave other code than the original, the original stays and Stopar says so. If `[DISABLE]` fails, the original bytes come back as well.
- **Permission:** a script from an opened table is shown before it runs, with a warning that added code can do anything the user can. The default is not to run it. The permission belongs to the exact text (SHA-256), for this run or until the text changes. A changed script from somebody else asks again. Scripts written in Stopar do not ask.
- **Limits:** 1 MB of text and 2 MB after `define`, 8 MB of result, 256 allocations, 512 patterns, 4,096 symbols and places. Work grows in proportion to the text.

## Speedhack

Functions that tell the time jump to code of ours, which asks the original function and returns `base + (real - base) × speed`. When the speed changes, the base is computed again, so time neither jumps nor goes back. The speed can be 0.1 to 10; outside of that, waits get too long or too short for a game to bear.

| | Functions |
|---|---|
| Wine, Proton | `QueryPerformanceCounter` and `timeGetTime` (through `NtQueryPerformanceCounter`), `GetTickCount` and `GetTickCount64` in `kernel32` and `kernelbase`, `NtGetTickCount`; `Sleep` and `SleepEx` (through `NtDelayExecution`) |
| Native, time | `clock_gettime` for the monotonic, raw, boot, wall and coarse clocks, `timespec_get`, and `gettimeofday` and `time`, which 64-bit programs call directly in the vDSO |
| Native, waits | `nanosleep`, `clock_nanosleep`, `usleep`, `sleep`; waits until a given time: `pthread_cond_timedwait`, `sem_timedwait`, `pthread_mutex_timedlock`, `pthread_rwlock_timed*`, `pthread_timedjoin_np`, their `clock` variants, `cnd_timedwait`, `mtx_timedlock`, `timerfd_settime`, and `FUTEX_WAIT_BITSET` and `futex_waitv` through `syscall`; in 32-bit programs also the variants with 64-bit time |

- **Game first:** all functions are replaced at once while the game stands still, or none is. At that moment the code still returns the real time. It takes no locks: a thread may be stopped or killed anywhere in it and the others go on. The latest time returned is remembered for each clock, and nobody gets an earlier one. The code adds 10 to 20 ns to one question.
- **Changing the speed:** Stopar writes a new record and then one byte that makes it valid. The change begins 20 ms later, and the record holds the old speed for the time before.
- **After a crash of Stopar:** a speed is valid for 3 s and Stopar prolongs it every half a second. When nobody does, time goes on at its real pace from where it is. The jumps stay until the game ends, because without them the time of a game that is ahead would go back. So the helper leaves this patch alone when it ends (`Keep`); the crash of the helper alone changes nothing. A new Stopar finds the code and can use it or put the original back, after it has checked that all of it is there. The data have a version number of their own, so builds by different compilers understand each other.
- **1× and turning off** are not the same. At 1×, time has its real pace but stays as far from the real one as it is. Turning off lets it return: at half the speed when the game is ahead, at twice when it is behind. Once they are the same, the original code is put back. For `QueryPerformanceCounter`, only an answer that the game has got proves that, so with a paused game Stopar waits and says so. This also finishes without Stopar, except for putting the code back.
- **Waits:** a wait that is until a time of the game is converted, or a game that is an hour ahead would wait for an hour. It is made of steps of at most 0.25 s, so it follows changes of the speed and does not get stuck at a low one. Functions that may wake up without a reason do so after a step. Waits for objects in Windows (`WaitForSingleObject`) and `poll` take a length of time and keep the real one, so they always end. The clock follows from the function and its arguments; only `pthread_cond_timedwait` and `timerfd_settime` do not say it, and there the size of the time tells. An alarm more than ten years away is left as it is.
- **Which clock Wine uses** for `QueryPerformanceCounter` depends on its version. Stopar finds it out from the answers and checks it all the time, because clocks that were the same differ after the computer has slept.
- **Cancelled threads** (`pthread_cancel`) clean up through our code as well: when a game first cancels a thread, the code registers its unwind tables with `libgcc_s`. `pthread_exit` in a signal handler during a wait is not covered unless the game has cancelled a thread before. Threads that cancel others for the first time at the same moment wait for each other, at most for about a second. **Known limit:** when the speed is turned off before the game has cancelled any thread, and a thread that still waits in our code is cancelled after that, functions it was called from do not clean up, and a lock of the game may stay locked. Keeping this one function replaced after "Turn off" would avoid it, but then the original code would not be back.
- **Who gets the real time in native games:** the C library itself, drivers, sound, the window system and overlays, by the address of the caller. They compare it with the system, and with another time they could wait forever.
- **Not affected:** games that read `rdtsc` or the shared page of Windows themselves, time from a server, sound, the wall clock in Windows programs (`GetSystemTime`), CPU time. When the game has not asked for the time for 3 s, Stopar says that the speed has no effect.
- **Refused:** programs with the C library linked in, because their waits could not follow; programs in a time namespace of their own; functions that a script has replaced. A script or a change by hand over the functions of the speedhack is refused as well.

## The `.CT` format

XML with the root `CheatTable`: nested `CheatEntry`, `AssemblerScript`, `LuaScript`, `Structures`, `UserdefinedSymbols`, `CheatCodes`, `Comments`. Offsets are hex; the last one listed is applied first, which matches the public AssaultHook table.

We keep the original file as bytes and remember the ranges that belong to entries. Saving replaces only changed values, so unknown elements, order, indentation and line ends stay. Test: opening and saving without edits gives a file identical byte for byte. **Unsupported parts:** a summary appears after loading, for example "10 of 11 entries work, 1 calls `createMenuItem`". Each affected entry has its own reason and cannot be turned on. Nothing is skipped silently and nothing is lost by saving.

## Lua

The table's `LuaScript` and `{$lua}` blocks in scripts are run. The list is based on functions called by 100 public tables with Lua. How they behave follows from the public documentation of Cheat Engine (`celua.txt`):

| Area | Functions |
|---|---|
| Memory | `read*` and `write*` for `Integer`, `SmallInteger`, `Qword`, `Float`, `Double`, `Bytes`, `String`, `Pointer` |
| Addresses | `getAddress`, `getAddressSafe`, `AOBScan`, `AOBScanUnique`, `registerSymbol`, `unregisterSymbol`, `errorOnLookupFailure` |
| Process | `openProcess` (also `OpenProcess`), `getProcessIDFromProcessName`, `getOpenedProcessID`, `getProcesslist`, `getAutoAttachList`, `targetIs64Bit` |
| Table | `getAddressList`, finding a record by description and ID; `Active`, `Value`, `Address`, `CurrentAddress`, `Type`, `OnActivate`, `OnDeactivate` |
| Actions | `autoAssemble`, `speedhack_setSpeed`, `createTimer`, `createHotkey`, `sleep`, `showMessage`, `messageDialog`, `print`, `getCEVersion` |
| Smaller ones | `getNameFromAddress`, `getModuleSize`, `inModule`, `AOBScanModuleUnique`, `readByte`, `writeByte`, `autoAssembleCheck`, `registerAutoAssemblerCommand`, `speedhack_getSpeed`, `synchronize`, `processMessages`, `getTickCount`, `printf`, tables of bytes, `bAnd` and the like, `closeCE` (ends only the script) |
| Menu, keys, pages | `getMainForm` (only its `Menu`), `createMenuItem` with `Caption`, `OnClick`, `ShortCut`, `Checked`, `Enabled`, `Visible` and items inside; `isKeyPressed`; `shellExecute` (also `ShellExecute`) for web pages |
| Older names | `addresslist_*`, `memoryrecord_*`, `timer_*`, `strings_*`, `stringlist_*`, `object_destroy` for the same operations |

**An unsupported call** ends with an error that names the function, the line and the affected entry, for example "Table script, line 12: createForm: Stopar does not show windows from Lua yet". Only that script stops. Known names are reported right after the table is loaded.

**Differences from Cheat Engine:**
- Timers run at most every 10 ms, one after another. A timer whose function fails stops.
- `openProcess` works only for the game the user has opened. Without one, the user is asked; `getAutoAttachList` only offers the game.
- `getProcesslist` lists games, not all programs of the user.
- The speed can be 0.1 to 10, so `speedhack_setSpeed(0)` is an error.
- `autoAssemble` that replaces the same code again takes the earlier change back first.
- **Menu:** items of a script are under "Script menu" next to "Lua running" and among the commands (`Ctrl K`), always marked as from the script and behind those of Stopar. At most 100 items, 5 levels and 100 characters each. Their shortcuts work in the window of Stopar, except for keys of writing. Nothing of Stopar can be changed: hiding panels of Cheat Engine and changing the title is left out with a note, everything else on `getMainForm` is an error.
- **`isKeyPressed`** answers only about keys that the question has shown. A key that the text does not name is refused, and the next question shows it. Keys of writing (letters, digits, signs, space, Enter, Tab, Backspace, Shift, Caps Lock) are "not pressed" unless Ctrl, the left Alt or Super is held, or the window of Stopar is active and nobody writes in it. It needs X11 or XWayland.
- **`shellExecute`** opens only `http` and `https`. Lua only asks; Stopar shows the whole address, and "Do not open" is the default. Agreeing is possible once the question was in sight for a second without a dialog over it, so that the question cannot appear under a click. One question at a time, and none after a refusal until Lua runs again. Refused are programs, files, parameters, other schemes, addresses over 500 characters, characters outside of ASCII, and a name before the server (`a@b`).
- Keys of entries, drop-down lists and threads are missing. Colors of entries are left out, and the output says so.
- **Keys:** X11 passes on only the keys a script asked for, and the game gets them too. On Wayland that covers only windows that run through XWayland; it was not tried. GPUI has no global shortcuts. The portal `GlobalShortcuts` could do more, but it asks the user in a system dialog and lets them choose other keys, so it is not used yet. Keys of writing without Ctrl, Alt or Super work only in the window of Stopar and not in a text field or a dialog there, or a script could read what is typed elsewhere. The number pad is not included in that.

### Estimated coverage

| Sample | Tables with Lua | Lua runs completely | With basic windows too |
|---|---|---|---|
| Before step 7: 11 repositories, 71 tables from one | 100 | 30 | 57 |
| 244 repositories, at most 4 tables from each, after step 7 | 442 | 78 (18 %) | 92 (21 %) |
| The same after step 8, with the menu, `isKeyPressed` and web pages | 442 | **133 (30 %)** | **151 (34 %)** |

The first sample was skewed by one repository, so earlier estimates were too high. In the second one, 2,625 of 3,599 scripts and blocks (73 %) use only what works, so many of the other tables work in part. The most common missing names are `io` (60 tables), `createForm` (42), Mono (41), `createMemScan` (34) and `allocateMemory` (27). Of the 133 tables, 6 ask `isKeyPressed` for letters, which works only with Ctrl or Alt.

Nothing was run. A script counts if it calls no global function that is neither on the list nor its own, and sets no property known not to work; `shellExecute` counts only with a web page written out in the text; the last column also checks controls and events in `<Forms>`. Auto Assembler and other methods of objects were not assessed, so this is rather an upper estimate. The second sample is skewed too: it comes from a search of GitHub for names of Lua functions, which favors larger scripts and leaves out tables from forums. To repeat the count: `cargo run -p stopar-app --example lua_stats -- FOLDER`.

**Library:** `mlua` 0.12.3 (MIT) with bundled Lua 5.3 (MIT); `seccompiler` 0.5 (Apache-2.0 or BSD-3-Clause) and `landlock` 0.4.8 (MIT or Apache-2.0) for the sandbox. Cheat Engine has Lua 5.3.0 and the libraries `lua53-64.dll` in its repository; I did not verify the version in the latest closed release. Luau has its own sandbox but lacks the 64-bit integers and bitwise operators of 5.3, which scripts working with addresses need. `piccolo` has had no release since June 2024.

**Security:** Lua from a table is foreign code.
- **Nothing runs without consent.** The question shows the code and what the scripts use. Consent applies to the exact content of the file (SHA-256); after a change Stopar asks again. The default choice is to open the table without Lua. Without "Remember", the consent ends with Stopar.
- **What it covers:** also what the scripts do in the game, `autoAssemble`, `speedhack_setSpeed` and turning on scripts of the table. What cannot be seen in the text (`load`, `_G`) is listed as possible. The list is binding: Stopar checks each call and refuses what was not on it, so a mistake of the analysis cannot give a script more. The answer of the user carries the whole list they saw, and scripts get only what is on it, whatever has changed while the question was open. Turning on an entry that the question covered adds nothing to it. Only timers run inside the process with Lua; what they do is checked like everything else. Texts that Lua itself puts into the table add nothing to the list. Reading through a pointer in an address (`[game.exe+10]`) and the value of an entry count as reading memory.
- **What it does not cover:** starting the helper with a password, opening another game, warnings about anti-cheat, files, other permissions, and a click of the user on another script of the table.
- **The sandbox** is turned on before the first byte from a table is read. The process keeps one descriptor, the connection to Stopar. Landlock has to forbid files (Linux 5.13). Newer kernels let it forbid TCP and signals to others too, where available. `seccomp` forbids all of that on every kernel: it allows only system calls for memory that cannot run, time and that connection, and anything else ends the process. If a part cannot be turned on, Lua does not run and Stopar says why.
- **In Lua,** there are `string`, `table`, `math`, `utf8`, `coroutine`, and from `os` only `clock`, `time`, `date`. `io`, `debug`, `package`, `dofile`, `string.dump` and loading of bytecode are missing.
- **Limits:** 256 MB for Lua and 768 MB for the process, 10 s of processor time for one run of a script, a timer or a key, 200 timers, 100 hotkeys, 8 MB for a message. A script that ignores the limit of time is ended with its process. The session works for Lua at most half of the time. At most 4 MB of Lua in one table, 1,000 entries to wait for, 8 scripts within each other, and 5 s for a message that has begun. Lua has no `__gc`, because it would run without a limit of time.
- **The process cannot reach the game or the helper.** It sends requests over a narrow protocol; one that breaks the rules ends it. Its requests become commands with the origin Lua.
- **Stopping:** the process is killed and searches for it end, so it also works inside one long call. Stopping, closing the table and the end or a crash of Stopar remove timers, hotkeys and frozen values, and scripts turned on by Lua go off with the original bytes back. A speed set by Lua returns to the one from before, or to the real one.
- **What belongs to the user:** a script that the question showed as turning entries on and off may do that with all entries of the table, also with those the user has turned on, for scripts only together with "Adds code to the game"; tables commonly do it. It may never keep the user from turning something off: `OnDeactivate` can only object in the output, and a script that is busy, or a search for a pattern it has started, is left out after 2 s. Releasing a value the user has frozen by changing, moving or removing its entry needs the same permission. Names of modules and of scripts the user has turned on cannot be changed by Lua, also not by `registersymbol` and `globalalloc` of scripts that Lua turns on; giving such a name to the address it has already changes nothing. A name from Lua has to look like one: it starts with a letter or `_`, has only letters, digits, `_`, `.` and `:`, is not a hexadecimal number (`face`), not a file (`later.dll`), and not the beginning of the name of a module. So it cannot change what an address in the table means, and names do not outlive the table. **Known limit:** a label that a script of Auto Assembler does not declare is taken for a name when there is one, as in Cheat Engine, so a name from Lua can still change a script with undeclared labels. A script of somebody else stays one, whatever Lua does with its text. Errors of scripts are marked as such.
- **Code:** Lua may not write to memory that can run, with one exception and apart from old games, see below. It may change values inside one allocation (`alloc`, not `globalalloc`) of an Auto Assembler script that is on and comes from the open table or from its Lua, if the question showed "Adds code to the game". The question shows that also when a script only writes and the table has a script with memory. **Why this adds no power:** with the same permission, `autoAssemble` may write any bytes to the same place, and the memory was put there by a script the user has allowed. Code of the game, of the speedhack and the gate for Wine stay closed. It is decided at each write, also for frozen values and pointers that move, and ends before the script is turned off, even if its memory stays. The effect of such a command is `Inject`, and it is in the history with the origin Lua. **There is a difference in safety, not in power:** a direct write does not stop the threads of the game, and Stop does not take it back, while `autoAssemble` does both.
- **Old 32-bit games, where all memory can run:** as soon as a 32-bit program in Wine loads one module whose file does not say that it can do with data that cannot run (`IMAGE_DLLCHARACTERISTICS_NX_COMPAT`), Wine lets all of its readable memory run, also what is loaded later, until the program ends. Then the rights say nothing about code, and the rule above would forbid Lua nearly every value. Stopar recognizes it by the data of `ntdll.dll` and `kernel32.dll`, which their files do not want to run. In such a game, and only there, code is told in another way:
  - **Code stays closed:** everything in a module except for a section that its file marks as writable and neither as code nor as running; the headers, and the rest of the last 64 kB block behind a module; images of programs outside of modules; all that Stopar or a script has allocated, as long as it is in the game; bytes that a script or a change by hand has replaced, and the pages around them outside of modules, also once the original is back. Numbers that a script has written with `dd` and the like count only while it is on.
  - **When in doubt, it is code:** memory that the game cannot write, that belongs to a file which is no module, or that lies above 4 GB. An error names what is there and what the script can do instead.
  - **A game whose own code is made while it runs,** by Mono, .NET, Java or LuaJIT: code outside of modules cannot be told from values, so there only sections for data are open. A browser inside of a game (`libcef.dll`) does not count, because nothing of the game is in there.
  - **The question says it:** such a game gets one more sentence, that a script which writes to memory could in theory also run code of its own. Where nothing keeps data from running, this rule protects from mistakes, not from a script that means harm.
  - **What remains:** a module that makes code is known only by its name, so an unknown one, one linked into the program, and the code that a browser has made are taken for values. So are small pieces of code that old programs put on the heap, for example for their windows, what a protection has unpacked there without the header of a program, and memory that an earlier run of Stopar has left.
  - **Nothing else changes:** programs with the flag, 64-bit ones and native ones keep the rule above. A value there can neither be allowed above the game nor in advance, because both need memory that cannot run; Stopar asks in the window.
- **What the sandbox does not limit:** code added to the game. It runs with the user's rights, including access to files and the network. The question says this directly; tables should be opened only from people the user trusts.
- **Checked by reading only:** an independent reading of step 7 found no way out of the sandbox and none to code without permission, but 18 mistakes in permissions and limits. A second reading, of the fixes and of step 8, found 8 more, 3 of them in what the question promises and in names. All are fixed, except for one limit of [cancelled threads](#speedhack). Nobody independent has checked the last fixes yet, and the sandbox was never attacked by somebody else.

## Later: Lua windows

Windows of scripts were planned for 0.1.0 and moved behind it. On the larger sample, Lua runs completely in 133 of 442 tables (30 %) without them and would in 151 (34 %) with them, so they are a lot of work for 18 tables. The design below stays valid. The numbers in it are from the first sample.

Of 100 tables, 48 have a window stored in the `<Forms>` element and only 7 create it by code. So both will be possible. The content of `<Forms>` is a binary Lazarus form (`TPF0`) in raw deflate, written as hex or Ascii85; all 50 windows from the sample could be read.

| What | Support (in brackets the number of tables with the control in `<Forms>`) |
|---|---|
| Controls | Form (42), Button (26), Label (22), ComboBox (12), Panel (9), Edit (8), Image (7), Splitter as a fixed gap (5), TrackBar (3), ToggleBox (3), ProgressBar (3), CheckBox (3), ListBox (3), GroupBox (2), Memo (1), Timer (1) |
| Properties | `Caption`, `Text`, `Left`, `Top`, `Width`, `Height`, `ClientWidth`, `ClientHeight`, `Align`, `Anchors`, `Visible`, `Enabled`, `TabOrder`, `Items`, `ItemIndex`, `Checked`, `Min`, `Max`, `Position`, `ReadOnly`, `MaxLength`, `Picture`, `Stretch` |
| Events | `OnClick` (button 25), `OnClose`, `OnChange`, `OnDblClick`, `OnSelect`, `OnTimer` |
| Functions | `create*` for the listed controls, `show`, `hide`, `close`, `closeCE` (ends only the script), `getProperty`, `setProperty`, `component_findComponentByName`, the older `form_*`, `control_*`, `listbox_*`, `combobox_*` |

Colors, fonts and border styles are ignored, the window looks like Stopar. An unsupported control or event ends with an error with its name and place. Drawing through `Canvas`, `TreeView`, `ListView` and trainer forms (`TTrainerForm`, 7 tables) are not planned.

- **Drawing:** `stopar-lua` only sends a description of the window and receives events. Stopar draws it through GPUI. The description has a limit on the number of controls, on size and on images.
- **Closing:** Stopar draws the title bar and the script cannot change it. Closing and "Stop script" work even when the script is stuck; `OnClose` does not prevent closing.
- **Against imitation:** the window always has a "Script window" strip with the name of the table, is never modal, does not cover the consent prompt or any other Stopar dialog, and does not get their focus. The consent prompt is drawn in the main window, where a script cannot draw. The same already applies to `showMessage` and `messageDialog`.

## AI agents

An agent talks MCP to `stopar-mcp`, which it starts itself. That program passes each call on to the window over a unix socket and has no other access: neither to the game nor to the helper. All decisions are made in `stopar-app`, because whoever runs as the same user could talk to the socket without `stopar-mcp`.

- **Protocol:** MCP 2026-07-28 and the older versions with a handshake, through the official SDK `rmcp` 3.17 (Apache-2.0), only over standard input and output. Between `stopar-mcp` and the window there are length-prefixed JSON messages of our own, at most 1 MB each. Nothing opens a network port.
- **Access** is off at each start of Stopar. The user turns it on in the window; it ends with Stopar or with one click in the title bar, also in the middle of work and of a question. Then all connections end, and so do scans and searches of agents. What the user has agreed to stays, for example a frozen value.
- **Socket:** `$XDG_RUNTIME_DIR/stopar/agent.sock`, the folder with rights 0700 and the socket 0600. Both sides check that the folder belongs to them and is closed to others, and ask the kernel for the user of the other process. Without `XDG_RUNTIME_DIR` there is no access. Only one window can listen.
- **What an agent works with:** the game that the user has opened, the same scan and the same table. The title bar shows who is connected, the status bar what an agent did last, and the dialog "Agents" the last twelve things. At most 4 agents with 8 calls each.

| Tools | |
|---|---|
| Look | `status`, `scan_results`, `wait_job`, `read_memory`, `read_values`, `inspect`, `list_modules`, `disassemble`, `find_pattern`, `access_results`, `pointer_paths`, `list_table`, `show_script` (with the output of Lua of an agent), `check_script` |
| Share the scan and the table | `search_with_player`, `tell_player`, `wait_for_player`, `first_scan`, `next_scan`, `undo_scan`, `find_fluctuating`, `show_fluctuating`, `take_snapshot`, `compare_snapshots`, `remove_snapshot`, `cancel_job`, `find_access`, `stop_watch`, `find_pointers`, `check_pointers`, `add_pointer`, `add_address`, `add_group`, `rename_entry`, `edit_entry`, `remove_entry`, `add_script`, `create_script` |
| Ask the user, unless they have allowed the first two | `set_value`, `freeze`, `toggle_script`, `write_bytes`, `set_speed`, `turn_off_speed` |

- **The question** shows what would happen: the new value first, then the one that is there now, the entry, the address with its module, and the type; for bytes also the instructions before and after; for a script its whole text with the usual warning. For a frozen pointer it shows the way to its address and says that Stopar follows it. A name that an agent has given to an entry is marked. Long names are shortened with the number of characters left out, and long lines go on in the next row.
- **Nothing is written that was not shown.** A value is refused when the text in the question would not lead back to exactly the same bytes, or when it contains zero bytes, line breaks, invalid text, or characters that are invisible or change the direction of a text. Freezing a text keeps only what belongs to it, not what lies behind its end.
- **Agreeing by mistake:** in the window, "Refuse" is the default. "Allow" works only after the question has been in sight for a second in an active window, and that second begins again when the window becomes active, so the click that brings it back agrees to nothing. If the question does not fit, it says how many lines are missing, and "Allow" works only once the end was in sight. The same time counts for questions about web pages from Lua. The title bar stays free during the question of an agent, so one click ends the access.
- **One question at a time,** for at most two minutes. After one that was withdrawn or not answered there is none for ten seconds.
- **Only what was agreed to is done.** After the click, the change is worked out again. For `set_value` and `freeze`, the user agrees to the address, the type and the new value. The value that is there before is only information, which the question keeps up to date; it says "changes on its own" when it does. The history gets the value that was really there. If the address, the type, the game, the text of a script or bytes to be replaced differ, nothing happens and there is a new question, or none for another game.
- **After a refusal** the agent learns the reason, also the one the user has typed. The same bytes at the same address are refused for two minutes without a question, whichever tool and entry would write them, and after three questions in a row that were refused, withdrawn or not answered, every change is.
- **Cancelling** a call withdraws only its own question. Once the user has agreed, the change is carried out and its true outcome is reported, also in `status`.
- **History:** writes of agents are in the history with the origin Agent and can be undone, and so can edits of the table. What agents add and rename in a row is one step, and each change or removal is one of its own. At most 20 steps of agents in a row are kept, older ones become one, so they do not push out what the user did. For injection, the original bytes are restored, not what the injected code did in the game meanwhile. An agent cannot undo a write or an edit itself.
- **Work of the user in the scan:** when an agent begins a new scan or takes back a step of the user, the steps from before are kept, and one undo of the user brings them back. When there is no room for them, or when the user has gone on from results of the agent, the agent is refused and has to ask for "New scan". An agent can delete only snapshots of agents. Pointer paths that the user has found, or that were checked after a restart, are not replaced; paths from the disk count as those of the user.
- **An agent can never** turn on its access, choose a game or list programs, answer a question, start the helper with a password, stop, change or run Lua of the user, run its own without a question, open or save files, rename, change or remove entries of the user, or change settings, consents and the warning about anti-cheat. There are no messages for that, and the session refuses the commands as well. Each command has to be sorted there, without a default. Agreeing to a script of an agent is for this one time and gives no lasting consent.
- **Entries of agents:** an agent may change and remove an entry that an agent has added, with `edit_entry` and `remove_entry`, so that a script that did not work is put right in its place. Nobody is asked, because nothing in the game changes.
  - **It becomes the user's** as soon as they change, move, freeze, turn on or allow it, set its value, or bring it back with undo, also when it is then the same as before. From then on, neither an agent nor its Lua changes, renames or removes it. Turning it off does not count. An entry with something of the user in it, at any depth, is closed as well. There is no question about it: the answer is no.
  - **Not while it does something:** a script has to be turned off first, and a frozen value released, which asks.
  - **A changed script has no permission.** That belongs to the exact text, so turning it on asks again with all of it. When the user undoes a change or a removal, the script from before is there and off, also if the changed one was on.
  - **Who has added an entry is only known while the table is open.** It is not saved, so a table from somebody else cannot claim to be from an agent: after opening a file, everything belongs to the user.
- **Lua of an agent:** an agent may write Lua, as a script of the table with `{$lua}`. Adding it runs nothing. `toggle_script` asks in the window, never above the game, with the whole text and the same binding list of what it may do as for Lua of a foreign table. It asks each time: no consent is kept, neither for the agent nor for the user, and "Let it change and freeze values" does not count. When the text or the list changes while the question is open, there is a new question.
  - **It runs alone,** in a process of its own with the same sandbox and the same limits, without the script of the table. Nothing that one of them defines or was allowed gets to the other. While Lua of the user runs, an agent cannot run its own; when the user turns on other Lua, that of the agent is stopped. One script of an agent with Lua runs at a time.
  - **What belongs to the user:** it reads the whole table, but changes, turns on, freezes and watches only entries that agents have added, and not even those while the user has frozen them or they were turned on without this Lua, nor when something like that lies inside of an entry that it would move. It cannot write over a value the user has frozen, neither in memory nor with assembly, nor into memory of other scripts; what it has frozen pauses where it would do so. Each command has to be sorted for it, without a default. What it adds counts as added by an agent, and a change of the table by it ends the consent for Lua of the user like one by the agent itself. A value of the user that is not frozen is memory of the game like any other. Scripts of agents that the user has not allowed stay closed to it as to any other Lua.
  - **Its end:** with its entry, in whatever way that is turned off or removed, with an error while it is turned on, when the user stops Lua, and with the game. It also ends when the helper has ended, which has put its code back. Then its timers, keys, frozen values and names go, and so does what it has turned on, and the speed is again the one from before. A command that it still waits for is not carried out any more. It does not end with the agent: the user has agreed to the script. Agents may turn it off without a question, but nothing of the user.
  - **The agent reads** what its own Lua prints and its errors, the last 50 lines and marked as `untrusted`, with the answer and with `show_script`; never what Lua of the user says. Functions that do not exist here are named before the question.
  - **Errors come by themselves.** A new error comes as `lua_failed` with the next answer of any tool, marked as `untrusted`, to the agent that has turned the script on, or to any other once that one is gone. It ends an open `wait_for_player`, so that the agent can put the script right while the player plays; it never ends a search with the player. The same error comes once, with how many times it has happened by then; long numbers in it do not count, because they are often addresses. At most five different ones come at once, and after five waits that have ended this way, new errors of the same run come only with other answers. The player sees in the strip that a script has failed, whether the agent knows, and the beginning of the error in quotes, marked as from the script: for 15 seconds, and not again for the same error.
  - **Marked as from an agent** are the question, the state next to the table, the output, its messages and its question about a web page; in the question about Lua of the table, so is each script that an agent has added.
- **Lua and agents:** Lua finds entries by their names, so agents cannot change the table while Lua runs, also their own, and after they have changed it, the user is asked about Lua again. Lua cannot turn on a script of an agent that the user has not allowed. Once the table is saved and opened again, such a script is one of somebody else like any other: the question about Lua counts it among what Lua can turn on, and turning it on by hand asks.
- **Changing values without a question:** when turning the access on, and any time later, the user chooses between "Ask me each time", the default, and "Let it change and freeze values". The second one covers `set_value` and `freeze` where all of the bytes lie in memory that can be written and cannot run. Scripts, `write_bytes`, code and the speed ask each time. So does every value that overlaps with one the user has changed (as long as that is in the history) or that somebody other than an agent has frozen, releasing such a value, releasing one whose address is not known now, whatever was refused in the last two minutes, and everything after 20 changes in a minute. It belongs to one agent, the first that is connected or connects next, and to one game, the one that runs or is opened next. It ends with that agent, with the access, with the game and with Stopar, and is never saved. The status bar says whose it is, with "Ask me again" next to it, and the window tells when it ends by itself. `status` tells an agent which rule applies; it cannot change it or ask for it.
- **A frozen value is written at once,** before the command is done, by the same check and under the same lock as by the thread that keeps it from then on. So are the values that undo brings back, and what the history remembers is what was kept, not what the game has made of it for a moment.
- **Who has frozen a value** is kept with it: the user, Lua, an agent after a question, or an agent by itself. What an agent has frozen by itself is checked before each write, because a pointer can lead elsewhere later: all of it has to lie in memory that can be written and cannot run, and must not overlap with a value of the user. Otherwise Stopar does not write there, and the table and `list_table` say why. It goes on once the pointer leads to data again. When the user changes a value that an agent keeps, it is theirs from then on.
- **Hexadecimal numbers:** every scan takes whole numbers with `0x`, in the tools and in the window, for example an address to find what points to it. They are for whole-number types only; `All` then means those that can hold the number. One that the type cannot hold is an error in every comparison, and never cut.
- **A pattern of bytes** is looked for with `find_pattern`, in one library or in all memory that can be read. The search is the one of Auto Assembler and runs outside of the session; it has nothing to do with the scan, so results and steps stay as they are. The answer has the number of places, up to 100,000, and the first 20.
- **Undo for agents:** freezing and releasing by an agent are in the history and in the list of changes, also while the address is not known. Undo of freezing releases the value and brings back the one from before, or the one it was frozen at before; undo of releasing freezes it again. It belongs to whoever held it then. If the value is no longer held as the agent has left it, for example because the user has frozen it since, nothing is taken back and the window says so. The value from before is written only if the entry still leads to the same address and the holder may still write there. Otherwise the window says that it is not back.
- **Foreign texts:** names, texts from memory, descriptions, scripts, instructions and errors come in fields named `untrusted`, in one line, shortened, and without invisible characters. The server and the skill tell the agent that they are data. This lowers the risk that a game talks an agent into something; the question to the user is what really protects the game.
- **Limits:** 100 rows, 1 kB of memory and 200 lines of a script in one answer, 64 kB for a script. All agents together can have 500 entries in the table, 1 MB of scripts and 6 snapshots; they are counted together, because one could connect anew. A scan is waited for 20 s at a time and ends after ten minutes. Cancelling a call ends its scan or question.
- **What this does not protect from:** an agent that may run programs on the computer can do what its user can, with Stopar or without it.

### Search with the player

`search_with_player` lets the player lead a search without leaving the game. The agent says what the player is to do, whether the value goes down, up or just changes, and when to stop. Then Stopar does the rounds by itself after each key, and the agent only waits. If the value has a number on the screen, the agent asks for it first and the search begins with it: that leaves thousands of addresses instead of a hundred million.

- **A number in the middle of the search** is a round of the same search. The agent calls `search_with_player` again with it as `value`, and Stopar compares exactly. What counts is when the player began to write, however late the agent calls: everything that was still being read then, or had been read less than a second before, may be from the middle of a change. One such round is taken back. When there are more of them, or the first values are among them, or nothing is left any more, the search begins again from the number, because a wrong round before it cannot be taken back alone; `began_again_from` in the answer says so. The player may have changed the value before they wrote, so what was known from before the number is not used for later keys. A key for a change that came after the message makes the number an old one, and it is left out. So is one that no address has. The answer at the end says so, and the search loses nothing. **Limit:** if the player changes the value after the message without a key, and the agent is slow, Stopar cannot know; they are told to wait for the sound.
- **One search, one beginning.** While a search of the agent runs, another call goes on with it, also with a new instruction. `change` and the type cannot be changed in it. Only `cancel_job` ends it, and one that has ended meanwhile is told before another can begin. A message that the agent has not read yet comes back at once, and nothing begins: an agent that reacts to each answer with the same call would otherwise begin again and again.

- **Keys:** `Home` means that the value has changed as the agent has said, `End` that nothing has happened. The user can choose others in the dialog "Agents", except for keys of writing; an agent cannot. They are not function keys, because those save, load or quit in many games. Only these two are watched, and only while a search runs. Another choice counts at once. They work with Shift, Ctrl and Alt held as well, because players run and crouch meanwhile; a combination that another program uses stays with it.
- **Only in the game:** the keys are taken only while a window of the game has the focus, so in every other program they are as always and mean nothing for the search. New windows of the game are found within a second. If no window belongs to the process of the game, the keys are taken with any focus, and the overview says so.
- **A wrong key** can be taken back in the overview. Its round is thrown away, and the next key is about everything since the one before. When nothing is left, the search waits 15 seconds for that, or until the next key.
- **Lua and these keys:** if a script has one of them already, they do not work in the game and the window says why. A script that asks for one during a search gets it after the end.
- **The game does not get them.** They are taken from the X server for the time of the search. Tried with a Windows program in Wine 64-bit and in Proton, 64-bit and 32-bit: it got neither the message, nor the state of the key, nor raw input, and kept the focus; all other keys went through. That was tried with keys held down, also together with Shift and Ctrl. One exception: when the player presses or lets go of another key while one of these is held, the game gets that at once, and until the release it can see that the key of the search is down. A native game that reads the keyboard past the X server would get them.
- **Where they do not work:** a game with a Wayland window of its own keeps its keys to itself. Stopar looks whether the X server knows a window of the game, and also whether another program or Lua of the table has the keys. If they do not work, `status`, the tool and the window say so, and the search goes on with two buttons in the window.
- **What a round compares:** the scan begins after the key, so all it reads is from after what the player has done. The player is told to wait for the sound. If they do not, the next key shows it: it comes while the scan still runs, or less than a second after its end, so what they did for it may have happened while memory was read. That round is thrown away, and both keys become one comparison with the values from before it: down twice is down, down and nothing is down. Two changes in unknown directions say nothing, so all results are kept with their new values. No key is lost, and no address is left out because of a value from the middle of a change. A key that comes while the first values are read, or less than a second after that, makes Stopar read them again, and a number from the agent does not count any more. So the first sound comes one second after the values were read: whoever waits for it is never too early. If the player acts during a scan and takes more than a second to press the key, Stopar cannot know.
- **The first scan** reads writable memory as aligned 4-byte numbers. Compared as whole numbers, positive floats go up and down as well, so one type is enough for most values. In the program for measurements it is 0.13 s and 470 MB on the disk for 1 GB of memory; the answer to the agent says what it was in the game.
- **It ends** when at most as many results as wanted are left (10 by default), when nothing is left, after four rounds in a row that removed less than a twentieth, after the chosen time (5 minutes, at most 15), and when the user, the agent, the game or the access ends it, or the user scans on their own.
- **Sounds:** one after each round and another at the end, played by `pw-play`, `paplay` or `aplay`, whichever the system has. There is one at a time, and a program that plays longer than three seconds is ended. They can be turned off. Nothing takes the focus.
- **The words of the agent** are shown in quotes under "The agent says", in one line without invisible characters, at most 160 of them.

**Not verified:** native games.

### Strip above the game

The player need not leave the game to talk to the agent. A strip in one corner shows the instruction, the round, how many addresses are left, what the agent says and how a search has ended. `Delete` opens a line for writing; `Enter` sends it and `Esc` closes it. The key, the corner and whether there is a strip at all can be chosen under "Agents".

- **How it is drawn:** it is a window of the X server above that of the game, and nothing is added to the game. Its input shape is empty, so the pointer goes through it, and it never has the focus. It follows the height of the game in its size. It is there only for the game that is open in Stopar, with access for agents turned on, while the game has the focus and there is something to say.
- **Typing:** the key itself takes the keyboard in the same step, so no letter gets to the game. Keys held at that moment are released for the game, and do not count in the line until they are pressed anew. The keyboard is free again once the line is closed and its last key is up, when the game loses the focus or ends, after a minute without a key, and when Stopar crashes. The layout of the user counts, with dead keys.
- **How an agent hears the player:** a server cannot begin a message to an agent, so the agent waits in a call, `wait_for_player`. What the player writes meanwhile comes as `player_says` with the next answer of any tool, also with an error, and only once. A message ends the call of `search_with_player` at once while the search goes on, and the next call goes on with it. Claude Code puts long calls into the background, so there a call waits up to two hours and reports progress every 20 seconds. Others get an answer after 50 seconds that says to call again.
- **Whether the agent hears** is in the strip: listening, working, not listening, or not connected. Stopar cannot see that an agent waits for a permission in the terminal. It only sees that no agent has called it yet, or that none has for 45 seconds, and then the strip says that the agent may wait there. Such an agent may also be thinking; this cannot be told apart.
- **A message is for one agent.** When that one leaves without having read it, nobody else gets it. The strip says so, and the text is in the line again, so `Enter` sends it to whoever is there then. The same happens with a message that the session does not take.
- **Questions of Stopar:** a change or freezing of a value can be answered there when all of its bytes lie in memory that can be written and cannot run. The session decides that and checks it again with the answer and right before it writes; a value frozen this way is never written anywhere else, also when its pointer moves. Releasing can be allowed there only for what an agent has frozen. Arrays of bytes, memory that can run as well, and what the user or Lua has frozen are only for the window, which says that it may be code, or who has frozen it. The strip first says only that there is a question. `Delete` opens it, `Enter` allows and `Esc` refuses, and `Enter` works only after the whole question was on the screen for a second. A key held since before does not count, nor does one that is still held and only repeats, nor do `Home` and `End`. What lies outside of the monitor is not on the screen. Each answer belongs to the question on the screen: when that one is over, it closes and another one has to be opened. Scripts, bytes, code, the speed and questions longer than 12 lines are only in the window.
- **Words of the agent** are in quotes after "Agent:", in one paragraph of at most 240 characters. Quotes in them and in its name become `'`, and gaps one space, so they cannot seem to be over. An open question stands alone in the strip, and Stopar writes all of it. An agent has no way to open the line, press a key or write for the player.

Tried in GNOME 51 on Wayland, in a session of its own with two monitors, with an OpenGL program in Proton, in a window, without a frame and with another resolution: the strip stayed above it, and while the player wrote, the game got no message, no state of a key and no raw input. **Not verified:** other desktops, games with a Wayland window of their own, which get no strip, and a real game.

The skill in [skills/stopar](skills/stopar/SKILL.md) tells an agent how to search together with the person who plays, and how to end with a script in the table that finds its place again after a restart. A frozen value is only the test on the way. All scripts in it are run by the tests, in 64-bit and 32-bit programs and after a restart. `check_script` and `add_script` name fixed addresses in a script, because those do not last. The same folder is a plugin for Claude Code that also brings the server, and `.claude-plugin/marketplace.json` offers it. The plugin has the version of Stopar, and a test checks that. So it is updated with a release, together with the tools that its skill describes.

Agents without the skill have the instructions of the server. With the strip, they go on while the user plays and wait for messages. Without it, the first answer is the whole plan with the keys and ends the turn: Claude Code shortens what an agent writes right before a call to one line, so the player would not learn the keys.

## Test programs

A small program with known values: HP as an int and a float, a pointer chain, a fluctuating value, a function with damage and time measurement. Variants: Linux 64-bit and 32-bit, Windows 64-bit and 32-bit. `winegcc` builds both PE variants without other packages, with sections aligned to 512 B as in games and without a console. Wine tests have their own temporary `WINEPREFIX`. Proton tests run a copy of the installed Proton in the Steam Runtime with a temporary prefix, without the Steam client. What cannot run on a given machine is listed as `ignored` with the reason. We also need `.CT` tables saved directly from Cheat Engine.

## Results of step 1

Measured on kernel 7.4, AMD Zen 5, `ptrace_scope=1`, Wine 11.23 and Proton Experimental 11.0-100 with Steam Linux Runtime 4. Each cell applies to 64-bit and 32-bit unless it says otherwise; `cargo test` runs them.

| Check | Native | Wine | Proton |
|---|---|---|---|
| Access to one's own descendant | yes | yes | yes |
| Access from an unrelated process of the same user | **no** | **no** | **yes** |
| The same when the program runs in its own user namespace | yes | yes | always the case |
| Reading, writing, ELF and PE modules, bitness | yes | yes | yes |
| Finding the game behind a launcher | – | yes | yes |
| `perf` watchpoint, also from a process without access to the memory | yes | yes | yes |
| Allocation, hook, restoring bytes, the program runs on | yes | yes, 32-bit through Wine since step 6 | yes |
| `kill -9` of the helper, the UI and the watchpoint | runs on | runs on | runs on |
| Helper with root rights, simulated in a user namespace | yes | yes | not needed |
| Helper with a password through `pkexec`, also after the fixes from the review | yes, 64-bit only | yes, 32-bit only | not needed |

**Not verified:** Proton started by the Steam client, other versions of Proton and the runtime, Steam in Flatpak, Intel CPUs, other distributions, and running alongside an application that `wineserver` is just debugging.

## Results of step 2

The scan commands are in `stopar-app`. `cargo test` compares the scan with a slow reference implementation on random data and checks it on test programs natively, in Wine and in Proton, 64-bit and 32-bit. Measured times are [below](#scan-speed).

- **The game runs on:** the scan does not use ptrace, it only reads `/proc/pid/mem` on half of the CPU threads with a lower priority. So the data does not come from a single moment.
- **Memory that disappeared:** `/proc/pid/mem` also reads mappings without any rights, as zeros. Wine turns freed memory into them, so only what `/proc/pid/maps` lists as readable at the start of the scan is read. The summary says how many bytes were read, how many were not, and how many results were dropped because of that.
- **Regions:** writable memory by default. Device mappings from `/dev` are never read, because reading registers of a graphics card may have side effects.
- **Alignment:** by type, at most 4; it can be changed to a power of two up to 4096.
- **Integers:** a byte is taken as unsigned, longer types as signed. An exact value accepts both, and a typed number out of range switches the sign.
- **Floats:** `87` finds 86.5 to 87.5; the other options are truncation and an exact match. The first and the second option skip subnormal floats, which are nearly always small integers.
- **All:** the numeric types that can hold the value. Text and arrays of bytes have types of their own, at most 4096 bytes.
- **Filter for fluctuating values:** results are checked every 100 ms for a chosen time. Marked ones are hidden; the next scan still includes them, so they can be shown again. The filter does not see a change that returns between two checks.
- **Snapshot groups:** numeric types only; the relation is a different, higher or lower value after the action.
- **An empty scan:** the result carries a suggestion of what to try next (all types, no alignment, memory that is not writable as well).

**Not verified:** memory larger than about 1 GB, another CPU and a slow disk. CI on GitHub has only 64-bit native tests.

## Results of step 3

The window (`stopar`), the `.CT` reader (`stopar-table`) and the table, freezing and settings (`stopar-app`) exist. `cargo test` runs the whole way natively, in Wine and in Proton, 64-bit and 32-bit: attach, find a value, add it to the table, freeze, save, start the program again, open the table. The same way was clicked through in the window with keys only, 64-bit in all three environments; pictures are in [docs/screens](docs/screens).

- **Wayland:** the window ran natively on one computer (GNOME, NVIDIA) and was usable. Single functions were not checked there: scaling, the clipboard, dialogs, dropping a file. All tests of the window ran under X11 (Xvfb, also at a scale of 1.25). At start it prints the display system, the GPU and the scale.
- **The window never waits:** the session has a thread of its own, starting the helper and listing processes another. The window asks for the visible rows several times a second.
- **Freezing** is a thread that writes the value every 50 ms (can be set) and only if it differs. Nothing is changed in the code of the game, so the end or a crash of Stopar releases it; verified with `kill -9`. Between two writes the game sees its own value.
- **`.CT`:** all 160 downloaded tables open; renaming an entry and back, or adding and removing one, does not change others. Limits: 64 MB, 256 nested elements, 2 million elements; document type declarations are refused. Text in an encoding other than UTF-8 stays as it is, only its display may be wrong.
- **Saving** goes through a temporary file and `rename`. If another program has changed the file, Stopar asks.
- **Addresses:** modules, hexadecimal arithmetic, `[pointers]` and addresses relative to the parent. Symbols that scripts define are reported as not loaded.
- **Undo** covers writes and edits of the table in one order. If the game has changed the value since, Stopar asks first.
- **Filter of results** collects at most 100,000 rows.
- **Without a system file dialog** the path is typed into the window.
- **CI** installs `libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev` on the runner, which the window links.

**Not verified:** single functions on Wayland, the system file dialog, dropping a file, AMD and Intel graphics, the password path from the window.

## Results of step 4

Pointer scan, the check of paths after a restart, the search for a base address with one command, and the guide in the window exist. `cargo test` runs three restarts with another layout of memory natively, in Wine and in Proton, 64-bit and 32-bit. The way through the window was clicked through in Proton, 64-bit; pictures are in [docs/screens](docs/screens).

- **Map:** all aligned pointers in writable memory that lead near writable memory go to a temporary file. Then a search goes backwards from the address and notes which places reach it and in how many steps, and paths are followed forwards from the modules only through those places. Shorter paths come first.
- **What a path is:** at most 10 offsets, no address twice, and no other base on the way, because the rest would be a shorter path of its own. So a path over a pointer into an array of the same module is not listed. Pointers that are not aligned to their size, and paths that start on a stack, are not found.
- **Modules:** the program itself by default; all modules of the game, those of the system too, or a single one can be chosen. Of the system are the files of Wine and Proton, everything in the Windows folder, Direct3D, Vulkan and OpenGL also when they lie next to the game, all `.so` files in Wine, and in native games those from system folders and the Steam Runtime. A module that shares its name with another one is left out, because a table could not refer to it.
- **Search for the base address:** `Ctrl B` on an address tries 3 offsets up to 400, 4 up to 800 and 5 up to 1000, then all modules of the game, then negative offsets, and ends at 50 paths. An address that lies in a module already is refused with that explanation. The last offset can come from an instruction, see step 5.
- **For a later version:** the automatic search goes on to longer paths only when the shorter ones give fewer than 50. When few paths survive a restart, that may be too few to stop at. A higher number would also bring searches that end at the limit, so it needs measuring first.
- **Limits:** 5 million paths, 2 GiB of RAM but at most a quarter of what is free, and the disk limit of the scan. When one is reached, the shorter paths are kept and the window says up to which length they are complete. When there were too many paths, the guide says which settings were too wide and offers to change one of them: no negative offsets, only modules of the game, only the program itself, or only as many offsets as fit completely. It also offers to look for the instruction that writes the value, which gives the last offset.
- **After a restart:** paths are stored as a module, its offset and offsets, in `~/.local/share/stopar/pointers`, one file for each program. A program is recognized by its file and folder, because Wine may give it another drive. Paths that fail are set aside and can be shown; order is by restarts survived, then by length. If no path leads to the chosen address, nothing is removed. The last check can be undone until Stopar ends.
- **Finding the value again:** Stopar follows all paths in the new process and counts where they end. The result of the scan with the most paths is suggested; the user confirms it. The suggested row is selected until the user selects another one, and the main button names the address it will use.
- **Load of the window:** with a changing value the window took 17 % of a core and 304 MB. Of samples in which it worked, 94 % were in handing the finished picture to the X server without a graphics card (Xvfb), not in drawing. It now reads and draws 5 times a second, twice when another window is active, and skips OpenGL drivers where Vulkan is available: 9 %, 4 % and 242 MB, the same way of measuring. If the window cannot be opened without OpenGL, Stopar starts again with it. The rest of the memory is mostly the graphics driver.

**Not verified:** the start with OpenGL after a failure of Vulkan, graphics cards other than NVIDIA, and the load on a real desktop.

## Results of step 5

The disassembler, the memory view, "find what writes" and "find what accesses", changes of code, and a pointer scan with a known last offset exist. `cargo test` runs them natively, in Wine and in Proton, 64-bit and 32-bit. The way from a value over the instruction to narrowed pointer paths was clicked through in Proton, 64-bit; pictures are in [docs/screens](docs/screens).

- **Disassembler:** 920,000 instructions of the test programs and of the C library, 64-bit and 32-bit, have the same borders as in `objdump`. Going up, code is read from many starts and the borders most of them agree on win; 3 of 132,000 were wrong. The bitness follows the module, because a 32-bit program under Wine also has 64-bit ones.
- **Threads:** every thread has an event for each processor, which new threads inherit, so they are watched from their first instruction. In the test, threads that lived for a moment were counted exactly.
- **Which instruction:** it has to end at the reported address, touch memory, and lead to the watched address with the registers of the hit. Repeated copies (`rep movs`) and calls through memory are recognized. In the C library, 163 of 93,000 accesses were not certain, 3 of those were wrong, and all the certain ones were right. The window marks the uncertain ones. After a `ret` or an indirect `jmp` the instruction is not known, and the window says that too.
- **Too many hits:** the game bears about 10,000 a second, about 1 % of its time. Above that the watchpoint is on only for a part of the time and the counts are marked as not complete. Measured numbers are [below](#cost-of-watching-a-value).
- **Limits:** the first 8 bytes of a value are watched. One that is not aligned takes more of the 4 watchpoints. Each error says what to do: all are taken, a strict setting, no support (tried on Stopar itself first), limits of open files and locked memory, the end of the game.
- **Changes of code** by hand always go through the helper, at most 32 bytes at once, only by the user. They go back with undo, with the end of Stopar and with its crash. For games that need no password, Stopar starts the helper that lies next to it. A value in code cannot be frozen.
- **Last offset:** the distance of the value from the base register of the instruction. The pointer scan then takes only paths that end with it. It is not offered for values on the stack, for addresses from two registers, or when the instruction has overwritten the register.
- **Registers:** general ones, after the access. `perf` does not report vector registers for watchpoints.

**Not verified:** Intel processors, virtual machines and strict settings (their errors are tested only as texts), processors that come online during a search.

## Results of step 6, first part

Auto Assembler, turning scripts on and off, the panel with a script and the question before one from others exist. `cargo test` runs scripts natively, in Wine and in Proton, 64-bit and 32-bit. The way from a value over the instruction to a script that works after a restart was clicked through in Proton, 64-bit; pictures are in [docs/screens](docs/screens).

- **Instructions:** 181,000 different instructions of the test programs and of the C library were translated from their text again, from ours and from that of `objdump`. All do the same and none is longer than the original. AVX-512 and jumps marked with `notrack` (6,389 more) are left out.
- **Real tables:** 160 tables from the internet, 79 of them with scripts, contain 215 different scripts. 171 can be read and translated, that is 171 of the 174 without Lua. In 56 of the 79 tables all scripts can be. Of the rest, 37 stop at Lua, 3 at a command defined by Lua, 2 at an address or a comment we do not know, 1 at `createthread`, 1 at `RepeatWith`. **This is an upper estimate:** nothing was run, names, patterns and memory were taken as if they existed, and the sample is skewed, with most tables from a few repositories. To repeat it: `cargo run -p stopar-app --example script_stats -- FOLDER`.
- **In a running program:** a thread goes through the replaced code all the time while scripts are turned on and off. Two scripts at once, overlaps, mistakes in the middle, and `kill -9` of Stopar or of its helper at random moments: the program runs on and the original bytes are back.
- **After a crash** of Stopar, memory of a script stays in the game until it ends; nothing leads there any more.

**Not verified:** scripts of others in a running program, 32-bit programs in the window (only through commands), fibers.

## Results of step 6, second part

The speedhack works natively, in Wine and in Proton, 64-bit and 32-bit; `cargo test` runs everything below on test programs. Changing the speed in the window was clicked through in Proton, 64-bit; pictures are in [docs/screens](docs/screens).

| Clock | 0.25× | 0.5× | 2× | 5× | back at 1× |
|---|---|---|---|---|---|
| `clock_gettime`, `gettimeofday`, native | 0.250–0.250 (0.249–0.251) | 0.500–0.500 (0.499–0.501) | 1.999–2.000 (1.999–2.001) | 5.000–5.000 (4.999–5.002) | 1.000–1.001 (0.999–1.001) |
| `QueryPerformanceCounter`, Wine and Proton | 0.250–0.250 (0.249–0.251) | 0.500–0.500 (0.499–0.501) | 2.000–2.000 (1.999–2.001) | 4.999–5.000 (4.997–5.002) | 1.000–1.000 (0.999–1.001) |
| `timeGetTime`, Wine and Proton | 0.250–0.250 (0.250–0.252) | 0.500–0.500 (0.498–0.502) | 2.000–2.000 (2.000–2.002) | 4.999–5.002 (4.996–5.002) | 1.000–1.000 (1.000–1.000) |
| `GetTickCount`, `GetTickCount64`, Wine and Proton | 0.250–0.250 (0.250–0.250) | 0.496–0.502 (0.488–0.514) | 1.988–2.004 (1.964–2.044) | 4.816–5.216 (4.799–5.216) | 1.002–1.002 (1.000–1.002) |

Measured speeds: the lowest and highest median of three runs over all variants (64-bit, 32-bit), and in brackets the lowest and highest run. One run takes 0.5 s, at 5× 0.3 s. `GetTickCount` moves in steps of about 16 ms in Wine, hence its spread.

- **Never back:** four threads ask in all ways and compare with the latest answer any of them got, while four others change the speed about 1,100 times in 4 s. A test of the code alone makes over a thousand changes in 3 s under 80 million questions, some of them late on purpose.
- **`kill -9`** of Stopar and of its helper, during the first change and between later ones: the program and its waits go on, time does not go back, and 3 s later it has its real pace. A new Stopar then puts the original code back.
- **With scripts:** a script on another function works at the same time. On the same function, whichever comes second is refused with a clear message.
- **The review of the first part** had twelve findings. All of them are fixed and have tests, except for a memory map that cannot be read after a crash, which we could not bring about.
- **The review of the speedhack** had twelve more findings, fixed with tests as well. Sleep of the computer is simulated there by moving the clocks.

**Not verified:** drivers and sound in a native game (only the rule by names is tested), other versions of Wine and of the C library, musl, stack traces that a program makes of a thread inside our code, sleep of the computer, the dialog of the speed on Wayland.

## Results of step 7

Lua from tables works natively, in Wine and in Proton, 64-bit and 32-bit; `cargo test` runs it on test programs. The way from opening a table over the question, its effect and Stop to an unsupported call was clicked through in Proton, 64-bit; pictures are in [docs/screens](docs/screens).

- **Sandbox:** 27 kinds of access tried from the inside, among them files, network, `io_uring`, starting programs, memory of Stopar and new code. All of them fail, most end the process. When Landlock or `seccomp` is missing, nothing starts.
- **Scripts that resist:** endless loops, also with `pcall`, in coroutines and inside one search of a text, deep recursion and scripts that take all memory. While they run, the session answers other commands within 0.4 s.
- **Protocol:** damaged, random, too long and too many messages from both sides end the script and never the session.
- **`kill -9`** of the process with Lua and of Stopar: the program runs on, the original bytes are back and nothing is held.
- **Keys** were tried under X11 only (Xvfb), also with a window of another program active.

**Not verified:** scripts of others in a running program, keys on Wayland, 32-bit programs in the window, systems without Landlock (only simulated), an independent review.

## Results of step 8

The menu, `isKeyPressed` and web pages work in all six environments of `cargo test`, with a keyboard and a program for opening pages made for the test. In the window they were clicked through in Proton, 64-bit, under X11 (Xvfb), with a harmless program in place of the browser.

- **Findings of the reading** of step 7: abilities could grow with texts that Lua had changed, Lua could rename addresses of the user and keep things turned on, and several limits had gaps. Each has a fix and a test, except for the wording about Landlock above. That typing in a text field does not reach a script was tried in the window.

**Not verified:** keys on Wayland, keyboards with other layouts, a real browser.

## Tests and measurements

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
- an AI agent, as a client from the official MCP SDK: finding a value, a change that is refused, one that is agreed to,
  code, scripts, the speed, pointers over a restart, and `kill -9` of `stopar-mcp` and of the window
- questions of agents: agreed, refused, late, and changed meanwhile; values that cannot be shown; the scan of the user after an agent; everything an agent must never do; damaged and huge
  messages, two agents at once, and a process of another user (as the kernel reports it to a listener of another user)
- a simple code hook, and restoring the original bytes
- the program keeps running after Stopar's processes are killed mid-operation
- the helper gives up root and refuses protected processes (native and Wine, the
  refusals native only; root is simulated in a user namespace)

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

## Order of steps

1. **Done:** test programs, the basis of `stopar-app`, `stopar-target`, direct access and the helper. The findings of the helper review are fixed and the path through `pkexec` was verified again.
2. **Done:** scan, filter for fluctuating values, snapshot groups.
3. **Done:** UI: process picker, scan, results, table, freezing; `.CT`.
4. **Done:** pointer scan, search for the base address, comparison after a restart.
5. **Done:** disassembler, hex view, find what writes/accesses, and search for the base address through it.
6. **Done:** allocation through Wine for 32-bit programs, Auto Assembler, injection, speedhack.
7. **Done:** Lua: a process with a sandbox, consent, functions from the list; tests of escaping and of stopping an endless loop.
8. **Done:** the menu of scripts, `isKeyPressed` and web pages; fixes from the reading of step 7. Windows of scripts come [later](#later-lua-windows).
9. **Done:** a run through on real games in Proton, screenshots, README.

## Main risks

| Risk | What to do about it |
|---|---|
| Rights with Proton do not work as expected | verified, direct access works; plain Wine needs the helper or `stopar run` |
| Injection breaks a Wine process | verified on test programs, 64-bit and 32-bit |
| A 32-bit program under Wine has no room for larger code | solved by allocation through Wine; a clear error if the game does not run |
| The Auto Assembler dialect is broad | Stopar supports the listed subset, otherwise a clear error |
| Lua does not cover all tables | a clear error; measured on 442 tables, Lua runs completely in 30 % |
| Windows (later) look different than in Cheat Engine | keep the dimensions and layout, not the style; compare on windows from the sample |
| A script imitates a Stopar dialog | our own title bar, marking and no modal windows |
| A foreign script gets around the sandbox through the game | a warning in the prompt, the default choice is without Lua |
| GPUI changes its API | exact versions, UI separated from the core |
| Snapshots take too much space | only writable memory, compression, a limit |
