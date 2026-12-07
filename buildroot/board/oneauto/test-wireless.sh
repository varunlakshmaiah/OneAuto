#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests oneauto-wireless, the root launcher of wireless Android Auto (R112, R118-R121, R127, R129, R138-R140), its
# configs, and oneauto-dirs, the sysinit step that binds the data partition's root state at /run/oneauto-wireless/state.
# The launcher runs against stand-ins on PATH, as test-wifi.sh does: modprobe, sysctl, nft, ip, iw, hostapd, udhcpd,
# dbus-daemon, bluetoothd, mount, mountpoint, umount, killall, setpriv, chgrp, chown, sync and mv log their arguments
# to one call log (setpriv, chgrp and mv then do the real thing). oneauto-modules (test-modules.sh) starts it after
# ui-up, once the modules are loaded and locked, with the radio's owner as its argument: here each run makes ui-up first
# and passes $RADIO (ap unless set). The script's paths line points at stand-ins: /proc is one too (uptime,
# modules_disabled), and the state's bind is a link to a stand-in the data partition directory that outlives the boot. QEMU has no
# radios: tools/qemu-smoke.sh sees the no-adapter paths.
# shellcheck disable=SC2016,SC2015,SC2012  # the stand-ins' $... expand when they run; A && B || fail; ls -n
set -euo pipefail
cd "$(dirname "$0")/../../.."
board=buildroot/board/oneauto
ov=$board/rootfs-overlay
script=$ov/usr/sbin/oneauto-wireless
dirs=$ov/usr/sbin/oneauto-dirs
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
t=setup
fail() { echo "FAIL $t: $*" >&2; exit 1; }
for f in "$script" "$dirs"; do
  [ -x "$f" ] || fail "$f missing or not executable"
  grep -q '^#!/bin/sh' "$f" || fail "$f is not a /bin/sh script"
done
for f in hostapd.conf.in udhcpd-ap.conf nft-car.nft nft-dev.nft modules; do [ -f "$ov/etc/oneauto/$f" ] || fail "no etc/oneauto/$f"; done
# Root, as in ci-shell's container: the launcher makes root's files and gives OneAuto's copy of ap.conf to gid 1001.
[ "$(id -u)" = 0 ] || fail "run as root (tools/ci-shell.sh does)"
paths='kmsg=/dev/kmsg run=/run sys=/sys etc=/etc proc=/proc btd=/usr/libexec/bluetooth/bluetoothd wait=0.1 gid=1001 every=30'
[ "$(grep -cxF "$paths" "$script")" = 1 ] || fail "the script's paths line is not '$paths'"
gid=1001
# The station line's 30 s never ends here (the sleep stand-in fails on "never"; station_line_every_30s runs it once).
sed "s|^$paths\$|kmsg=$tmp/kmsg run=$tmp/run sys=$tmp/sys etc=$tmp/etc proc=$tmp/proc btd=$tmp/bin/bluetoothd wait=0 gid=$gid every=never|" \
  "$script" >"$tmp/script"

mkdir "$tmp/bin"
real_mv=$(command -v mv) real_chgrp=$(command -v chgrp)
for c in killall sync chown; do printf '#!/bin/sh\necho "%s $*" >>%s/log\n' "$c" "$tmp" >"$tmp/bin/$c"; done
printf '#!/bin/sh\necho "mv $*" >>%s/log\n[ -z "${FAIL_MV:-}" ] || exit 1\nexec %s "$@"\n' "$tmp" "$real_mv" >"$tmp/bin/mv"
# chgrp: group net (N-1's move request) only with MOVE, as the container has no such group.
printf '#!/bin/sh\necho "chgrp $*" >>%s/log\n[ "$1" != net ] || { [ -n "${MOVE:-}" ]; exit; }\nexec %s "$@"\n' "$tmp" "$real_chgrp" >"$tmp/bin/chgrp"
# setpriv --nnp chpst -u oneauto:oneauto CMD...: CMD (the stand-in can't drop to a user the container lacks). With
# SWAP_FIFO, oneauto swaps ui-up for a FIFO between the launcher's check and its read.
cat >"$tmp/bin/setpriv" <<EOF
#!/bin/sh
echo "setpriv \$*" >>$tmp/log
shift 4
[ -z "\${SWAP_FIFO:-}" ] || { rm -f $tmp/run/oneauto/ui-up && mkfifo $tmp/run/oneauto/ui-up; }
exec "\$@"
EOF
# Each stand-in that can fail: FAIL_<NAME>=1 makes it fail. A module asked for after the lock is logged LOCKED too.
cat >"$tmp/bin/modprobe" <<EOF
#!/bin/sh
echo "modprobe \$*" >>$tmp/log
[ "\$(cat $tmp/proc/sys/kernel/modules_disabled)" = 0 ] || echo "LOCKED modprobe \$*" >>$tmp/log
[ "\$1" != "\${FAIL_MODPROBE:-}" ] || { echo "modprobe: can't load module \$1" >&2; exit 1; }
EOF
# R144: sysctl only logs. The lock is the launcher's own write to the stand-in /proc, so a lock through sysctl locks nothing.
printf '#!/bin/sh\necho "sysctl $*" >>%s/log\n' "$tmp" >"$tmp/bin/sysctl"
cat >"$tmp/bin/nft" <<EOF
#!/bin/sh
echo "nft \$*" >>$tmp/log
[ -z "\${FAIL_NFT:-}" ] || { echo "Error: Could not process rule" >&2; exit 1; }
EOF
cat >"$tmp/bin/ip" <<EOF
#!/bin/sh
echo "ip \$*" >>$tmp/log
[ "\$1 \$2" != 'addr add' ] || [ -z "\${FAIL_IPADDR:-}" ] || { echo "ip: RTNETLINK answers: File exists" >&2; exit 1; }
EOF
cat >"$tmp/bin/udhcpd" <<EOF
#!/bin/sh
echo "udhcpd \$*" >>$tmp/log
[ -z "\${FAIL_UDHCPD:-}" ] || { echo "udhcpd: bind: Address in use" >&2; exit 1; }
EOF
# mount: p1 is the stand-in directory; a bind only logs. umount gives the mount point back. mountpoint: the state is
# bound unless NO_STATE.
cat >"$tmp/bin/mount" <<EOF
#!/bin/sh
echo "mount \$*" >>$tmp/log
[ "\$1" = -t ] || exit "\${FAIL_BIND:-0}"
[ -z "\${FAIL_P1:-}" ] || exit 1
rmdir "\$6" && ln -s $tmp/p1 "\$6"
EOF
printf '#!/bin/sh\necho "umount $*" >>%s/log; rm "$1" && mkdir "$1"\n' "$tmp" >"$tmp/bin/umount"
printf '#!/bin/sh\necho "mountpoint $*" >>%s/log\n[ -z "${NO_STATE:-}" ]\n' "$tmp" >"$tmp/bin/mountpoint"
# The stand-in sleep logs each poll; with WLAN0_LATE, wlan0 shows up at its fifth call. "never" fails at once,
# unlogged; "once" returns once, then fails.
cat >"$tmp/bin/sleep" <<EOF
#!/bin/sh
[ "\$1" != never ] || exit 1
[ "\$1" != once ] || { [ ! -e $tmp/slept ] && : >$tmp/slept && exit 0; exit 1; }
echo "sleep \$*" >>$tmp/log
[ -z "\${WLAN0_LATE:-}" ] || [ "\$(grep -c ^sleep $tmp/log)" != 5 ] || wlan0
EOF
# dbus-daemon makes the system bus socket; bluetoothd stops at once.
cat >"$tmp/bin/dbus-daemon" <<EOF
#!/bin/sh
echo "dbus-daemon \$*" >>$tmp/log
[ -z "\${FAIL_DBUS:-}" ] || { echo "Failed to start message bus" >&2; exit 1; }
python3 -c 'import socket, sys; socket.socket(socket.AF_UNIX).bind(sys.argv[1])' $tmp/run/dbus/system_bus_socket
EOF
printf '#!/bin/sh\necho "bluetoothd $*" >>%s/log\n' "$tmp" >"$tmp/bin/bluetoothd"
# wlan0: brcmfmac's interface and its wiphy's name, in the stand-in /sys (WLAN0_LATE: at the fifth sleep, after ui-up).
cat >"$tmp/bin/wlan0" <<EOF
#!/bin/sh
mkdir -p $tmp/sys/class/net/wlan0/phy80211 && echo dc:a6:32:01:1a:2b >$tmp/sys/class/net/wlan0/address
echo phy0 >$tmp/sys/class/net/wlan0/phy80211/name && echo 'wlan0 appears' >>$tmp/log
EOF
# hostapd -B [-d] -f LOG CONF fails its first $HOSTAPD_FAILS runs, with real hostapd's kinds of lines in LOG: its state
# changes, the reason, a hexdump, the SSID and wlan0's address, and here the passphrase too (hostapd prints [REMOVED]);
# -d adds a debug line. A run that works starts the AP (iw then shows its SSID and channel), unless HOSTAPD_LATE: -B
# returns 0, and hostapd runs on with no beacon; or HOSTAPD_DIES: -B returns 0, and hostapd is gone (its setup failed
# after it forked).
cat >"$tmp/bin/hostapd" <<EOF
#!/bin/sh
echo "hostapd \$*" >>$tmp/log
n=\$(grep -c '^hostapd ' $tmp/log)
for c; do :; done
cp "\$c" $tmp/hostapd.conf.\$n
d='' ts=''; [ "\$2" != -d ] || d=1
case " \$* " in *' -t '*) ts='12.345678: ' ;; esac
while [ "\$1" != -f ]; do shift; done
k=\$(sed -n 's/^wpa_passphrase=//p' "\$c")
if [ "\$n" -le "\${HOSTAPD_FAILS:-0}" ] || [ -n "\${HOSTAPD_DIES:-}" ]; then
  # -t puts hostapd's time first, twice on its logger's lines; a hexdump's own lines go on without it.
  printf "\$ts%s\\n" 'random: Trying to read entropy from /dev/random' 'wlan0: interface state UNINITIALIZED->COUNTRY_UPDATE' \
    "\${ts}wlan0: Could not set channel for kernel driver" 'Using interface wlan0 with hwaddr dc:a6:32:01:1a:2b and ssid "OneAuto-1a2b"' \
    'SSID - hexdump_ascii(len=12):' >>"\$2"
  printf '%s\n' '     4f 6e 65 41 75 74 6f 2d 31 61 32 62               OneAuto-1a2b' >>"\$2"
  printf "\$ts%s\\n" "a stand-in line with the passphrase \$k, and 1a2b" 'wlan0: AP-DISABLED ' >>"\$2"
  [ -z "\$d" ] || echo "\${ts}nl80211: Beacon set failed: -22 (Invalid argument)" >>"\$2"
  [ -n "\${HOSTAPD_DIES:-}" ] && exit 0 || exit 1
