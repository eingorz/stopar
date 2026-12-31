# UI design

`screens/*.html` are static mockups, `png/` holds their pictures at 1440×900 and 1100×700. `./shots.sh` regenerates everything including the banner (Python, Firefox, ImageMagick; it takes the Lucide icons from the cargo cache after the spike is built). The data is made up. The UI is in English.

Screens 01 to 08 exist in the program, see [docs/screens](../docs/screens). Where they differ, the program is right: dialogs for entries, access and anti-cheat were added in the same style.

| Screen | What it shows |
|---|---|
| 01-main | scan, results with a filter and several value types side by side, address table, detail |
| 02-memory | disassembler, writes, registers, Auto Assembler, hex |
| 03-pointer-scan | guide: scan, game restart, removal of invalid paths, sorting by stability |
| 04-process-picker | process picker and the state of access |
| 05-empty | start without a process, two ways: open a table or find a value |
| 08-lua-consent | prompt before running Lua from a table, the default is without Lua |
| 06-command-palette, 07-snapshots | extra: commands and comparison of snapshot groups |

The pointer guide differs from its design in these points: a form with settings before the first scan, a list of addresses with the number of paths that lead to them while the value is looked for again, and numbers in the circles of steps that are not done. "Points to" is empty while the game does not run, "Stable" shows a dash before the first restart. After two restarts the main button is "Use the best path", before that it is the restart. With paths longer than five offsets there are more, narrower columns.

The memory view differs from its design in these points: the panel with the script is there only when a script is open. Without one, the list of instructions takes the space and registers lie at the bottom, with the way to pointer paths under them. "Assemble" opens a dialog. A script that is on says so next to its button, and mistakes are underlined and listed below the text. In a narrow window, "Edit bytes" has only its shortcut. The red dot marks instructions found by a search, because there are no breakpoints that stop the game. There are no `xmm` registers, because the kernel does not report them. New are buttons for back and forward, "Edit bytes", `rip`, amber marks at changed code, and a menu when there are more searches. Numbers have no leading zeros (`[rsp+8]`), and sizes of indirect calls are written.

The speed in the title bar looks as in 01 while it is the real one. Any other speed makes the button amber, and while it is being turned off, the button says how long that takes. Its dialog is not in the designs: it hangs under the button, the window behind it stays bright, and it stays open, so that the effect of a speed can be seen in the values. In windows narrower than 1000 px, the word "Speed" and the number of the process are left out.

A single Auto Assembler script has a question like 08 of its own: it is about one script and not about the whole table, the default is to keep it off, and nothing is listed as blocked, because nothing limits code that is added to the game.

The question before Lua (08) differs from its design in these points: adding code comes first, "Blocked" stays in sight below the list, functions that do not work are listed, a script that makes names while it runs has "Also possible" in amber, and the dialog is higher when the list is longer. If it still does not fit, it says to scroll. "Lua running" and "Stop" look as in 01; without permission there is "Lua is off" and "Run". The output of scripts is not in the designs: it lies below the entries of the address table, takes only as much room as it has lines, up to six, and can be hidden. Messages of scripts lie in the lower right corner, with an amber frame and the words "Script window", and below all dialogs.

"Script menu" next to "Stop" and the question about a web page are not in the designs either. The menu names the table it is from. The question lies in the same corner as messages of scripts, but it is one of Stopar: it has no amber frame, the server stands out in the address, and "Do not open" is the main button.

Access for AI agents is not in the designs. The button "Agents" lies next to the speed and turns amber while they have access, with the name of the agent and a cross that ends it. Its dialog hangs below like that of the speed. The status bar says what an agent did last. The question before a change looks like the one before a script: what will be new is amber, "Refuse" is the main button, and a script is shown whole. In windows narrower than 1000 px, only the icon and the cross are left. The overview of a search with the player is a dialog too: the number of addresses that are left is the largest thing in it, the two keys are buttons as well, and it can be hidden while the search goes on.

Everything is in one window with panels that remember their layout. Colors have a fixed meaning: blue is focus, selection, the main action and freezing; amber a change or a warning; red an error and a breakpoint; green a static address and a state that is all right. A selected row in a panel without focus is grey. Below 1240 px the address detail is hidden and search shrinks to an icon.

The elements match GPUI: `DataTable`, `Input`, `Select`, `Checkbox`, `Dialog`, `Command`, `Kbd`, grid layout. The disassembler with jump arrows and the hex view need custom drawing. The Inter and JetBrains Mono fonts (OFL) are in `assets/fonts`. Hinting was removed from the Inter files, because it distorts small text.

`logo/` contains the Stopar mark and the logotype in light, dark and single-color variants. `logo/build.py` regenerates them together with the app icon `assets/icon.svg` (needs fontTools).

`banner/banner.html` is the source of `docs/banner.png` and `docs/social-preview.png`. `banner/window.png` in it is the top left corner of a real window, drawn at 2.36 times the normal size (`GPUI_X11_SCALE_FACTOR=2.36`) with the test program in Proton. After a new screenshot, `./shots.sh banner` makes both pictures.
