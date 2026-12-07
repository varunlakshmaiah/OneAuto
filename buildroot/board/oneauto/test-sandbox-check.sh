#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests oneauto-sandbox-check (the dev image's per-helper sandbox verification, run by tools/qemu-smoke.sh) on a fake
# /proc, a fake /run and stub probe, chpst and sleep: that it reads the right fields, reports PASS, FAIL and SKIP per
# check and exits 1 on any FAIL. What the real kernel and filters say is the smoke's to find out on the booted image.
set -euo pipefail
cd "$(dirname "$0")/../../.."
script=buildroot/board/oneauto/oneauto-sandbox-check
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
t=setup
fail() { echo "FAIL $t: $*" >&2; exit 1; }
[ -x "$script" ] || fail "$script missing or not executable"
grep -q '^#!/bin/sh' "$script" || fail "not a /bin/sh script"
mkdir -p "$tmp/bin" "$tmp/run/oneauto-power"
: >"$tmp/run/oneauto-power/request"
# Stubs: the probe prints $tmp/probe.PID (or fails), chpst runs the command after "-u USER:GROUP" unless $tmp/noconnect,
# sleep removes the pid in $tmp/die, timeout runs its command (the FIFO write is a plain file here).
cat >"$tmp/bin/probe" <<EOF
#!/bin/sh
[ "\$1" = connect ] && { echo "\$2" >$tmp/last; [ ! -e $tmp/noconnect ]; exit; }
cat $tmp/probe.\$2
EOF
printf '#!/bin/sh\nshift 2; exec "$@"\n' >"$tmp/bin/chpst"
printf '#!/bin/sh\necho "$*" >>%s/timeouts\nshift; exec "$@"\n' "$tmp" >"$tmp/bin/timeout"
cat >"$tmp/bin/sleep" <<EOF
#!/bin/sh
# $tmp/die: "SOCKET-DIR PID": that helper is gone by the sleep after its connect
[ "\$1" != 1 ] || [ ! -e $tmp/die ] || ! grep -q "\$(cut -d' ' -f1 $tmp/die)/" $tmp/last || rm -rf $tmp/proc/\$(cut -d' ' -f2 $tmp/die)
EOF
chmod +x "$tmp/bin/"*
export PATH="$tmp/bin:$PATH" PROC=$tmp/proc RUN=$tmp/run PROBE=$tmp/bin/probe TRIES=2

# mk PID NAME UID GID [SECCOMP [AS [CAP [NNP]]]]: a process of the fake /proc and the probe's answer for it.
mk() {
  local d=$tmp/proc/$1
  mkdir -p "$d"
  printf '%.15s\n' "$2" >"$d/comm"
  printf 'Name:\t%s\nUid:\t%s\t%s\t%s\t%s\nGid:\t%s\t%s\t%s\t%s\nCapEff:\t%s\nNoNewPrivs:\t%s\nSeccomp:\t%s\n' "$2" \
    "$3" "$3" "$3" "$3" "$4" "$4" "$4" "$4" "${7:-0000000000000000}" "${8:-1}" "${5:-2}" >"$d/status"
  printf 'Limit                     Soft Limit           Hard Limit           Units\nMax cpu time              unlimited            unlimited            seconds\nMax address space         %s            %s            bytes\n' "${6:-536870912}" "${6:-536870912}" >"$d/limits"
}
probe() { printf 'filters=2\ninet=%s\ninet6=%s\nunix=%s\nexec=%s\nexecat=%s\nmkdir=%s\nunlink=deny\nptrace=deny\n' "$2" "$2" "$3" "$4" "$4" "$5" >"$tmp/probe.$1"; }
# all: every helper that must be up, as it should be.
all() {
  rm -rf "$tmp/proc" "$tmp/die" "$tmp/noconnect"
  mk 11 oneauto-btaudio 1013 1013; probe 11 deny allow deny deny
  mk 12 oneauto-mediad 1015 1015; probe 12 deny allow deny deny
  mk 13 oneauto-speechd 1016 1016; probe 13 deny allow deny deny
  mk 14 oneauto-navd 1017 1001; probe 14 deny deny deny deny
  mk 15 oneauto-maps 1012 1012; probe 15 deny deny deny deny
  mk 16 oneauto-obd 1002 1002 2 unlimited; probe 16 deny allow allow allow
}
run() { bash "$script" >"$tmp/out" 2>&1 && echo 0 >"$tmp/rc" || echo 1 >"$tmp/rc"; }

