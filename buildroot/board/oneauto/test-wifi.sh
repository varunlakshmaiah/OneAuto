#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests oneauto-wifi (the dev image's Wi-Fi from wifi.txt) with stubs: mount puts a stand-in p1 directory at the mount
# point; sleep makes OneAuto's ui-up, and later oneauto-modules' modules-ready; ip, iw, modprobe, wpa_supplicant and
# udhcpc log their arguments. The script's paths are rewritten to stand-ins.
# QEMU has no Wi-Fi, so tools/qemu-smoke.sh dev checks only the config it writes; the radio is a hardware check.
# Every network name and password here is made up; none may reach a log, the output or the status (R104).
# shellcheck disable=SC2016,SC2015,SC2012  # the stubs' $... expand when they run; A && B || fail; ls of known names
set -euo pipefail
cd "$(dirname "$0")/../../.."
script=buildroot/board/oneauto/oneauto-wifi
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
t=setup
fail() { echo "FAIL $t: $*" >&2; exit 1; }
[ -x "$script" ] || fail "$script missing or not executable"
grep -q '^#!/bin/sh' "$script" || fail "not a /bin/sh script"
paths='kmsg=/dev/kmsg run=/run dev=/dev sys=/sys wait=0.5 tick=5 scans=3'
[ "$(grep -cxF "$paths" "$script")" = 1 ] || fail "the script's paths line is not '$paths'"
sed -e "s|^$paths\$|kmsg=$tmp/kmsg run=$tmp/run dev=$tmp/dev sys=$tmp/sys wait=0 tick=1 scans=2|" \
  -e "s|/usr/share/udhcpc/default.script|$tmp/bin/default.script|" "$script" >"$tmp/script"

mkdir "$tmp/bin"
cat >"$tmp/bin/mount" <<EOF
#!/bin/sh
echo "mount \$*" >>$tmp/log
rmdir "\$6" && ln -s $tmp/p1 "\$6"
EOF
printf '#!/bin/sh\necho "umount $*" >>%s/log; rm "$1" && mkdir "$1"\n' "$tmp" >"$tmp/bin/umount"
# OneAuto's ui-up shows up after the third sleep (never with NO_UI_UP).
cat >"$tmp/bin/sleep" <<EOF
#!/bin/sh
echo "sleep \$*" >>$tmp/log
[ -n "\${NO_UI_UP:-}" ] || [ "\$(grep -c ^sleep $tmp/log)" -lt 3 ] || { mkdir -p $tmp/run/oneauto; : >$tmp/run/oneauto/ui-up; }
# R142: oneauto-modules' modules-ready, at the second sleep after p1 is read (never with NO_READY).
[ -n "\${NO_READY:-}" ] || [ "\$(sed '1,/^umount /d' $tmp/log | grep -c ^sleep)" -lt 2 ] || { mkdir -p $tmp/run/oneauto-late; : >$tmp/run/oneauto-late/modules-ready; }
EOF
for c in ip wpa_supplicant udhcpc default.script modprobe; do printf '#!/bin/sh\necho "%s $*" >>%s/log\n' "$c" "$tmp" >"$tmp/bin/$c"; done
printf '#!/bin/sh\n' >"$tmp/bin/flock"
# iw logs too; "scan dump" prints $tmp/scan, and IW_RC fails the rest.
cat >"$tmp/bin/iw" <<EOF
#!/bin/sh
echo "iw \$*" >>$tmp/log
[ "\$*" != "dev wlan0 scan dump" ] || { cat $tmp/scan; exit 0; }
[ -z "\${IW_RC:-}" ] || { echo "command failed: No such file or directory (-2)" >&2; exit "\$IW_RC"; }
EOF
chmod +x "$tmp/bin/"*

