#!/usr/bin/env bash
# Přegeneruje mockupy, jejich PNG, banner a social preview (Firefox headless, vlastní dočasné profily).
set -euo pipefail
cd "$(dirname "$0")"
python3 build.py
mkdir -p png ../docs ../.cache
profile() { realpath "$(mktemp -d ../.cache/ff.XXXX)"; }
snap() { # profil, šířka,výška, výstup, stránka
  firefox --headless --no-remote --profile "$1" --window-size "$2" --screenshot "$3" "file://$PWD/$4" >/dev/null 2>&1
}
shoot() {
  local size=$1 p; p=$(profile)
  for f in screens/*.html; do snap "$p" "${size/x/,}" "$PWD/png/$(basename "$f" .html)-$size.png" "$f"; done
}
banner() {
  local p; p=$(profile)
  snap "$p" 1280,640 "$PWD/../docs/social-preview.png" banner/banner.html
  snap "$p" 1920,800 "$PWD/../.cache/banner.png" banner/banner.html
  # Průhledné rohy, aby banner seděl na světlém i tmavém pozadí.
  magick ../.cache/banner.png \( -size 1920x800 xc:black -fill white -draw 'roundrectangle 0,0 1919,799 20,20' \) \
    -alpha off -compose CopyOpacity -composite -strip ../docs/banner.png
}
shoot 1440x900 & shoot 1100x700 & banner & wait
