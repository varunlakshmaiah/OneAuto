#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Soak test for a dev Pi (f-install): run from the Mac, over the dev image's SSH (key auth, as tools/dev-push.sh).
#   boots:  N reboot (or power-cycle) rounds, each recording the first-frame time OneAuto logs ("first frame on screen
#           X.XXs after boot") and how long SSH took to come back;
#   long:   a run of SECS, sampling every EVERY seconds: available memory, OneAuto's resident size, CPU per thread
#           (OneAuto's threads, by name, in jiffies since the last sample), the SoC temperature, the firmware's
#           throttling flags and the log's size; then a summary (memory low and high, the hottest, any throttling, the
#           log's growth an hour, the five busiest threads).
# Reads only: it changes nothing on the Pi but the reboots asked for. Never reads wifi.txt or any secret.
# Usage: tools/soak.sh --ip IP [--rounds N] [--power-cycle CMD] [--long SECS] [--every SECS] [--out DIR]
#   --power-cycle CMD: run CMD on the Mac between rounds (a smart plug's off-wait-on) instead of `reboot` on the Pi.
# Output: DIR/boots.csv, DIR/samples.csv, DIR/summary.txt (DIR defaults to soak-<date> in the current directory).
# Tested with stubs by tools/test-soak.sh (ONEAUTO_SOAK_SSH replaces ssh, ONEAUTO_SOAK_SLEEP replaces sleep).
set -euo pipefail

ip='' rounds=0 cycle='' long=0 every=60 out="soak-$(date +%Y%m%d-%H%M%S)"
while [ $# -gt 0 ]; do
  case $1 in
    --ip) ip=$2; shift 2 ;;
    --rounds) rounds=$2; shift 2 ;;
    --power-cycle) cycle=$2; shift 2 ;;
    --long) long=$2; shift 2 ;;
    --every) every=$2; shift 2 ;;
    --out) out=$2; shift 2 ;;
    *) echo "soak: unknown argument $1" >&2; exit 2 ;;
  esac
done
[ -n "$ip" ] || { echo "soak: --ip IP is needed" >&2; exit 2; }
for n in "$rounds" "$long" "$every"; do case $n in '' | *[!0-9]*) echo "soak: $n is not a number" >&2; exit 2 ;; esac; done
[ "$every" -gt 0 ] || { echo "soak: --every must be above 0" >&2; exit 2; }
mkdir -p "$out"

key=${ONEAUTO_SSH_KEY:-$HOME/.ssh/oneauto_dev}
ssh_cmd=${ONEAUTO_SOAK_SSH:-ssh}
nap=${ONEAUTO_SOAK_SLEEP:-sleep}
pi() { "$ssh_cmd" -i "$key" -o IdentitiesOnly=yes -o BatchMode=yes -o ConnectTimeout=10 -o "UserKnownHostsFile=$HOME/.ssh/oneauto_known_hosts" "root@$ip" "$@"; }
log=/var/lib/oneauto/oneauto.log

# One sample, on the Pi, as key=value words on one line (BusyBox sh and its tools only).
# shellcheck disable=SC2016  # expanded on the Pi
sample='p=$(pidof oneauto | cut -d" " -f1)
m=$(sed -n "s/^MemAvailable: *\([0-9]*\).*/\1/p" /proc/meminfo)
r=$( [ -n "$p" ] && sed -n "s/^VmRSS: *\([0-9]*\).*/\1/p" /proc/$p/status)
t=$(cat /sys/class/thermal/thermal_zone0/temp 2>/dev/null)
th=$(for d in /sys/class/hwmon/hwmon*; do [ "$(cat $d/name 2>/dev/null)" = rpi_volt ] && cat $d/throttled 2>/dev/null; done)
l=$(wc -c <'"$log"' 2>/dev/null)
th2=""; [ -n "$p" ] && for s in /proc/$p/task/*/stat; do th2="$th2$(sed "s/^[0-9]* (\(.*\)) . \([^ ]* \)\{10\}\([0-9]*\) \([0-9]*\).*/\1:\3:\4/;s/ /_/g" $s),"; done
echo "mem_kb=${m:-0} rss_kb=${r:-0} temp_mc=${t:-0} throttled=${th:-none} log_bytes=${l:-0} threads=$th2"'

