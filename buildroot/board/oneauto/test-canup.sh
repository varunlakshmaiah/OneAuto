#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests oneauto-canup (root's CAN bring-up, oneauto-power's c) with stubs: ip, mount and umount (the boot partition is
# a directory copied in), timeout and setpriv (run the rest), chown, chmod, pidof and mountpoint log their arguments.
# The script's paths line is rewritten to stand-ins.
# shellcheck disable=SC2016,SC2015  # the stubs' $... expand when they run; A && B || fail
set -euo pipefail
cd "$(dirname "$0")/../../.."
script=buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-canup
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
t=setup
fail() { echo "FAIL $t: $*" >&2; [ ! -f "$tmp/log" ] || sed 's/^/  log: /' "$tmp/log" >&2; [ ! -f "$tmp/kmsg" ] || sed 's/^/  kmsg: /' "$tmp/kmsg" >&2; exit 1; }
[ -x "$script" ] || fail "$script missing or not executable"
paths='kmsg=/dev/kmsg run=/run dev=/dev data=/var/lib/oneauto media=/run/media/internal sys=/sys share=/usr/share/oneauto'
[ "$(grep -cxF "$paths" "$script")" = 1 ] || fail "the script's paths line is not '$paths'"
sed "s|^$paths\$|kmsg=$tmp/kmsg run=$tmp/run dev=$tmp/dev data=$tmp/data media=$tmp/media sys=$tmp/sys share=$tmp/share|" "$script" >"$tmp/script"

mkdir "$tmp/bin"
stub() { printf '#!/bin/sh\n%s\n' "$2" >"$tmp/bin/$1" && chmod +x "$tmp/bin/$1"; }
stub ip "echo \"ip \$*\" >>$tmp/log"
stub mount "echo \"mount \$*\" >>$tmp/log
case \"\$*\" in *vfat*) eval \"t=\\\${\$#}\"; cp -R $tmp/p1/. \"\$t\"/ ;; *) exit 1 ;; esac"
stub umount "echo \"umount \$*\" >>$tmp/log
rm -rf \"\$1\"/*"
stub timeout 'shift 3
exec "$@"'
stub setpriv "echo \"setpriv \$*\" >>$tmp/log
shift 4
exec \"\$@\""
for c in chown chmod; do stub "$c" "echo \"$c \$*\" >>$tmp/log"; done
for c in pidof mountpoint; do stub "$c" "echo \"$c \$*\" >>$tmp/log; exit 1"; done

# fresh WORD CANFILE: a new boot (no root word yet), p1 holding oneauto-canbus.txt with WORD (no file if '-'), OneAuto's
# can file CANFILE, the HAT's two interfaces present.
fresh() {
  rm -rf "${tmp:?}/run" "${tmp:?}/dev" "${tmp:?}/data" "${tmp:?}/sys" "${tmp:?}/p1" "${tmp:?}/victim" && : >"$tmp/log" && : >"$tmp/kmsg"
  mkdir -p "$tmp/run" "$tmp/dev" "$tmp/data" "$tmp/sys/class/net/can0" "$tmp/sys/class/net/can1" "$tmp/p1" "$tmp/share"
  : >"$tmp/dev/mmcblk0p1"
  [ "$1" = - ] || printf '%s\n' "$1" >"$tmp/p1/oneauto-canbus.txt"
  printf '%b' "$2" >"$tmp/data/can"
}
run() { PATH="$tmp/bin:$PATH" sh "$tmp/script" >"$tmp/out" 2>&1 || fail "exited non-zero: $(cat "$tmp/out")"; }
# lo IFACE: the listen-only setting the last bring-up of IFACE asked for.
lo() { grep "^ip link set $1 type can" "$tmp/log" | sed -n 's/.* listen-only \([a-z]*\) .*/\1/p' | tail -n 1; }

t=no_word_nothing_sends # C1: without root's word every interface is listen-only, whatever OneAuto's file says
fresh - 'can0 bus 500000\ncan1 bus 125000\n'
run
{ [ "$(lo can0)" = on ] && [ "$(lo can1)" = on ]; } || fail "an interface came up able to send"
grep -q 'refused: can0 as the sensor bus' "$tmp/kmsg" || fail "the refusal isn't said"
[ "$(cat "$tmp/run/oneauto-canbus")" = '' ] || fail "root's word is not empty: $(cat "$tmp/run/oneauto-canbus")"
grep -q '^umount ' "$tmp/log" || fail "p1 left mounted"
echo "ok $t"

t=oneautos_car_claimed_as_bus_stays_listen_only # C1: root marked can1; OneAuto calls the car's can0 the bus too
fresh can1 'can0 bus 500000\ncan1 bus 500000\n'
run
[ "$(lo can0)" = on ] || fail "OneAuto's file turned listen-only off on can0"
[ "$(lo can1)" = off ] || fail "root's own bus interface isn't able to send"
[ "$(cat "$tmp/run/oneauto-canbus")" = can1 ] || fail "root's word for the CAN process isn't can1"
grep -qx "chmod 0644 $tmp/run/oneauto-canbus.tmp" "$tmp/log" || fail "root's word is not made 0644"
echo "ok $t"

