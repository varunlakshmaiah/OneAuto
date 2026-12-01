#!/usr/bin/env bash
# Tests legacy/tools/deploy.sh with fake ssh/rsync/sudo/cargo on PATH; ssh runs the remote script locally.
# shellcheck disable=SC2016  # the fake scripts are written literally

set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
mkdir -p "$tmp/bin" "$tmp/home/.cargo" "$tmp/home/OneAuto"
: > "$tmp/home/.cargo/env"
cd "$tmp/bin"
printf '#!/bin/sh\nexit 0\n' > rsync; cp rsync dpkg; cp rsync systemctl
printf '#!/bin/sh\necho "$@" >> "$LOG"\ncase "$*" in *remount,rw*) echo rw > "$STATE" ;; *remount,ro*) echo ro > "$STATE" ;; esac\n' > sudo
printf '#!/bin/sh\necho "sync" >> "$LOG"\n' > sync
printf '#!/bin/sh\ncat "$STATE"\n' > findmnt
printf '#!/bin/sh\necho cargo >> "$LOG"\nexit "${CARGO_RC:-0}"\n' > cargo
# git too: a worktree's .git names a directory outside the container's mount (review M9).
printf '#!/bin/sh\necho 0000000\n' > git
printf '#!/bin/sh\nshift\ncd "$HOME"\nexec bash -c "$*"\n' > ssh
chmod +x ./*
run() { : > "$tmp/log"; rc=0; echo "$1" > "$tmp/state"
  LOG="$tmp/log" STATE="$tmp/state" HOME="$tmp/home" PATH="$tmp/bin:$PATH" CARGO_RC="$2" bash "$here/deploy.sh" fakehost >"$tmp/out" 2>&1 || rc=$?; }

run ro 1
[ "$rc" != 0 ] || fail "deploy should fail when cargo fails"
grep -q 'mount -o remount,rw /' "$tmp/log" || fail "no rw remount on a ro root"
[ "$(cat "$tmp/state")" = ro ] || fail "root left rw after a failed build"
[ "$(grep -n 'remount,rw' "$tmp/log" | head -1 | cut -d: -f1)" -lt "$(grep -n '^cargo' "$tmp/log" | cut -d: -f1)" ] || fail "remount rw is not before the build"
! grep -q 'install' "$tmp/log" || fail "installed after a failed build"

run ro 0
[ "$rc" = 0 ] || fail "deploy failed with a working build: $(tail -3 "$tmp/out")"
[ "$(cat "$tmp/state")" = ro ] || fail "root left rw"
[ "$(tail -1 "$tmp/log")" = "mount -o remount,ro /" ] || fail "ro remount is not last: $(tail -1 "$tmp/log")"
grep -q 'install -m 0755 target/release/oneauto' "$tmp/log" || fail "binary not installed"
grep -q 'sync' "$tmp/log" || fail "no sync before the ro remount"

run rw 0
! grep -q remount "$tmp/log" || fail "remounted although root is already rw"
echo "test-deploy: ok"