# card WIFI_TXT [wlan0]: p1 holding wifi.txt with WIFI_TXT (none if "-"); with wlan0, the chip is up.
card() {
  rm -rf "${tmp:?}/p1" "$tmp/run" "${tmp:?}/dev" "$tmp/sys" "$tmp/log" "$tmp/kmsg" && mkdir -p "$tmp/p1" "$tmp/run" "$tmp/dev" "$tmp/sys/bus/sdio/devices"
  : >"$tmp/dev/mmcblk0p1" && : >"$tmp/log" && : >"$tmp/kmsg"
  [ "$1" = - ] || printf '%b' "$1" >"$tmp/p1/wifi.txt"
  if [ "${2:-}" = wlan0 ]; then mkdir -p "$tmp/sys/class/net/wlan0"; fi
}
run() { PATH="$tmp/bin:$PATH" sh "$tmp/script" "$@" >"$tmp/out" 2>&1 || fail "exited non-zero: $(cat "$tmp/out")"; }
conf=$tmp/run/wpa_supplicant.conf st=$tmp/run/oneauto-wifi-status
want() { [ "$(cat "$conf")" = "$(printf '%b' "$1")" ] || fail "wpa_supplicant.conf: $(cat "$conf")"; }
status_is() { [ "$(cat "$st" 2>/dev/null)" = "$1" ] || fail "status '$(cat "$st" 2>/dev/null)', not '$1'"; }
# wait_status S: the watcher runs in the background; up to 5 s for it.
wait_status() { local i=0; while [ "$(cat "$st" 2>/dev/null)" != "$1" ] && [ $i -lt 50 ]; do /bin/sleep 0.1; i=$((i + 1)); done; status_is "$1"; }
hex() { printf '%s' "$1" | od -An -v -tx1 | tr -d ' \n'; }
# secret VALUE...: in no log, no output, no status and no kernel-log line.
secret() { local s; for s; do ! grep -rqF -- "$s" "$tmp/log" "$tmp/kmsg" "$tmp/out" "$st" 2>/dev/null || fail "'$s' was logged: $(cat "$tmp/kmsg")"; done; }

t=writes_config_after_ui_up # a Mac or Windows file: CRLF, a BOM, a space in the SSID, a quote in the psk
card '\357\273\277ssid=Home Net 5G\r\npsk=pa"ss word\r\ncountry=gb\r\n' wlan0
run
want "country=GB\ndisable_btm=1\nnetwork={\n\tssid=$(hex 'Home Net 5G')\n\tscan_ssid=1\n\tpsk=\"pa\"ss word\"\n}"
[ "$(ls -l "$conf" | cut -c1-10)" = -rw------- ] || fail "wpa_supplicant.conf is not 0600: $(ls -l "$conf")"
[ "$(grep -m1 -v '^sleep' "$tmp/log")" = "mount -t vfat -o ro,nodev,nosuid,noexec,umask=077 $tmp/dev/mmcblk0p1 $tmp/run/oneauto-wifi" ] ||
  fail "read p1 before ui-up, or not read-only: $(cat "$tmp/log")"
[ "$(sed '/^mount /q' "$tmp/log" | grep -c '^sleep ')" = 3 ] || fail "did not wait for ui-up: $(cat "$tmp/log")"
grep -qx "umount $tmp/run/oneauto-wifi" "$tmp/log" && [ ! -e "$tmp/run/oneauto-wifi" ] || fail "p1 left mounted"
grep -qx 'ip link set wlan0 up' "$tmp/log" || fail "wlan0 not brought up"
grep -qx "udhcpc -b -A 3 -i wlan0 -s /usr/sbin/oneauto-wifi -x hostname:oneauto" "$tmp/log" || fail "udhcpc: $(cat "$tmp/log")"
# wpa_supplicant runs in the foreground, piped to the watcher, which reports when it stops (the stub stops at once).
wait_status 'wpa_supplicant stopped'
grep -qx "wpa_supplicant -i wlan0 -D nl80211 -c $conf" "$tmp/log" || fail "wpa_supplicant: $(cat "$tmp/log")"
grep -qx 'oneauto-wifi: joining the network in wifi.txt on wlan0; Diagnostics shows the address' "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
grep -qx 'oneauto-wifi: status: starting' "$tmp/kmsg" && grep -qx 'oneauto-wifi: status: scanning' "$tmp/kmsg" || fail "statuses: $(cat "$tmp/kmsg")"
secret 'pa"ss word' 'Home Net'
echo "ok $t"

t=reloads_regulatory_db # R104: regulatory.db is read again before the join
card 'ssid=Lab\npsk=secret123\n' wlan0
run
[ "$(grep -n '^iw reg reload$' "$tmp/log" | cut -d: -f1)" -lt "$(grep -n '^ip link set wlan0 up$' "$tmp/log" | cut -d: -f1)" ] ||
  fail "no iw reg reload before the join: $(cat "$tmp/log")"