# --- Reboot rounds: the first-frame time each boot, and SSH's return.
if [ "$rounds" -gt 0 ]; then
  echo "round,ssh_back_s,first_frame_s" >"$out/boots.csv"
  for i in $(seq 1 "$rounds"); do
    if [ -n "$cycle" ]; then sh -c "$cycle"; else pi 'reboot' </dev/null || true; fi
    "$nap" 5
    back=''
    for w in $(seq 1 60); do
      if pi true </dev/null 2>/dev/null; then back=$((5 + w * 2)); break; fi
      "$nap" 2
    done
    [ -n "$back" ] || { echo "$i,never," >>"$out/boots.csv"; echo "soak: round $i: no SSH within 125 s" >&2; continue; }
    ff=$(pi "grep -o 'first frame on screen [0-9.]*s after boot' $log | tail -1" </dev/null | sed -n 's/.* \([0-9.]*\)s after boot/\1/p')
    echo "$i,$back,${ff:-unknown}" >>"$out/boots.csv"
    echo "soak: round $i: SSH back in ${back}s, first frame ${ff:-unknown}s"
  done
fi

# --- The long run.
if [ "$long" -gt 0 ]; then
  echo "t_s,mem_kb,rss_kb,temp_c,throttled,log_bytes,busiest" >"$out/samples.csv"
  prev='' n=$((long / every))
  [ "$n" -gt 0 ] || n=1
  for i in $(seq 0 "$n"); do
    line=$(pi "$sample" </dev/null 2>/dev/null) || line=''
    t_s=$((i * every))
    get() { printf '%s\n' "$line" | tr ' ' '\n' | sed -n "s/^$1=//p"; }
    threads=$(get threads)
    # CPU per thread: this sample's jiffies less the last one's, by name; the three busiest on the line.
    busiest=$(awk -v now="$threads" -v before="$prev" 'BEGIN {
      n = split(before, b, ","); for (i = 1; i <= n; i++) if (split(b[i], f, ":") == 3) was[f[1]] += f[2] + f[3]
      n = split(now, a, ","); for (i = 1; i <= n; i++) if (split(a[i], f, ":") == 3) cur[f[1]] += f[2] + f[3]
      for (k in cur) if (k in was) print cur[k] - was[k], k }' | sort -rn | head -3 | awk '{ printf "%s%s=%s", (NR > 1 ? " " : ""), $2, $1 }')
    prev=$threads
    temp=$(get temp_mc); temp=${temp:-0}
    echo "$t_s,$(get mem_kb),$(get rss_kb),$(awk -v m="$temp" 'BEGIN { printf "%.1f", m / 1000 }'),$(get throttled),$(get log_bytes),$busiest" >>"$out/samples.csv"
    [ "$i" = "$n" ] || "$nap" "$every"
  done
  awk -F, -v every="$every" 'NR == 1 { next }
    { n++; if (min == "" || $2 < min) min = $2; if ($2 > max) max = $2; if ($4 > hot) hot = $4
      if ($5 != "none" && $5 != "0x0" && $5 != "") thr = thr " " $5; if (first == "") first = $6; last = $6; t = $1
      split($7, b, " "); for (i in b) { split(b[i], kv, "="); cpu[kv[1]] += kv[2] } }
    END {
      printf "samples: %d over %d s\n", n, t
      printf "memory available: lowest %d kB, highest %d kB\n", min, max
      printf "hottest: %.1f C\n", hot
      printf "throttling: %s\n", (thr == "" ? "none" : thr)
      printf "log growth: %d bytes (%.0f bytes an hour)\n", last - first, (t > 0 ? (last - first) * 3600 / t : 0)
      printf "busiest threads (jiffies, summed over the samples):"
      for (k in cpu) if (k != "") printf " %s=%d", k, cpu[k]
      printf "\n" }' "$out/samples.csv" >"$out/summary.txt"
  if [ -f "$out/boots.csv" ]; then
    awk -F, 'NR > 1 && $3 ~ /^[0-9.]+$/ { n++; s += $3; if (max == "" || $3 > max) max = $3 }
      END { if (n) printf "first frame: %d boots, mean %.2f s, slowest %.2f s\n", n, s / n, max }' "$out/boots.csv" >>"$out/summary.txt"
  fi
  cat "$out/summary.txt"
fi
echo "soak: results in $out"