fi
: >$tmp/hostapd-up
sed -n 's/^channel=//p' "\$c" >$tmp/ap-chan
[ -n "\${HOSTAPD_LATE:-}" ] || : >$tmp/ap-on
EOF
# pidof: hostapd runs from a start that worked until killall; nothing else here.
printf '#!/bin/sh\n[ "$1" = hostapd ] && [ -e %s/hostapd-up ]\n' "$tmp" >"$tmp/bin/pidof"
# iw, as iw 6.9 prints on the Pi: cfg80211's country is the last one set ("00" before), or "00" for the first $REG_LATE
# looks, or for all of them with REG_NEVER; FAIL_REGSET refuses the set. wlan0's wiphy has channel 36 usable, or with the
# flag $CH36 (no IR, disabled; missing: not listed). The AP's channel is $AP_CHANNEL's, or 36 at 80 MHz. With STATION
# and the AP on, a phone is associated.
cat >"$tmp/bin/iw" <<EOF
#!/bin/sh
echo "iw \$*" >>$tmp/log
[ "\$*" != 'reg reload' ] || echo "iw reg reload: modules_disabled=\$(cat $tmp/proc/sys/kernel/modules_disabled)" >>$tmp/log
case \$* in
  'reg set '*)
    [ -z "\${FAIL_REGSET:-}" ] || { echo 'command failed: Invalid argument (-22)' >&2; exit 1; }
    echo "\$3" >$tmp/reg ;;
  'reg get')
    r=\$(cat $tmp/reg 2>/dev/null || echo 00)
    [ -z "\${REG_NEVER:-}" ] && [ "\$(grep -c '^iw reg get$' $tmp/log)" -gt "\${REG_LATE:-0}" ] || r=00
    printf 'global\ncountry %s: DFS-JP\n\t(5170 - 5250 @ 80), (N/A, 23), (N/A)\n' "\$r" ;;
  'phy phy0 info')
    f=" (\${CH36:-})"; [ -n "\${CH36:-}" ] || f=''
    printf 'Wiphy phy0\n\tBand 2:\n\t\tFrequencies:\n'
    [ "\${CH36:-}" = missing ] || printf '\t\t\t* 5180.0 MHz [36] (20.0 dBm)%s\n' "\$f"
    printf '\t\t\t* 5200.0 MHz [40] (20.0 dBm)\n\t\t\t* 5240.0 MHz [48] (20.0 dBm)\n\t\t\t* 5260.0 MHz [52] (20.0 dBm) (no IR, radar detection)\n'
    printf '\t\t\t* 5500.0 MHz [100] (20.0 dBm) (no IR, radar detection)\n'
    printf '\t\t\t* 5745.0 MHz [149] (30.0 dBm)%s\n\t\t\t* 5825.0 MHz [165] (30.0 dBm)\n\t\tBitrates (non-HT):\n' "\${CH149:-}" ;;
  'dev wlan0 info')
    printf 'Interface wlan0\n\taddr dc:a6:32:01:1a:2b\n'
    if [ -e $tmp/ap-on ]; then
      n=\$(cat $tmp/ap-chan 2>/dev/null || echo 36)
      printf '\tssid OneAuto-1a2b\n\ttype AP\n\tchannel %s\n' "\${AP_CHANNEL:-\$n (\$((5000 + n * 5)) MHz), width: 80 MHz, center1: 5210 MHz}"
    else printf '\ttype managed\n'; fi ;;
  'dev wlan0 station dump')
    [ -e $tmp/ap-on ] && [ -n "\${STATION:-}" ] || exit 0
    printf 'Station 9a:00:00:00:00:01 (on wlan0)\n\tinactive time:\t40 ms\n\ttx packets:\t812\n\ttx failed:\t3\n'
    printf '\tsignal:  \t-48 [-48] dBm\n\ttx bitrate:\t433.3 MBit/s\n\trx bitrate:\t866.7 MBit/s\n\tconnected time:\t31 seconds\n' ;;
  'dev wlan0 get power_save') echo 'Power save: off' ;;
esac
EOF
printf '#!/bin/sh\necho "killall $*" >>%s/log; rm -f %s/ap-on %s/hostapd-up\n' "$tmp" "$tmp" "$tmp" >"$tmp/bin/killall"
chmod +x "$tmp/bin/"*

# card [car|dev]: a fresh boot. dev marks the dev image (/etc/oneauto-dev). wlan0 is there unless NO_WLAN0 or
# WLAN0_LATE. Module loading is locked: oneauto-modules did that before it started the launcher.
# /run/oneauto-wireless/state is what oneauto-dirs bound at sysinit: here a link to the data partition's directory ($tmp/p3state),
# which outlives boots.
card() {
  rm -rf "${tmp:?}/run" "${tmp:?}/sys" "${tmp:?}/log" "${tmp:?}/kmsg" "${tmp:?}/etc" "${tmp:?}/proc" "${tmp:?}"/hostapd.conf.* "${tmp:?}/ap-on" "${tmp:?}/hostapd-up" "${tmp:?}/reg" "${tmp:?}/slept" "${tmp:?}/ap-chan"
  mkdir -p "$tmp/run/oneauto-wireless" "$tmp/sys/class/net" "$tmp/etc" "$tmp/p3state" "$tmp/proc/sys/kernel" "$tmp/proc/sys/net"
  chmod 0700 "$tmp/p3state" && ln -s "$tmp/p3state" "$tmp/run/oneauto-wireless/state"
  echo '12.34 56.78' >"$tmp/proc/uptime" && echo 1 >"$tmp/proc/sys/kernel/modules_disabled"
  cp -r "$ov/etc/oneauto" "$tmp/etc/oneauto"
  : >"$tmp/log" && : >"$tmp/kmsg"
  [ "${1:-car}" = car ] || echo 'OneAuto dev image (R103)' >"$tmp/etc/oneauto-dev"
  [ -n "${NO_WLAN0:-}${WLAN0_LATE:-}" ] || "$tmp/bin/wlan0"
  : >"$tmp/log"
}
# fresh: card with the data partition's state empty too.
fresh() { rm -rf "${tmp:?}/p3state"; card "$@"; }
# run: OneAuto's ui-up ($UI_UP, or a FIFO with UI_UP_FIFO, or none with NO_UI_UP), then the launcher as oneauto-modules
# starts it, with $RADIO (ap unless set), to the end of its Bluetooth branch too (the pipe stays open while any of it
# runs).
run() {
  if [ -z "${NO_UI_UP:-}" ]; then
    mkdir -p "$tmp/run/oneauto" && rm -f "$tmp/run/oneauto/ui-up"
    if [ -n "${UI_UP_FIFO:-}" ]; then mkfifo "$tmp/run/oneauto/ui-up"; else echo "${UI_UP:-wireless=on country=IN}" >"$tmp/run/oneauto/ui-up"; fi
  fi
  { PATH="$tmp/bin:$PATH" sh "$tmp/script" "${RADIO-ap}" 2>&1; echo "exit $?" >"$tmp/status"; } | cat >"$tmp/out"
  # The launcher's follower of hostapd's log outlives it, as on the Pi; only KEEP_TAIL's test keeps it.
  [ -n "${KEEP_TAIL:-}" ] || pkill -f "tail -n \\+1 -f $tmp/run" || true
  [ "$(cat "$tmp/status")" = 'exit 0' ] || fail "$(cat "$tmp/status"): $(cat "$tmp/out")"
}
logged() { grep -qE "^wireless: $1 [0-9]+\.[0-9]+s\$" "$tmp/kmsg" || fail "no 'wireless: $1' line: $(cat "$tmp/kmsg")"; }
# quoted LINE: LINE, whole, among the kernel log's quoted output lines ("wireless: | LINE").
quoted() { grep -qxF "wireless: | $1" "$tmp/kmsg" || fail "no quoted '$1': $(cat "$tmp/kmsg")"; }
# count RE: how many call-log lines match RE.
count() { grep -cE "$1" "$tmp/log" || true; }
# wait36: the call log from the country's first setting to the first hostapd.
wait36() { awk '/^iw reg set / { on = 1 } on { print } on && /^hostapd / { exit }' "$tmp/log"; }
# The time hostapd -t puts first on each of its lines here.
ts='12.345678: '
# at RE: the call log's first line matching RE (0 if none).
at() { local n; n=$(grep -nE "$1" "$tmp/log" | sed -n '1s/:.*//p'); echo "${n:-0}"; }
before() { [ "$(at "$1")" -gt 0 ] && [ "$(at "$1")" -lt "$(at "$2")" ] || fail "'$1' not before '$2': $(cat "$tmp/log")"; }
none() { ! grep -qE "$1" "$tmp/log" || fail "called '$1': $(cat "$tmp/log")"; }
off_is() { [ "$(cat "$tmp/run/oneauto-wireless/wireless-off" 2>/dev/null)" = "$1" ] || fail "wireless-off: '$(cat "$tmp/run/oneauto-wireless/wireless-off" 2>/dev/null)', not '$1'"; }
# went_off REASON: the launcher's main path stopped for REASON (wireless-off may hold the Bluetooth branch's later one:
# the stand-in bluetoothd stops at once).
went_off() { grep -qE "^wireless: off \($1\) [0-9.]+s\$" "$tmp/kmsg" || fail "no 'off ($1)': $(cat "$tmp/kmsg")"; }
mode() { ls -nd "$1" | awk '{ print $1, $3, $4 }'; }
st=$tmp/run/oneauto-wireless/state rw=$tmp/run/oneauto-wireless
psk() { sed -n 's/^psk=//p' "$tmp/p3state/ap.conf"; }
# conf N: hostapd's Nth config, without comments.
conf() { grep -v '^#' "$tmp/hostapd.conf.$1"; }

