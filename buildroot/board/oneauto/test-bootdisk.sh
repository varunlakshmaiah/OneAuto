#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests `bootp`, the shell function every root script that needs p1 carries (docs/design/storage.md): the boot disk's
# partition found from the data partition's mount, so the same image works from the SD card (/dev/mmcblk0p1) and from a
# USB SSD (/dev/sda1), and a USB stick is never taken for p1. The function is cut out of each script and run on a fake /dev.
set -euo pipefail
cd "$(dirname "$0")/../../.."
board=buildroot/board/oneauto
sbin=$board/rootfs-overlay/usr/sbin
scripts="$sbin/oneauto-canup $sbin/oneauto-modules $sbin/oneauto-power $sbin/oneauto-logcopy $board/oneauto-wifi"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
t=setup
fail() { echo "FAIL $t: $*" >&2; exit 1; }

t=one_function_everywhere # the same text in each script, so one test covers all
first=
for s in $scripts; do
  sed -n '/^bootp() {/,/^}/p' "$s" >"$tmp/fn"
  [ -s "$tmp/fn" ] || fail "$s has no bootp"
  [ -n "$first" ] || { first=$tmp/fn.first; cp "$tmp/fn" "$first"; }
  cmp -s "$tmp/fn" "$first" || fail "$s's bootp differs from the first script's"
done

t=no_mmcblk_glob_for_p1 # nothing else may pick p1 by a bare mmcblk glob
for s in $scripts; do
  if grep -v '^ *#' "$s" | grep -n 'mmcblk\[0-9\]p1' | grep -v 'bootp'; then fail "$s globs mmcblk[0-9]p1 outside bootp"; fi
done
grep -q 'sd\[a-z\]5' $sbin/oneauto-import-cert || fail "oneauto-import-cert does not take a USB SSD's p5"

dev=$tmp/dev
mkdir -p "$dev"
run() { # run MOUNTS: bootp 1 with that mounts file, as the scripts see it
  printf '%s\n' "$1" >"$tmp/mounts"
  sh -c ". $first; dev=$dev mounts=$tmp/mounts; bootp \"\$@\"" sh "${2:-1}" 2>/dev/null || echo FAIL
}
data() { printf '/dev/root / squashfs ro 0 0\n%s /var/lib/oneauto ext4 rw 0 0\n' "$1"; }
# The helper sees $dev, so the mounts name $dev/..., as /dev/... is on the Pi.
touch "$dev/mmcblk0p1" "$dev/mmcblk0p4" "$dev/sda1" "$dev/sda4" "$dev/sdb1"

t=card
[ "$(run "$(data "$dev/mmcblk0p5")")" = "$dev/mmcblk0p1" ] || fail "card: $(run "$(data "$dev/mmcblk0p5")")"
[ "$(run "$(data "$dev/mmcblk0p5")" 4)" = "$dev/mmcblk0p4" ] || fail "card p4"

t=usb_ssd
[ "$(run "$(data "$dev/sda5")")" = "$dev/sda1" ] || fail "ssd p1: $(run "$(data "$dev/sda5")")"
[ "$(run "$(data "$dev/sda5")" 4)" = "$dev/sda4" ] || fail "ssd p4"

t=ssd_with_a_stick # the data partition says which disk; sdb1 is somebody's stick
[ "$(run "$(data "$dev/sda5")")" = "$dev/sda1" ] || fail "the stick was taken"
rm "$dev/sda1"
[ "$(run "$(data "$dev/sda5")")" = FAIL ] || fail "no sda1: nothing, never sdb1 or the card's: $(run "$(data "$dev/sda5")")"
touch "$dev/sda1"

t=no_mount_means_the_cards_p1_only
[ "$(run '')" = "$dev/mmcblk0p1" ] || fail "no mounts: $(run '')"
rm "$dev/mmcblk0p1"
[ "$(run '')" = FAIL ] || fail "a USB disk's sda1 was taken without the data partition's say-so: $(run '')"
touch "$dev/mmcblk0p1"

t=a_foreign_mount_is_not_the_data_partition
[ "$(run "$(data "$dev/sdb4")")" = "$dev/mmcblk0p1" ] || fail "sdb4 as data: $(run "$(data "$dev/sdb4")")"

echo "ok test-bootdisk"
