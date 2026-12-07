#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests tools/ssd-boot-prepare.sh: it only prints, names the right EEPROM value, and applies nothing (no fake
# rpi-eeprom-config on PATH is ever called with --apply).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
mkdir "$tmp/bin"
for c in rpi-eeprom-config rpi-eeprom-update reboot sudo dd flock; do printf '#!/bin/sh\necho "%s $*" >>%s/called\n' "$c" "$tmp" >"$tmp/bin/$c"; chmod +x "$tmp/bin/$c"; done
out=$(PATH="$tmp/bin:$PATH" bash "$here/ssd-boot-prepare.sh") || fail "exited non-zero"
[ ! -e "$tmp/called" ] || fail "it ran something: $(cat "$tmp/called")"
grep -q 'BOOT_ORDER=0xf14' <<<"$out" || fail "no BOOT_ORDER=0xf14"
grep -q 'BOOT_ORDER=0xf1 back' <<<"$out" || fail "no undo to 0xf1"
grep -q 'does NOT do' <<<"$out" || fail "does not say it applies nothing"
grep -q 'BOOT_ORDER=0xf1$' "$here/../buildroot/board/oneauto/rpi-eeprom.conf" 2>/dev/null || grep -rq 'BOOT_ORDER=0xf1' "$here/../buildroot" || fail "the image's own SD-only BOOT_ORDER=0xf1 is not found"
echo "ok ssd-boot-prepare prints the steps and applies nothing"