t=launcher_started_after_ui_up # R112, R142: oneauto-modules starts it once ui-up is there; it waits and polls for nothing
! grep -qE '^[^#]*(while|until) [^;]*ui-up' "$script" || fail "the launcher waits for ui-up itself"
fresh
NO_UI_UP=1 run
[ "$(grep -vc '^sleep' "$tmp/log")" = 0 ] || fail "went on without ui-up: $(cat "$tmp/log")"
logged 'no ui-up from OneAuto; radios off'
fresh
run
[ "$(sed '/^setpriv /q' "$tmp/log" | grep -c '^sleep ')" = 0 ] || fail "slept before reading ui-up: $(cat "$tmp/log")"
echo "ok $t"

t=ui_up_read_as_oneauto # review M1: oneauto's file, opened as oneauto (a planted FIFO or device is its own problem)
fresh
run
grep -qx "setpriv --nnp chpst -u oneauto:oneauto head -c 64 $tmp/run/oneauto/ui-up" "$tmp/log" || fail "ui-up: $(grep -E 'head|setpriv' "$tmp/log")"
echo "ok $t"

t=launcher_exits_when_wireless_off # R126: the setting is off, so no radio module, nothing (the car locks, R139)
fresh
UI_UP='wireless=off country=IN' run
[ "$(grep -vcE '^(sleep|setpriv)' "$tmp/log")" = 0 ] || fail "did something: $(cat "$tmp/log")"
logged 'off in Settings'
[ ! -e "$tmp/run/oneauto-wireless/wireless-off" ] || fail "a reason for Home: OneAuto knows its own setting"
echo "ok $t"

t=launcher_rejects_bad_country # Review Focus 7: it goes into hostapd.conf and iw, so two capitals or nothing
for c in in GBR 'I*' "I'" ''; do
  fresh
  UI_UP="wireless=on country=$c" run
  [ "$(grep -vcE '^(sleep|mv|setpriv)' "$tmp/log")" = 0 ] || fail "country '$c' went on: $(cat "$tmp/log")"
  off_is 'bad Wi-Fi country'
done
echo "ok $t"

t=radio_owner_from_the_loader # R127: oneauto-modules gave the radio to dev's client, or found p1 unreadable: nothing starts
for r in client p1 off ''; do
  fresh dev
  RADIO=$r run
  none '^(nft|iw|hostapd|dbus-daemon|bluetoothd|mount) '
  case $r in
    client) off_is 'dev Wi-Fi client' ;;
    p1) off_is 'boot partition unreadable' ;;
    *) off_is 'radio modules not loaded' ;;
  esac
  [ "$(mode "$rw/wireless-off")" = '-rw-r--r-- 0 0' ] || fail "wireless-off: $(mode "$rw/wireless-off")"
done
for img in dev car; do
  fresh "$img"
  run
  grep -q '^hostapd ' "$tmp/log" || fail "$img, the AP's radio: no AP"
done
echo "ok $t"

t=launcher_loads_and_locks_nothing # R142: oneauto-modules loaded every module and locked loading before it started this
fresh
run
none '^(modprobe|sysctl -w kernel)'
! grep -qE '^[^#]*(modprobe|modules_disabled|/var/lib/oneauto)' "$script" || fail "the launcher loads, locks or names the data partition: $(grep -nE 'modprobe|modules_disabled' "$script")"
echo "ok $t"

t=ui_up_never_blocks_the_launcher # R143: a FIFO at ui-up, or one swapped in after the check: off, at once
fresh
UI_UP_FIFO=1 run
off_is 'ui-up unreadable'
none '^setpriv '
fresh
s=$SECONDS
SWAP_FIFO=1 run
[ $((SECONDS - s)) -le 6 ] || fail "the read of a swapped-in FIFO took $((SECONDS - s)) s"
off_is 'ui-up unreadable'
none '^(nft|hostapd) '
echo "ok $t"

t=state_only_through_the_bound_path # R138: root's state is /run/oneauto-wireless/state, bound at sysinit; no data partition path here
! grep -q '/var/lib/oneauto' "$script" || fail "the launcher names a data partition path: $(grep -n '/var/lib/oneauto' "$script")"
fresh
run
[ "$(mode "$tmp/p3state/bluetooth")" = 'drwx------ 0 0' ] || fail "bluetooth/: $(mode "$tmp/p3state/bluetooth")"
before "^mountpoint -q $st\$" '^dbus-daemon '
before "^mountpoint -q $st\$" '^hostapd '
fresh
NO_STATE=1 run
none '^(hostapd|bluetoothd|dbus-daemon|ip) '
off_is 'state directory unavailable'
echo "ok $t"

t=fail_closed_after_hostapd # R140a: no half-open AP; hostapd and udhcpd stopped, the address gone, wlan0 down
fresh
FAIL_UDHCPD=1 run
before "^udhcpd $tmp/etc/oneauto/udhcpd-ap.conf\$" '^killall -q hostapd udhcpd$'
before '^killall -q hostapd udhcpd$' '^ip addr del 10.77.0.1/24 dev wlan0$'
before '^ip addr del 10.77.0.1/24 dev wlan0$' '^ip link set wlan0 down$'
[ ! -e "$rw/ap-ready" ] || fail "ap-ready with no DHCP"
went_off 'no DHCP server'
grep -qF 'udhcpd failed: udhcpd: bind: Address in use' "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
fresh
FAIL_IPADDR=1 run
none '^hostapd '
grep -qx 'ip link set wlan0 down' "$tmp/log" || fail "wlan0 left up"
went_off 'no AP address'
fresh
HOSTAPD_FAILS=4 run
before '^ip addr del 10.77.0.1/24 dev wlan0$' '^ip link set wlan0 down$'
went_off 'no 5 GHz AP: Could not set channel for kernel driver'
echo "ok $t"

t=regulatory_domain_after_wlan0 # R118, R145: the country once brcmfmac's wiphy is there to take it, before hostapd
WLAN0_LATE=1 fresh
WLAN0_LATE=1 run
before '^wlan0 appears$' '^iw reg reload$'
before '^iw reg reload$' '^iw reg set IN$'
before '^iw reg set IN$' '^hostapd '
grep -qx 'iw reg reload: modules_disabled=1' "$tmp/log" || fail "iw reg reload before the lock: $(cat "$tmp/log")"
logged wlan0
# The country goes in before ap.conf is made, so cfg80211 takes it while the launcher does that.
before '^iw reg set IN$' "^mv -f $st/ap.conf.tmp $st/ap.conf\$"
# QEMU: no wlan0, so no country either.
NO_WLAN0=1 fresh
run
none '^iw reg'
echo "ok $t"

t=country_waited_for # hostapd waits 5 s for a channel-list update unless cfg80211 already has its country: up to 1 s for it
fresh
REG_LATE=3 run
w=$(wait36)
[ "$(grep -c '^iw reg get$' <<<"$w")" = 4 ] && [ "$(grep -c '^sleep 0$' <<<"$w")" = 3 ] ||
  fail "not 4 looks 100 ms apart: $w"
logged 'country IN, channel 36: usable'
logged 'AP enabled 80 MHz: channel 36 \(5180 MHz\), width: 80 MHz, center1: 5210 MHz'
# Already there: one look, no wait. And channel 36 as iw 6.9 lists it ("5180.0 MHz") is usable.
fresh
run
w=$(wait36)
[ "$(grep -c '^iw reg get$' <<<"$w")" = 1 ] && ! grep -q '^sleep ' <<<"$w" || fail "waited for a country that was there: $w"
[ "$(grep -c '^iw phy phy0 info$' <<<"$w")" = 1 ] || fail "channel 36 looked at more than once: $w"
logged 'country IN, channel 36: usable'
echo "ok $t"

t=country_wait_is_bounded # never more than 1 s, and none when the answer can't change; then hostapd, which says why
fresh
REG_NEVER=1 run
w=$(wait36)
[ "$(grep -c '^iw reg get$' <<<"$w")" = 11 ] && [ "$(grep -c '^sleep 0$' <<<"$w")" = 10 ] || fail "not 10 polls of 100 ms: $w"
[ "$(grep -c '^iw reg set IN$' <<<"$w")" = 1 ] || fail "the country set again in the wait: $w"
logged 'country 00, channel 36: usable'
[ "$(count '^hostapd ')" = 1 ] || fail "hostapd ran $(count '^hostapd ') times"
# iw refused the country: nothing to wait for.
fresh
FAIL_REGSET=1 run
w=$(wait36)
! grep -q '^sleep ' <<<"$w" || fail "waited for a country iw refused: $w"
grep -qE '^wireless: iw reg set IN failed: command failed: Invalid argument \(-22\) [0-9.]+s$' "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
# Channel 36 not usable: logged, never waited for (hostapd's own reasons follow), and Home says why.
for f in 'no IR' disabled missing; do
  fresh
  CH36=$f HOSTAPD_FAILS=4 run
  w=$(wait36)
  [ "$(grep -c '^iw phy phy0 info$' <<<"$w")" = 1 ] && ! grep -q '^sleep ' <<<"$w" || fail "$f: waited for channel 36: $w"
  [ "$(count '^hostapd ')" = 4 ] || fail "$f: hostapd ran $(count '^hostapd ') times"
  w=${f/missing/not in the channel list}
  logged "country IN, channel 36: $w"
  went_off "no 5 GHz AP: channel 36 $w"
