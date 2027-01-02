# Recipes for kinds of values

Each says what the person does and which `change` goes with it. "Home" and "End" stand for the keys from `status`.

Every key is about the time since the key before. So between two keys, the value may only do what the next key says. If
it goes down and up again in between, neither key is true, and the search loses the value.

Where there is a number on the screen, ask for it first and give it as `value`, unless they have told it already.

| Then | The script, see [scripts.md](scripts.md) |
|---|---|
| Ammunition, things that are used up | Leave out the `sub` |
| Health, armour | Leave out the `sub`, for the player only |
| Money, experience | Multiply what the `add` adds |
| Always full | Write a fixed number |

## Ammunition in the magazine

- "How many rounds are in the magazine now?", then **Home** after one shot, `decreased`. **End** after a few seconds
  without a shot.
- No reload between two keys, because that brings the number up. Begin with a full magazine.
- Some weapons have no magazine, and each shot takes from the reserve. Then this finds the reserve.

> Reload now. Then fire one shot and press Home each time. Don't reload until you hear the different sound.

## Ammunition in reserve

- Ask for the number of the reserve, not of the magazine.
- **Home** after a reload that took from the reserve, `decreased`. **End** after shots without a reload: this also rules
  out the magazine.
- No picking up of ammunition meanwhile. One shot before each reload is enough in most games.

> Fire one shot, reload, press Home. Once or twice, only fire a shot and press End.

## Health, armour

- **Home** after they were hurt, `decreased`. **End** after a few seconds in safety.
- No healing between two keys. If health comes back by itself, they press Home right after each hit and get hit again
  before it has grown, or you search for the healing instead: `increased`, and Home each time it has gone up.
- Ask for the number and give it with `type: all`, because health often has a fraction that the screen does not show. That
  finds 57 as well as 56.8. Some games cut the fraction off and show 57 for 57.9, which it does not find: when nothing is
  left, search again without a `value` and without a type.
- A small fall is the easiest way to get hurt a little.

## Money, experience, things in the inventory

- **Home** after buying something, `decreased`, or after earning, `increased`. Choose the one they can do more often.
- **End** after anything else, such as walking around.
- It changes rarely, so the number as `value` saves the most here. Ask for it again after each purchase if they like to
  write, and give it to the same search.
- Many games write such a number only when a shop or a menu closes. Ask them to close it before they press the key.

## A timer

- It changes all the time, so there is no "nothing has happened": **Home** every few seconds, `decreased` for a
  countdown, `increased` for a clock. **End** only while the game is paused and the timer stands still.
- Clocks of the game and of the system go up as well. Expect more results, and rule them out with End in a pause.
- To keep a timer, freeze it at the value it has.

## A value without a number

- **A bar** (stamina, oxygen): like health, but without `value` and type. `decreased` while it shrinks.
- **On or off** (a door, a lamp, crouching): `changed`, and **Home** after each switch. **End** after a few seconds
  without one.
- **Only "before" and "after" are clear:** `take_snapshot` with `before` twice, then the person does it, then `after`
  twice, then `compare_snapshots`. They tell you in the chat when to take each. At most six snapshots at once; delete
  them with `remove_snapshot`.

## Who points to this address

To find the object or the list that holds something, look for its address as a number:

- `first_scan` with `exact`, the address as `value` with `0x` in front, such as `0x1EB46FB4`, and the `type` by `bits` in
  `status`: `4 bytes` for 32, `8 bytes` for 64. Hexadecimal numbers are for whole-number types only, and one that is too
  large for the type is an error.
- Pointers mostly lead to the start of an object, not to the value in it. `object` of `find_access` has that address.
  Otherwise use `between`, from some hundred bytes below the value up to it.
- A scan replaces the results. If you still need them, use `find_pattern` without `module` instead, with the bytes of the
  address from the last to the first: `B4 6F B4 1E` for the one above, and zeros up to eight bytes in a 64-bit game.
- A result in a `module` stays the same after a restart. For a whole path, use `find_pointers`, see [lasting.md](lasting.md).

## Nothing was found

Try one thing at a time, and say what you try.

1. Ask whether the number was right at the sound, and whether the value went the other way between two keys, for example by
   a reload. Then repeat the search with the number they have now.
2. The same number with `type: all`, which also finds fractions and other sizes of numbers. Then leave `value` and `type`
   out.
3. `type: double`, then `8 bytes`. `all` tries every type at once, but takes several times more time and disk space.
4. The screen may show something else than the game keeps: 50 % for 0.5, or what was used instead of what is left. Use
   `changed` instead of a direction.
5. With `first_scan`, `aligned: false` and then `writable_only: false`.

## Too many results

- Ask for the number they have now and give it to the search. Nothing rules out more.
- More rounds of both keys. Each **End** rules out what changes on its own.
- `find_fluctuating` while the person does nothing hides values that change by themselves.
- `next_scan` with `unchanged`, `decreased` or a number goes on from the results that are there. After the end
  of a search with the player, `search_with_player` begins anew. While one runs, `next_scan` is refused, and a number goes
  to `search_with_player`, which compares it in the same search.
