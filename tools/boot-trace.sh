#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# M4c boot trace: where the time goes from power-on to OneAuto's first frame (plan 2026-11-28-oneauto-m4c, Task 1).
# Usage:
#   tools/boot-trace.sh HOST [SYSTEM_MAP]  # on the Mac, after a cold boot of the dev image: prints the report and keeps
#                                          # the raw dump in captures/. SYSTEM_MAP names the initcalls (no kallsyms).
#   tools/boot-trace.sh on|off P1_DIR      # the card's p1 mounted on the Mac: add or remove the trace options
# Logs in as dev with ~/.ssh/oneauto_dev (ONEAUTO_SSH_KEY overrides). Everything it reads is readable by dev: dmesg,
# /proc, /proc/cmdline and OneAuto's log on the data partition (p5). Root-only figures come from the dev inittab's kernel-log marker.
set -euo pipefail
cd "$(dirname "$0")/.."
# initcall_debug times every initcall and probe; its lines overflow the default 128 KiB log, hence log_buf_len.
# nokaslr makes the initcall addresses match System.map (the kernel has no kallsyms to name them, R70).
trace_opts="initcall_debug printk.time=1 log_buf_len=4M nokaslr"

cmdline() { # on|off DIR: edit DIR/cmdline.txt in place, keeping it one line
  local f=$2/cmdline.txt line w out=
  [ -f "$f" ] || { echo "boot-trace: no $f (mount the card's p1 and pass its directory)" >&2; exit 1; }
  [ "$(wc -l <"$f")" -le 1 ] || { echo "boot-trace: $f has more than one line" >&2; exit 1; }
  line=$(tr -d '\n' <"$f")
  for w in $line; do case " $trace_opts " in *" $w "*) ;; *) out="$out $w" ;; esac; done
  [ "$1" = on ] && out="$out $trace_opts"
  echo "${out# }" >"$f.new" && mv "$f.new" "$f"
  echo "boot-trace: $f: $(cat "$f")"
}

# Runs on the Pi as dev. Each section starts with a "== name" line.
remote='echo "== cmdline"; cat /proc/cmdline
echo "== dmesg"; dmesg
echo "== stat"; cat /proc/[0-9]*/stat 2>/dev/null
echo "== log"; cat /var/lib/oneauto/oneauto.log 2>/dev/null | grep -E "oneauto started|first frame on screen" | tail -n 20
echo "== vclog"; vclog --msg 2>/dev/null
echo "== end"'

