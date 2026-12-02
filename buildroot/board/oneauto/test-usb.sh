#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests oneauto-usb (the dev image's USB-C network link to a Mac) with stubs: mount, ip, flock and udhcpd log their
# arguments. oneauto-modules starts it after ui-up, with the gadget's modules loaded (test-modules.sh), so each run here
# is that moment: the device controller is there unless NO_UDC. The script's paths are rewritten to stand-ins:
# configfs is a plain directory here, so this checks what is written where, not the kernel.
# The link itself needs the Pi and a Mac (docs/user/install.md, the USB-C steps).
# shellcheck disable=SC2016  # the stubs' $... expand when they run
set -euo pipefail
cd "$(dirname "$0")/../../.."
script=buildroot/board/oneauto/oneauto-usb
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
t=setup
fail() { echo "FAIL $t: $*" >&2; exit 1; }
[ -x "$script" ] || fail "$script missing or not executable"
grep -q '^#!/bin/sh' "$script" || fail "not a /bin/sh script"
paths='kmsg=/dev/kmsg run=/run sys=/sys dt=/proc/device-tree mounts=/proc/mounts'
[ "$(grep -cxF "$paths" "$script")" = 1 ] || fail "the script's paths line is not '$paths'"
sed "s|^$paths\$|kmsg=$tmp/kmsg run=$tmp/run sys=$tmp/sys dt=$tmp/dt mounts=$tmp/mounts|" "$script" >"$tmp/script"

mkdir "$tmp/bin"
for c in mount ip udhcpd modprobe sleep; do printf '#!/bin/sh\necho "%s $*" >>%s/log\n' "$c" "$tmp" >"$tmp/bin/$c"; done
printf '#!/bin/sh\n' >"$tmp/bin/flock"
chmod +x "$tmp/bin/"*

# pi [okay|disabled|-]: the dev image's /run and /sys, and the OTG controller's DT status (- for none).
pi() {
  rm -rf "${tmp:?}/run" "$tmp/sys" "$tmp/dt" "$tmp/log" "$tmp/kmsg" && mkdir -p "$tmp/run" "$tmp/sys/kernel/config" "$tmp/dt/soc/usb@7e980000"
  : >"$tmp/log" && : >"$tmp/kmsg" && : >"$tmp/mounts"
  [ "$1" = - ] || printf '%s\0' "$1" >"$tmp/dt/soc/usb@7e980000/status"
  # dwc2, loaded by oneauto-modules, brought up the Pi's device controller, unless NO_UDC.
  [ "$1" != okay ] || [ -n "${NO_UDC:-}" ] || mkdir -p "$tmp/sys/class/udc/fe980000.usb"
}
run() { PATH="$tmp/bin:$PATH" sh "$tmp/script" >"$tmp/out" 2>&1 || fail "exited non-zero: $(cat "$tmp/out")"; }
g=$tmp/sys/kernel/config/usb_gadget/oneauto

t=ncm_gadget_started_by_the_loader # R112, R142: started after ui-up, its modules in; configfs, gadget, address, udhcpd
! grep -qE '^[^#]*(ui-up|modprobe)' "$script" || fail "it waits for ui-up or loads a module itself"
grep -qx '  "$sbin/oneauto-usb" &' buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-modules || fail "oneauto-modules does not start it"
pi okay
run
! grep -qE '^(sleep|modprobe) ' "$tmp/log" || fail "it waited or loaded: $(cat "$tmp/log")"
[ "$(head -n 1 "$tmp/log")" = "mount -t configfs configfs $tmp/sys/kernel/config" ] || fail "not configfs first: $(cat "$tmp/log")"
for f in idVendor:0x1d6b idProduct:0x0104 bcdUSB:0x0200 strings/0x409/product:'OneAuto dev' configs/c.1/MaxPower:500 \
  functions/ncm.usb0/host_addr:02:4f:41:00:00:02 functions/ncm.usb0/dev_addr:02:4f:41:00:00:01 UDC:fe980000.usb; do
  [ "$(cat "$g/${f%%:*}")" = "${f#*:}" ] || fail "$g/${f%%:*}: $(cat "$g/${f%%:*}")"