t=root_marked_bus_as_car_stays_listen_only # OneAuto may keep even root's bus interface listen-only
fresh can1 'can1 car 500000\n'
run
[ "$(lo can1)" = on ] || fail "a car role came up able to send"
echo "ok $t"

t=odd_word_is_none_and_read_once_a_boot # anything but can0..can3 is no interface; the word is read once a boot
fresh 'can9' 'can0 bus 500000\n'
run
grep -q "refused: oneauto-canbus.txt names 'can9'" "$tmp/kmsg" || fail "an odd word isn't refused"
[ "$(lo can0)" = on ] || fail "can0 came up able to send on an odd word"
printf 'can0\n' >"$tmp/p1/oneauto-canbus.txt"
: >"$tmp/log"
run
! grep -q '^mount .*vfat' "$tmp/log" || fail "p1 read again in the same boot"
[ "$(lo can0)" = on ] || fail "a word changed under a running boot took effect"
echo "ok $t"

t=windows_line_end_is_read # a word saved by Notepad (CRLF)
fresh - 'can1 bus 500000\n'
printf 'can1\r\n' >"$tmp/p1/oneauto-canbus.txt"
run
[ "$(lo can1)" = off ] || fail "can1 with a CRLF word didn't come up as the bus"
echo "ok $t"

t=dbc_copies_in_roots_directory_only # H1: root never writes, chowns or chmods below the can user's /run/oneauto-can
fresh - 'can0 car 500000\n'
mkdir -p "$tmp/data/dbc" "$tmp/run/oneauto-can" "$tmp/victim"
printf 'BO_ 1 X: 8 Vector__XXX\n' >"$tmp/data/dbc/car.dbc"
printf 'secret\n' >"$tmp/victim/mmcblk0" && chmod 0600 "$tmp/victim/mmcblk0"
# What a compromised CAN process could plant in its own directory: its old dbc/ as a link to anywhere, a FIFO.
ln -s "$tmp/victim" "$tmp/run/oneauto-can/dbc"
mkfifo "$tmp/run/oneauto-can/fifo"
run
[ "$(cat "$tmp/victim/mmcblk0")" = secret ] && [ "$(stat -c %a "$tmp/victim/mmcblk0")" = 600 ] || fail "the link's target was written"
[ ! -e "$tmp/victim/car.dbc" ] && [ ! -e "$tmp/victim/car.dbc.tmp" ] || fail "a DBC copy went through the planted link"
! grep -E '^(chown|chmod) .*/run/oneauto-can/' "$tmp/log" || fail "root changed something below /run/oneauto-can"
[ "$(cat "$tmp/run/oneauto-candbc/car.dbc")" = 'BO_ 1 X: 8 Vector__XXX' ] || fail "the DBC file isn't in root's directory"
grep -qx "chown root:can $tmp/run/oneauto-candbc/car.dbc.tmp" "$tmp/log" && grep -qx "chmod 0640 $tmp/run/oneauto-candbc/car.dbc.tmp" "$tmp/log" ||
  fail "the copy is not root:can 0640"
grep -qx "chown root:can $tmp/run/oneauto-candbc" "$tmp/log" && grep -qx "chmod 0750 $tmp/run/oneauto-candbc" "$tmp/log" || fail "root's DBC directory is not root:can 0750"
[ -p "$tmp/run/oneauto-can/fifo" ] || fail "the FIFO was touched"
echo "ok $t"

t=dbc_sources_never_links_or_fifos # the maintainer's files are read only when regular, by safe names; root's own directory checked
fresh - 'can0 car 500000\n'
mkdir -p "$tmp/data/dbc" "$tmp/victim"
printf 'secret\n' >"$tmp/victim/s"
ln -s "$tmp/victim/s" "$tmp/data/dbc/link.dbc"
mkfifo "$tmp/data/dbc/pipe.map"
run
[ ! -e "$tmp/run/oneauto-candbc/link.dbc" ] && [ ! -e "$tmp/run/oneauto-candbc/pipe.map" ] || fail "a link or a FIFO was copied"
fresh - 'can0 car 500000\n'
ln -s "$tmp/victim" "$tmp/run/oneauto-candbc"
mkdir -p "$tmp/data/dbc" && printf 'x\n' >"$tmp/data/dbc/a.dbc"
run
grep -q "refused: $tmp/run/oneauto-candbc is not root's directory" "$tmp/kmsg" || fail "a link at root's DBC directory isn't refused"
[ ! -e "$tmp/victim/a.dbc" ] || fail "a copy went through a link at root's DBC directory"
echo "ok $t"