done
echo "ok $t"

t=hostapd_retried_with_pauses # R145: 80, 40, 20 MHz a second apart; then the country again and 20 MHz at debug level
fresh
HOSTAPD_FAILS=3 run
h=$(grep -E '^(hostapd |sleep 1$|iw reg (reload|set IN)$)' "$tmp/log" | sed -n '/^hostapd /,$p' | sed 's/ -f .*//')
[ "$h" = $'hostapd -B -t\nsleep 1\nhostapd -B -t\nsleep 1\nhostapd -B -t\nsleep 1\niw reg reload\niw reg set IN\nhostapd -B -d -t' ] ||
  fail "the attempts: $h"
logged 'AP enabled 20 MHz: channel .*'
for m in 80 40 20; do logged "hostapd at $m MHz failed \\(Could not set channel for kernel driver\\)"; done
# hostapd -B returned 0, then its setup failed and it was gone: no 10 s wait for a beacon (one look each).
fresh
HOSTAPD_DIES=1 run
[ "$(count '^hostapd ')" = 4 ] && [ "$(count '^iw dev wlan0 info$')" -le 5 ] || fail "waited for a hostapd that was gone: $(cat "$tmp/log")"
went_off 'no 5 GHz AP: Could not set channel for kernel driver'
echo "ok $t"

t=hostapd_output_logged_redacted # R145: every line of each failed run, then iw's view; no passphrase, no SSID suffix
fresh
HOSTAPD_FAILS=4 run
k=$(psk)
[ "$(grep -c "^wireless: | $ts${ts}wlan0: Could not set channel for kernel driver\$" "$tmp/kmsg")" = 4 ] || fail "not each run's lines: $(cat "$tmp/kmsg")"
for l in 'random: Trying to read entropy from /dev/random' 'wlan0: interface state UNINITIALIZED->COUNTRY_UPDATE' \
  'Using interface wlan0 with hwaddr dc:a6:32:01:[id] and ssid "OneAuto-[id]"' 'a stand-in line with the passphrase [passphrase], and [id]' \
  'wlan0: AP-DISABLED ' 'nl80211: Beacon set failed: -22 (Invalid argument)'; do
  quoted "$ts$l"
done
for l in 'global' 'country IN: DFS-JP' $'\t\t\t* 5180.0 MHz [36] (20.0 dBm)' $'\t\t\t* 5260.0 MHz [52] (20.0 dBm) (no IR, radar detection)' \
  $'\taddr dc:a6:32:01:[id]'; do
  quoted "$l"
done
[ "$(grep -c "^wireless: | $ts"'nl80211: Beacon set failed' "$tmp/kmsg")" = 1 ] || fail "-d's line not from the debug run only"
logged 'hostapd at 20 MHz \(debug\) failed \(Could not set channel for kernel driver\)'
for l in "hostapd's output:" 'iw reg get:' 'iw phy phy0 \(5 GHz\):' 'iw dev wlan0 info:'; do logged "$l"; done
! grep -q 'hexdump\|4f 6e 65' "$tmp/kmsg" || fail "a hexdump was logged: $(grep 'hexdump\|4f 6e' "$tmp/kmsg")"
! grep -q 'Bitrates' "$tmp/kmsg" || fail "iw phy's other lines were logged"
for s in "$k" 1a2b 1a:2b; do
  ! grep -rqF -- "$s" "$tmp/kmsg" "$tmp/out" "$rw/wireless-off" || fail "'$s' was logged: $(grep -F -- "$s" "$tmp/kmsg" "$tmp/out")"
done
[ "$(mode "$rw/hostapd.log")" = '-rw------- 0 0' ] || fail "hostapd.log: $(mode "$rw/hostapd.log")"
echo "ok $t"

t=nft_before_hostapd # R121: the firewall before any radio is up; without it nothing starts
fresh
run
before "^nft -f $tmp/etc/oneauto/nft-car.nft\$" '^ip addr add'
before "^nft -f $tmp/etc/oneauto/nft-car.nft\$" '^dbus-daemon '
before '^sysctl -w net.ipv4.ip_forward=0$' '^hostapd '
logged firewall
fresh dev
run
grep -qx "nft -f $tmp/etc/oneauto/nft-dev.nft" "$tmp/log" || fail "dev's ruleset: $(cat "$tmp/log")"
fresh
FAIL_NFT=1 run
none '^(hostapd|udhcpd|dbus-daemon|bluetoothd|ip) '
off_is 'no firewall'
echo "ok $t"

# The car's ruleset: R121's accepts and nothing else (docs/protocol/wireless.md §8.3).
car_rules=$'table inet oneauto {\n\tchain input {\n\t\ttype filter hook input priority filter; policy drop;\n\t\tiifname "lo" accept\n\t\tct state established,related accept\n\t\tiifname "wlan0" udp dport 67 accept\n\t\tiifname "wlan0" tcp dport 5277 accept\n\t}\n\tchain forward {\n\t\ttype filter hook forward priority filter; policy drop;\n\t}\n}'
t=car_nft_ruleset_exact
[ "$(grep -v '^#' "$ov/etc/oneauto/nft-car.nft")" = "$car_rules" ] || fail "nft-car.nft: $(cat "$ov/etc/oneauto/nft-car.nft")"
echo "ok $t"

t=dev_nft_allows_ssh # R121: the car's, plus SSH on the AP and on the USB-C link (and its DHCP), and eth0 open as before M5
dev_rules=${car_rules/$'tcp dport 5277 accept\n'/$'tcp dport 5277 accept\n\t\tiifname "wlan0" tcp dport 22 accept\n\t\tiifname "usb0" tcp dport 22 accept\n\t\tiifname "usb0" udp dport 67 accept\n\t\tiifname != "wlan0" accept\n'}
[ "$(grep -v '^#' "$ov/etc/oneauto/nft-dev.nft")" = "$dev_rules" ] || fail "nft-dev.nft: $(cat "$ov/etc/oneauto/nft-dev.nft")"
echo "ok $t"

t=ap_conf_mode_0640_root_oneauto # R120, R138: root 0600 in the state; OneAuto's copy root:oneauto 0640 in root's /run
fresh
run
[ "$(mode "$tmp/p3state/ap.conf")" = '-rw------- 0 0' ] || fail "the state's ap.conf: $(mode "$tmp/p3state/ap.conf")"
[ "$(mode "$rw/ap.conf")" = '-rw-r----- 0 1001' ] || fail "OneAuto's ap.conf: $(mode "$rw/ap.conf")"
cmp -s "$tmp/p3state/ap.conf" "$rw/ap.conf" || fail "OneAuto's copy differs"
grep -qx 'ssid=OneAuto-1a2b' "$tmp/p3state/ap.conf" || fail "ssid: $(grep ssid "$tmp/p3state/ap.conf")"
[ "$(wc -l <"$tmp/p3state/ap.conf")" = 2 ] && [[ "$(psk)" =~ ^[A-Z2-7]{20}$ ]] || fail "ap.conf is not ssid= and 20 base32 characters"
# chgrp only ever on root's /run directory: never on a path oneauto could swap.
[ "$(grep '^chgrp ' "$tmp/log" | tr '\n' '|')" = "chgrp $gid $rw/ap.conf.tmp|chgrp net $rw/move|" ] || fail "chgrp: $(grep '^chgrp ' "$tmp/log")"
echo "ok $t"

t=ap_conf_written_atomically # G6, R120: a temporary file, synced, then renamed; OneAuto's copy after it
before '^sync *$' "^mv -f $st/ap.conf.tmp $st/ap.conf\$"
before "^mv -f $st/ap.conf.tmp $st/ap.conf\$" "^mv -f $rw/ap.conf.tmp $rw/ap.conf\$"
[ ! -e "$st/ap.conf.tmp" ] && [ ! -e "$rw/ap.conf.tmp" ] || fail "a temporary file is left"
logged 'ap.conf made'
echo "ok $t"

t=ap_conf_kept_across_runs # made once per unit
k=$(psk)
card
run
[ "$(psk)" = "$k" ] || fail "a new passphrase on the second boot"
none "$st/ap\\.conf\\.tmp"
grep -qx "wpa_passphrase=$k" "$tmp/hostapd.conf.1" || fail "hostapd has another passphrase"
cmp -s "$tmp/p3state/ap.conf" "$rw/ap.conf" || fail "OneAuto's copy differs"
echo "ok $t"

t=new_passphrase_every_start_when_asked # security audit M1: ui-up's hotspot=new (the stricter setting) makes a new psk
k=$(psk)
card
UI_UP='wireless=on country=IN hotspot=new' run
logged 'ap.conf: a new passphrase \(every start\)'
[[ "$(psk)" =~ ^[A-Z2-7]{20}$ ]] && [ "$(psk)" != "$k" ] || fail "no new passphrase: $(psk)"
grep -qx 'ssid=OneAuto-1a2b' "$tmp/p3state/ap.conf" || fail "the SSID changed: $(grep ssid "$tmp/p3state/ap.conf")"
grep -qx "wpa_passphrase=$(psk)" "$tmp/hostapd.conf.1" && cmp -s "$tmp/p3state/ap.conf" "$rw/ap.conf" || fail "hostapd or OneAuto has the old one"
! grep -qF "$k" "$tmp/kmsg" || fail "the old psk was logged"
k=$(psk)
for other in 'hotspot=keep' 'hotspot=new2' 'hotspot=' 'xhotspot=new'; do
  card
  UI_UP="wireless=on country=IN $other" run
  [ "$(psk)" = "$k" ] || fail "$other: a new passphrase"
