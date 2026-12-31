#!/usr/bin/env bash
# Přegeneruje mockupy a jejich PNG (Firefox headless, vlastní dočasný profil).
set -euo pipefail
cd "$(dirname "$0")"
python3 build.py
mkdir -p png ../.cache
shoot() {
  local size=$1 profile; profile=$(mktemp -d ../.cache/ff.XXXX); profile=$(realpath "$profile")
  for f in screens/*.html; do
    firefox --headless --no-remote --profile "$profile" --window-size "${size/x/,}" \
      --screenshot "$PWD/png/$(basename "$f" .html)-$size.png" "file://$PWD/$f" >/dev/null 2>&1
  done
}
shoot 1440x900 & shoot 1100x700 & wait
