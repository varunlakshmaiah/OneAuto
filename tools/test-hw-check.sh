#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests tools/hw-check.sh with a stub ssh, as tools/test-dev-push.sh does: the stub plays a dev Pi from a state
# directory (its boot number, whether the last stop was a reboot, a freeze or a hang reset, the crashes since the last
# deliberate one), and answers each of hw-check's commands by the name it begins with. No Docker or Pi.
# FREEZE_FAILS=1: no display thread to freeze; NO_RESET=1: a frozen thread never resets the Pi; NOT_COUNTED=1: the
# reset is not in health.toml; PHONE=1: a phone projects; HOT=1: a thread at 40 % of a core; CAR=1: no dev image;
# NOWD=1: the dev switch that stops the watchdog is set; NOT_ARMED=1: OneAuto never holds /dev/watchdog open (the stub's
# log never says armed: hw-check must not read it from there, H-3).
# shellcheck disable=SC2016  # the stub is written literally
set -euo pipefail
cd "$(dirname "$0")/.."
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
t=setup
fail() { echo "FAIL $t: $*" >&2; exit 1; }
mkdir -p "$tmp/repo/tools" "$tmp/bin" "$tmp/home/.ssh"
cp tools/hw-check.sh "$tmp/repo/tools/"
printf '#!/bin/sh\n' >"$tmp/bin/sleep"
cat >"$tmp/bin/ssh" <<'EOF'
#!/bin/sh
for a; do cmd=$a; done
echo "$cmd" | head -n 1 >>"$LOG"
n=$(cat "$PI/boot")
case $cmd in
  'test -e /etc/oneauto-dev') [ -z "${CAR:-}" ] ;;
  *no-watchdog*) [ -z "${NOWD:-}" ] || echo off ;;
  reboot) echo $((n + 1)) >"$PI/boot"; echo reboot >"$PI/last"; echo 0 >"$PI/hangs" ;;
  '# hw-check:boot-id'*) echo "boot-$n" ;;
  '# hw-check:times'*) printf 'init 0.93\nstarted 1.10\nframe 1.32\n' ;;
  '# hw-check:last-run'*)
    echo '[t INFO oneauto] oneauto started 1.10s after boot'
    if [ "$(cat "$PI/last")" = reboot ]; then echo '[t INFO oneauto::health] health: boot 9, restarts 0, unclean stops 3, rsts 0x1000, after a deliberate shutdown'; fi
    if [ "$(cat "$PI/hangs")" -ge 3 ]; then echo '[t WARN oneauto::health] health: safe mode, so no wireless and no resume'; fi
    [ -z "${PHONE:-}" ] || echo '[t INFO oneauto::display] session: video in 1800, shown 1790'
    case $cmd in *ui-up*) echo; if [ "$(cat "$PI/hangs")" -ge 3 ]; then echo wireless=off; else echo wireless=on; fi ;; esac ;;
  '# hw-check:armed'*) [ -n "${NOT_ARMED:-}" ] || echo armed ;;
  '# hw-check:freeze'*)
    [ -z "${FREEZE_FAILS:-}" ] || { echo "no display thread"; exit 1; }
    echo "frozen 300/312"
    [ -n "${NO_RESET:-}" ] || { echo $((n + 1)) >"$PI/boot"; echo hang >"$PI/last"; echo $(($(cat "$PI/hangs") + 1)) >"$PI/hangs"; } ;;
  '# hw-check:health'*)
    echo 'crashes = [700]'
    if [ "$(cat "$PI/last")" = hang ] && [ -z "${NOT_COUNTED:-}" ]; then echo 'errors = ["a watchdog reset before this boot (a loop hung and the feeder stopped, rsts 0x1000)"]'; fi ;;
  '# hw-check:clock'*)
    echo "saved 1764480000 now 1764480100"
    [ "$(cat "$PI/last")" != reboot ] || echo '[    3.10] oneauto-power: clock from saved: 2026-11-30T05:20:00Z' ;;
  '# hw-check:ask-reboot'*) echo asked; echo $((n + 1)) >"$PI/boot"; echo reboot >"$PI/last" ;;
  '# hw-check:cpu'*) echo "display ${HOT:+40.0}${HOT:-3.1}"; echo "audio 1.2"; echo "session 0.4" ;;
  '# hw-check:bluetooth'*) printf 'JustWorksRepairing = never\nsc_only_mode N\nauto_accept_delay 0\n' ;;
  *) echo "unknown command: $cmd" >&2; exit 9 ;;
esac
EOF
chmod +x "$tmp/bin/"*
reset() { mkdir -p "$tmp/pi"; echo 1 >"$tmp/pi/boot"; echo power >"$tmp/pi/last"; echo 0 >"$tmp/pi/hangs"; : >"$tmp/log"; }
run() {
  rc=0
  HOME=$tmp/home LOG=$tmp/log PI=$tmp/pi PATH="$tmp/bin:$PATH" bash "$tmp/repo/tools/hw-check.sh" "$@" >"$tmp/out" 2>&1 || rc=$?
}
has() { grep -qF -- "$1" "$tmp/out" || fail "no '$1' in: $(cat "$tmp/out")"; }

