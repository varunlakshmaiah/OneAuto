#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests tools/boot-trace.sh: the report from a recorded-style dump (a fake ssh prints it), and the cmdline toggle.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
has() { grep -qF -- "$1" "$tmp/out" || { cat "$tmp/out"; fail "report lacks '$1'"; }; }

# A dump as the remote script prints it. ST_CLO 0x005573c0 is 5.600 s at uptime 3.10: 2.50 s before the kernel.
cat >"$tmp/dump" <<'EOF'
== cmdline
root=PARTUUID=0ea0be4b-06 rootfstype=squashfs ro rootwait quiet loglevel=0 initcall_debug nokaslr
== dmesg
[    0.000000] Booting Linux on physical CPU 0x0000000000 [0x410fd083]
[    0.250000] initcall 0xffffffc080a1b2c4 returned 0 after 180000 usecs
[    0.300000] probe of fd500000.pcie returned 0 after 210000 usecs
[    0.310000] initcall 0xffffffc080000010 returned 0 after 12 usecs
[    0.900000] mmc0: new ultra high speed DDR50 SDXC card at address aaaa
[    0.930000] Run /sbin/init as init process
[    1.200000] EXT4-fs (mmcblk0p5): recovery complete
[    1.210000] EXT4-fs (mmcblk0p5): mounted filesystem 9ecb r/w with ordered data mode. Quota mode: none.
[    3.120000] boot-trace: st_clo 0x005573C0 uptime 3.10 9.20
== stat
1 (init) S 0 1 1 0 -1 4194560 1 2 0 0 0 0 0 0 20 0 1 0 1 1 1
150 (mdev) S 1 150 150 0 -1 4194560 1 2 0 0 0 0 0 0 20 0 1 0 140 1 1
151 (oneauto-run) S 1 151 151 0 -1 4194560 1 2 0 0 0 0 0 0 20 0 1 0 160 1 1
160 (oneauto) S 151 151 151 0 -1 4194560 1 2 0 0 0 0 0 0 20 0 1 0 165 1 1
170 (oneauto) S 151 151 151 0 -1 4194560 1 2 0 0 0 0 0 0 20 0 1 0 900 1 1
== log
[1970-01-01T00:00:02Z INFO  oneauto] oneauto started 1.20s after boot
[1970-01-01T00:00:02Z INFO  oneauto::display::run] first frame on screen 1.50s after boot
[1970-01-01T00:00:02Z INFO  oneauto] oneauto started 2.80s after boot
[1970-01-01T00:00:03Z INFO  oneauto::display::run] first frame on screen 3.03s after boot
[1970-01-01T00:00:09Z INFO  oneauto::display::run] first frame on screen 9.00s after boot
== vclog
== end
EOF
mkdir -p "$tmp/bin" "$tmp/repo/tools"
cp "$here/boot-trace.sh" "$tmp/repo/tools/"
printf '#!/bin/sh\necho "$@" >"%s/ssh.args"\ncat "%s/dump"\n' "$tmp" "$tmp" >"$tmp/bin/ssh"
chmod +x "$tmp/bin/ssh"
printf 'ffffffc080a1b2c4 T brcm_pcie_driver_init\nffffffc080000010 t tiny_init\n' >"$tmp/System.map"

PATH="$tmp/bin:$PATH" ONEAUTO_SSH_KEY=/k bash "$tmp/repo/tools/boot-trace.sh" pi.lan "$tmp/System.map" >"$tmp/out" 2>&1 ||
  { cat "$tmp/out"; fail "boot-trace exited non-zero"; }
