#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# What a build added to the image since the previous release: rootfs.squashfs's size (the part that is flashed and
# downloaded) and, from the two squashfs listings, every file that is new, gone or grew (uncompressed bytes), the new
# binaries and the fonts first. Needs unsquashfs (the oneauto-buildroot image has it; with docker and no unsquashfs
# here, this runs itself in that image).
# Usage: tools/size-report.sh NEW OLD [MIN_BYTES]
#   NEW, OLD  an images/ directory (or dist/ one) holding rootfs.squashfs, or the squashfs file itself
#   MIN_BYTES smallest change listed among the files that only grew or shrank (default 4096)
# Env: ONEAUTO_SIZE_BUDGET_PCT: exit 1 if the squashfs grew by more than this many percent (default: only report).
# tools/test-size-report.sh checks the arithmetic on listings (SIZE_REPORT_LISTINGS=1: NEW and OLD are `unsquashfs -ll`
# output files and the squashfs sizes come from SIZE_NEW_BYTES and SIZE_OLD_BYTES).
set -euo pipefail
[ $# -ge 2 ] || { echo "usage: tools/size-report.sh NEW OLD [MIN_BYTES]" >&2; exit 2; }
new=$1 old=$2 min=${3:-4096}
sq() { if [ -d "$1" ]; then echo "$1/rootfs.squashfs"; else echo "$1"; fi; }
listing() { if [ "${SIZE_REPORT_LISTINGS:-}" = 1 ]; then cat "$1"; else unsquashfs -ll "$(sq "$1")"; fi; }
if [ "${SIZE_REPORT_LISTINGS:-}" != 1 ] && ! command -v unsquashfs >/dev/null; then
  command -v docker >/dev/null || { echo "size-report: no unsquashfs and no docker" >&2; exit 1; }
  root="$(cd "$(dirname "$0")/.." && pwd)"
  docker build -q -t oneauto-buildroot:trixie -f "$root/tools/docker/Dockerfile.buildroot" "$root/tools/docker" >/dev/null
  exec docker run --rm --name "oneauto-size-report-$$" -v "$(cd "$(dirname "$(sq "$new")")" && pwd):/new:ro" -v "$(cd "$(dirname "$(sq "$old")")" && pwd):/old:ro" \
    -v "$root/tools/size-report.sh:/usr/local/bin/size-report.sh:ro" oneauto-buildroot:trixie \
    size-report.sh "/new/$(basename "$(sq "$new")")" "/old/$(basename "$(sq "$old")")" "$min"
fi
size() { if [ "${SIZE_REPORT_LISTINGS:-}" = 1 ]; then echo "$2"; else stat -c %s "$(sq "$1")"; fi; }
nb=$(size "$new" "${SIZE_NEW_BYTES:-0}") ob=$(size "$old" "${SIZE_OLD_BYTES:-0}")
pct=$(awk -v n="$nb" -v o="$ob" 'BEGIN { printf "%.2f", o ? (n - o) * 100 / o : 0 }')
printf 'rootfs.squashfs  old %d B  new %d B  delta %+d B (%s%%)\n' "$ob" "$nb" $((nb - ob)) "$pct"
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
# "path size" of each regular file; the listing is `-rwxr-xr-x root/root 1234 2026-11-28 10:00 squashfs-root/usr/bin/x`
files() { listing "$1" | awk '/^-/ { p = $0; sub(/^.* [0-9][0-9]:[0-9][0-9] squashfs-root/, "", p); print p, $3 }' | LC_ALL=C sort; }
files "$new" >"$tmp/new"
files "$old" >"$tmp/old"
# join (paths have no spaces in this image) lists each path once with its two sizes, "-" where a side lacks it. Binaries
# and fonts show whenever they changed; other files when they changed by MIN_BYTES or are new or gone.
LC_ALL=C join -a1 -a2 -e - -o 0,1.2,2.2 "$tmp/new" "$tmp/old" | awk -v min="$min" '
  function kind(p) { return p ~ /^\/usr\/s?bin\/oneauto/ ? "a" : p ~ /^\/usr\/share\/fonts\// ? "b" : "z" }
  { n = ($2 == "-") ? 0 : $2; o = ($3 == "-") ? 0 : $3; d = n - o
    if ($3 == "-") st = "new"; else if ($2 == "-") st = "gone"; else if (d == 0) next
    else if (kind($1) == "z" && d < min && -d < min) next; else st = d > 0 ? "grew" : "shrank"
    printf "%s %s %s %d %d %d\n", kind($1), st, $1, o, n, d }' |
  LC_ALL=C sort -t' ' -k1,1 -k6,6nr | awk '
  BEGIN { print "" ; printf "%-6s %-7s %-52s %12s %12s %12s\n", "kind", "change", "path", "old B", "new B", "delta B" }
  { k = ($1 == "a") ? "binary" : ($1 == "b") ? "font" : "file"; printf "%-6s %-7s %-52s %12d %12d %+12d\n", k, $2, $3, $4, $5, $6; t += $6 }
  END { printf "\n%d files changed by at least the minimum or added or removed; their uncompressed delta is %+d B\n", NR, t }'
if [ -n "${ONEAUTO_SIZE_BUDGET_PCT:-}" ]; then
  awk -v p="$pct" -v b="$ONEAUTO_SIZE_BUDGET_PCT" 'BEGIN { exit !(p <= b) }' || { echo "size-report: the squashfs grew ${pct}%, over the ${ONEAUTO_SIZE_BUDGET_PCT}% budget" >&2; exit 1; }
fi
