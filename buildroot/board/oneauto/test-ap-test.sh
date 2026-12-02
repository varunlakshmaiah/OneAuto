#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests oneauto-ap-test, the dev image's timed AP test window, with stand-ins on PATH as test-wifi.sh does: mount,
# sync, reboot, sleep, iw, nft, netstat, lsmod, dmesg, dbus-send, pidof and setpriv log their arguments (dmesg prints
# a line holding the passphrase, which the outcome must drop). The script's paths line points at stand-ins.
# shellcheck disable=SC2016,SC2015,SC2012  # the stand-ins' $... expand when they run; A && B || fail; ls -n
set -euo pipefail
cd "$(dirname "$0")/../../.."
script=buildroot/board/oneauto/oneauto-ap-test
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
t=setup
fail() { echo "FAIL $t: $*" >&2; exit 1; }
[ -x "$script" ] || fail "$script missing or not executable"
grep -q '^#!/bin/sh' "$script" || fail "not a /bin/sh script"
[ "$(id -u)" = 0 ] || fail "run as root (tools/ci-shell.sh does)"
paths='kmsg=/dev/kmsg run=/run data=/var/lib/oneauto'
[ "$(grep -cxF "$paths" "$script")" = 1 ] || fail "the script's paths line is not '$paths'"
sed "s|^$paths\$|kmsg=$tmp/kmsg run=$tmp/run data=$tmp/data|" "$script" >"$tmp/script" && chmod +x "$tmp/script"
psk=MADEUPPASSPHRASE2345

mkdir "$tmp/bin"
printf '#!/bin/sh\necho "mountpoint $*" >>%s/log\n[ -z "${NO_STATE:-}" ]\n' "$tmp" >"$tmp/bin/mountpoint"
for c in sync reboot sleep iw nft netstat lsmod pidof dbus-send; do printf '#!/bin/sh\necho "%s $*" >>%s/log\n' "$c" "$tmp" >"$tmp/bin/$c"; done
# iw dev prints a made-up interface; the AP's details are not secret, the passphrase is.
printf '#!/bin/sh\necho "iw $*" >>%s/log\necho "Interface wlan0 type AP"\n' "$tmp" >"$tmp/bin/iw"
printf '#!/bin/sh\necho "dmesg $*" >>%s/log\nprintf "[ 8.0] wireless: modules 8.0s\\n[ 9.0] something %s leaked\\n[ 9.5] wireless: AP enabled 80 MHz 9.5s\\n"\n' "$tmp" "$psk" >"$tmp/bin/dmesg"
# setpriv --nnp chpst -u oneauto:oneauto CMD...: CMD, as oneauto-logcopy's reads of OneAuto's log are.
printf '#!/bin/sh\necho "setpriv $*" >>%s/log\nshift 4\nexec "$@"\n' "$tmp" >"$tmp/bin/setpriv"
# sed fails with FAIL_SED, as when /run is full and the passphrase's pattern file can't be written.
real_sed=$(command -v sed)
printf '#!/bin/sh\n[ -z "${FAIL_SED:-}" ] || exit 1\nexec %s "$@"\n' "$real_sed" >"$tmp/bin/sed"
# mount: a remount of p1 logs (FAIL_RW refuses read-write); a bind onto itself logs.
cat >"$tmp/bin/mount" <<EOF
#!/bin/sh
echo "mount \$*" >>$tmp/log
case \$2 in remount,rw) [ -z "\${FAIL_RW:-}" ] || exit 1 ;; esac
EOF
chmod +x "$tmp/bin/"*

# card [MINUTES]: a fresh boot; p1 holds oneauto-ap-test with MINUTES ("-" for none), the data partition with OneAuto's log, and the state
# (as oneauto-dirs bound it) ap.conf.
card() {
  rm -rf "${tmp:?}/run" "${tmp:?}/p1" "${tmp:?}/data" "${tmp:?}/log" "${tmp:?}/kmsg"
  mkdir -p "$tmp/run/oneauto-wireless/state" "$tmp/p1" "$tmp/data"
  : >"$tmp/log" && : >"$tmp/kmsg"
  [ "${1--}" = - ] || printf '%b' "$1" >"$tmp/p1/oneauto-ap-test"
  echo 4 >"$tmp/run/oneauto-debug"
  printf 'ssid=OneAuto-1a2b\npsk=%s\n' "$psk" >"$tmp/run/oneauto-wireless/state/ap.conf"
  printf '[x INFO  aa_wireless::run] wireless: hci0 9.1s\n[x INFO  oneauto] phone connected over wifi\n' >"$tmp/data/oneauto.log"
}
# take: as oneauto-logcopy's check calls it, p1 at its mount point; its status in $rc. The timer runs to its end
# (sleep is a stand-in), and the pipe stays open while it runs.
take() {
  rc=0
  { PATH="$tmp/bin:$PATH" sh "$tmp/script" take "$tmp/p1" 2>&1 || echo "rc $?"; } | cat >"$tmp/out"
  ! grep -q '^rc ' "$tmp/out" || rc=$(sed -n 's/^rc //p' "$tmp/out")
  # The timer is detached, as under init: up to 10 s for it to reach its reboot.
  local i=0
  while [ "$rc" = 0 ] && ! grep -q '^reboot' "$tmp/log" && [ $i -lt 100 ]; do /bin/sleep 0.1; i=$((i + 1)); done
}
at() { local n; n=$(grep -nE "$1" "$tmp/log" | sed -n '1s/:.*//p'); echo "${n:-0}"; }
before() { [ "$(at "$1")" -gt 0 ] && [ "$(at "$1")" -lt "$(at "$2")" ] || fail "'$1' not before '$2': $(cat "$tmp/log")"; }
outcome=$tmp/run/oneauto-wireless/state/ap-test/ap-test-4.txt

