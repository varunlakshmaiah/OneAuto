#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests tools/soak.sh with stubs (f-install): a stand-in ssh that answers like the dev Pi (reboot, true, the first-frame
# grep, one sample with two OneAuto threads whose CPU grows each sample) and a sleep that only logs. Checks the boots
# CSV, the samples CSV (memory, temperature in °C, the throttling flags, per-thread CPU deltas) and the summary.
# shellcheck disable=SC2015  # A && B || fail
set -euo pipefail
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
fail() { echo "FAIL: $*" >&2; for f in "$tmp"/out/*; do sed "s|^|  $(basename "$f"): |" "$f" >&2; done; exit 1; }
cat >"$tmp/ssh" <<STUB
#!/bin/sh
# The last argument is the remote command.
for a; do cmd=\$a; done
n=\$(cat $tmp/n 2>/dev/null || echo 0); echo \$((n + 1)) >$tmp/n
case \$cmd in
  reboot) echo reboot >>$tmp/log ;;
  true) [ "\$(grep -c reboot $tmp/log)" -le "\$(grep -c up $tmp/log)" ] || { echo up >>$tmp/log; exit 255; }; exit 0 ;;
  *first\ frame*) echo "first frame on screen 3.4\$(grep -c reboot $tmp/log)s after boot" ;;
  *MemAvailable*)
    k=\$(cat $tmp/k 2>/dev/null || echo 0); echo \$((k + 1)) >$tmp/k
    echo "mem_kb=\$((900000 - k * 1000)) rss_kb=120000 temp_mc=\$((51000 + k * 500)) throttled=\$([ \$k = 2 ] && echo 0x50000 || echo 0x0) log_bytes=\$((1000 + k * 360)) threads=oneauto:\$((k * 10)):\$k,display:\$((k * 40)):\$((k * 2)),"
    ;;
esac
STUB
printf '#!/bin/sh\necho "sleep $*" >>%s/sleeps\n' "$tmp" >"$tmp/sleep"
chmod +x "$tmp/ssh" "$tmp/sleep"
export ONEAUTO_SOAK_SSH=$tmp/ssh ONEAUTO_SOAK_SLEEP=$tmp/sleep ONEAUTO_SSH_KEY=/dev/null

bash tools/soak.sh --ip 192.0.2.7 --rounds 2 --long 120 --every 60 --out "$tmp/out" >"$tmp/stdout"
[ "$(sed -n 1p "$tmp/out/boots.csv")" = "round,ssh_back_s,first_frame_s" ] || fail "boots header"
[ "$(sed -n 2p "$tmp/out/boots.csv" | cut -d, -f3)" = 3.41 ] && [ "$(sed -n 3p "$tmp/out/boots.csv" | cut -d, -f3)" = 3.42 ] || fail "first-frame times"
[ "$(grep -c reboot "$tmp/log")" = 2 ] || fail "two reboots"
[ "$(wc -l <"$tmp/out/samples.csv" | tr -d " ")" = 4 ] || fail "three samples (0, 60, 120 s) and the header"
[ "$(sed -n 2p "$tmp/out/samples.csv" | cut -d, -f1-5)" = "0,900000,120000,51.0,0x0" ] || fail "the first sample: $(sed -n 2p "$tmp/out/samples.csv")"
[ "$(sed -n 3p "$tmp/out/samples.csv" | cut -d, -f7)" = "display=42 oneauto=11" ] || fail "per-thread CPU deltas: $(sed -n 3p "$tmp/out/samples.csv")"
grep -q "^throttling:  0x50000" "$tmp/out/summary.txt" || fail "the throttling flags in the summary"
grep -q "^memory available: lowest 898000 kB, highest 900000 kB" "$tmp/out/summary.txt" || fail "memory range"
grep -q "^hottest: 52.0 C" "$tmp/out/summary.txt" || fail "the hottest"
grep -q "^log growth: 720 bytes (21600 bytes an hour)" "$tmp/out/summary.txt" || fail "log growth"
grep -q "^first frame: 2 boots, mean 3.42 s, slowest 3.42 s" "$tmp/out/summary.txt" || fail "the boots' summary"
[ "$(grep -c '^sleep 60' "$tmp/sleeps")" = 2 ] || fail "slept between samples only"
# Bad arguments are refused before anything runs.
for bad in "--rounds x" "--every 0" "--nope"; do
  # shellcheck disable=SC2086  # each is two words
  if bash tools/soak.sh --ip 192.0.2.7 $bad --out "$tmp/bad" 2>/dev/null; then fail "'$bad' accepted"; fi
done
bash tools/soak.sh --rounds 1 --out "$tmp/bad" 2>/dev/null && fail "no --ip accepted"
echo "ok soak"
