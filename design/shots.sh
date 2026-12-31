#!/usr/bin/env bash
# Regenerates the mockups, their PNGs, the banner and the social preview (headless Firefox, own temporary profiles).
# With the argument `banner` only the last two; they show banner/window.png, a screenshot.
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p png ../docs ../.cache
profile() { realpath "$(mktemp -d ../.cache/ff.XXXX)"; }
snap() { # profile, width,height, output, page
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
  # Transparent corners, so that the banner fits both a light and a dark background.
  magick ../.cache/banner.png \( -size 1920x800 xc:black -fill white -draw 'roundrectangle 0,0 1919,799 20,20' \) \
    -alpha off -compose CopyOpacity -composite -strip ../docs/banner.png
  magick ../docs/social-preview.png -strip ../docs/social-preview.png
  rm -r "$p" ../.cache/banner.png
}
if [ "${1:-}" = banner ]; then
  banner
else
  python3 build.py
  shoot 1440x900 & shoot 1100x700 & banner & wait
fi
