# Installing the helper

Stopar needs this only for games that the system does not let it access directly: native games and
plain Wine. Proton games work without it.

> The helper was tested through the real `pkexec`, but not yet installed with this policy. Nothing in this repository runs these commands.

```sh
cargo build --release -p stopar-helper
sudo install -D -o root -g root -m 755 target/release/stopar-helper /usr/lib/stopar/stopar-helper
sudo install -D -o root -g root -m 644 packaging/io.github.eingorz.stopar.policy \
  /usr/share/polkit-1/actions/io.github.eingorz.stopar.policy
```

- The path is fixed, both in Stopar and in the policy. Stopar refuses to start the helper with a password
  if anybody other than root could change the file or a directory above it.
- Do not set the setuid bit or file capabilities. The helper refuses to run setuid, and with capabilities
  any program of the user could use it without a password.
- The policy asks for an administrator's password every time (`auth_admin`) and only in an active local
  session. Do not change it to `auth_admin_keep` or `yes`: any program of the user could then start the
  helper without asking.

To remove it, delete both files.

Lua scripts run in `stopar-lua`. Stopar looks for it next to its own program, then at
`/usr/lib/stopar/stopar-lua`. It needs no rights and no policy.