# report [SYSTEM_MAP] < dump: the summary, the kernel milestones and stalls, the slowest initcalls and probes.
report() {
  awk -v top="${BOOT_TRACE_TOP:-15}" -v map="${1:-}" '
    function ts(l) { return (match(l, /^\[ *[0-9]+\.[0-9]+\]/)) ? substr(l, 2, RLENGTH - 2) + 0 : -1 }
    function row(name, v, note) { printf "  %-28s %s%s\n", name, (v == "" ? "n/a" : sprintf("%6.2f s", v)), note }
    BEGIN { while (map != "" && (getline l < map) > 0) { split(l, m, " "); sym[m[1]] = m[3] } }  # address type name
    /^== / { sec = $2; next }
    sec == "cmdline" { cmd = $0 }
    sec == "dmesg" {
      t = ts($0); if (t < 0) next
      if (index($0, "Run /sbin/init")) init = t
      if ($0 ~ /EXT4-fs \((mmcblk[0-9]p|sd[a-z]+)5\): mounted/) data = t
      if ($0 ~ /EXT4-fs \((mmcblk[0-9]p|sd[a-z]+)5\): recovery complete/) replay = 1
      if (match($0, /boot-trace: st_clo 0x[0-9a-fA-F]+ uptime [0-9.]+/)) {
        split(substr($0, RSTART, RLENGTH), m, " "); h = tolower(substr(m[3], 3)); st = 0
        for (i = 1; i <= length(h); i++) st = st * 16 + index("0123456789abcdef", substr(h, i, 1)) - 1
        fw = st / 1e6 - m[5]; while (fw < 0) fw += 4294.967296   # ST_CLO is 32 bits of microseconds
      }
      if ($0 ~ /mmc[0-9]: new |brcm-pcie.*link up|vc4-drm .*bound|\[drm\] Initialized|random: crng init done|deferred|Freeing unused kernel memory|Run \/sbin\/init|EXT4-fs \((mmcblk[0-9]p|sd[a-z]+)5\)|boot-trace:/)
        mile[++nm] = $0
      if (init == "" && last != "" && t - last > 0.05) gap[++ng] = sprintf("%7.3f s  before: %s", t - last, $0)
      last = t
      if (match($0, /initcall 0x[0-9a-f]+ returned -?[0-9]+ after [0-9]+ usecs/) || match($0, /initcall [^ ]+ returned -?[0-9]+ after [0-9]+ usecs/)) {
        split(substr($0, RSTART, RLENGTH), m, " "); a = m[2]; sub(/^0x/, "", a); sub(/\+0x.*/, "", a)
        slow[++ns] = sprintf("%9d us  initcall %s", m[6], (a in sym) ? sym[a] : m[2])
      }
      if (match($0, /probe of [^ ]+ returned -?[0-9]+ after [0-9]+ usecs/)) {
        split(substr($0, RSTART, RLENGTH), m, " "); slow[++ns] = sprintf("%9d us  probe of %s (returned %s)", m[7], m[3], m[5])
      }
    }
    sec == "stat" {
      # pid (comm) state ppid ...: starttime is field 22, in clock ticks (USER_HZ is 100 on arm64).
      c = substr($0, index($0, "(") + 1); c = substr(c, 1, match(c, /\) [A-Za-z] /) - 1)
      r = substr($0, match($0, /\) [A-Za-z] /) + 2); split(r, f, " "); s = f[20] / 100
      if (c in proc && proc[c] <= s) next
      proc[c] = s
    }
    sec == "log" {
      if (match($0, /oneauto started [0-9.]+s/)) { started = substr($0, RSTART + 16, RLENGTH - 17) + 0; frame = "" }
      if (match($0, /first frame on screen [0-9.]+s/) && frame == "") frame = substr($0, RSTART + 22, RLENGTH - 23) + 0
    }
    sec == "vclog" && /Starting OS/ { vc = $0 }
    END {
      print "cmdline: " cmd
      print "summary (uptime, from kernel start; pre-kernel from power-on):"
      row("pre-kernel (ST_CLO)", fw)
      if (vc != "") print "  vclog: " vc
      row("kernel -> /sbin/init", init)
      row("data mounted (mount -a)", data, replay ? "  (journal replayed)" : "")
      row("mdev scan done", ("mdev" in proc) ? proc["mdev"] : "")
      row("oneauto-run started", ("oneauto-run" in proc) ? proc["oneauto-run"] : "")
      row("oneauto exec", ("oneauto" in proc) ? proc["oneauto"] : "")
      row("oneauto started (log)", started)
      row("first frame (log)", frame)
      row("power-on -> first frame", (fw != "" && frame != "") ? fw + frame : "", "  (est.; the camera is the G1 truth)")
      print "processes started in the first 30 s (uptime s, earliest of each name):"
      n = 0; for (c in proc) if (proc[c] > 0 && proc[c] < 30) line[++n] = sprintf("  %6.2f  %s", proc[c], c)
      print_sorted(line, n, 0)
      print "kernel milestones:"; for (i = 1; i <= nm; i++) print "  " mile[i]
      print "dmesg gaps over 50 ms before /sbin/init:"; print_sorted(gap, ng, 1)
      print "slowest initcalls and probes (initcall_debug):"
      if (ns == 0) print "  none: boot with tools/boot-trace.sh on P1_DIR"
      print_sorted(slow, ns, 1, top)
    }
    function print_sorted(a, n, desc, max,   i, j, t) {  # insertion sort on the leading number
      for (i = 2; i <= n; i++) for (j = i; j > 1 && ((a[j-1] + 0 > a[j] + 0) != desc) && a[j-1] + 0 != a[j] + 0; j--) { t = a[j]; a[j] = a[j-1]; a[j-1] = t }
      for (i = 1; i <= n && (max == "" || i <= max); i++) print a[i]
    }
  '
}

case "${1:-}" in
  on|off) [ $# = 2 ] || { echo "usage: $0 on|off P1_DIR" >&2; exit 2; }; cmdline "$1" "$2" ;;
  ""|-*) echo "usage: $0 HOST [SYSTEM_MAP] | on|off P1_DIR" >&2; exit 2 ;;
  *)
    host=$1; map=${2:-}
    [ -z "$map" ] || [ -f "$map" ] || { echo "boot-trace: no $map" >&2; exit 1; }
    mkdir -p captures; raw=captures/boot-trace-$(date -u +%Y%m%dT%H%M%SZ).txt
    # shellcheck disable=SC2029  # the remote script is meant to expand there
    ssh -i "${ONEAUTO_SSH_KEY:-$HOME/.ssh/oneauto_dev}" -o BatchMode=yes "dev@$host" "$remote" >"$raw"
    grep -qx '== end' "$raw" || { echo "boot-trace: incomplete dump in $raw" >&2; exit 1; }
    report "$map" <"$raw"
    echo "raw dump: $raw"
    ;;
esac
