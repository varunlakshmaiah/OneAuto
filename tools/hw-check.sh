#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# The fix round's hardware checks (fx-sys), run against a dev Pi over SSH as root, with no one at the Pi. Each step
# prints PASS, FAIL or SKIP and a line of what it saw; the raw outputs go to dist/hw-check/<ip>-<time>/.
#   boots      five reboots (BOOTS=N), each one's "Run /sbin/init", "oneauto started" and first-frame times
#   clock      the clock after a reboot comes from the data partition's saved time (or an RTC), before any network
#              time: oneauto-power's line comes before ntpd starts, so the network plays no part
#   shutdown   OneAuto's power helper: a reboot asked through its FIFO (as oneauto), and the next boot sees a
#              deliberate shutdown
#   cpu        with a phone projecting, no OneAuto thread above CPU_MAX % (5) of a core over 10 s
#   bluetooth  what decides a no-confirmation ("Just Works") pairing without a second device: the agent's capability
#              (OneAuto's RegisterAgent), main.conf's pairing keys, and the controller's SSP and auto-accept settings
#   hang       B-H1: the display thread frozen (a cgroup v1 freezer, that one thread) stops the watchdog's feeding;
#              the Pi resets, and the next boot counts a watchdog reset in health.toml
#   safe-mode  B-H1: a deliberate reboot (which clears the crash count), three hangs in a row, then the boot after is
#              in safe mode (wireless=off); a deliberate reboot leaves it
# Usage: tools/hw-check.sh PI_IP [STEP...]   (all of them, in that order, without steps). ONEAUTO_SSH_KEY overrides
# ~/.ssh/oneauto_dev. A car image has no SSH: these need the dev image.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
usage() { echo "usage: tools/hw-check.sh PI_IP [boots|clock|shutdown|cpu|bluetooth|hang|safe-mode ...]" >&2; exit 2; }
[ $# -ge 1 ] || usage
ip=$1; shift
case $ip in '' | -* | */* | *[[:space:]@]*) usage ;; esac
steps=("$@"); [ ${#steps[@]} -gt 0 ] || steps=(boots clock shutdown cpu bluetooth hang safe-mode)
for s in "${steps[@]}"; do case $s in boots | clock | shutdown | cpu | bluetooth | hang | safe-mode) ;; *) usage ;; esac; done
key=${ONEAUTO_SSH_KEY:-$HOME/.ssh/oneauto_dev}
opts=(-i "$key" -o IdentitiesOnly=yes -o BatchMode=yes -o ConnectTimeout=10 -o StrictHostKeyChecking=accept-new
  -o "UserKnownHostsFile=$HOME/.ssh/oneauto_known_hosts")
# shellcheck disable=SC2029  # the commands expand on the Pi
pi() { ssh "${opts[@]}" "root@$ip" "$@"; }
out=$root/dist/hw-check/$ip-$(date +%Y%m%d-%H%M%S)
mkdir -p "$out"
failed=0
pass() { echo "PASS $*"; }
bad() { echo "FAIL $*"; failed=1; }
skip() { echo "SKIP $*"; }

# These run on the Pi, as root, in BusyBox sh. Each begins with its name, which tools/test-hw-check.sh's stub reads.
boot_id='# hw-check:boot-id
cat /proc/sys/kernel/random/boot_id'
# The newest OneAuto start's lines in its log, from that start on (the log keeps every boot's). A watchdog reset leaves
# NUL bytes where the hung run's last unwritten lines were, and BusyBox grep -n counts each as a line, so its numbers
# don't match tail's (H-3): the NULs go first, and awk keeps the lines from the last start.
# shellcheck disable=SC2016
section='tr -d "\000" </var/lib/oneauto/oneauto.log | awk "/oneauto started/ { n = 0 } { l[n++] = \$0 } END { for (i = 0; i < n; i++) print l[i] }"'
last_run="# hw-check:last-run
$section"
times="# hw-check:times
dmesg | grep -m 1 'Run /sbin/init' | sed 's/^\[ *\([0-9.]*\)\].*/init \1/'
$section | sed -n 's/.*oneauto started \([0-9.]*\)s after boot.*/started \1/p; s/.*first frame on screen \([0-9.]*\)s after boot.*/frame \1/p' | head -n 2"
# Whether this boot's OneAuto holds /dev/watchdog open: its feeder opens it once the first frame is up, and the
# watchdog runs exactly while it is open. Not from the log (H-3).
# shellcheck disable=SC2016
armed_now='# hw-check:armed
for p in $(pidof oneauto); do ls -l /proc/"$p"/fd 2>/dev/null; done | grep -q " -> /dev/watchdog$" && echo armed'
# The display thread into a frozen cgroup v1 freezer of its own: one thread, so the watchdog's feeder (another
# thread) sees the display loop stop, as in a real hang.
# shellcheck disable=SC2016
freeze='# hw-check:freeze
set -e
pid=$(pidof oneauto); tid=
for t in /proc/"$pid"/task/*; do [ "$(cat "$t/comm")" = display ] && tid=${t##*/}; done
[ -n "$tid" ] || { echo "no display thread"; exit 1; }
f=/run/hw-check-freezer; mkdir -p "$f"
grep -q " $f " /proc/mounts || mount -t cgroup -o freezer hwcheck "$f"
mkdir -p "$f/display"; echo "$tid" >"$f/display/tasks"; echo FROZEN >"$f/display/freezer.state"
echo "frozen $pid/$tid"'
# shellcheck disable=SC2016
health='# hw-check:health
f=/var/lib/oneauto/health.toml; [ -f "$f" ] && [ ! -L "$f" ] && timeout -s KILL 5 head -c 65536 "$f"'
# shellcheck disable=SC2016
clock='# hw-check:clock
f=/var/lib/oneauto/clock; s=; [ -f "$f" ] && [ ! -L "$f" ] && s=$(timeout -s KILL 2 head -c 16 "$f")
echo "saved ${s:-none} now $(date +%s)"; dmesg | grep -m 1 "oneauto-power: clock from"; dmesg | grep -m 1 "ntpd" || true'
# shellcheck disable=SC2016
ask_reboot='# hw-check:ask-reboot
timeout -s KILL 5 chpst -u oneauto:oneauto sh -c "printf r >/run/oneauto-power/request" && echo asked'
# Ten seconds of each thread's user and system time (clock ticks, 100 a second): its share of one core, in %.
# shellcheck disable=SC2016
cpu='# hw-check:cpu
pid=$(pidof oneauto); [ -n "$pid" ] || exit 1
snap() { for t in /proc/"$pid"/task/*; do read -r s <"$t/stat" 2>/dev/null && echo "${t##*/} $(cat "$t/comm" | tr " " _) $s"; done; }
snap >/tmp/hw-cpu.a; sleep 10; snap >/tmp/hw-cpu.b
awk "NR == FNR { a[\$1] = \$16 + \$17; next } (\$1 in a) { printf \"%s %.1f\\n\", \$2, (\$16 + \$17 - a[\$1]) / 10 }" /tmp/hw-cpu.a /tmp/hw-cpu.b | sort -k2 -rn'
# shellcheck disable=SC2016
bluetooth='# hw-check:bluetooth
grep -E "^[[:space:]]*(JustWorksRepairing|SecureConnections|Pairable|PairableTimeout|Privacy|MinEncKeySize)" /etc/bluetooth/main.conf
grep -h "agent" /var/lib/oneauto/oneauto.log | tail -n 3
d=/sys/kernel/debug/bluetooth/hci0; [ -d "$d" ] || mount -t debugfs debugfs /sys/kernel/debug 2>/dev/null
for k in ssp_debug_mode sc_only_mode auto_accept_delay min_encrypt_key_size; do [ -r "$d/$k" ] && echo "$k $(cat "$d/$k")"; done
command -v btmgmt >/dev/null && timeout 5 btmgmt info 2>&1 | head -n 12; true'

