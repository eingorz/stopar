# Pointers: find the address again after a restart

A [script](scripts.md) is the better end for most wishes. A pointer is for when they want to set the number themselves, or
when the code cannot be changed. Do this once the value is found and the person has seen in the game that it is the right
one. Say first what it takes: one or two restarts of the game.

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