done
echo "ok $t"

t=malformed_ap_conf_replaced # a short psk, a third line, no ssid, lower case, a missing newline
for bad in 'ssid=OneAuto-1a2b\npsk=ABCDEFGHIJKLMNOPQRS\n' 'ssid=OneAuto-1a2b\npsk=ABCDEFGHIJKLMNOPQRST\nx=1\n' \
  'psk=ABCDEFGHIJKLMNOPQRST\n' 'ssid=OneAuto-1a2b\npsk=abcdefghijklmnopqrst\n' 'ssid=OneAuto-1a2b\npsk=ABCDEFGHIJKLMNOPQRST' ''; do
  printf '%b' "$bad" >"$tmp/p3state/ap.conf"
  card
  run
  logged 'ap.conf malformed: replaced'
  [ "$(wc -l <"$tmp/p3state/ap.conf")" = 2 ] && [[ "$(psk)" =~ ^[A-Z2-7]{20}$ ]] || fail "not replaced: $(cat "$tmp/p3state/ap.conf")"
  ! grep -qF ABCDEFGHIJKLMNOPQRS "$tmp/kmsg" || fail "the old psk was logged"
done
echo "ok $t"

t=psk_not_in_launcher_log # Review Focus 2: in no log line, no command's arguments, no output
for f in 0 4; do
  fresh
  HOSTAPD_FAILS=$f run
  k=$(psk)
  [ -n "$k" ] || fail "no psk"
  ! grep -rqF -- "$k" "$tmp/kmsg" "$tmp/log" "$tmp/out" "$rw/ap-ready" "$rw/wireless-off" 2>/dev/null ||
    fail "the psk was logged: $(cat "$tmp/kmsg")"
  ! grep -rqF -- "$k" "$tmp/run/oneauto" || fail "the psk is in oneauto's /run/oneauto"
done
echo "ok $t"

t=hostapd_conf_values # docs/protocol/wireless.md §3.2, R118; 0600 in root's directory
fresh
run
[ "$(mode "$rw/hostapd.conf")" = '-rw------- 0 0' ] || fail "hostapd.conf: $(mode "$rw/hostapd.conf")"
grep -qx "hostapd -B -t -f $rw/hostapd.log $rw/hostapd.conf" "$tmp/log" || fail "hostapd: $(grep hostapd "$tmp/log")"
for kv in interface=wlan0 driver=nl80211 ssid=OneAuto-1a2b country_code=IN ieee80211d=1 hw_mode=a channel=36 ieee80211n=1 \
  ieee80211ac=1 wmm_enabled=1 'ht_capab=[HT40+][SHORT-GI-20][SHORT-GI-40]' vht_oper_chwidth=1 \
  vht_oper_centr_freq_seg0_idx=42 'vht_capab=[SHORT-GI-80]' wpa=2 wpa_key_mgmt=WPA-PSK rsn_pairwise=CCMP auth_algs=1 \
  ignore_broadcast_ssid=0 max_num_sta=1 ap_isolate=1 noscan=1 "wpa_passphrase=$(psk)"; do
  [ "$(conf 1 | grep -cxF -- "$kv")" = 1 ] || fail "hostapd.conf lacks '$kv': $(conf 1)"
done
[ "$(conf 1 | wc -l)" = 23 ] || fail "hostapd.conf has more than the table: $(conf 1)"
# noscan is OpenWrt's patch, not upstream hostapd's: unpatched 2.12 stops at it ("unknown configuration item"), as
# 0.7.0-pre1's AP did on the Pi. So the image carries the patch, and tools/qemu-smoke.sh has the image's hostapd read
# each width's file with it.
p=$board/patches/hostapd/0001-Add-noscan-no_ht_coex-config-options.patch
grep -qx '+	} else if (os_strcmp(buf, "noscan") == 0) {' "$p" || fail "no noscan patch for hostapd: $p"
! conf 1 | grep -q @ || fail "a placeholder left: $(conf 1)"
fresh dev
UI_UP='wireless=on country=GB' run
conf 1 | grep -qx max_num_sta=2 || fail "dev: $(conf 1)"
conf 1 | grep -qx country_code=GB || fail "the country: $(conf 1)"
grep -qx 'iw reg set GB' "$tmp/log" || fail "iw reg: $(grep iw "$tmp/log")"
echo "ok $t"

t=hostapd_conf_has_no_ctrl_interface # Review Focus 3: no control socket, no WPS: nothing else listens
for f in "$ov/etc/oneauto/hostapd.conf.in" "$tmp/hostapd.conf.1"; do
  ! grep -qE '^(ctrl_interface|wps_|eap_server|ieee8021x)' "$f" || fail "$f: $(grep -E '^(ctrl|wps|eap|ieee8021x)' "$f")"
done
echo "ok $t"

t=width_ladder_80_40_20_then_gives_up # R118: 80, then 40, then 20 MHz; never 2.4 GHz or DFS
for f in 1 2; do
  fresh
  HOSTAPD_FAILS=$f run
  [ "$(grep -c '^hostapd ' "$tmp/log")" = $((f + 1)) ] || fail "hostapd ran $(grep -c '^hostapd ' "$tmp/log") times"
  logged 'hostapd at 80 MHz failed \(Could not set channel for kernel driver\)'
  [ "$(at '^killall -q hostapd$')" -gt 0 ] || fail "no killall between rungs"
done
conf 2 | grep -qxF 'ht_capab=[HT40+][SHORT-GI-20][SHORT-GI-40]' && conf 2 | grep -qx vht_oper_chwidth=0 && conf 2 | grep -qx vht_oper_centr_freq_seg0_idx=38 || fail "40 MHz: $(conf 2)"
! conf 2 | grep -q vht_capab || fail "40 MHz keeps SHORT-GI-80"
conf 3 | grep -qx vht_oper_chwidth=0 && conf 3 | grep -qx vht_oper_centr_freq_seg0_idx=36 && ! conf 3 | grep -q 'ht_capab' || fail "20 MHz: $(conf 3)"
logged 'AP enabled 20 MHz: channel .*'
for c in 2 3; do conf "$c" | grep -qx 'channel=36' && conf "$c" | grep -qx 'hw_mode=a' || fail "rung $c left channel 36"; done
fresh
HOSTAPD_FAILS=4 run
[ "$(grep -c '^hostapd ' "$tmp/log")" = 4 ] || fail "hostapd ran $(grep -c '^hostapd ' "$tmp/log") times"
went_off 'no 5 GHz AP: Could not set channel for kernel driver'
none '^udhcpd '
[ ! -e "$rw/ap-ready" ] || fail "ap-ready without an AP"
# hostapd -B returned and ran on, but the AP never beaconed: 10 s (100 looks), then the next rung.
fresh
HOSTAPD_LATE=1 run
[ "$(grep -c '^hostapd ' "$tmp/log")" = 4 ] || fail "late: hostapd ran $(grep -c '^hostapd ' "$tmp/log") times"
[ "$(awk '/^hostapd / { on = 1 } on && /^iw dev wlan0 info$/ { n++ } on && /^killall/ { exit } END { print n }' "$tmp/log")" = 101 ] ||
  fail "late: not 10 s for the beacon: $(cat "$tmp/log")"
logged 'hostapd at 80 MHz failed \(no beacon in 10 s\)'
went_off 'no 5 GHz AP: no beacon in 10 s'
echo "ok $t"

t=ap_ready_written_after_hostapd # R117: ip freq bssid, for OneAuto, in root's directory, once udhcpd runs
fresh
run
[ "$(cat "$rw/ap-ready")" = '10.77.0.1 5180 dc:a6:32:01:1a:2b' ] || fail "ap-ready: $(cat "$rw/ap-ready")"
[ "$(mode "$rw/ap-ready")" = '-rw-r--r-- 0 0' ] || fail "ap-ready: $(mode "$rw/ap-ready")"
before '^ip addr add 10.77.0.1/24 dev wlan0$' '^ip link set wlan0 up$'
before '^ip link set wlan0 up$' '^hostapd '
before '^hostapd ' "^udhcpd $tmp/etc/oneauto/udhcpd-ap.conf\$"
before '^hostapd ' '^iw dev wlan0 set power_save off$'
logged 'AP enabled 80 MHz: channel 36 \(5180 MHz\), width: 80 MHz, center1: 5210 MHz'
logged ap-ready
# R145: the frequency is the AP's own, as iw has it: hostapd may move the primary channel for its 40 MHz neighbours.
fresh
AP_CHANNEL='40 (5200 MHz), width: 40 MHz, center1: 5190 MHz' run
[ "$(cat "$rw/ap-ready")" = '10.77.0.1 5200 dc:a6:32:01:1a:2b' ] || fail "ap-ready: $(cat "$rw/ap-ready")"
fresh
AP_CHANNEL='36 (garbled' run
[ "$(cat "$rw/ap-ready")" = '10.77.0.1 5180 dc:a6:32:01:1a:2b' ] || fail "ap-ready, iw garbled: $(cat "$rw/ap-ready")"
[ ! -e "$tmp/run/oneauto/ap-ready" ] && [ ! -e "$tmp/run/oneauto/hostapd.conf" ] || fail "root wrote into oneauto's /run/oneauto"
[ "$(ls -A "$tmp/run/oneauto")" = ui-up ] || fail "/run/oneauto: $(ls -A "$tmp/run/oneauto")"
echo "ok $t"

t=hostapd_lines_followed_once_up # R145: the phone's join and handshake as hostapd logs them, clean, 200 lines at most
fresh
KEEP_TAIL=1 run
k=$(psk)
printf '%s\n' 'wlan0: STA 9a:00:00:00:00:01 IEEE 802.11: associated (aid 1)' "a line with $k and 1a2b" \
  'SSID - hexdump_ascii(len=12):' >>"$rw/hostapd.log"
