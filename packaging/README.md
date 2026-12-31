# Packaging

- `PKGBUILD` builds an Arch package from the current source: `makepkg -si` in this folder.
- `archive.sh` packs the programs into an archive with a checksum. The workflow `release.yml` does it for a tag and
  puts the result into a draft of a release.
- `licenses.py` collects the licences of all crates in the programs. It fails when one has only a licence that is not
  permissive, such as the GPL.

## Installing the helper by hand

The package does this for you.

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