t=usage
for a in "" "-x" "pi.lan frob" "a/b boots" "root@pi boots"; do
  # shellcheck disable=SC2086
  reset; run $a
  [ "$rc" = 2 ] || fail "'$a' exited $rc"
done
echo "ok $t"

t=refuses_a_car_image_and_the_watchdog_switch
reset; CAR=1 run pi.lan boots
[ "$rc" = 1 ] || fail "ran on a car image: $rc"; has 'no dev image answers'
[ "$(grep -c reboot "$tmp/log")" = 0 ] || fail "rebooted it"
reset; NOWD=1 run pi.lan hang
[ "$rc" = 1 ] || fail "ran with the watchdog off: $rc"; has 'no-watchdog'
echo "ok $t"

t=every_step_on_a_well_pi
reset; PHONE=1 run pi.lan
[ "$rc" = 0 ] || fail "exited $rc: $(cat "$tmp/out")"
has 'PASS boots: 1: init 0.93 started 1.10 frame 1.32'
[ "$(grep -c '^reboot$' "$tmp/log")" -ge 7 ] || fail "not five reboots and the others: $(grep -c '^reboot$' "$tmp/log")"
has 'PASS clock: [    3.10] oneauto-power: clock from saved'
has 'PASS shutdown: rebooted on OneAuto'
has 'PASS cpu: no thread above 5 % of a core; the busiest: display 3.1'
has 'PASS bluetooth: agent DisplayYesNo'
has 'PASS hang: reset by the watchdog, and counted'
has 'PASS safe-mode: three watchdog resets in a row'
has 'hw-check: the raw outputs are in'
echo "ok $t"

t=a_hang_that_never_resets_or_isnt_counted
reset; NO_RESET=1 run pi.lan hang
[ "$rc" = 1 ] || fail "passed with no reset"; has 'FAIL hang: no watchdog reset'
reset; FREEZE_FAILS=1 run pi.lan hang
[ "$rc" = 1 ] || fail "passed with no display thread"; has 'no display thread'
reset; NOT_COUNTED=1 run pi.lan hang
[ "$rc" = 1 ] || fail "passed with the reset uncounted"; has 'FAIL hang: reset, but not counted'
reset; NO_RESET=1 run pi.lan safe-mode
[ "$rc" = 1 ] || fail "safe mode passed with no reset"; has 'FAIL safe-mode: hang 1 did not reset'
echo "ok $t"

t=armed_means_the_watchdog_held_open # H-3: not a log line; no freeze while it isn't
reset; NOT_ARMED=1 run pi.lan hang
[ "$rc" = 1 ] || fail "passed with the watchdog never open"; has 'FAIL hang: no watchdog reset after freezing the display thread: the watchdog never armed'
! grep -q '^# hw-check:freeze' "$tmp/log" || fail "froze the display thread with no watchdog armed"
reset; NOT_ARMED=1 run pi.lan safe-mode
[ "$rc" = 1 ] || fail "safe mode passed with the watchdog never open"; has 'FAIL safe-mode: hang 1 did not reset the Pi: the watchdog never armed'
echo "ok $t"

t=last_start_past_a_resets_nul_bytes # H-3: a watchdog reset leaves NUL bytes where the hung run's last lines were;
# BusyBox grep -n counted each as a line, so the old "grep -n, then tail -n +N" began past the newest start
section=; eval "$(grep -E '^section=' tools/hw-check.sh)"
{ printf '[a] oneauto started 1.07s after boot\n[a] watchdog: /dev/watchdog armed: x\n[a] the hung run'"'"'s last li'
  head -c 141 /dev/zero; printf '[b] oneauto started 1.16s after boot\n[b] watchdog: /dev/watchdog armed: y\n[b] after\n'; } >"$tmp/oneauto.log"
o=$(sh -c "${section//\/var\/lib\/oneauto\/oneauto.log/$tmp/oneauto.log}")
if [ "$(printf '%s\n' "$o" | grep -c 'oneauto started')" != 1 ] || ! grep -q 'armed: y' <<<"$o" || grep -q 'armed: x' <<<"$o"; then fail "$o"; fi
grep -q '^\$section' <(sed -n '/^last_run=/,/^[a-z_]*=/p' tools/hw-check.sh) || fail "last_run is not the section"
echo "ok $t"

t=cpu_needs_a_phone_and_flags_a_hot_thread
reset; run pi.lan cpu
[ "$rc" = 0 ] || fail "$rc"; has 'SKIP cpu: no phone projecting'
reset; PHONE=1 HOT=1 run pi.lan cpu
[ "$rc" = 1 ] || fail "a 40 % thread passed"; has 'FAIL cpu: above 5 % of a core: display 40.0'
reset; PHONE=1 HOT=1 CPU_MAX=50 run pi.lan cpu
[ "$rc" = 0 ] || fail "CPU_MAX ignored"
echo "ok $t"

t=boots_count
reset; BOOTS=2 run pi.lan boots
[ "$(grep -c '^reboot$' "$tmp/log")" = 2 ] || fail "BOOTS=2 rebooted $(grep -c '^reboot$' "$tmp/log") times"
echo "ok $t"