seq -f 'line %g' 300 >>"$rw/hostapd.log"
i=0
until grep -q '^wireless: | hostapd: line 197$' "$tmp/kmsg" || [ $i -ge 100 ]; do /bin/sleep 0.1; i=$((i + 1)); done
quoted 'hostapd: wlan0: STA 9a:00:00:00:00:01 IEEE 802.11: associated (aid 1)'
quoted 'hostapd: a line with [passphrase] and [id]'
quoted 'hostapd: line 197'
/bin/sleep 1.5
! grep -q '^wireless: | hostapd: line 198$' "$tmp/kmsg" || fail "more than 200 lines followed"
! grep -qF -e hexdump -e "$k" -e 1a2b "$tmp/kmsg" || fail "the follower logged a hexdump, the passphrase or the SSID's digits"
# Done after its 200 lines (tail goes at its next write).
echo more >>"$rw/hostapd.log" && /bin/sleep 1.5
! pgrep -f "tail -n \\+1 -f $rw/hostapd.log" >/dev/null || fail "the follower still runs after 200 lines"
pkill -f "tail -n \\+1 -f $tmp/run" || true
echo "ok $t"

t=unknown_station_logged_once # hardware run 2: brcmfmac dropped a station hostapd never had every 20 s, and hostapd logged
# each as "disassociated": the first with a note, no repeat, so they can't use up the follower's 200 lines
fresh
KEEP_TAIL=1 run
for i in 1 2 3; do echo "${ts}${ts}wlan0: STA e2:e7:64:b5:d0:0a IEEE 802.11: disassociated" >>"$rw/hostapd.log"; done
printf "$ts$ts%s\\n" 'wlan0: STA 9a:00:00:00:00:01 IEEE 802.11: associated (aid 1)' 'wlan0: STA 9a:00:00:00:00:01 IEEE 802.11: disassociated' \
  'wlan0: STA 9a:00:00:00:00:01 IEEE 802.11: disassociated' 'wlan0: AP-STA-POLL-OK last' >>"$rw/hostapd.log"
i=0
until grep -q 'AP-STA-POLL-OK last' "$tmp/kmsg" || [ $i -ge 50 ]; do /bin/sleep 0.1; i=$((i + 1)); done
pkill -f "tail -n \\+1 -f $tmp/run" || true
quoted "hostapd: $ts${ts}wlan0: STA e2:e7:64:b5:d0:0a IEEE 802.11: disassociated (never associated here; its repeats not logged)"
[ "$(grep -c 'e2:e7:64:b5:d0:0a' "$tmp/kmsg")" = 1 ] || fail "the unknown station's repeats were logged: $(cat "$tmp/kmsg")"
[ "$(grep -c "^wireless: | hostapd: $ts${ts}wlan0: STA 9a:00:00:00:00:01 IEEE 802.11: disassociated\$" "$tmp/kmsg")" = 2 ] ||
  fail "a known station's leaving was not logged as it came: $(cat "$tmp/kmsg")"
echo "ok $t"

t=station_line_every_30s # every 30 s while a phone is on the AP: its signal, rates and failures, the width, power save
fresh
sed 's/ every=never$/ every=once/' "$tmp/script" >"$tmp/script-once"
mv "$tmp/script" "$tmp/script-never" && cp "$tmp/script-once" "$tmp/script"
STATION=1 run
i=0
until grep -q '^wireless: station ' "$tmp/kmsg" || [ $i -ge 50 ]; do /bin/sleep 0.1; i=$((i + 1)); done
logged 'station \.\.00:01: signal -48 dBm, rx 866\.7 MBit/s, tx 433\.3 MBit/s, retries -, failed 3; width 80 MHz, power save off'
! grep -q '9a:00:00:00' "$tmp/kmsg" || fail "more than a station's last two bytes logged: $(grep 9a: "$tmp/kmsg")"
! grep -q 'survey' "$tmp/log" || fail "a survey dump: brcmfmac tunes to every channel for one"
# No station: no line.
fresh
cp "$tmp/script-once" "$tmp/script"
run
/bin/sleep 0.5
! grep -q '^wireless: station ' "$tmp/kmsg" || fail "a station line with no station: $(cat "$tmp/kmsg")"
mv -f "$tmp/script-never" "$tmp/script"
echo "ok $t"

t=no_wlan0_gives_up_once # QEMU: no Wi-Fi chip; 10 s, one line, a clean exit, and Bluetooth still comes up
NO_WLAN0=1 fresh
run
[ "$(grep -cE 'no Wi-Fi chip' "$tmp/kmsg")" = 1 ] || fail "logged $(cat "$tmp/kmsg")"
none '^(hostapd|udhcpd) '
grep -q '^bluetoothd ' "$tmp/log" || fail "no bluetoothd without Wi-Fi"
echo "ok $t"

t=bluetooth_after_dbus # R113, step 7: the system bus, its socket, then bluetoothd in the foreground, plugins off
fresh
run
before '^dbus-daemon --system$' '^bluetoothd '
grep -qx 'bluetoothd -n -P autopair,wiimote,hostname' "$tmp/log" || fail "bluetoothd: $(grep bluetoothd "$tmp/log")"
logged dbus
logged bluetoothd
# The stand-in stops at once: Home says the service stopped.
logged 'bluetoothd stopped \(0\)'
grep -qE "^wireless: off \(the Bluetooth service stopped\)" "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
# Review M5: the Bluetooth branch's reason goes through its own temporary file.
grep -qx "mv -f $rw/wireless-off.tmp.bt $rw/wireless-off" "$tmp/log" || fail "the Bluetooth branch's reason: $(grep wireless-off "$tmp/log")"
fresh
FAIL_DBUS=1 run
none '^bluetoothd '
grep -qE "^wireless: off \(D-Bus didn't start\)" "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
grep -q '^hostapd ' "$tmp/log" || fail "the AP waited for D-Bus"
echo "ok $t"

t=udhcpd_conf_no_router_no_dns # R119: .10-.20 on wlan0, no router or DNS option, leases on the tmpfs, root's directory
u=$ov/etc/oneauto/udhcpd-ap.conf
for l in 'interface wlan0' 'start 10.77.0.10' 'end 10.77.0.20' 'max_leases 4' 'option subnet 255.255.255.0' \
  'lease_file /run/oneauto-wireless/udhcpd.leases' 'pidfile /run/oneauto-wireless/udhcpd.pid'; do
  grep -qxF "$l" "$u" || fail "$u lacks '$l'"
done
[ "$(grep -vcE '^(#|$)' "$u")" = 7 ] || fail "$u has more: $(grep -vE '^(#|$)' "$u")"
! grep -qiE '^(opt|option) +(router|dns|domain|wins)' "$u" || fail "a router or DNS option"
echo "ok $t"

t=dbus_policy_oneauto_send_org_bluez_only # R114, carry: oneauto owns no name; method calls to org.bluez and the bus only
p=$ov/etc/dbus-1/system.d/oneauto.conf
[ -f "$p" ] || fail "no $p"
pol=$(sed -n '/<policy user="oneauto">/,/<\/policy>/p' "$p" | grep -vE '^\s*<!--|^\s*$')
want='  <policy user="oneauto">
    <deny own="*"/>
    <deny send_type="method_call"/>
    <allow send_type="method_call" send_destination="org.bluez"/>
    <allow send_type="method_call" send_destination="org.freedesktop.DBus" send_interface="org.freedesktop.DBus"/>
    <deny send_type="method_call" send_destination="org.freedesktop.DBus" send_interface="org.freedesktop.DBus" send_member="UpdateActivationEnvironment"/>
  </policy>'
[ "$pol" = "$want" ] || fail "oneauto's policy: $pol"
# The OBD broker's (uid obd): BlueZ's object list, property reads and the three GATT calls it makes; no agent, pairing, adapter
# or property write, and a call to org.bluez outside those is not allowed.
ob=$(sed -n '/<policy user="obd">/,/<\/policy>/p' "$p" | grep -vE '^\s*<!--|^\s*$')
want_obd='  <policy user="obd">
    <deny own="*"/>
    <deny send_type="method_call"/>
    <allow send_type="method_call" send_destination="org.bluez" send_interface="org.freedesktop.DBus.ObjectManager" send_member="GetManagedObjects"/>
    <allow send_type="method_call" send_destination="org.bluez" send_interface="org.freedesktop.DBus.Properties" send_member="Get"/>
    <allow send_type="method_call" send_destination="org.bluez" send_interface="org.freedesktop.DBus.Properties" send_member="GetAll"/>
    <allow send_type="method_call" send_destination="org.bluez" send_interface="org.bluez.Device1" send_member="Connect"/>
    <allow send_type="method_call" send_destination="org.bluez" send_interface="org.bluez.GattCharacteristic1" send_member="WriteValue"/>
    <allow send_type="method_call" send_destination="org.bluez" send_interface="org.bluez.GattCharacteristic1" send_member="StartNotify"/>
    <allow send_type="method_call" send_destination="org.freedesktop.DBus" send_interface="org.freedesktop.DBus"/>
    <deny send_type="method_call" send_destination="org.freedesktop.DBus" send_interface="org.freedesktop.DBus" send_member="UpdateActivationEnvironment"/>
  </policy>'
