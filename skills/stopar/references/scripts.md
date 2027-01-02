# Scripts that change the code of the game

This is where the work is meant to end: a script in the table that the person turns on next time, without a search. It
changes what the game does, so the value follows by itself, also after a death, a new level or a restart.

- [The way](#the-way)
- [What a script has to have](#what-a-script-has-to-have)
- [Examples](#examples)
- [One instruction for many things](#one-instruction-for-many-things)
- [Before you turn it on](#before-you-turn-it-on)
- [When something goes wrong](#when-something-goes-wrong)

For keys, timers and several values at once, see [lua.md](lua.md).

## The way

1. `find_access` with `writes` on the right address, and the player changes the value. Release it first if it is frozen,
   or nobody will see whether the script works.
2. Choose the instruction that does what should change: `sub` or `dec` for a loss, `add` for a gain, often a `mov` right
   after one of them. Some games do all in one, such as `dec dword [game.exe+3000]`. The answer has the registers at that moment, and `object` says which one holds the address.
   `disassemble` with `before: 10` shows what computes the value.
3. `create_script` at that instruction. It makes a script with everything around your change: a pattern that finds the code
   again, memory, the jump there and back, and the original bytes for `[DISABLE]`. So far, it changes nothing in the game.
   It is an entry of the table already, which you go on with.
4. Change its text. What the instructions did is between `mem:` and `jmp return`; a line such as
   `db 29 D0 // sub eax, edx` is the instruction behind the `//`. Leave out or change only what you mean, and keep the rest.
5. `check_script` with the new text until it has no mistakes and no `will_not_last`.
6. `stop_watch`, then `edit_entry` with the new text. Give it a name that the person understands, such as "Endless ammo",
   with `create_script` or `rename_entry`. `add_script` is for a script that you begin yourself.
7. Tell the player what will come: they save the game, then `toggle_script` asks in the window of Stopar, where they see
   the whole text. It cannot be allowed above the game.
8. They try it in the game. Ask with `wait_for_player` what they see, and look at the value yourself.
9. When it works, they press `Ctrl S` in Stopar. **The script is theirs only once the table is saved.** After a restart of
   the game they open the table and turn the script on; Stopar asks once more, because it then counts as a foreign one.

> I've found the code that takes your ammo, and I've written a script that leaves it out. Save your game, then go to the
> window of Stopar: it shows you the script and asks.

## What a script has to have

- `[ENABLE]` with what happens when it is turned on, and `[DISABLE]` with what puts the game back: the original bytes,
  `unregistersymbol` for each registered name, and `dealloc` for each `alloc`.
- **`aobscanmodule(name,$process,bytes)` instead of an address.** `$process` is the program itself; for code in a library,
  write its name. An address such as `7F3A10C0` is another one after a restart, `game.exe+1A2B` after an update. A script
  that does not find its place by itself is not finished.
- The pattern has to be at exactly one place. Make it longer if there are more. Write `??` for bytes that are addresses,
  because those change; `create_script` does both for you. Never begin with a pattern of only a few bytes. `find_pattern`
  with the pattern and the name of the library counts the places without touching the scan; never read the files of the game
  for that.
- `registersymbol(name)` for what `[DISABLE]` needs, because it does not search again.
- A jump takes 5 bytes. Replace whole instructions: when they have 6 bytes, `jmp mem` and `nop 1`.
- Numbers are hexadecimal. Write `#99` or `(int)99` for ninety-nine and `(float)1.5` for a fraction.
- In 32-bit games the registers are `eax`, `ecx`; in 64-bit ones `rax`, `rcx` for addresses and `eax`, `ecx` for numbers of
  four bytes. `bits` in `status` says which it is.
- Leave registers and the stack as the game expects them: what you use besides, `push` first and `pop` afterwards. Also
  flags count, if a conditional jump comes after your code.

## Examples

All of them are whole scripts for the same small functions of a game. The pattern, the registers and the offsets are
different in yours: take them from `create_script` and `find_access`.

### Endless ammo, 64-bit and 32-bit

The game does `mov eax,[rcx]`, `sub eax,edx`, `mov [rcx],eax`. Without the one in the middle, it writes back what was there.
Filling up with `nop` needs no memory and is the same for both.

```asm
[ENABLE]
aobscanmodule(shot,$process,8B 01 29 D0 89 01 0F 1F 84)
registersymbol(shot)

shot+2:
  nop 2 // was sub eax,edx

[DISABLE]
shot+2:
  db 29 D0

unregistersymbol(shot)
```

### Always the same number, 64-bit

Whatever the game wants to write, it is 99. The register gets it too, because the code after this may go on with it.

```asm
[ENABLE]
aobscanmodule(shot,$process,8B 01 29 D0 89 01 0F 1F 84)
alloc(mem,$1000,shot)
label(return)
registersymbol(shot)

mem:
  mov eax,#99
  mov [rcx],eax
  jmp return

shot:
  jmp mem
  nop 1
return:

[DISABLE]
shot:
  db 8B 01 29 D0 89 01

unregistersymbol(shot)
dealloc(mem)
```

### Always the same number, 32-bit

```asm
[ENABLE]
aobscanmodule(shot,$process,8B 01 29 D0 89 01 0F 1F 84)
alloc(mem,$1000,shot)
label(return)
registersymbol(shot)

mem:
  mov eax,#99
  mov [ecx],eax
  jmp return

shot:
  jmp mem
  nop 1
return:

[DISABLE]
shot:
  db 8B 01 29 D0 89 01

unregistersymbol(shot)
dealloc(mem)
```

### Four times as much money, 64-bit

The game adds `edx` to the money at `[rcx+08]`. `rdx` comes back from the stack, in case the game still needs it.

```asm
[ENABLE]
aobscanmodule(gain,$process,01 51 08 8B 41 08 C3)
alloc(mem,$1000,gain)
label(return)
registersymbol(gain)

mem:
  push rdx
  imul edx,edx,4
  add [rcx+08],edx
  pop rdx
  mov eax,[rcx+08]
  jmp return

gain:
  jmp mem
  nop 1
return:

[DISABLE]
gain:
  db 01 51 08 8B 41 08

unregistersymbol(gain)
dealloc(mem)
```

### Four times as much money, 32-bit

```asm
[ENABLE]
aobscanmodule(gain,$process,01 51 08 8B 41 08 C3)
alloc(mem,$1000,gain)
label(return)
registersymbol(gain)

mem:
  push edx
  imul edx,edx,4
  add [ecx+08],edx
  pop edx
  mov eax,[ecx+08]
  jmp return

gain:
  jmp mem
  nop 1
return:

[DISABLE]
gain:
  db 01 51 08 8B 41 08

unregistersymbol(gain)
dealloc(mem)
```

### No damage for the player only, 64-bit

The same `sub` hurts everybody. `[rcx+04]` is 1 for the player and something else for enemies, see
[below](#one-instruction-for-many-things).

```asm
[ENABLE]
aobscanmodule(hurt,$process,29 51 08 8B 41 08 C3)
alloc(mem,$1000,hurt)
label(return)
label(skip)
registersymbol(hurt)

mem:
  cmp dword ptr [rcx+04],1
  je skip
  sub [rcx+08],edx
skip:
  mov eax,[rcx+08]
  jmp return

hurt:
  jmp mem
  nop 1
return:

[DISABLE]
hurt:
  db 29 51 08 8B 41 08

unregistersymbol(hurt)
dealloc(mem)
```

### No damage for the player only, 32-bit

```asm
[ENABLE]
aobscanmodule(hurt,$process,29 51 08 8B 41 08 C3)
alloc(mem,$1000,hurt)
label(return)
label(skip)
registersymbol(hurt)

mem:
  cmp dword ptr [ecx+04],1
  je skip
  sub [ecx+08],edx
skip:
  mov eax,[ecx+08]
  jmp return

hurt:
  jmp mem
  nop 1
return:

[DISABLE]
hurt:
  db 29 51 08 8B 41 08

unregistersymbol(hurt)
dealloc(mem)
```

## One instruction for many things

The same code often takes health from the player and from enemies, or rounds from every weapon. Find out before you change
it:

1. Ask the player to hit an enemy, and then to get hurt themselves. Look at `access_results` with `registers: true` after
   each, or use `find_access` on the health of an enemy. If the same instruction comes with another address in its
   register, it serves both.
2. Read the object of each with `read_memory`, from the address in that register. Look for a number or a pointer that is
   different for the player and equal for all enemies: a team, a type, the address of a class.
3. Compare it in the script, as in the last example. `cmp` is done before the original instruction, and both ways have to
   end at `jmp return`.
4. Try it on both: the player loses nothing, an enemy still does.

If nothing tells them apart, look one step up: the code that calls this function is often another one for each. If it is
good for the player anyway, such as endless ammo for everybody, say so and let them choose.

## Before you turn it on

- `check_script` says no mistakes, and `will_not_last` is not there.
- `[DISABLE]` has exactly the bytes that `[ENABLE]` replaces, as many of them as `jmp` and `nop` take.
- No jump of the game leads into the middle of the replaced code. `create_script` warns about those it sees.
- Nothing writes past the code you meant, and a script that is on already is not at the same place.
- The player has saved the game and knows what the question will be about.

## When something goes wrong

| What you see | What to do |
|---|---|
| The pattern was not found | Another script may have changed this code. Turn it off, and take the pattern from `create_script` again |
| It is in more places | Make it longer, with the instructions behind it or before it, until `find_pattern` counts one |
| The question was refused | Do not ask again. Ask what they would like instead |
| The script is on, and the value still changes | Other code writes it too: `find_access` once more while the script is on |
| The game crashes | The person starts it again, and the code is the original one. Look for a register or the stack that you have not left as it was |
| It works, but for enemies too | See above |

**Put it right in its place:** turn it off with `toggle_script`, then `edit_entry` with the whole new text. Turning it on
asks again and shows all of it. `remove_entry` takes away what did not work, so that the person is not left with two
scripts of which one is broken. Both are only for entries with `yours` in `list_table`. What the person has changed, frozen
or turned on themselves is theirs, without a question: then add another script and tell them which one to delete.

All examples change a value only through the register that holds the object at that moment, so it is always the right one.
**An address that a script remembers for later is not,** because the game frees objects: whoever writes there has to look
first whether it is still the same one, as the examples in [lua.md](lua.md) do. An entry of the table does not look, so use
one with such an address for reading, and do not freeze it.

A script can also keep an address for the table: in `mem:`, it writes the register with the object into memory of its own
under a registered name, and an entry with the address `[name]+offset` follows it. That works after each restart once the
script is on.
