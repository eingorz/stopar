#!/usr/bin/env bash
# Saves a picture of the spike's window. GNOME does not let an app silently capture other Wayland
# windows, and GPUI 0.3.0 has no render_to_image on Linux, so the spike runs through XWayland
# and `import` (ImageMagick) reads only its window.
# Usage: ./screenshot.sh <out.png> [driver commands, one per line]
set -euo pipefail
out=$(realpath -m "$1"); commands=${2:-}
cd "$(dirname "$0")"
bin=target/debug/stopar-gpui-spike
{ sleep 2; printf '%s\n' "$commands"; sleep 4; echo 'key ctrl-q'; } |
  env -u WAYLAND_DISPLAY GPUI_KIT_DRIVER=stdin timeout 30 "$bin" &
sleep 4.5
window=$(xdotool search --onlyvisible --name '^Stopar GPUI spike$' | tail -1)
import -window "$window" "$out"
wait