[ "$ob" = "$want_obd" ] || fail "obd's policy: $ob"
! echo "$ob" | grep -E 'send_destination="org\.bluez"' | grep -qvE 'send_interface=.* send_member=' || fail "obd may call a whole interface of org.bluez"
! echo "$ob" | grep -qE 'AgentManager1|Adapter1|Agent1|Profile1|Pair|RemoveDevice' || fail "obd policy names agent, adapter or pairing calls"
[ "$(grep -c '<policy' "$p")" = 2 ] || fail "other policies: $(grep '<policy' "$p")"
! grep -qE '<allow[^>]*(own|send_interface="org\.bluez\.(Profile1|Agent1)")' "$p" || fail "a hole for a name or for our Profile1/Agent1"
# dbus-daemon parses it (an unknown user only skips that policy).
mkdir -p "$tmp/bus/system.d" && cp "$p" "$tmp/bus/system.d/"
printf '<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">\n<busconfig><type>system</type><listen>unix:path=%s/bus/s</listen><auth>EXTERNAL</auth><policy context="default"><allow user="*"/></policy><includedir>%s/bus/system.d</includedir></busconfig>\n' "$tmp" "$tmp" >"$tmp/bus/bus.conf"
if command -v dbus-daemon >/dev/null; then
  timeout 5 dbus-daemon --config-file="$tmp/bus/bus.conf" --nofork --print-address >"$tmp/bus/addr" 2>"$tmp/bus/err" &
  b=$!; i=0
  while [ ! -s "$tmp/bus/addr" ] && kill -0 "$b" 2>/dev/null && [ $i -lt 50 ]; do /bin/sleep 0.1; i=$((i + 1)); done
  kill "$b" 2>/dev/null || true; wait "$b" 2>/dev/null || true
  # A broken included file is only logged, and the bus starts anyway.
  [ -s "$tmp/bus/addr" ] && ! grep -q 'Encountered error' "$tmp/bus/err" || fail "dbus-daemon refused the policy: $(cat "$tmp/bus/err")"
fi
echo "ok $t"

t=main_conf_class_and_timeouts # R113, R125: a car-audio class, the 120 s window, never Just Works again, on at start
m=$ov/etc/bluetooth/main.conf
[ "$(grep -vE '^(#|$)' "$m")" = $'[General]\nName = OneAuto\nClass = 0x200420\nDiscoverableTimeout = 120\nPairableTimeout = 120\nJustWorksRepairing = never\n[Policy]\nAutoEnable = true' ] ||
  fail "main.conf: $(grep -vE '^(#|$)' "$m")"
echo "ok $t"

t=inittab_wireless_shutdown # oneauto-modules starts it (test-modules.sh); shutdown stops it and its daemons before umount
i=$ov/etc/inittab
[ "$(grep -v '^#' "$i" | grep -c 'oneauto-wireless')" = 1 ] || fail "inittab: $(grep oneauto-wireless "$i")"
grep -qx '"$sbin/oneauto-wireless" "$radio" &' $ov/usr/sbin/oneauto-modules || fail "oneauto-modules does not start the launcher"
k=$(grep -n '^::shutdown:/usr/bin/killall -q oneauto-run oneauto oneauto-logcopy oneauto-wireless bluetoothd hostapd udhcpd dbus-daemon$' "$i" | cut -d: -f1)
[ -n "$k" ] || fail "no killall of the daemons: $(grep shutdown "$i")"
[ "$k" -lt "$(grep -n '^::shutdown:/bin/umount -a -r$' "$i" | cut -d: -f1)" ] || fail "killall after umount"
! grep -E '^[^#]*:(sysinit|wait):.*oneauto-wireless' "$i" || fail "OneAuto would wait for the launcher"
echo "ok $t"

# oneauto-dirs (R138, R142a), the sysinit step: /run/oneauto for OneAuto, root's /run/oneauto-wireless, and the data partition's
# wireless/: kept if it is root's own 0700 directory; else renamed aside in one rename (never walked), a fresh one made
# and checked; bound at /run/oneauto-wireless/state only then. On any failure nothing is bound and Home says why. The
# bind is logged by the mount stand-in. Nothing runs as oneauto yet, so what it finds can't change under it.
dpaths='run=/run data=/var/lib/oneauto'
[ "$(grep -cxF "$dpaths" "$dirs")" = 1 ] || fail "oneauto-dirs' paths line is not '$dpaths'"
sed "s|^$dpaths\$|run=$tmp/drun data=$tmp/dp3|" "$dirs" >"$tmp/dirs"
dw=$tmp/dp3/wireless
bind_line="mount -o bind $dw $tmp/drun/oneauto-wireless/state"
# boot [WHAT]: oneauto-dirs on a fresh /run (20 s at most), with the data partition's wireless/ as WHAT: none; ok (root's 0700, with
# a file); deep (oneauto's tree, 60 levels); link:TARGET; file; fifo; mode (root's 0750).
boot() {
  rm -rf "${tmp:?}/drun" "${tmp:?}/dp3" && mkdir -p "$tmp/drun" "$tmp/dp3" && : >"$tmp/log"
  case ${1:-none} in
    none) ;;
    ok) mkdir -m 0700 "$dw" && echo keys >"$dw/f" ;;
    deep) mkdir "$dw" && (cd "$dw" && for _ in $(seq 60); do mkdir a && cd a; done && echo planted >f) && chown -R 1001:1001 "$dw" ;;
    link:*) ln -s "${1#link:}" "$dw" ;;
    file) echo planted >"$dw" ;;
    fifo) mkfifo "$dw" ;;
    mode) mkdir -m 0750 "$dw" ;;
  esac
  PATH="$tmp/bin:$PATH" timeout 20 sh "$tmp/dirs" >"$tmp/out" 2>&1 || fail "${1:-none}: oneauto-dirs failed or hung: $(cat "$tmp/out")"
}
# fresh_bound: a verified fresh (or kept) root 0700 directory, bound; never_bound: off, and nothing bound.
bound() { [ ! -L "$dw" ] && [ "$(stat -c '%F %u %a' "$dw")" = 'directory 0 700' ] && grep -qxF "$bind_line" "$tmp/log" && [ ! -e "$tmp/drun/oneauto-wireless/wireless-off" ]; }
unbound() { ! grep -q '^mount ' "$tmp/log" && [ "$(cat "$tmp/drun/oneauto-wireless/wireless-off")" = 'state directory unavailable' ]; }

t=hotspot_moves_between_sessions_only # N-1 (N4): the helper's request moves it to a usable UNII channel, never under a phone
fresh
mkdir -p "$tmp/run/oneauto" && echo 'wireless=on country=IN' >"$tmp/run/oneauto/ui-up"
MOVE=1 PATH="$tmp/bin:$PATH" setsid sh "$tmp/script" ap >"$tmp/out" 2>&1 &
mpid=$!
i=0; until [ -p "$rw/move" ] && [ -e "$rw/ap-ready" ]; do [ $i -lt 100 ] || fail "no move FIFO: $(cat "$tmp/kmsg")"; /bin/sleep 0.05; i=$((i + 1)); done
[ "$(mode "$rw/move")" = "prw--w---- 0 0" ] || fail "the FIFO: $(mode "$rw/move")"
grep -qxF "chgrp net $rw/move" "$tmp/log" || fail "the FIFO is not group net's"
ask() { printf '%s\n' "$1" >"$rw/move"; }
await() { local n=0; until grep -qE "$1" "$tmp/kmsg"; do [ $n -lt 100 ] || fail "no '$1': $(cat "$tmp/kmsg")"; /bin/sleep 0.05; n=$((n + 1)); done; }
# Junk, a DFS channel, a 2.4 GHz one, the channel it is on: nothing moves. Five bytes each, as the helper writes (only
# group net may write; a writer that broke the framing would only break its own moves).
for junk in 'xxxx\n' '5260\n' '2412\n' '5180\n' '$(reb' 'oot)\n'; do printf '%b' "$junk" >"$rw/move"; done
ask 5745
await 'hotspot moving to channel 149'
await 'AP enabled 80 MHz: channel 149'
[ "$(grep -c 'hotspot moving' "$tmp/kmsg")" = 1 ] || fail "junk moved it: $(cat "$tmp/kmsg")"
n=$(grep -c '^hostapd ' "$tmp/log")
conf "$n" | grep -qx channel=149 && conf "$n" | grep -qx vht_oper_centr_freq_seg0_idx=155 && conf "$n" | grep -qxF 'ht_capab=[HT40+][SHORT-GI-20][SHORT-GI-40]' ||
  fail "149 at 80 MHz: $(conf "$n")"
i=0; until [ "$(cat "$rw/ap-ready")" = '10.77.0.1 5745 dc:a6:32:01:1a:2b' ]; do [ $i -lt 100 ] || fail "ap-ready: $(cat "$rw/ap-ready")"; /bin/sleep 0.05; i=$((i + 1)); done
# M1 (security review 0.10.0): one move a minute at most, so a helper gone wrong can't keep the hotspot restarting.
ask 5200
await 'move to 5200 MHz refused: one a minute'
echo '73.00 56.78' >"$tmp/proc/uptime"
ask 5200
await 'hotspot moving to channel 40'
kill -- "-$mpid" 2>/dev/null; wait "$mpid" 2>/dev/null || true
# pre2 (the maintainer's ruling: the router's channel wins): a phone on the hotspot doesn't stop the move (OneAuto ended
# its session first and calls it back); the client's interface still beside the AP does (the helper removes it first).
fresh
mkdir -p "$tmp/run/oneauto" && echo 'wireless=on country=IN' >"$tmp/run/oneauto/ui-up"
STATION=1 MOVE=1 CH149=' (no IR)' PATH="$tmp/bin:$PATH" setsid sh "$tmp/script" ap >"$tmp/out" 2>&1 &
mpid=$!
i=0; until [ -p "$rw/move" ] && [ -e "$rw/ap-ready" ]; do [ $i -lt 100 ] || fail "no move FIFO: $(cat "$tmp/kmsg")"; /bin/sleep 0.05; i=$((i + 1)); done
mkdir -p "$tmp/sys/class/net/wlcli0"
ask 5200
await 'move to 5200 MHz refused: the client interface is still beside the hotspot'
rmdir "$tmp/sys/class/net/wlcli0"
ask 5200
await 'hotspot moving to channel 40'
# L5 (security review 0.12.0): with a phone on it, one move an hour at most.
read -r u _ <"$tmp/proc/uptime" && echo "$((${u%%.*} + 120)).00 56.78" >"$tmp/proc/uptime"
ask 5180
await 'move to 5180 MHz refused: a phone is on the hotspot'
kill -- "-$mpid" 2>/dev/null; wait "$mpid" 2>/dev/null || true
fresh
mkdir -p "$tmp/run/oneauto" && echo 'wireless=on country=IN' >"$tmp/run/oneauto/ui-up"
MOVE=1 CH149=' (no IR)' PATH="$tmp/bin:$PATH" setsid sh "$tmp/script" ap >"$tmp/out" 2>&1 &
mpid=$!
i=0; until [ -p "$rw/move" ] && [ -e "$rw/ap-ready" ]; do [ $i -lt 100 ] || fail "no move FIFO: $(cat "$tmp/kmsg")"; /bin/sleep 0.05; i=$((i + 1)); done
ask 5745
await 'move to 5745 MHz refused: no IR'
[ "$(cat "$rw/ap-ready")" = '10.77.0.1 5180 dc:a6:32:01:1a:2b' ] || fail "ap-ready changed: $(cat "$rw/ap-ready")"
kill -- "-$mpid" 2>/dev/null; wait "$mpid" 2>/dev/null || true
# Without group net (no network helper in the image): the launcher ends as before.
fresh
run
logged 'no move request: the hotspot stays where it is'
[ ! -e "$rw/move" ] || fail "a FIFO left without its group"
echo "ok $t"