grep -qx 'oneauto-wifi: regulatory.db loaded' "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
card 'ssid=Lab\npsk=secret123\n' wlan0
IW_RC=1 run
grep -qx 'oneauto-wifi: regulatory.db not loaded: command failed: No such file or directory (-2)' "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
grep -q '^udhcpc' "$tmp/log" || fail "a regulatory.db failure stopped the join"
echo "ok $t"

t=quotes_hex_psk_and_open # quotes around a whole value go; a 64-digit hex psk is the raw key; no psk is open
card 'ssid="Cafe"\npsk="secret123"\n' wlan0
run
want "disable_btm=1\nnetwork={\n\tssid=$(hex Cafe)\n\tscan_ssid=1\n\tpsk=\"secret123\"\n}"
k=0123456789abcdef0123456789abcdef0123456789ABCDEF0123456789abcdef
card "ssid=Lab\npsk=$k" wlan0
run
want "disable_btm=1\nnetwork={\n\tssid=$(hex Lab)\n\tscan_ssid=1\n\tpsk=$k\n}"
secret "$k"
card 'ssid=Open\n' wlan0
run
want "disable_btm=1\nnetwork={\n\tssid=$(hex Open)\n\tscan_ssid=1\n\tkey_mgmt=NONE\n}"
echo "ok $t"

t=textedit_quirks # R104: trailing spaces, spaces around =, comments, blank lines, smart quotes (noted in the status)
card '# my bench\r\n\r\n  ssid = \342\200\234Test Net\342\200\235  \r\npsk=\342\200\230made up pw\342\200\231\t\r\ncountry=in \r\n' wlan0
run
want "country=IN\ndisable_btm=1\nnetwork={\n\tssid=$(hex 'Test Net')\n\tscan_ssid=1\n\tpsk=\"made up pw\"\n}"
grep -qx 'oneauto-wifi: wifi.txt: smart quotes removed' "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
grep -qx 'oneauto-wifi: status: scanning (smart quotes removed)' "$tmp/kmsg" || fail "statuses: $(cat "$tmp/kmsg")"
secret 'Test Net' 'made up pw'
echo "ok $t"

t=bad_wifi_txt_starts_nothing # the reason and line are logged, the status names the line, never a value
for c in 'psk=secret123\n|no ssid= line|(no ssid= line)' \
  'ssid=a\npsk=short7!\n|line 2: psk= must be 8 to 63 characters, or 64 hex digits|(line 2)' \
  'ssid=a\npsk=secret123\ncountry=GBR\n|line 3: country= must be two letters, such as GB or IN|(line 3)' \
  'ssid=123456789012345678901234567890123\npsk=secret123\n|line 1: the ssid is over 32 bytes|(line 1)' \
  '{\\\\rtf1\\\\ansi secret123\n|line 1: not name=value (is wifi.txt plain text?)|(line 1)' \
  'ssid=a\npasword=secret123\n|line 2: not ssid=, psk= or country=|(line 2)'; do
  w=${c#*|}
  card "${c%%|*}" wlan0
  run
  [ ! -e "$conf" ] || fail "a config from a bad wifi.txt: ${c%%|*}"
  grep -qxF "oneauto-wifi: wifi.txt: ${w%|*}; no Wi-Fi" "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg"), not '${w%|*}'"
  status_is "wifi.txt unreadable ${w#*|}"
  ! grep -qE '^(wpa_supplicant|udhcpc|ip|iw) ' "$tmp/log" || fail "started the network: $(cat "$tmp/log")"
  secret short7! secret123
done
echo "ok $t"

t=no_wifi_txt # the usual dev boot: one read-only look
card - wlan0
echo old >"$conf"
run
[ ! -e "$conf" ] || fail "an old config is left"
grep -qx "oneauto-wifi: no wifi.txt on $tmp/dev/mmcblk0p1; no Wi-Fi" "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
status_is 'no wifi.txt'
! grep -qE '^(wpa_supplicant|udhcpc|ip) ' "$tmp/log" || fail "started the network"
echo "ok $t"