grep -qF -- '-i /k -o BatchMode=yes dev@pi.lan' "$tmp/ssh.args" || fail "ssh args: $(cat "$tmp/ssh.args")"
has 'pre-kernel (ST_CLO)            2.50 s'
has 'kernel -> /sbin/init           0.93 s'
has 'data mounted (mount -a)        1.21 s  (journal replayed)'
has 'mdev scan done                 1.40 s'
has 'oneauto-run started            1.60 s'
has 'oneauto exec                   1.65 s'   # the earliest oneauto, not the respawn
has 'oneauto started (log)          2.80 s'   # the last start in the log
has 'first frame (log)              3.03 s'   # the first frame after it
has 'power-on -> first frame        5.53 s'
has '   210000 us  probe of fd500000.pcie (returned 0)'
has '   180000 us  initcall brcm_pcie_driver_init'
has 'cmdline: root=PARTUUID=0ea0be4b-06'
# Slowest first, and the 50 ms gap before the mmc line is a stall.
[ "$(grep -A1 'slowest initcalls' "$tmp/out" | tail -1)" = '   210000 us  probe of fd500000.pcie (returned 0)' ] || fail "probes not slowest first"
grep -qE '^ +0\.590 s +before: \[ +0\.900000\] mmc0' "$tmp/out" || fail "no gap before mmc0"
ls "$tmp/repo/captures"/boot-trace-*.txt >/dev/null || fail "no raw dump kept"

# Without a map the initcall shows its address; without the marker the pre-kernel figure is n/a.
grep -v 'boot-trace: st_clo' "$tmp/dump" >"$tmp/dump2" && mv "$tmp/dump2" "$tmp/dump"
PATH="$tmp/bin:$PATH" bash "$tmp/repo/tools/boot-trace.sh" pi.lan >"$tmp/out" 2>&1 || { cat "$tmp/out"; fail "no-map run failed"; }
has 'initcall 0xffffffc080a1b2c4'
has 'pre-kernel (ST_CLO)          n/a'
has 'power-on -> first frame      n/a'

# An incomplete dump (ssh cut off) is an error, not a report.
printf '#!/bin/sh\necho "== cmdline"\n' >"$tmp/bin/ssh"
! PATH="$tmp/bin:$PATH" bash "$tmp/repo/tools/boot-trace.sh" pi.lan >"$tmp/out" 2>&1 || fail "accepted an incomplete dump"

# The toggle: on adds the options once, off restores the original line.
mkdir "$tmp/p1"; orig='root=PARTUUID=0ea0be4b-06 rootfstype=squashfs ro rootwait quiet loglevel=0 console=ttyAMA0,115200'
echo "$orig" >"$tmp/p1/cmdline.txt"
bash "$here/boot-trace.sh" on "$tmp/p1" >/dev/null && bash "$here/boot-trace.sh" on "$tmp/p1" >/dev/null
[ "$(cat "$tmp/p1/cmdline.txt")" = "$orig initcall_debug printk.time=1 log_buf_len=4M nokaslr" ] || fail "on: $(cat "$tmp/p1/cmdline.txt")"
[ "$(wc -l <"$tmp/p1/cmdline.txt" | tr -d ' ')" = 1 ] || fail "cmdline.txt is not one line"
bash "$here/boot-trace.sh" off "$tmp/p1" >/dev/null
[ "$(cat "$tmp/p1/cmdline.txt")" = "$orig" ] || fail "off: $(cat "$tmp/p1/cmdline.txt")"
! bash "$here/boot-trace.sh" on "$tmp/nope" 2>/dev/null || fail "on accepted a directory without cmdline.txt"

# The dev inittab writes the marker the report reads; the car inittab does not.
board="$here/../buildroot/board/oneauto"
grep -qF "devmem 0xfe003004 32) uptime \$(cat /proc/uptime)\" >/dev/kmsg'" "$board/inittab.dev" || fail "inittab.dev has no ST_CLO marker"
grep -q '^::once:.*boot-trace' "$board/inittab.dev" || fail "the marker must not be a sysinit step (it would delay OneAuto)"
! grep -q 'boot-trace' "$board/rootfs-overlay/etc/inittab" || fail "the car inittab has the marker"
echo "test-boot-trace: ok"
