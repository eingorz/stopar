#!/usr/bin/env bash
# Packs the programs from target/release into target/dist/stopar-VERSION-x86_64-linux.tar.gz and writes its checksum.
# Build them first: cargo build --release --locked --bins
set -euo pipefail
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml)
name="stopar-$version-x86_64-linux"
dir="target/dist/$name"
rm -rf "$dir" "$dir.tar.gz" target/dist/SHA256SUMS
install -Dm755 -s target/release/{stopar,stopar-mcp,stopar-lua,stopar-helper} -t "$dir"
install -Dm644 packaging/io.github.eingorz.stopar.policy -t "$dir"
install -Dm644 packaging/README-archive.md "$dir/README.md"
install -Dm644 CHANGELOG.md -t "$dir"
git ls-files .claude-plugin skills | while read -r file; do install -Dm644 "$file" "$dir/$file"; done
install -Dm644 LICENSE assets/fonts/Inter-LICENSE.txt assets/fonts/JetBrainsMono-OFL.txt design/LICENSE-LUCIDE.txt \
  -t "$dir/licenses"
python3 packaging/licenses.py "$dir/licenses/THIRD-PARTY-LICENSES.txt"
# The same input gives the same archive, and nothing in it tells who made it.
tar --create --sort=name --owner=0 --group=0 --numeric-owner --mtime="@$(git log -1 --format=%ct)" \
  --directory=target/dist "$name" | gzip -9n > "$dir.tar.gz"
rm -r "$dir"
cd target/dist
sha256sum "$name.tar.gz" | tee SHA256SUMS
