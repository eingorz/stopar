# Stopar

Memory scanner and debugger for single-player Linux and Proton games. Documentation:
https://github.com/eingorz/stopar

Start `./stopar`. Keep the programs in one folder.

For AI agents, add `stopar-mcp` to your MCP client, for example `claude mcp add stopar -- "$PWD/stopar-mcp"`, and turn on
"Agents" in the window. `skills/stopar` is a skill that tells agents how to work with it. With this folder on your `PATH`,
`claude plugin install stopar --marketplace "$PWD"` adds both to Claude Code.

The keys of the player and the strip above the game need X11 or XWayland. Sounds need `pw-play`, `paplay` or `aplay`.

You need x86-64 Linux with glibc 2.39 or newer (Ubuntu 24.04), a graphics card with Vulkan, and the
libraries `libxcb`, `libxkbcommon` and `libxkbcommon-x11`.

**Without installing anything else** you can use Stopar with Proton games. If the system denies access
to a game, as it usually does for native games and plain Wine, Stopar needs its helper installed, which
then asks for a password:

```sh
sudo install -D -o root -g root -m 755 stopar-helper /usr/lib/stopar/stopar-helper
sudo install -D -o root -g root -m 644 io.github.eingorz.stopar.policy \
  /usr/share/polkit-1/actions/io.github.eingorz.stopar.policy
```

Do not set the setuid bit or file capabilities. To remove the helper, delete both files. Use the helper
from the same version as the window.

Licences are in `licenses/`.