t=oneauto_ap_steps_aside # R127: oneauto-ap on p1 gives the radio to wireless AA's AP (oneauto-wireless): no client
card 'ssid=Lab\npsk=secret123\n' wlan0
: >"$tmp/p1/oneauto-ap"
run
! grep -qE '^(modprobe|iw|ip|wpa_supplicant|udhcpc) ' "$tmp/log" || fail "a client step: $(cat "$tmp/log")"
[ ! -e "$conf" ] || fail "wpa_supplicant.conf written"
grep -qx "umount $tmp/run/oneauto-wifi" "$tmp/log" && [ ! -e "$tmp/run/oneauto-wifi" ] || fail "p1 left mounted"
grep -qx "oneauto-wifi: oneauto-ap on $tmp/dev/mmcblk0p1: the radio is wireless AA's access point; no Wi-Fi client" "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
status_is "off (oneauto-ap: wireless AA's access point)"
# An AP test window's mark (oneauto-ap-test took its file off p1 at sysinit): the same.
card 'ssid=Lab\npsk=secret123\n' wlan0
mkdir -p "$tmp/run" && echo 3 >"$tmp/run/oneauto-ap-test"
run
! grep -qE '^(modprobe|iw|ip|wpa_supplicant|udhcpc) ' "$tmp/log" || fail "a client step in an AP test window: $(cat "$tmp/log")"
echo "ok $t"

t=no_wlan0_waits_for_modules_ready # R142: oneauto-modules loads the Wi-Fi modules; this waits for them, then gives up
card 'ssid=Lab\npsk=secret123\n'
run
! grep -q '^modprobe ' "$tmp/log" || fail "oneauto-wifi loaded a module itself: $(grep '^modprobe ' "$tmp/log")"
w=$(sed -n '/^cfg80211$/,/^bcm2835-mmc$/p' buildroot/board/oneauto/rootfs-overlay/etc/oneauto/modules | tr '\n' ' ')
[ "$w" = 'cfg80211 brcmutil brcmfmac brcmfmac-cyw bcm2835-mmc ' ] || fail "etc/oneauto/modules' Wi-Fi modules: $w"
grep -qF "load ${w% }" buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-modules || fail "oneauto-modules does not load them"
[ -e "$tmp/run/oneauto-late/modules-ready" ] || fail "did not wait for modules-ready: $(cat "$tmp/log")"
# cfg80211 is in by modules-ready: regulatory.db is read again after it.
[ "$(sed -n '/^umount /,$p' "$tmp/log" | grep -c '^sleep ')" -ge 2 ] && grep -q '^iw reg reload$' "$tmp/log" ||
  fail "iw reg reload before modules-ready: $(cat "$tmp/log")"
[ -f "$conf" ] || fail "no config"
grep -qx 'oneauto-wifi: wpa_supplicant.conf written, but there is no wlan0 (QEMU has no Wi-Fi)' "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
status_is 'no Wi-Fi chip'
! grep -qE '^(wpa_supplicant|udhcpc) ' "$tmp/log" || fail "started wpa_supplicant without wlan0"
echo "ok $t"

t=no_modules_ready_goes_on # 30 s for oneauto-modules, then on: the chip may be there anyway
card 'ssid=Lab\npsk=secret123\n'
NO_READY=1 run
grep -qx 'oneauto-wifi: no modules-ready from oneauto-modules in 30 s; going on' "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
[ "$(sed -n '/^umount /,$p' "$tmp/log" | grep -c '^sleep ')" = 80 ] || fail "not 60 polls for modules-ready and 20 for wlan0: $(cat "$tmp/log")"
status_is 'no Wi-Fi chip'
echo "ok $t"

t=no_ui_up_goes_on # a OneAuto that never draws: 30 s, then Wi-Fi anyway, for SSH
card 'ssid=Lab\npsk=secret123\n' wlan0
NO_UI_UP=1 run
n=$(sed '/^mount /q' "$tmp/log" | grep -c '^sleep ' || true)
[ "$n" = 60 ] || fail "waited $n times"
grep -qx 'oneauto-wifi: no ui-up from OneAuto in 30 s; going on' "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
grep -qx 'ip link set wlan0 up' "$tmp/log" || fail "wlan0 not brought up"
echo "ok $t"

