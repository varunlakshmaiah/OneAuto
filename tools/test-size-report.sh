#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests tools/size-report.sh on two made-up `unsquashfs -ll` listings (SIZE_REPORT_LISTINGS=1): the squashfs delta, new and
# grown binaries and fonts, the minimum for other files, removed files and the percentage budget.
set -euo pipefail
cd "$(dirname "$0")/.."
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
t=setup
fail() { echo "FAIL $t: $*" >&2; exit 1; }
l() { printf -- '-rwxr-xr-x root/root %9d 2026-11-28 10:00 squashfs-root%s\n' "$2" "$1"; }
{
  echo 'Parallel unsquashfs: Using 2 processors'
  echo 'drwxr-xr-x root/root                 0 2026-11-28 10:00 squashfs-root/usr'
  echo 'lrwxrwxrwx root/root                 4 2026-11-28 10:00 squashfs-root/bin -> usr/bin'
  l /usr/bin/oneauto 20000000; l /usr/sbin/oneauto-obd 900000; l /usr/sbin/oneauto-gone 5000
  l /usr/share/fonts/a.ttf 300000; l /usr/lib/libbig.so 5000000; l /usr/lib/libsmall.so 100000; l /etc/same 10
} >"$tmp/old"
{
  l /usr/bin/oneauto 21500000; l /usr/sbin/oneauto-obd 900000; l /usr/sbin/oneauto-navd 1200000
  l /usr/share/fonts/a.ttf 300000; l /usr/share/fonts/b.ttf 450000; l /usr/lib/libbig.so 5100000; l /usr/lib/libsmall.so 100010; l /etc/same 10
} >"$tmp/new"
run() { SIZE_REPORT_LISTINGS=1 SIZE_NEW_BYTES=${NEW:-25000000} SIZE_OLD_BYTES=${OLD:-24000000} bash tools/size-report.sh "$tmp/new" "$tmp/old" "$@"; }

t=report
o=$(run) || fail "$o"
grep -q 'delta +1000000 B (4.17%)' <<<"$o" || fail "squashfs line: $o"
grep -qE '^binary +grew +/usr/bin/oneauto +20000000 +21500000 +\+1500000$' <<<"$o" || fail "grown binary: $o"
grep -qE '^binary +new +/usr/sbin/oneauto-navd +0 +1200000 +\+1200000$' <<<"$o" || fail "new binary: $o"
grep -qE '^binary +gone +/usr/sbin/oneauto-gone +5000 +0 +-5000$' <<<"$o" || fail "gone binary: $o"
grep -qE '^font +new +/usr/share/fonts/b.ttf +0 +450000 +\+450000$' <<<"$o" || fail "new font: $o"
grep -qE '^file +grew +/usr/lib/libbig.so +5000000 +5100000 +\+100000$' <<<"$o" || fail "grown file: $o"
! grep -q 'libsmall\|/etc/same\|oneauto-obd\|a.ttf' <<<"$o" || fail "an unchanged or tiny change is listed: $o"
[ "$(grep -n 'oneauto-navd\|oneauto  \|/usr/bin/oneauto ' <<<"$o" | head -n 1 | cut -d: -f1)" -lt "$(grep -n libbig <<<"$o" | cut -d: -f1)" ] || fail "binaries do not come first: $o"
grep -q '^5 files changed' <<<"$o" || fail "count: $o"
echo "ok $t"

t=minimum_bytes
o=$(run 1) || fail "$o"
grep -q libsmall <<<"$o" || fail "a 10 B change is not listed at a minimum of 1: $o"
echo "ok $t"

t=budget
ONEAUTO_SIZE_BUDGET_PCT=5 run >/dev/null || fail "4.17% failed a 5% budget"
! ONEAUTO_SIZE_BUDGET_PCT=4 run >/dev/null 2>&1 || fail "4.17% passed a 4% budget"
echo "ok $t"