# wait_boot OLD [SECONDS]: until the Pi answers from a boot other than OLD; prints the new boot_id.
wait_boot() {
  local i id
  for i in $(seq $((${2:-300} / 5))); do
    sleep 5
    id=$(pi "$boot_id" </dev/null 2>/dev/null) || id=
    if [ -n "$id" ] && [ "$id" != "$1" ]; then echo "$id"; return 0; fi
  done
  return 1
}
# reboot_and_wait: a deliberate reboot; prints the new boot_id.
reboot_and_wait() { local old; old=$(pi "$boot_id" </dev/null); pi reboot </dev/null >/dev/null 2>&1 || true; wait_boot "$old"; }
# armed: until this boot's OneAuto has its watchdog armed (its health layer runs after the first frame).
armed() {
  local i
  for i in $(seq 24); do
    [ "$(pi "$armed_now" </dev/null 2>/dev/null || true)" = armed ] && return 0
    sleep 5
  done
  return 1
}
# hang_once NAME: freezes the display thread, waits for the watchdog's reset; 0 once a new boot answers. With the
# watchdog never armed, what the log says of the last start goes with the failure.
hang_once() {
  local old
  old=$(pi "$boot_id" </dev/null) || return 1
  armed || {
    { echo "the watchdog never armed"; pi "$last_run" </dev/null 2>&1 | grep -E 'oneauto started|watchdog' | tail -n 5 || true; } >"$out/$1.freeze"
    return 1
  }
  pi "$freeze" </dev/null >"$out/$1.freeze" 2>&1 || return 1
  wait_boot "$old" 180 >/dev/null
}