t=udhcpc_script_writes_the_address # for Diagnostics (diagnostics.rs reads /run/oneauto-ip and the status)
card -
interface=wlan0 ip=192.168.1.23 run bound
[ "$(cat "$tmp/run/oneauto-ip")" = 'wlan0 192.168.1.23' ] || fail "oneauto-ip: $(cat "$tmp/run/oneauto-ip")"
grep -qx 'default.script bound' "$tmp/log" || fail "Buildroot's script did not run"
grep -qx 'oneauto-wifi: wlan0 has 192.168.1.23' "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
status_is 'connected 192.168.1.23'
interface=wlan0 ip=192.168.1.24 run renew
[ "$(cat "$tmp/run/oneauto-ip")" = 'wlan0 192.168.1.24' ] || fail "renew: $(cat "$tmp/run/oneauto-ip")"
status_is 'connected 192.168.1.24'
interface=wlan0 run deconfig
[ ! -e "$tmp/run/oneauto-ip" ] || fail "the address is left after deconfig"
# oneauto-usb's line (the USB-C link) stays through all three.
echo 'usb0 10.55.0.1' >"$tmp/run/oneauto-ip"
interface=wlan0 ip=192.168.1.23 run bound
[ "$(cat "$tmp/run/oneauto-ip")" = "$(printf 'usb0 10.55.0.1\nwlan0 192.168.1.23')" ] || fail "with usb0: $(cat "$tmp/run/oneauto-ip")"
interface=wlan0 ip=192.168.1.24 run renew
[ "$(cat "$tmp/run/oneauto-ip")" = "$(printf 'usb0 10.55.0.1\nwlan0 192.168.1.24')" ] || fail "renew with usb0: $(cat "$tmp/run/oneauto-ip")"
interface=wlan0 run deconfig
[ "$(cat "$tmp/run/oneauto-ip")" = 'usb0 10.55.0.1' ] || fail "deconfig with usb0: $(cat "$tmp/run/oneauto-ip")"
! grep -q mount "$tmp/log" || fail "the udhcpc script read p1"
grep -qF 'IP_PATH: &str = "run/oneauto-ip"' crates/oneauto/src/diagnostics.rs || fail "Diagnostics reads another file"
grep -qF 'WIFI_PATH: &str = "run/oneauto-wifi-status"' crates/oneauto/src/diagnostics.rs || fail "Diagnostics does not read the status"
echo "ok $t"

# watch LINES...: the watcher on wpa_supplicant-like lines (each "\n"-ended), for the made-up network $net.
net='Test Net' b='0a:1b:2c:3d:4e:5f'
watch() {
  card -
  printf 'network={\n\tssid=%s\n\tscan_ssid=1\n\tpsk="made up pw"\n}\n' "$(hex "$(printf '%b' "$net")")" >"$conf"
  [ -z "${IP:-}" ] || echo "wlan0 $IP" >"$tmp/run/oneauto-ip"
  printf '%b' "$@" | PATH="$tmp/bin:$PATH" sh "$tmp/script" watch >"$tmp/out" 2>&1 || fail "watch exited non-zero: $(cat "$tmp/out")"
}
try="wlan0: Trying to associate with $b (SSID='$net' freq=2437 MHz)\n"

t=watch_connects_and_turns_power_save_off # R104
watch "Successfully initialized wpa_supplicant\n$try" "wlan0: Associated with $b\n" \
  "wlan0: CTRL-EVENT-CONNECTED - Connection to $b completed [id=0 id_str=]\n"
status_is 'connected (getting an address)'
grep -qx 'iw dev wlan0 set power_save off' "$tmp/log" || fail "power save left on: $(cat "$tmp/log")"
grep -qx 'oneauto-wifi: power save off' "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
grep -qx 'oneauto-wifi: status: associating' "$tmp/kmsg" || fail "statuses: $(cat "$tmp/kmsg")"
secret "$net" 'made up pw'
# A join with the lease still held shows the address at once; a drop then goes back to scanning.
IP=10.0.0.5 watch "$try" "wlan0: CTRL-EVENT-CONNECTED - Connection to $b completed\n"
status_is 'connected 10.0.0.5'
# The USB-C link's line first: Wi-Fi's own address still.
card -; printf 'network={\n}\n' >"$conf"; printf 'usb0 10.55.0.1\nwlan0 10.0.0.6\n' >"$tmp/run/oneauto-ip"
printf 'wlan0: CTRL-EVENT-CONNECTED - x\n' | PATH="$tmp/bin:$PATH" sh "$tmp/script" watch >"$tmp/out" 2>&1 || fail "watch: $(cat "$tmp/out")"
status_is 'connected 10.0.0.6'
IP=10.0.0.5 watch "wlan0: CTRL-EVENT-CONNECTED - x\n" "wlan0: CTRL-EVENT-DISCONNECTED bssid=$b reason=4 locally_generated=0\n"
status_is scanning
grep -qx 'oneauto-wifi: disconnected (reason 4)' "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
echo "ok $t"