t=all_good
all; run
[ "$(cat "$tmp/rc")" = 0 ] || fail "failed on a good tree: $(cat "$tmp/out")"
grep -q 'SANDBOX-CHECK  .* 0 FAIL, 3 SKIP' "$tmp/out" || fail "totals: $(tail -n 1 "$tmp/out")"
grep -qE '^10 .*/probe filters ' "$tmp/timeouts" || fail "the probe's filters call has no timeout: $(cat "$tmp/timeouts")"
grep -qE '^SKIP  oneauto-radio +start ' "$tmp/out" || fail "radio without a device is not a SKIP: $(cat "$tmp/out")"
grep -qE '^PASS  oneauto-navd +mem-limit +RLIMIT_AS 512 MiB' "$tmp/out" || fail "no navd mem-limit: $(cat "$tmp/out")"
grep -qE '^PASS  oneauto-obd +filter-inet +deny' "$tmp/out" || fail "no obd filter row: $(cat "$tmp/out")"
! grep -q 'obd .*mem-limit' "$tmp/out" || fail "obd has no address-space limit to check"
echo "ok $t: $(tail -n 1 "$tmp/out")"

# expect_fail NAME CHECK PATTERN: the run fails, with this row a FAIL.
expect_fail() {
  run
  [ "$(cat "$tmp/rc")" = 1 ] || fail "$1: passed: $(cat "$tmp/out")"
  grep -qE "^FAIL  $2 +$3" "$tmp/out" || fail "$1: no FAIL row '$2 $3': $(cat "$tmp/out")"
  echo "ok $1"
}
t=wrong_uid;           all; mk 11 oneauto-btaudio 0 1013;  expect_fail $t oneauto-btaudio uid
t=wrong_gid;           all; mk 14 oneauto-navd 1017 1017;  expect_fail $t oneauto-navd gid
t=capabilities_left;   all; mk 12 oneauto-mediad 1015 1015 2 536870912 0000000000000400; expect_fail $t oneauto-mediad no-caps
t=no_new_privs_off;    all; mk 13 oneauto-speechd 1016 1016 2 536870912 0000000000000000 0; expect_fail $t oneauto-speechd no-new-privs
t=seccomp_off;         all; mk 15 oneauto-maps 1012 1012 0; expect_fail $t oneauto-maps seccomp
t=seccomp_filter_mode; all; mk 15 oneauto-maps 1012 1012 1; expect_fail $t oneauto-maps seccomp
t=memory_unlimited;    all; mk 11 oneauto-btaudio 1013 1013 2 unlimited; expect_fail $t oneauto-btaudio mem-limit
t=network_allowed;     all; probe 12 allow allow deny deny; expect_fail $t oneauto-mediad filter-inet
t=ipv6_allowed;        all; printf 'filters=1\ninet=deny\ninet6=allow\nunix=allow\nexec=deny\nexecat=deny\nmkdir=deny\n' >"$tmp/probe.12"; expect_fail $t oneauto-mediad filter-inet6
t=exec_allowed;        all; probe 13 deny allow allow deny; expect_fail $t oneauto-speechd filter-exec
t=socket_allowed;      all; probe 14 deny allow deny deny; expect_fail $t oneauto-navd filter-unix
t=probe_unreadable;    all; : >"$tmp/probe.15"; expect_fail $t oneauto-maps filter-inet
t=helper_missing;      all; rm -rf "$tmp/proc/12"; expect_fail $t oneauto-mediad start
t=cannot_connect;      all; : >"$tmp/noconnect"; expect_fail $t oneauto-btaudio connect
t=helper_dies;         all; echo 'oneauto-speech 13' >"$tmp/die"; expect_fail $t oneauto-speechd alive
t=pid_reused_by_another; all; echo oneauto-obd >"$tmp/proc/14/comm"; expect_fail $t oneauto-navd start

t=hardware_helper_up_is_checked # sensors present, with a loose filter: it is checked, not skipped
all; mk 21 oneauto-sensors 1004 1004; probe 21 allow allow deny deny
expect_fail $t oneauto-sensors filter-inet

t=rows_match_the_image # each row's uid and gid are in users.table, its byte starts that helper in oneauto-power
n=0
while read -r name byte uid gid _; do
  [ -n "$name" ] || continue
  fn=${name#oneauto-}; [ "$fn" != speechd ] || fn=speech
  grep -qE "^[a-z]+ $uid [a-z]+ $gid " buildroot/board/oneauto/users.table || fail "$name: no $uid:$gid in users.table"
  grep -qE "^    $byte\) $fn( |;)" buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-power || fail "$name: oneauto-power's '$byte' does not start $fn"
  n=$((n + 1))
done < <(sed -n "/^rows='/,/^'/p" "$script" | grep '^oneauto-')
[ "$n" -ge 9 ] || fail "only $n rows"
echo "ok $t: $n rows"