pi 'test -e /etc/oneauto-dev' </dev/null || { echo "hw-check: no dev image answers at root@$ip (the car image has no SSH)" >&2; exit 1; }
[ "$(pi '[ -e /run/oneauto-dev/no-watchdog ] && echo off' </dev/null)" != off ] ||
  { echo "hw-check: /run/oneauto-dev/no-watchdog is there: the watchdog steps need it gone (rm it, killall oneauto)" >&2; exit 1; }

for step in "${steps[@]}"; do
  case $step in
    boots)
      n=${BOOTS:-5} ok=1 rows=
      for i in $(seq "$n"); do
        reboot_and_wait >/dev/null || { bad "boots: boot $i of $n never came back"; ok=; break; }
        sleep 5
        row=$(pi "$times" </dev/null 2>/dev/null | tee "$out/boot-$i.times" | tr '\n' ' ')
        rows="$rows$i: $row; "
        case $row in *init*started*frame*) ;; *) ok= ;; esac
      done
      if [ -n "$ok" ]; then pass "boots: $rows"; else bad "boots: a boot without its times: $rows"; fi
      ;;
    clock)
      pi "$clock" </dev/null >"$out/clock.before" 2>&1 || true
      saved=$(sed -n 's/^saved \([0-9]*\) now .*/\1/p' "$out/clock.before")
      reboot_and_wait >/dev/null || { bad "clock: the Pi never came back"; continue; }
      pi "$clock" </dev/null >"$out/clock.after" 2>&1 || true
      line=$(grep 'oneauto-power: clock from' "$out/clock.after" || true)
      if [ -z "$saved" ]; then skip "clock: no saved time before the reboot (OneAuto saves it once it runs a while)"
      elif [[ $line == *"clock from saved"* || $line == *"clock from rtc"* ]]; then pass "clock: $line (saved $saved)"
      else bad "clock: not from the saved time: ${line:-no oneauto-power clock line}"; fi
      ;;
    shutdown)
      old=$(pi "$boot_id" </dev/null)
      pi "$ask_reboot" </dev/null >"$out/shutdown.ask" 2>&1 || true
      if ! grep -qx asked "$out/shutdown.ask"; then bad "shutdown: the request FIFO took no byte: $(cat "$out/shutdown.ask")"; continue; fi
      wait_boot "$old" >/dev/null || { bad "shutdown: no new boot after OneAuto asked for a reboot"; continue; }
      sleep 10
      pi "$last_run" </dev/null >"$out/shutdown.run" 2>&1 || true
      if grep -q 'after a deliberate shutdown' "$out/shutdown.run"; then pass "shutdown: rebooted on OneAuto's request; the next boot saw a deliberate shutdown"
      else bad "shutdown: the next boot did not see a deliberate shutdown: $(grep 'health: boot' "$out/shutdown.run" || true)"; fi
      ;;
    cpu)
      pi "$last_run" </dev/null >"$out/cpu.run" 2>&1 || true
      phone=; grep -q 'session: video in' "$out/cpu.run" && phone=1
      pi "$cpu" </dev/null >"$out/cpu.threads" 2>&1 || { bad "cpu: no OneAuto to measure"; continue; }
      top=$(head -n 1 "$out/cpu.threads")
      over=$(awk -v m="${CPU_MAX:-5}" '$2 > m' "$out/cpu.threads" | tr '\n' ' ')
      if [ -z "$phone" ]; then skip "cpu: no phone projecting in this run (connect one); the busiest thread: $top"
      elif [ -z "$over" ]; then pass "cpu: no thread above ${CPU_MAX:-5} % of a core; the busiest: $top"
      else bad "cpu: above ${CPU_MAX:-5} % of a core: $over"; fi
      ;;
    bluetooth)
      pi "$bluetooth" </dev/null >"$out/bluetooth.txt" 2>&1 || true
      # OneAuto's agent is DisplayYesNo (aa-wireless/src/bluez.rs RegisterAgent): a pairing needs the maintainer's yes
      # unless the kernel takes Just Works itself (no MITM asked by either side), which only a second device shows.
      pass "bluetooth: agent DisplayYesNo (RegisterAgent); $(grep -E '^[[:space:]]*(JustWorksRepairing|SecureConnections)|^(sc_only_mode|ssp_debug_mode|auto_accept_delay) ' "$out/bluetooth.txt" | tr -s ' \n' ' ')(a Just Works pairing from a NoInputNoOutput peer needs a second device: security audit, assumption 6)"
      ;;
    hang)
      if ! hang_once hang; then bad "hang: no watchdog reset after freezing the display thread: $(cat "$out/hang.freeze" 2>/dev/null)"; continue; fi
      sleep 10
      pi "$health" </dev/null >"$out/hang.health" 2>&1 || true
      if grep -q 'a watchdog reset before this boot (a loop hung' "$out/hang.health"; then pass "hang: reset by the watchdog, and counted: $(grep -m 1 '^crashes' "$out/hang.health")"
      else bad "hang: reset, but not counted as a watchdog reset: $(grep -E '^(crashes|stalled|short_stops)' "$out/hang.health" | tr '\n' ' ')"; fi
      ;;
    safe-mode)
      reboot_and_wait >/dev/null || { bad "safe-mode: the first reboot never came back"; continue; }
      ok=1
      for i in 1 2 3; do hang_once "safe-$i" || { ok=; break; }; done
      [ -n "$ok" ] || { bad "safe-mode: hang $i did not reset the Pi: $(cat "$out/safe-$i.freeze" 2>/dev/null)"; continue; }
      sleep 15
      pi "$last_run; echo; cat /run/oneauto/ui-up" </dev/null >"$out/safe.run" 2>&1 || true
      if grep -q 'health: safe mode' "$out/safe.run" && grep -q 'wireless=off' "$out/safe.run"; then
        reboot_and_wait >/dev/null || { bad "safe-mode: in safe mode, but the reboot to leave it never came back"; continue; }
        sleep 15
        pi "$last_run" </dev/null >"$out/safe.left" 2>&1 || true
        if grep -q 'health: safe mode' "$out/safe.left"; then bad "safe-mode: still in safe mode after a deliberate reboot"
        else pass "safe-mode: three watchdog resets in a row, then safe mode (wireless off); a deliberate reboot left it (so does running a minute, then a power cycle)"; fi
      else bad "safe-mode: no safe mode after three resets: $(grep -E 'health:' "$out/safe.run" | tail -n 2 | tr '\n' ' ')"; fi
      ;;
  esac
done
echo "hw-check: the raw outputs are in $out"
exit "$failed"
