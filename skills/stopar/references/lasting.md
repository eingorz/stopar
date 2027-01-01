# Make it last

Do this once the value is found and the person has seen in the game that it is the right one. Say first what it takes:
a pointer needs one or two restarts of the game, a script a change of its code.

## Pointers: find the address again after a restart

1. `find_access` with `writes` on the value, and ask the person to change it in the game. `last_offset` in the answer
   makes the search for pointers much more exact. It is a decimal number, and `find_pointers` takes it as it is.
2. `find_pointers` without `options`. It begins with the main module and without negative offsets. Widen it only when
   nothing is found: modules `game`, more depth, a larger offset, negative offsets last.
3. Ask the person to restart the game, to choose it again in Stopar (`Ctrl P`), and to load the same place.
4. Find the value again with a search. The result with the most `leading_paths` is the right one. Call `check_pointers`
   with its address. Repeat steps 3 and 4 if many paths are left; two restarts are enough.
5. `add_pointer` adds the best path to the table. The person saves the table with `Ctrl S`.

> To find your ammo again next time, I need one restart. Please save, quit the game, start it again, and choose it in
> Stopar with Ctrl P. Then tell me.

Thousands of paths mean that the search was too wide, not that it went well.

**Other values of the same object** need no search of their own. Take `base` and `offsets` of the path, change the last
offset by the distance of the two values, and give them to `add_address` as `address` and `offsets`, in the same order.
All offsets there are hexadecimal.

## Scripts: change what the code does

Stopar always asks about a script and shows its whole text.

1. `find_access` with `writes` on the value, and ask the person to change it in the game. In the window it is `F6`.
2. `create_script` at that instruction adds a script that does the same as before. Read it.
3. Write the change into a copy of it, test it with `check_script`, add it with `add_script`, then `toggle_script`.
   Leaving out the instruction that takes ammunition is the simplest change.
4. The same instruction often serves enemies too. Ask the person to try it, and compare the registers from
   `access_results` with `registers: true`: the one that holds the object tells them apart.

> This instruction takes a round away with each shot. I've written a script that leaves it out. Save your game first;
> Stopar will show you the script and ask.

A script can also keep the address: it remembers the register with the object in memory of its own under a registered
name (`registersymbol`), and an address `[name]+offset` in the table follows it. That works after each restart once the
script is on.

Agents cannot add Lua. When a script is turned off, the original code comes back.
