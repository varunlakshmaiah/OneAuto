#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests tools/g6-check.sh and the R55 columns of tools/boot-report.sh with fake binaries on PATH.
# shellcheck disable=SC2016  # the fake scripts are written literally
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
mkdir -p "$tmp/bin" "$tmp/var"
cd "$tmp/bin"
# findmnt -no OPTIONS <mountpoint>: root options from $ROOT_OPTS, p3 (/var/lib/oneauto) from $DATA_OPTS.
printf '#!/bin/sh\ncase "$*" in *"$G6_DIR"*) echo "${DATA_OPTS:-rw,noatime}" ;; *) echo "${ROOT_OPTS:-ro,noatime}" ;; esac\n' > findmnt
printf '#!/bin/sh\necho "Filesystem state:         ${P2_STATE:-clean}"\n' > tune2fs
printf '#!/bin/sh\necho mmcblk0\n' > lsblk
printf '#!/bin/sh\necho "Filesystem state:         ${P3_STATE:-clean}"\n' > dumpe2fs
printf '#!/bin/sh\nexit 0\n' > sync
printf '#!/bin/sh\necho "${KLOG:-[    0.5] booted}"\n' > journalctl
printf '#!/bin/sh\necho "[    0.000000] Booting Linux"\necho "[    2.310000] systemd[1]: Reached target"\necho "[    9.870000] last line"\n' > dmesg
printf '#!/bin/sh\n[ "$1" = is-active ] && { echo "${UNIT:-active}"; [ "${UNIT:-active}" = active ]; }\n' > systemctl
printf '#!/bin/sh\ncase "$1" in --check-settings) exit "${SETTINGS_RC:-0}" ;; esac\n' > oneauto
printf '#!/bin/sh\necho "000001.000: loading"; echo "003.452: Starting OS at 0x0"\n' > vclog
printf '#!/bin/sh\necho "Startup finished in 2.3s (kernel) + 6.7s (userspace) = 9.0s"\n' > systemd-analyze
printf '#!/bin/sh\necho "sudo $*" >> "$SUDO_LOG"\n[ "${SUDO_DENY:-0}" = 0 ] || exit 1\n[ "$1 $2" = "-n true" ] || echo REEXEC\nexit 0\n' > sudo
printf '#!/bin/sh\necho "${FAKE_UID:-0}"\n' > id
# runuser -u USER -- CMD...: records the call, runs CMD (there is no oneauto user in the container).
printf '#!/bin/sh\necho "runuser $*" >> "$RUNUSER_LOG"\nwhile [ "$1" != -- ]; do shift; done; shift\nexec "$@"\n' > runuser
# rm: the real one; with PLANT set, it then puts a link to $PLANT at each path it removed (oneauto racing the write).
printf '#!/bin/sh\n%s "$@"\n[ -n "${PLANT:-}" ] || exit 0\nfor a; do case "$a" in -*) ;; *) ln -s "$PLANT" "$a" ;; esac; done\n' "$(command -v rm)" > ./rm
chmod +x ./*
: > "$tmp/var/settings.toml"
RUNUSER_LOG="$tmp/runuser.log"; export RUNUSER_LOG
echo 11111111-1111-1111-1111-111111111111 > "$tmp/bootid"
env_run() { rc=0; PATH="$tmp/bin:$PATH" G6_DIR="$tmp/var" G6_ROOT_DEV=/dev/mmcblk0p2 G6_ONEAUTO="$tmp/bin/oneauto" G6_BOOT_ID_FILE="$tmp/bootid" "$@" >"$tmp/out" 2>&1 || rc=$?; }

# Not root: it re-executes itself under sudo -n, or says clearly why it cannot.
SUDO_LOG="$tmp/sudo.log"; export SUDO_LOG
env_run env FAKE_UID=1000 bash "$here/g6-check.sh"
grep -q REEXEC "$tmp/out" || fail "no sudo re-exec for a non-root user: $(cat "$tmp/out")"
grep -q "^sudo -n $here/g6-check.sh" "$SUDO_LOG" || fail "no sudo re-exec for a non-root user: $(cat "$tmp/out")"
env_run env FAKE_UID=1000 SUDO_DENY=1 bash "$here/g6-check.sh"
[ "$rc" = 1 ] || fail "sudo denied should exit 1"
grep -q '^FAIL root' "$tmp/out" || fail "no clear FAIL without sudo: $(cat "$tmp/out")"
: > "$SUDO_LOG"
env_run bash "$here/g6-check.sh"
[ ! -s "$SUDO_LOG" ] || fail "root re-executed under sudo"
[ "$rc" = 0 ] || fail "clean system should pass: $(cat "$tmp/out")"
[ "$(cat "$tmp/var/g6-count")" = 1 ] || fail "count not 1"
env_run bash "$here/g6-check.sh"
[ "$(cat "$tmp/var/g6-count")" = 1 ] || fail "same-boot re-run double-counted"
echo 22222222-2222-2222-2222-222222222222 > "$tmp/bootid"
env_run bash "$here/g6-check.sh"
[ "$(cat "$tmp/var/g6-count")" = 2 ] || fail "count not 2 after a new boot"
grep -q 'e2fsck -n' "$tmp/out" || fail "no manual e2fsck hint"

env_run env KLOG='EXT4-fs error (device mmcblk0p3): bad' bash "$here/g6-check.sh"
[ "$rc" != 0 ] || fail "should fail on EXT4-fs error"
grep -q 'FAIL' "$tmp/out" || fail "no FAIL line"
env_run env KLOG='blk_update_request: I/O error, dev mmcblk0' bash "$here/g6-check.sh"
[ "$rc" != 0 ] || fail "should fail on I/O error"

env_run env ROOT_OPTS=rw,noatime bash "$here/g6-check.sh"
[ "$rc" != 0 ] || fail "should fail when root is rw"
env_run env DATA_OPTS=ro bash "$here/g6-check.sh"
[ "$rc" != 0 ] || fail "should fail when p3 is ro"
for st in 'not clean' 'clean with errors'; do
  env_run env P2_STATE="$st" bash "$here/g6-check.sh"
  [ "$rc" != 0 ] || fail "g6_check_fails_when_p2_not_clean: '$st' passed"
done
env_run env G6_ONEAUTO="$tmp/bin/missing" bash "$here/g6-check.sh"
[ "$rc" != 0 ] || fail "missing oneauto passed"
grep -q 'FAIL settings check: .*missing' "$tmp/out" || fail "missing oneauto should fail: $(cat "$tmp/out")"
touch "$tmp/var/settings.toml.tmp"
env_run bash "$here/g6-check.sh"
grep -q '^WARN leftover' "$tmp/out" || fail "no WARN for a leftover .tmp"
rm "$tmp/var/settings.toml.tmp"
env_run env P3_STATE='not clean' bash "$here/g6-check.sh"
[ "$rc" != 0 ] || fail "should fail when p3 is not clean"
env_run env UNIT=failed bash "$here/g6-check.sh"
[ "$rc" != 0 ] || fail "should fail when the unit is down"
env_run env SETTINGS_RC=1 bash "$here/g6-check.sh"
[ "$rc" != 0 ] || fail "should fail on bad settings"
# M2: the check runs as oneauto, not root, and cannot hang the G6 check.
grep -qxF "runuser -u oneauto -- timeout 5 $tmp/bin/oneauto --check-settings $tmp/var/settings.toml" "$RUNUSER_LOG" ||
  fail "check-settings not run as oneauto under a timeout: $(cat "$RUNUSER_LOG")"
# M1: no settings.toml is a legitimate state (no setting changed yet), so PASS with a note.
rm "$tmp/var/settings.toml"
env_run env SETTINGS_RC=1 bash "$here/g6-check.sh"
[ "$rc" = 0 ] || fail "g6_absent_settings_passes: an absent settings.toml failed: $(cat "$tmp/out")"
{ grep -q '^PASS settings check' "$tmp/out" && grep -q '^note: no settings.toml' "$tmp/out"; } || fail "g6_absent_settings_passes: no PASS with a note: $(cat "$tmp/out")"
: > "$tmp/var/settings.toml"

# I4: g6-count and g6-bootid are oneauto's files, read by root: never evaluated, never followed.
g6_count_is_not_evaluated() {
  # shellcheck disable=SC2016  # the command substitution is the hostile payload, written literally
  printf 'BASH_VERSINFO[$(touch %s/pwned)0]\n' "$tmp" > "$tmp/var/g6-count"
  echo 33333333-3333-3333-3333-333333333333 > "$tmp/bootid"
  env_run bash "$here/g6-check.sh"
  [ ! -e "$tmp/pwned" ] || fail "g6_count_is_not_evaluated: the count's content ran as a command"
  [ "$(cat "$tmp/var/g6-count")" = 1 ] || fail "g6_count_is_not_evaluated: a bad count is not restarted at 1: $(cat "$tmp/var/g6-count")"
}
g6_refuses_symlinked_count() {
  local f
  for f in g6-count g6-bootid; do
    rm -f "$tmp/var/g6-count" "$tmp/var/g6-bootid"
    echo precious > "$tmp/victim"
    ln -s "$tmp/victim" "$tmp/var/$f"
    echo 44444444-4444-4444-4444-44444444444$((${#f} % 10)) > "$tmp/bootid"
    env_run bash "$here/g6-check.sh"
    [ "$(cat "$tmp/victim")" = precious ] || fail "g6_refuses_symlinked_count: wrote through a linked $f"
    { [ "$rc" != 0 ] && grep -q '^FAIL boot count' "$tmp/out"; } || fail "g6_refuses_symlinked_count: no FAIL for a linked $f: $(cat "$tmp/out")"
    [ -L "$tmp/var/$f" ] || fail "g6_refuses_symlinked_count: the linked $f was replaced, not refused"
  done
  rm -f "$tmp/var/g6-count" "$tmp/var/g6-bootid"
}
# R76: the write itself never follows a link, even one put in after the rm: no write, no chmod, a FAIL.
g6_write_never_follows_a_link() {
  rm -f "$tmp/var/g6-count" "$tmp/var/g6-bootid"
  echo precious > "$tmp/victim"; chmod 600 "$tmp/victim"
  echo 55555555-5555-5555-5555-555555555555 > "$tmp/bootid"
  env_run env PLANT="$tmp/victim" bash "$here/g6-check.sh"
  [ "$(cat "$tmp/victim")" = precious ] || fail "g6_write_never_follows_a_link: wrote through a link planted after the rm"
  [ "$(stat -c %a "$tmp/victim")" = 600 ] || fail "g6_write_never_follows_a_link: changed the mode of the link's target to $(stat -c %a "$tmp/victim")"
  { [ "$rc" != 0 ] && grep -q '^FAIL boot count' "$tmp/out"; } || fail "g6_write_never_follows_a_link: no FAIL when the target became a link: $(cat "$tmp/out")"
  rm -f "$tmp/var/g6-count" "$tmp/var/g6-bootid"
}
g6_count_is_not_evaluated
g6_refuses_symlinked_count
g6_write_never_follows_a_link

env_run env KLOG=$'oneauto started 2.10s after boot\nfirst frame on screen 2.60s after boot' bash "$here/boot-report.sh"
[ "$rc" = 0 ] || fail "boot-report failed: $(cat "$tmp/out")"
row="$(tail -1 "$tmp/out")"
IFS='|' read -ra c <<<"$row"
# | date | rev | kernel | user | started | power-on->commit | kernel->commit | notes |
[ "${#c[@]}" = 9 ] || fail "row has ${#c[@]} fields, want 9: $row"
[ "${c[6]// /}" = 6.05 ] || fail "power-on column wrong: $row"
[ "${c[7]// /}" = 2.60 ] || fail "kernel column wrong: $row"
echo "boot_report_prints_r55_columns: $row"
echo "test-g6-check: ok"
