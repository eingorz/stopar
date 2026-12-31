#!/usr/bin/env bash
# Uloží snímek okna spiku. GNOME nedovolí aplikaci tiše snímat cizí Wayland okna a
# GPUI 0.3.0 neumí na Linuxu render_to_image, proto se spike pustí přes XWayland
# a `import` (ImageMagick) přečte jen jeho okno.
# Použití: ./screenshot.sh <out.png> [příkazy driveru, jeden na řádek]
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