t=watch_wrong_password # R104: the 4-way handshake failing, WRONG_KEY, or a handshake timeout (reason 15)
for l in "wlan0: WPA: 4-Way Handshake failed - pre-shared key may be incorrect\n" \
  "wlan0: CTRL-EVENT-SSID-TEMP-DISABLED id=0 ssid=\"$net\" auth_failures=1 duration=10 reason=WRONG_KEY\n" \
  "wlan0: CTRL-EVENT-DISCONNECTED bssid=$b reason=15\n"; do
  # wpa_supplicant tries again and again; the status stays.
  watch "$try" "$l" "$try"
  status_is 'wrong password'
  secret "$net" 'made up pw'
done
echo "ok $t"

t=watch_cant_join # a refusal says its status code, a drop while joining its reason, a stop its exit status
watch "$try" "wlan0: CTRL-EVENT-ASSOC-REJECT bssid=$b status_code=17\n"
status_is "can't join (status 17)"
watch "$try" "wlan0: CTRL-EVENT-DISCONNECTED bssid=$b reason=3 locally_generated=1\n"
status_is "can't join (reason 3)"
# A field that isn't a plain word is not echoed (it could be part of an SSID).
watch "$try" "wlan0: CTRL-EVENT-ASSOC-REJECT bssid=$b status_code=$net\n"
status_is "can't join (status ?)"
watch "wlan0: CTRL-EVENT-SSID-TEMP-DISABLED id=0 ssid=\"$net\" auth_failures=2 duration=20 reason=CONN_FAILED\n"
grep -qx 'oneauto-wifi: wpa_supplicant paused the network (reason CONN_FAILED)' "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
watch '@exit 255\n'
status_is 'wpa_supplicant stopped'
grep -qx 'oneauto-wifi: wpa_supplicant stopped (255)' "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
secret "$net"
echo "ok $t"

# bss SSID SUITES: one BSS of iw's scan dump, SSID as iw prints it; SUITES "" is an open network.
bss() {
  printf 'BSS %s(on wlan0)\n\tfreq: 2437\n\tSSID: %s\n' "$b" "$1"
  [ -z "$2" ] || printf '\tRSN:\t * Version: 1\n\t\t * Group cipher: CCMP\n\t\t * Authentication suites: %s\n' "$2"
}
t=watch_scan_view # R104: after the ticks with no join, iw's scan dump says why, by the SSID in hex
for c in "Other|PSK|network not found" "$net|SAE|network is WPA3-only (this image does WPA2)" \
  "$net|PSK SAE|scanning" "$net|IEEE 802.1X|network needs an 802.1X login (not supported)" \
  "$net||network is open: leave psk= out of wifi.txt" '\x20Test Net|PSK|network not found'; do
  { bss Neighbour PSK; bss "$(cut -d'|' -f1 <<<"$c")" "$(cut -d'|' -f2 <<<"$c")"; } >"$tmp/scan"
  watch '@tick\n' '@tick\n'
  status_is "$(cut -d'|' -f3 <<<"$c")"
  grep -qx 'iw dev wlan0 scan dump' "$tmp/log" || fail "no scan dump"
  secret "$net"
done
# One tick is not enough, and a join in progress is not second-guessed.
bss Other PSK >"$tmp/scan"
watch '@tick\n'
! grep -q 'scan dump' "$tmp/log" || fail "looked after one tick"
watch "$try" '@tick\n@tick\n@tick\n'
status_is associating
# iw escapes a leading or trailing space and non-ASCII bytes as \xNN; the hex compare decodes them.
net=' Caf\303\251 '
bss '\x20Caf\xc3\xa9\x20' SAE >"$tmp/scan"
watch '@tick\n@tick\n'
status_is 'network is WPA3-only (this image does WPA2)'
echo "ok $t"
