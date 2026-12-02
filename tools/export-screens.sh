#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Exports OneAuto's UI as screenshots for a redesign: Main core, Amber scheme, 1920x1080 and 800x480, drawn by the
# software renderer in the build image (no hardware), with the render tests' demo data (tests/render.rs, map.rs, camera_ui.rs).
# 1. Runs the render_* tests, among them render_all_screens_to_png (every Settings group and section and the other
#    screens the older tests don't draw), into target-renders/raw (ci.sh's cargo settings and target volume).
# 2. Files them by area as images/<WxH>/<area>/NN-name.png in the order of tools/export-screens.map (an area's unlisted
#    files from render_all_screens_to_png follow), keeping lossless-optimised copies (oxipng, in an alpine container).
# 3. Makes a contact sheet per area and sheets/overview.png (ImageMagick, in an alpine container).
# Usage: tools/export-screens.sh [OUT]    OUT defaults to ../OneAuto-ui-screens (the docs there are written by hand).
set -euo pipefail
cd "$(dirname "$0")/.."
out=$(mkdir -p "${1:-../OneAuto-ui-screens}" && cd "${1:-../OneAuto-ui-screens}" && pwd)
raw=target-renders/raw
image=oneauto-build:trixie
docker build -q -t "$image" -f tools/docker/Dockerfile.trixie tools/docker >/dev/null
if [ -z "${EXPORT_REUSE_RENDERS:-}" ]; then # EXPORT_REUSE_RENDERS=1: file the last run's PNGs again
  rm -rf "$raw" && mkdir -p "$raw"
  docker run --rm -v "$PWD":/src -v "${ONEAUTO_TARGET_VOLUME:-oneauto-target}":/target -v oneauto-cargo:/root/.cargo/registry \
    -e CARGO_TARGET_DIR=/target -e CARGO_PROFILE_DEV_DEBUG=line-tables-only -e CARGO_PROFILE_TEST_DEBUG=line-tables-only -e CARGO_BUILD_JOBS=6 \
    -e ONEAUTO_RENDER_DIR=/src/$raw -w /src "$image" sh -c \
    'cargo test -p oneauto --test render -- --ignored render_ && cargo test -p oneauto --test map -- --ignored render_map && cargo test -p oneauto --test camera_ui'
fi
rm -rf "$out/images" "$out/sheets" && mkdir -p "$out/sheets"
for size in 1920x1080 800x480; do
  cnt=$(mktemp -d)
  next() { local i=$(( $(cat "$cnt/$1" 2>/dev/null || echo 0) + 1 )); echo $i >"$cnt/$1"; printf %02d "$i"; } # same numbers at both sizes
  put() { # area src-file name
    mkdir -p "$out/images/$size/$1"; cp "$2" "$out/images/$size/$1/$(next "$1")-$3.png"
  }
  while IFS='|' read -r area src name; do
    case $area in ''|'#'*) continue ;; esac
    if [[ $src == @* ]]; then f=$raw/$size/${src#@}.png; else f=$raw/oneauto-$src-$size.png; [ -f "$f" ] || f=$raw/$src-$size.png; fi
    if [ -f "$f" ]; then put "$area" "$f" "$name"; else next "$area" >/dev/null; echo "not at $size: $src (its number stays free)" >&2; fi
  done < tools/export-screens.map
  for f in "$raw/$size"/*/*.png; do # the new test's files the map doesn't list
    a=$(basename "$(dirname "$f")"); s=@$a/$(basename "$f" .png)
    grep -q "|$s|" tools/export-screens.map || put "$a" "$f" "$(basename "$f" .png | sed 's/^[0-9]*-//')"
  done
done
# Sheets and optimisation in one alpine container (needs the network the first time, for the packages).
docker run --rm -v "$out":/out alpine:3.20 sh -c '
  apk add -q imagemagick oxipng ttf-dejavu >/dev/null
  cd /out
  for size in 1920x1080 800x480; do
    for d in images/$size/*/; do
      a=$(basename $d); [ $size = 1920x1080 ] && s=sheets/$a.png || s=sheets/$size-$a.png
      montage -font DejaVu-Sans -pointsize 13 -label "%t" $d*.png -tile 5x -geometry 384x216+6+14 -background "#202020" -fill white $s
    done
  done
  montage -font DejaVu-Sans -pointsize 18 -label "%t" $(ls sheets/*.png | grep -v "[0-9]x[0-9]*-") -tile 3x -geometry 640x+8+22 -background "#202020" -fill white sheets/overview.png.tmp
  mv sheets/overview.png.tmp sheets/overview.png
  find images sheets -name "*.png" | xargs oxipng -q -o 2 --strip safe'
echo "$out: $(find "$out/images/1920x1080" -name '*.png' | wc -l) screenshots at 1920x1080, $(find "$out/images/800x480" -name '*.png' | wc -l) at 800x480"
