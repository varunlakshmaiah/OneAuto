#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Prints one docs/dev/boot-times.md row for the current boot. Run on the Pi as user dev.
# Columns: | date | git rev | kernel s | userspace s | oneauto started s | power-on -> first commit s (est.) | kernel -> first commit s | notes |
set -euo pipefail

# "1min 2.5s" / "2.345s" / "850ms" -> seconds with 2 decimals.
to_secs() {
  awk '{ t = 0
         for (i = 1; i <= NF; i++) {
           v = $i
           if (v ~ /min$/) { sub(/min$/, "", v); t += v * 60 }
           else if (v ~ /ms$/) { sub(/ms$/, "", v); t += v / 1000 }
           else if (v ~ /s$/) { sub(/s$/, "", v); t += v }
         }
         printf "%.2f", t }' <<<"$1"
}

# First "oneauto started N.NNs" in the given journal text, or "?" if there is none.
# Takes text, not a pipe, so grep -m1 cannot SIGPIPE journalctl under pipefail.
parse_started() {
  local found
  found="$(grep -m1 -oE 'oneauto started [0-9.]+s' <<<"$1" | grep -oE '[0-9.]+' || true)"
  echo "${found:-?}"
}

# First "first frame on screen N.NNs" in the journal text, or "?".
parse_first_frame() {
  local found
  found="$(grep -m1 -oE 'first frame on screen [0-9.]+s' <<<"$1" | grep -oE '[0-9.]+' || true)"
  echo "${found:-?}"
}

# Firmware seconds from `vclog --msg` text: the timestamp of the "Starting OS" line (else the last stamped line); "n/a" if none.
parse_fw() {
  local l
  l="$(grep -m1 'Starting OS' <<<"$1" || true)"
  [ -n "$l" ] || l="$(grep -E '^[[:space:]]*\[?[0-9]+\.[0-9]+' <<<"$1" | tail -n1 || true)"
  sed -nE 's/^[[:space:]]*\[?[[:space:]]*([0-9]+\.[0-9]+).*/\1/p' <<<"$l" | awk 'NF { printf "%.2f", $1 + 0 } END { if (NR == 0) printf "n/a" }'
}

# a + b to 2 decimals, or "n/a" if either is not a number.
add_secs() {
  case "$1$2" in *[!0-9.]*|"") echo "n/a" ;; *) awk -v a="$1" -v b="$2" 'BEGIN { printf "%.2f", a + b }' ;; esac
}

if [ "${1:-}" = "--self-test" ]; then
  [ "$(to_secs '2.345s')" = 2.35 ] || [ "$(to_secs '2.345s')" = 2.34 ] || { echo "FAIL 2.345s"; exit 1; }
  [ "$(to_secs '1min 2.5s')" = 62.50 ] || { echo "FAIL 1min 2.5s"; exit 1; }
  [ "$(to_secs '850ms')" = 0.85 ] || { echo "FAIL 850ms"; exit 1; }
  [ "$(parse_started "$(printf 'x\noneauto started 7.25s after boot\noneauto started 9.00s after boot\n')")" = 7.25 ] || { echo "FAIL started"; exit 1; }
  [ "$(parse_started "")" = "?" ] || { echo "FAIL started missing"; exit 1; }
  [ "$(parse_first_frame "$(printf 'first frame on screen 2.60s after boot\n')")" = 2.60 ] || { echo "FAIL first frame"; exit 1; }
  [ "$(parse_first_frame "x")" = "?" ] || { echo "FAIL first frame missing"; exit 1; }
  [ "$(parse_fw "$(printf '001.5: a\n003.452: Starting OS at 0x0\n')")" = 3.45 ] || { echo "FAIL fw"; exit 1; }
  [ "$(parse_fw "")" = "n/a" ] || { echo "FAIL fw missing"; exit 1; }
  [ "$(add_secs 3.45 2.6)" = 6.05 ] || { echo "FAIL add"; exit 1; }
  [ "$(add_secs n/a 2.6)" = "n/a" ] || { echo "FAIL add n/a"; exit 1; }
  echo "self-test passed"; exit 0
fi

line="$(systemd-analyze | head -n1)"   # Startup finished in 2.3s (kernel) + 6.7s (userspace) = 9.0s
kernel="$(to_secs "$(sed -nE 's/.*in (.*) \(kernel\).*/\1/p' <<<"$line")")"
user="$(to_secs "$(sed -nE 's/.*\+ (.*) \(userspace\).*/\1/p' <<<"$line")")"
journal="$(journalctl -b -u oneauto -o cat --no-pager || true)"
started="$(parse_started "$journal")"
rev="$(cat "$HOME/OneAuto/REVISION" 2>/dev/null || echo '?')"
frame="$(parse_first_frame "$journal")"
# Power-on needs the firmware time; without vclog it is n/a and the camera (spec G1) is the source of truth.
sudo_n=""; [ "$(id -u)" = 0 ] || sudo_n="sudo -n"
fw="$(parse_fw "$($sudo_n vclog --msg 2>/dev/null || true)")"
power="$(add_secs "$fw" "$frame")"
kfirst="$(dmesg 2>/dev/null | sed -nE '1s/^\[ *([0-9.]+)\].*/\1/p')"
klast="$(dmesg 2>/dev/null | sed -nE '$s/^\[ *([0-9.]+)\].*/\1/p')"
echo "| $(date +%F) | $rev | $kernel | $user | $started | $power | $frame | camera is the G1 truth; fw ${fw}s; dmesg ${kfirst:-?}..${klast:-?}s |"