done
[ "$(readlink "$g/configs/c.1/ncm.usb0")" = "$g/functions/ncm.usb0" ] || fail "NCM is not in the configuration"
[ "$(grep '^ip ' "$tmp/log")" = "$(printf 'ip addr flush dev usb0\nip addr add 10.55.0.1/30 dev usb0\nip link set usb0 up')" ] ||
  fail "address: $(grep '^ip ' "$tmp/log")"
# One lease, the Mac's, on usb0 only, with no router or DNS for the Mac to take.
[ "$(cat "$tmp/run/oneauto-usb/udhcpd.conf")" = "$(printf 'interface usb0\nstart 10.55.0.2\nend 10.55.0.2\nmax_leases 1\nlease_file %s/run/oneauto-usb/udhcpd.leases\npidfile %s/run/oneauto-usb/udhcpd.pid\noption subnet 255.255.255.252' "$tmp" "$tmp")" ] ||
  fail "udhcpd.conf: $(cat "$tmp/run/oneauto-usb/udhcpd.conf")"
[ "$(tail -n 1 "$tmp/log")" = "udhcpd -f $tmp/run/oneauto-usb/udhcpd.conf" ] || fail "udhcpd: $(cat "$tmp/log")"
grep -qx 'oneauto-usb: usb0 has 10.55.0.1; a Mac on the USB-C cable gets 10.55.0.2 (ssh root@10.55.0.1)' "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
echo "ok $t"

t=status_line_beside_wifi # Diagnostics' ip: line (/run/oneauto-ip) keeps Wi-Fi's line and adds usb0's
pi okay
echo 'wlan0 192.168.1.23' >"$tmp/run/oneauto-ip"
run
[ "$(cat "$tmp/run/oneauto-ip")" = "$(printf 'wlan0 192.168.1.23\nusb0 10.55.0.1')" ] || fail "oneauto-ip: $(cat "$tmp/run/oneauto-ip")"
# Run again by hand (dev-push --script): the bound gadget stays; the line is not doubled.
: >"$tmp/log"
run
[ "$(cat "$tmp/run/oneauto-ip")" = "$(printf 'wlan0 192.168.1.23\nusb0 10.55.0.1')" ] || fail "again: $(cat "$tmp/run/oneauto-ip")"
[ "$(cat "$g/UDC")" = fe980000.usb ] || fail "rebound: $(cat "$g/UDC")"
grep -qF 'ipline "$interface" "$ip"' buildroot/board/oneauto/oneauto-wifi ||
  fail "oneauto-wifi does not keep the other interfaces' lines"
echo "ok $t"

t=no_device_mode_loads_nothing # no dtoverlay=dwc2 (QEMU, or the line removed): one look, no module, no link
for s in disabled -; do
  pi "$s"
  run
  ! grep -qE '^(modprobe|mount|ip|udhcpd) ' "$tmp/log" || fail "status '$s' started the link: $(cat "$tmp/log")"
  grep -qx 'oneauto-usb: the USB-C port is not in device mode (no dtoverlay=dwc2 in config.txt): no USB network' "$tmp/kmsg" ||
    fail "logged $(cat "$tmp/kmsg")"
  [ ! -e "$tmp/run/oneauto-ip" ] || fail "an address line with no link"
done
echo "ok $t"

t=no_controller_stops # dwc2 loaded but never bound: said so, no address, no DHCP server
NO_UDC=1 pi okay
run
grep -qx 'oneauto-usb: no USB device controller (dwc2 did not bind): no USB network' "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
! grep -qE '^(ip|udhcpd) ' "$tmp/log" || fail "went on: $(cat "$tmp/log")"
echo "ok $t"