t=no_flag_nothing # the usual dev boot: false, so oneauto-logcopy goes on as before
card -
take
[ "$rc" = 1 ] || fail "returned $rc"
[ ! -s "$tmp/log" ] && [ ! -e "$tmp/run/oneauto-ap-test" ] && [ ! -e "$tmp/run/oneauto-wireless/state/ap-test" ] || fail "did something: $(cat "$tmp/log")"
echo "ok $t"

t=minutes_clamped_1_to_15_default_3
for c in '5\n:5' '0:1' '99:15' '16:15' 'abc:3' ':3' ' 7\r\n:7' '08:8' '-2:3' '1.5:3'; do
  card "${c%:*}"
  take
  [ "$(cat "$tmp/run/oneauto-ap-test")" = "${c##*:}" ] || fail "'${c%:*}' gave $(cat "$tmp/run/oneauto-ap-test")"
  grep -qx "sleep $((${c##*:} * 60))" "$tmp/log" || fail "'${c%:*}': the window: $(grep sleep "$tmp/log")"
done
echo "ok $t"

t=flag_deleted_and_synced_first # the mark before the file goes, so nothing sees neither; then p1 back read-only
card '2\n'
take
[ "$rc" = 0 ] || fail "returned $rc: $(cat "$tmp/out")"
[ ! -e "$tmp/p1/oneauto-ap-test" ] || fail "the flag is still on p1"
before "^mount -o remount,rw $tmp/p1\$" '^sync *$'
before '^sync *$' "^mount -o remount,ro $tmp/p1\$"
before "^mount -o remount,ro $tmp/p1\$" '^sleep 120$'
grep -qE '^oneauto-ap-test: on: an AP boot for 2 min' "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
echo "ok $t"

t=flag_not_deleted_no_test # a test that can't remove its flag would repeat at every boot: a client boot instead
card '2\n'
FAIL_RW=1 take
[ "$rc" = 1 ] || fail "returned $rc"
[ ! -e "$tmp/run/oneauto-ap-test" ] || fail "the AP mark is left"
! grep -qE '^(sleep|reboot)' "$tmp/log" || fail "the window ran: $(cat "$tmp/log")"
grep -q '^oneauto-ap-test: failed: removing' "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
echo "ok $t"

t=outcome_on_data_then_reboot # after the window: the outcome, root's, in the bound state (R138), then back to the client
card '1\n'
take
[ "$(ls -nd "${outcome%/*}" | awk '{ print $1, $3, $4 }')" = 'drwx------ 0 0' ] || fail "ap-test/: $(ls -nd "${outcome%/*}")"
before '^sleep 60$' "^mountpoint -q $tmp/run/oneauto-wireless/state\$"
[ "$(ls -n "$outcome" | awk '{ print $1, $3, $4 }')" = '-rw------- 0 0' ] || fail "outcome: $(ls -n "${outcome%/*}")"
! grep -q '^mount -o bind' "$tmp/log" || fail "take binds something itself"
for s in "wireless: lines" "OneAuto's wireless lines" 'iw dev' 'iw dev wlan0 info' 'Bluetooth adapter' 'nft list ruleset' \
  'listeners' 'lsmod' 'dmesg'; do
  grep -qF "== $s" "$outcome" || fail "no '$s' section: $(cat "$outcome")"
done
grep -qx '\[ 9.5\] wireless: AP enabled 80 MHz 9.5s' "$outcome" || fail "no wireless: line: $(cat "$outcome")"
grep -qE '^modules_disabled: [01]$' "$outcome" || fail "no modules_disabled value"
grep -qF 'phone connected over wifi' "$outcome" || fail "no OneAuto line"
grep -q '^setpriv --nnp chpst -u oneauto:oneauto ' "$tmp/log" || fail "root opened OneAuto's log itself"
[ "$(tail -n 1 "$tmp/log")" = 'reboot ' ] || fail "no reboot at the end: $(tail -n 3 "$tmp/log")"
before '^sync *$' '^reboot'
grep -q "^oneauto-ap-test: outcome in $outcome; rebooting to the Wi-Fi client" "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
echo "ok $t"

t=no_passphrase_in_the_outcome # never printed: a line holding it is dropped, whatever printed it
! grep -rqF "$psk" "${outcome%/*}" "$tmp/kmsg" "$tmp/out" "$tmp/run/oneauto-ap-test" || fail "the passphrase is in the outcome or a log"
[ -z "$(find "$tmp/run" -name '*.pat')" ] || fail "the passphrase's pattern file is left in /run"
echo "ok $t"

t=filter_fails_closed # the passphrase's pattern can't be written: no outcome at all, rather than an unfiltered one
card '1\n'
FAIL_SED=1 take
[ ! -e "$outcome" ] && [ ! -e "$outcome.tmp" ] || fail "an outcome without the filter"
grep -q '^oneauto-ap-test: no outcome file: the passphrase filter could not be made' "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
[ "$(tail -n 1 "$tmp/log")" = 'reboot ' ] || fail "no reboot"
echo "ok $t"

t=no_state_still_reboots # no root state (no data partition): no outcome file, but the window ends all the same
card '1\n'
NO_STATE=1 take
[ ! -e "${outcome%/*}" ] || fail "an outcome without the state"
grep -q '^oneauto-ap-test: no outcome file' "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
[ "$(tail -n 1 "$tmp/log")" = 'reboot ' ] || fail "no reboot"
echo "ok $t"
