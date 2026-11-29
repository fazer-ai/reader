#!/usr/bin/env bash
# Regenerates the app and tray icons from the SVG sources in
# src-tauri/icons/source (the fazer.ai mark). Needs rsvg-convert and
# ImageMagick (brew install librsvg imagemagick).
#
#   app-icon.svg -> `tauri icon` -> src-tauri/icons (32, 128, 256, icns, ico)
#   glyph.svg    -> resources/tray_idle.png       white mark, dark Windows taskbar
#                   resources/tray_idle_dark.png  black mark, light Windows taskbar
#                   resources/tray_colored.png    white mark on the dark tile, Linux panels (from app-icon.svg)
# On macOS the tray icon is a template image (icon_as_template), so only the
# alpha of tray_idle*.png counts and the menu bar tints it for light and dark.
set -euo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"
src="$root/src-tauri/icons/source"
res="$root/src-tauri/resources"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

rsvg-convert -w 1024 -h 1024 "$src/app-icon.svg" -o "$work/app-icon.png"
(cd "$root" && bun tauri icon "$work/app-icon.png" -o "$work/icons" > /dev/null)
for f in 32x32.png 128x128.png 128x128@2x.png icon.icns icon.ico; do
  cp "$work/icons/$f" "$root/src-tauri/icons/$f"
done

# The mark fills 56 px of the 64 px tray canvas, centred.
rsvg-convert -h 56 "$src/glyph.svg" -o "$work/glyph-black.png"
magick "$work/glyph-black.png" -background none -gravity center -extent 64x64 \
  -define png:exclude-chunks=date,time -strip "$res/tray_idle_dark.png"
magick "$work/glyph-black.png" -channel RGB -negate +channel -background none \
  -gravity center -extent 64x64 -define png:exclude-chunks=date,time -strip "$res/tray_idle.png"
# The tile without the app icon margin, so the mark stays legible at 22 px.
magick "$work/app-icon.png" -crop 824x824+100+100 +repage -resize 64x64 \
  -define png:exclude-chunks=date,time -strip "$res/tray_colored.png"
echo "icons regenerated from $src"