t=hotspot_starts_on_the_chosen_networks_channel # pre2: the helper's hint (a frequency alone), with Wi-Fi internet on
# Valid: one of the hotspot's channels iw says is usable here; anything else (garbage, 2.4 GHz, DFS, a channel the
# country forbids, a missing file, a link, internet off) keeps channel 36.
hint() { mkdir -p "$st/net" "$tmp/run/oneauto-late" && rm -f "$st/net/channel" && printf '%b' "$1" >"$st/net/channel" && echo "${2:-on}" >"$tmp/run/oneauto-late/internet"; }
first() { conf 1; }
fresh; hint '5240\n'; run
first | grep -qx channel=48 && first | grep -qx vht_oper_centr_freq_seg0_idx=42 || fail "5240 at 80 MHz: $(first)"
logged "hotspot on channel 48 for Wi-Fi internet's network"
grep -q '^10.77.0.1 5240 ' "$rw/ap-ready" || fail "ap-ready: $(cat "$rw/ap-ready")"
fresh; hint '5825\n'; run
first | grep -qx channel=165 && first | grep -qx vht_oper_centr_freq_seg0_idx=165 || fail "165, 20 MHz only: $(first)"
for bad in 'x\n' '2412\n' '5500\n' '$(reboot)' ''; do
  fresh; hint "$bad"; run
  first | grep -qx channel=36 || fail "'$bad' moved it: $(first)"
done
fresh; hint '5240\n' off; run
first | grep -qx channel=36 || fail "internet off: $(first)"
fresh; hint '5745\n'; CH149=' (no IR)' run
first | grep -qx channel=36 || fail "a channel not usable here: $(first)"
fresh; mkdir -p "$st/net" "$tmp/run/oneauto-late" && echo on >"$tmp/run/oneauto-late/internet" && echo 5240 >"$tmp/x" && ln -s "$tmp/x" "$st/net/channel"; run
first | grep -qx channel=36 || fail "a link was followed: $(first)"
echo "ok $t"

t=dirs_run_and_state_bound # /run/oneauto as before; root's /run directory; root's own state kept and bound
boot ok
[ "$(mode "$tmp/drun/oneauto")" = 'drwxrwxr-x 0 0' ] || fail "/run/oneauto: $(mode "$tmp/drun/oneauto")"
grep -qx "chown root:oneauto $tmp/drun/oneauto" "$tmp/log" || fail "/run/oneauto not oneauto's group: $(cat "$tmp/log")"
[ "$(mode "$tmp/drun/oneauto-wireless")" = 'drwxr-xr-x 0 0' ] || fail "/run/oneauto-wireless: $(mode "$tmp/drun/oneauto-wireless")"
bound || fail "root's state not bound: $(cat "$tmp/log")"
[ "$(cat "$dw/f")" = keys ] || fail "root's own state was replaced"
! grep -q '^mv ' "$tmp/log" || fail "root's own state was moved"
echo "ok $t"

t=dirs_rename_aside_what_isnt_roots # R142a: one rename aside, never walked; then a fresh, checked directory, bound
for what in none deep 'link:/proc/*/root/*/*' 'link:/*/*/*/*/*/*/*/*' "link:/tmp/a b
c" file fifo mode; do
  boot "$what"
  bound || fail "$what: no verified fresh directory bound: $(cat "$tmp/log"); $(ls -la "$tmp/dp3")"
  [ -z "$(ls -A "$dw")" ] || fail "$what: something kept in the fresh directory"
  case $what in
    none) [ ! -e "$dw.bad.0" ] || fail "none: something moved aside" ;;
    link:*) [ "$(readlink "$dw.bad.0")" = "${what#link:}" ] || fail "$what: the link was not moved aside as it was" ;;
    deep) [ "$(cat "$dw.bad.0/$(printf 'a/%.0s' $(seq 60))f")" = planted ] || fail "deep: the tree was not moved aside whole" ;;
    *) [ -e "$dw.bad.0" ] || [ -L "$dw.bad.0" ] || fail "$what: not moved aside" ;;
  esac
done
# The aside name taken (oneauto planted wireless.bad.0): the next free one.
boot file
rm -rf "$dw" && echo planted >"$dw" && echo old >"$dw.bad.0" && rm -rf "$tmp/drun" && mkdir "$tmp/drun" && : >"$tmp/log"
PATH="$tmp/bin:$PATH" timeout 20 sh "$tmp/dirs" >"$tmp/out" 2>&1
bound && [ "$(cat "$dw.bad.1")" = planted ] && [ "$(cat "$dw.bad.0")" = old ] || fail "the next aside name: $(ls -la "$tmp/dp3")"
echo "ok $t"

t=dirs_fail_closed # R142a: a rename or a bind that fails: nothing bound, and wireless off. L12: all ten aside names
# taken (an earlier OneAuto planted them) is no longer off for good: a random name, one more at most a boot.
boot file
rm -rf "$tmp/drun" && mkdir "$tmp/drun" && : >"$tmp/log"
echo planted >"$dw.bad.0" 2>/dev/null; rm -rf "$dw" && echo planted >"$dw"
for n in 0 1 2 3 4 5 6 7 8 9; do echo x >"$dw.bad.$n"; done
PATH="$tmp/bin:$PATH" timeout 20 sh "$tmp/dirs" >"$tmp/out" 2>&1 || fail "exited non-zero"
bound || fail "all ten aside names taken, and not bound: $(cat "$tmp/log")"
moved=$(find "$tmp/dp3" -maxdepth 1 -name 'wireless.bad.*-*-*-*-*' | head -n 1)
[ -n "$moved" ] && [ "$(cat "$moved")" = planted ] || fail "the planted file was not moved to a random name: $(ls "$tmp/dp3")"
for n in 0 1 2 3 4 5 6 7 8 9; do [ "$(cat "$dw.bad.$n")" = x ] || fail "wireless.bad.$n was touched"; done
FAIL_MV=1 boot 'link:/tmp'
unbound || fail "a failed rename, yet bound: $(cat "$tmp/log")"
[ "$(readlink "$dw")" = /tmp ] || fail "the link was touched"
FAIL_BIND=1 boot none
grep -qxF "$bind_line" "$tmp/log" && [ "$(cat "$tmp/drun/oneauto-wireless/wireless-off")" = 'state directory unavailable' ] ||
  fail "a failed bind: no reason for Home"
echo "ok $t"

t=dirs_at_sysinit_before_oneauto # R138: in both inittabs, before oneauto-dev-perms and before OneAuto starts
i=$ov/etc/inittab
d=$(grep -n '^::sysinit:/usr/sbin/oneauto-dirs$' "$i" | cut -d: -f1)
[ -n "$d" ] || fail "no sysinit oneauto-dirs line: $(grep sysinit "$i")"
[ "$d" -gt "$(grep -n '^::sysinit:/bin/mount -a$' "$i" | cut -d: -f1)" ] || fail "oneauto-dirs before the data partition is mounted"
[ "$d" -lt "$(grep -n '^::sysinit:/usr/sbin/oneauto-dev-perms$' "$i" | cut -d: -f1)" ] || fail "oneauto-dirs after oneauto-dev-perms"
[ "$d" -lt "$(grep -n 'respawn:/usr/bin/oneauto-run$' "$i" | cut -d: -f1)" ] || fail "oneauto-dirs after OneAuto"
# Dev's inittab is the car's lines then inittab.dev's (post-build.sh): the same order; inittab.dev runs nothing as oneauto
# at sysinit.
! grep -E '^[^#]*::sysinit:.*(oneauto-run|chpst|setpriv)' "$i" $board/inittab.dev || fail "a sysinit line runs something as oneauto"
# R142a: no sysinit script that looks at the data partition globs (set -f) or parses ls.
grep -qx 'set -f' "$dirs" || fail "oneauto-dirs globs"
! grep -q 'ls -n' "$dirs" || fail "oneauto-dirs parses ls"
grep -F '/var/lib/oneauto/dropbear' $board/inittab.dev | grep -q "sh -c 'set -f; " || fail "inittab.dev's key line globs"
! grep -F '/var/lib/oneauto/dropbear' $board/inittab.dev | grep -q 'ls -n' || fail "inittab.dev's key line parses ls"
echo "ok $t"
