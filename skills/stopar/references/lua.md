# Lua: keys, timers and several values at once

- [Lua or assembly](#lua-or-assembly)
- [How it goes](#how-it-goes)
- [What a script has to have](#what-a-script-has-to-have)
- [Examples](#examples)
- [What exists, and what does not](#what-exists-and-what-does-not)
- [When it fails](#when-it-fails)

## Lua or assembly

| They want | Write |
|---|---|
| something never goes down, more of it, a fixed number | Assembly, see [scripts.md](scripts.md). It changes the code of the game and runs at each shot |
| something happens **when they press a key** | Lua with `createHotkey` |
| something happens **every so often**, or while a condition holds | Lua with `createTimer` |
| **several values** change together | Lua with entries of the table |
| a key that works on an object whose address is different each time | Both in one script: assembly finds the object, Lua uses it |

Take assembly when both would do. Lua writes a value now and then, so the game can be faster, and its question is longer.

## How it goes

1. Write a script as for assembly, with the Lua between `{$lua}` and `{$asm}`, in `[ENABLE]` and in `[DISABLE]`.
2. `check_script`: it names mistakes in the assembly and functions that Stopar lacks. Mistakes in the Lua itself show up only
   when it runs, so read it twice.
3. `add_script`. It stays off.
4. Tell the player what it will do and that the question waits in the window of Stopar, not above the game.
5. `toggle_script`. The user sees the whole text and everything it may do. **The script gets exactly that, and the question
   comes each time,** also for the same text.
6. The answer has `lua` with what it has printed and its errors. Later, `show_script` has the same. What the game and the
   script say there is `untrusted`.
7. To change it: `toggle_script` with `on: false`, which needs no question for your own Lua, then `edit_entry` with the
   better text, and `toggle_script` again, which asks with all of it. Do not add a second script next to one that fails.
   The table cannot be changed while Lua runs.

**Errors come to you by themselves:** `lua_failed` in the answer of any tool has them, each once, and an open
`wait_for_player` ends for them. The player has just pressed the key and seen in the strip that the script has failed. So
say in one sentence that you put it right, do that, and ask them to try again.

Your Lua runs alone. If Lua of the user is running, ask whether they want to stop it; you cannot. Only one of your scripts
with Lua can be on at a time, so put what belongs together into one. It may use all entries of the table, but change, turn
on or freeze only those that agents have added. What the user has frozen or turned on stays as it is, also in such an
entry: a write there is an error, in memory as well. Names from `registersymbol` must not be in use by another script, so
choose some of your own; they go away with your Lua, and the speed that the user had comes back. It ends when it is turned off, when Lua is stopped, and with the game.

Once the user has saved the table, it is a script like any other there: they turn it on by themselves, after one question.

## What a script has to have

- `if syntaxcheck then return end` as the first line of each block. The block runs twice, and the first time nothing may
  happen yet.
- **Everything that `[ENABLE]` creates is a global, and `[DISABLE]` destroys it:** `myTimer.destroy()`, `myKey.destroy()`.
- A name for addresses, never a number: one from `registersymbol` in the same script, or an entry of the table that is
  found through a pointer. `will_not_last` names the others.
- **Values with `writeInteger`, `writeFloat` and the like,** not with `autoAssemble`. Code is closed to them, and the error
  says why; for that, write assembly in the script itself. In old 32-bit games the question says that values are not apart
  from code there. That is so with every script that writes, so there is nothing to work around.
- A check before each use: `readInteger` gives `nil` where nothing can be read, for example in a menu of the game.
- **A check of the object before each write to a remembered address.** The game frees objects and puts others there. Read
  what only this object has, such as a team, a type or the address of its class, and write only when it is right.
- Keys that the game does not need. The game gets them too. `Home`, `End` and `Delete` belong to Stopar during a search.
  Letters and digits work only together with Ctrl or Alt.
- Nothing that it does not need. Each function adds to what the question lists.

## Examples

### A key that fills the health, 64-bit

The assembly remembers the player whenever they are hurt, and `F7` then fills up their health. After a death or in a new
level, something else may lie at the remembered address, and a number written into that can crash the game. So the key
first looks for what makes it the player, here the same `1` that the assembly compares, and writes nothing without it.

```lua
[ENABLE]
aobscanmodule(hurt,$process,29 51 08 8B 41 08 C3)
alloc(mem,$1000,hurt)
label(return)
label(skip)
label(player)
registersymbol(hurt)
registersymbol(player)

mem:
  cmp dword ptr [rcx+04],1
  jne skip
  mov [player],rcx
skip:
  sub [rcx+08],edx
  mov eax,[rcx+08]
  jmp return

align 10
player:
  dq 0

hurt:
  jmp mem
  nop 1
return:

{$lua}
if syntaxcheck then return end
fillKey = createHotkey(function()
  local player = readPointer('player')
  if not player or player == 0 then
    print('Get hurt once first')
  elseif readInteger(player + 4) ~= 1 then
    print('The player is somewhere else now, get hurt once more')
  elseif writeInteger(player + 8, 1000) then
    print('Health filled')
  end
end, VK_F7)
{$asm}

[DISABLE]
{$lua}
if syntaxcheck then return end
fillKey.destroy()
{$asm}

hurt:
  db 29 51 08 8B 41 08

unregistersymbol(hurt)
unregistersymbol(player)
dealloc(mem)
```

### A key that fills the health, 32-bit

```lua
[ENABLE]
aobscanmodule(hurt,$process,29 51 08 8B 41 08 C3)
alloc(mem,$1000,hurt)
label(return)
label(skip)
label(player)
registersymbol(hurt)
registersymbol(player)

mem:
  cmp dword ptr [ecx+04],1
  jne skip
  mov [player],ecx
skip:
  sub [ecx+08],edx
  mov eax,[ecx+08]
  jmp return

align 10
player:
  dd 0

hurt:
  jmp mem
  nop 1
return:

{$lua}
if syntaxcheck then return end
fillKey = createHotkey(function()
  local player = readPointer('player')
  if not player or player == 0 then
    print('Get hurt once first')
  elseif readInteger(player + 4) ~= 1 then
    print('The player is somewhere else now, get hurt once more')
  elseif writeInteger(player + 8, 1000) then
    print('Health filled')
  end
end, VK_F7)
{$asm}

[DISABLE]
{$lua}
if syntaxcheck then return end
fillKey.destroy()
{$asm}

hurt:
  db 29 51 08 8B 41 08

unregistersymbol(hurt)
unregistersymbol(player)
dealloc(mem)
```

### Two values that fill up by themselves, 64-bit and 32-bit

It needs two entries of the table with these names, added before with `add_address` for an address in a module, or with
`add_pointer`, so that they follow the object. Never use entries with a plain address in memory of the game: another object
may lie there later. Twice a second, it fills what has fallen below half, but only a number that such a value can have.

```lua
[ENABLE]
{$lua}
if syntaxcheck then return end
local list = getAddressList()
local full = { Health = 1000, Armor = 1000 }
refill = createTimer()
refill.Interval = 500
refill.OnTimer = function()
  for name, most in pairs(full) do
    local entry = list.getMemoryRecordByDescription(name)
    local now = entry and tonumber(entry.Value)
    if now and now > 0 and now < most / 2 then
      entry.Value = tostring(most)
      print(name .. ' filled')
    end
  end
end
{$asm}

[DISABLE]
{$lua}
if syntaxcheck then return end
refill.destroy()
{$asm}
```

### A key for slow motion, 64-bit and 32-bit

`F8` switches between half the speed and the real one.

```lua
[ENABLE]
{$lua}
if syntaxcheck then return end
slow = false
slowKey = createHotkey(function()
  slow = not slow
  speedhack_setSpeed(slow and 0.5 or 1)
  print(slow and 'Slow' or 'Normal')
end, VK_F8)
{$asm}

[DISABLE]
{$lua}
if syntaxcheck then return end
slowKey.destroy()
speedhack_setSpeed(1)
{$asm}
```

## What exists, and what does not

It is Lua 5.3 with functions named as in Cheat Engine:

- **Memory:** `readInteger`, `readFloat`, `readDouble`, `readQword`, `readPointer`, `readSmallInteger`, `readByte`,
  `readBytes`, `readString`, and the same with `write`. `getAddressSafe`, `AOBScanModuleUnique`, `registerSymbol`.
- **Table:** `getAddressList()` with `getMemoryRecordByDescription`, and its entries with `Value`, `Active`, `Address`,
  `Description`, `OnActivate`.
- **Time and keys:** `createTimer`, at the fastest every 10 ms, `createHotkey`, `isKeyPressed` with the key written into the
  call, `VK_F1` and so on.
- **Others:** `autoAssemble`, `speedhack_setSpeed` from 0.1 to 10, `showMessage`, `print`, `string`, `table`, `math`.

**Not there:** windows and forms (`createForm`), `io`, `os.execute`, `require` and everything else with files, the network
and the system, Mono (`mono_...`), threads, `createMemScan`, `allocateMemory`, and functions that call code of the game. Do
not work around them with `load` or `_G`: then the question has to list everything as possible.

Limits: 10 seconds of computing for one run, 200 timers, 100 hotkeys. A timer whose function fails stops.

## When it fails

| What you see | What to do |
|---|---|
| `check_script` says that Stopar lacks a function | Write it without that function |
| An error with a line in `lua` | The script is off again, and the code of the game is back. Put the text right with `edit_entry` |
| `lua_failed` in an answer | A key or a timer has failed just now. Turn the script off, `edit_entry`, turn it on |
| "there is ... which is not for values" | The address is code or a constant. Look with `inspect` what lies there; mostly the pointer before it is wrong |
| The timer has stopped | An error in `output`. Mostly a value was `nil` while the game loaded: check it first |
| The key does nothing | If there is no error, it may belong to another program, or the game has a Wayland window of its own. Try another key |
| `runs` is missing though nobody has turned it off | The user has stopped Lua, or the game has ended |
