#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests oneauto-power (power requests and the clock, as root; docs/design/power-clock.md) with stubs: date keeps a stand-in
# kernel clock in $tmp/now (and the image's build time in $tmp/floor), hwclock reads $tmp/rtc, setpriv checks it drops
# to oneauto and runs the rest, sleep logs (and makes the RTC's node after its third call with RTC_LATE), and chgrp,
# chown, ntpd, poweroff and reboot log their arguments. The script's paths line is rewritten to stand-ins.
# oneauto-modules starts it after ui-up and the late modules (test-modules.sh), so each run here is that moment.
# shellcheck disable=SC2016,SC2015,SC2010  # the stubs' $... expand when they run; A && B || fail; ls of /proc's links
set -euo pipefail
cd "$(dirname "$0")/../../.."
script=buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-power
tmp=$(mktemp -d)
pid=''
stop() { [ -z "$pid" ] || kill -- "-$pid" 2>/dev/null || true; pid=''; }
trap 'stop; rm -rf "$tmp"' EXIT
t=setup
fail() { echo "FAIL $t: $*" >&2; [ ! -f "$tmp/log" ] || sed 's/^/  log: /' "$tmp/log" >&2; [ ! -f "$tmp/kmsg" ] || sed 's/^/  kmsg: /' "$tmp/kmsg" >&2; exit 1; }
[ -x "$script" ] || fail "$script missing or not executable"
grep -q '^#!/bin/sh' "$script" || fail "not a /bin/sh script"
paths='kmsg=/dev/kmsg run=/run dev=/dev sys=/sys etc=/etc proc=/proc data=/var/lib/oneauto share=/usr/share/oneauto wait=0.5'
[ "$(grep -cxF "$paths" "$script")" = 1 ] || fail "the script's paths line is not '$paths'"
# The helpers' binaries from $tmp/sbin (none there but in the H1 test below).
sed -e "s|^$paths\$|kmsg=$tmp/kmsg run=$tmp/run dev=$tmp/dev sys=$tmp/sys etc=$tmp/etc proc=$tmp/proc data=$tmp/data share=$tmp/share wait=0|" \
  -e "s|/usr/sbin/oneauto-|$tmp/sbin/oneauto-|g" "$script" >"$tmp/script"

mkdir "$tmp/bin"
cat >"$tmp/bin/date" <<EOF
#!/bin/sh
echo "date \$*" >>$tmp/log
case "\$*" in
  '+%s') cat $tmp/now ;;
  '-r '*' +%s') cat $tmp/floor ;;
  '-u -s @'*) echo "\${3#@}" >$tmp/now ;;
  *) echo 2026-11-29T08:30:00Z ;;
esac
EOF
cat >"$tmp/bin/hwclock" <<EOF
#!/bin/sh
echo "hwclock \$*" >>$tmp/log
[ "\$1" != -s ] || { [ -s $tmp/rtc ] && cp $tmp/rtc $tmp/now; }
EOF
cat >"$tmp/bin/setpriv" <<EOF
#!/bin/sh
echo "setpriv \$*" >>$tmp/log
case "\$1 \$2 \$3 \$4" in '--nnp chpst -u oneauto:oneauto' | '--nnp chpst -u sensors:sensors' | '--nnp chpst -u radio:radio' | '--nnp chpst -u btaudio:btaudio' | '--nnp chpst -u mediad:mediad' | '--nnp chpst -u maps:maps' | '--nnp chpst -u speech:speech' | '--nnp chpst -u navd:oneauto') ;; '--nnp chpst -u obd:obd') exit 0 ;; *) exit 99 ;; esac
shift 4
exec "\$@"
EOF
cat >"$tmp/bin/sleep" <<EOF
#!/bin/sh
echo "sleep \$*" >>$tmp/log
[ -z "\${RTC_LATE:-}" ] || [ "\$(grep -c ^sleep $tmp/log)" -lt 3 ] || : >$tmp/dev/rtc0
/bin/sleep 0.01
EOF
# pidof: oneauto is "running" while $tmp/oneauto-up exists (the fan's backstop); nothing else is.
cat >"$tmp/bin/pidof" <<EOF
#!/bin/sh
[ "\$1" = oneauto ] && [ -e $tmp/oneauto-up ]
EOF
for c in chgrp chown ntpd poweroff reboot mount umount sync; do printf '#!/bin/sh\necho "%s $*" >>%s/log\n' "$c" "$tmp" >"$tmp/bin/$c"; done
chmod +x "$tmp/bin/"*

# card [SAVED]: a fresh stand-in system, the kernel at 1000 s (no RTC, no restore yet), built at 1780000000, the data partition's
# clock holding SAVED (none if absent), no RTC and no PWM.
card() {
  stop
  rm -rf "${tmp:?}/run" "${tmp:?}/dev" "${tmp:?}/sys" "${tmp:?}/etc" "${tmp:?}/data" "${tmp:?}/rtc" "${tmp:?}/proc" && : >"$tmp/log" && : >"$tmp/kmsg"
  mkdir -p "$tmp/run" "$tmp/dev" "$tmp/sys" "$tmp/etc" "$tmp/data" "$tmp/proc" && echo '500.25 900.00' >"$tmp/proc/uptime"
  echo 1000 >"$tmp/now" && echo 1780000000 >"$tmp/floor"
  : >"$tmp/etc/os-release"
  [ $# = 0 ] || printf '%b' "$1" >"$tmp/data/clock"
}
# start [ARG]: the script in its own process group, until stop; or, with an ntpd event, once.
start() {
  if [ $# = 1 ]; then PATH="$tmp/bin:$PATH" sh "$tmp/script" "$1" >"$tmp/out" 2>&1 || fail "exited non-zero: $(cat "$tmp/out")"; return; fi
  PATH="$tmp/bin:$PATH" setsid sh "$tmp/script" >"$tmp/out" 2>&1 &
  pid=$!
}
# await TEXT: up to 5 s for a kernel-log line with TEXT.
await() { local i=0; until grep -qF -- "$1" "$tmp/kmsg"; do [ $i -lt 100 ] || fail "no '$1' in the kernel log"; /bin/sleep 0.05; i=$((i + 1)); done; }
state_is() { await "clock from $1"; [ "$(cat "$tmp/run/oneauto-clock")" = "$1" ] || fail "state '$(cat "$tmp/run/oneauto-clock")', not '$1'"; }
# ask BYTE: what OneAuto writes into the FIFO.
ask() { printf '%s' "$1" >"$tmp/run/oneauto-power/request"; }

t=started_late_restores_the_saved_time # forward from the kernel's 1000 s, never before the build
# R142: oneauto-modules starts it after ui-up and the late modules; it waits for nothing of the kind itself.
! grep -qE '^[^#]*(ui-up|modules_disabled)' "$script" || fail "the helper waits for ui-up or the lock itself"
grep -qx '"$sbin/oneauto-power" &' buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-modules || fail "oneauto-modules does not start it"
card '1795941000\n'
start
state_is saved
await ready
[ "$(cat "$tmp/now")" = 1795941000 ] || fail "the clock is at $(cat "$tmp/now")"
! grep -q '^sleep ' "$tmp/log" || fail "slept with no RTC: $(grep '^sleep' "$tmp/log")"
grep -qxF "setpriv --nnp chpst -u oneauto:oneauto head -c 16 $tmp/data/clock" "$tmp/log" || fail "the data partition's file not read as oneauto, 16 bytes"
grep -qx 'date -u -s @1795941000' "$tmp/log" || fail "no date -s"
[ "$(stat -c %a "$tmp/run/oneauto-clock")" = 644 ] || fail "the state file is not 0644"
echo "ok $t"

t=never_sets_the_clock_back # the kernel already past the saved time (a restart of this helper, say)
card '1795941000\n'
echo 1795950000 >"$tmp/now"
start
state_is saved
! grep -q '^date -u -s' "$tmp/log" || fail "the clock was set"
echo "ok $t"

t=bad_saved_files_give_the_build_time # oneauto's file: anything but 1 to 10 digits before 2100 is no time
for bad in 'abc' '-1795941000' '17959410000' '4102444801' '' '1795941000 x' '\377\376' '1795941000\n1' '0x6a'; do
  card "$bad"
  start
  state_is none
  grep -qx 'date -u -s @1780000000' "$tmp/log" || fail "'$bad': not the build time"
done
card
start
state_is none
echo "ok $t"

t=saved_file_regular_and_read_within_2_s # R143: a FIFO, a link or a directory at the data partition's clock never holds the helper
for kind in fifo link dir; do
  card
  case $kind in
    fifo) mkfifo "$tmp/data/clock" ;;
    link) echo 1795941000 >"$tmp/victim" && ln -s "$tmp/victim" "$tmp/data/clock" ;;
    dir) mkdir "$tmp/data/clock" ;;
  esac
  mkdir -p "$tmp/sys/class/pwm/pwmchip0/pwm0"
  start
  state_is none
  await 'backlight PWM' # the rest of the background work went on
  await ready
done
echo "ok $t"

t=planted_future_time_rejected # more than 10 years past the build is no time, though before 2100
card "$((1780000000 + 315576000 + 1))\n"
start
state_is none
grep -qx 'date -u -s @1780000000' "$tmp/log" || fail "not the build time"
card "$((1780000000 + 315576000))\n"
start
state_is saved
echo "ok $t"

t=rtc_after_the_modules # rtc-ds1307 comes with the late modules; the RTC wins over the saved time, even behind it
card '1795941000\n'
: >"$tmp/dev/rtc0" && echo 1795900000 >"$tmp/rtc"
start
state_is rtc
[ "$(cat "$tmp/now")" = 1795900000 ] || fail "the clock is at $(cat "$tmp/now")"
grep -qx "hwclock -s -u -f $tmp/dev/rtc0" "$tmp/log" || fail "no hwclock -s"
echo "ok $t"

t=rtc_without_a_time_keeps_the_saved_one # a new module, or a flat cell: the driver refuses it
card '1795941000\n'
: >"$tmp/dev/rtc0"
start
await 'the RTC has no valid time'
[ "$(cat "$tmp/run/oneauto-clock")" = saved ] && [ "$(cat "$tmp/now")" = 1795941000 ] || fail "lost the saved time"
echo "ok $t"

t=rtc_before_the_build_is_ignored # garbage the driver took
card '1795941000\n'
: >"$tmp/dev/rtc0" && echo 946684800 >"$tmp/rtc"
start
await 'before the image was built'
[ "$(cat "$tmp/run/oneauto-clock")" = saved ] && [ "$(cat "$tmp/now")" = 1795941000 ] || fail "took the RTC's 2000"
echo "ok $t"

t=waits_for_the_rtc_node_only_with_an_rtc # the driver found one (sysfs): up to 5 s for its node, then the RTC wins
card '1795941000\n'
mkdir -p "$tmp/sys/class/rtc/rtc0" && echo 1795900000 >"$tmp/rtc"
RTC_LATE=1 start
state_is rtc
[ "$(grep -c '^sleep ' "$tmp/log")" = 3 ] || fail "$(grep -c '^sleep ' "$tmp/log") waits for the node, not 3"
card '1795941000\n'
mkdir -p "$tmp/sys/class/rtc/rtc0"
start
await ready
/bin/sleep 0.3
[ "$(grep -c '^sleep ' "$tmp/log")" = 10 ] || fail "$(grep -c '^sleep ' "$tmp/log") waits for a node that never came, not 10"
[ "$(cat "$tmp/run/oneauto-clock")" = saved ] || fail "lost the saved time"
echo "ok $t"

t=pwm_handed_to_oneauto # dtoverlay=pwm: exported, and its three files oneauto's
card
mkdir -p "$tmp/sys/class/pwm/pwmchip0" && : >"$tmp/sys/class/pwm/pwmchip0/export"
start
await 'backlight PWM'
[ "$(cat "$tmp/sys/class/pwm/pwmchip0/export")" = 0 ] || fail "pwm0 not exported"
p=$tmp/sys/class/pwm/pwmchip0/pwm0
grep -qxF "chown oneauto:oneauto $p/period $p/duty_cycle $p/enable" "$tmp/log" || fail "not handed over"
# One channel's three attributes and nothing else: not export, not polarity, not the chip (review P-I2's check).
[ "$(grep -c '^chown' "$tmp/log")" = 1 ] || fail "handed over more than pwm0's period, duty cycle and enable"
card
start
await ready
/bin/sleep 0.2
! grep -q '^chown' "$tmp/log" || fail "chown without a PWM chip"
echo "ok $t"

t=ntpd_on_the_dev_image_only # BusyBox ntpd runs this again with its events
card
start
await ready
/bin/sleep 0.2
! grep -q '^ntpd' "$tmp/log" || fail "ntpd on the car"
card
: >"$tmp/etc/oneauto-dev"
start
await ready
/bin/sleep 0.2
grep -qxF "ntpd -p pool.ntp.org -S $tmp/script" "$tmp/log" || fail "no ntpd on dev"
stop
card '1795941000\n'
start step
[ "$(cat "$tmp/run/oneauto-clock")" = network ] || fail "a step is not the network's time"
! grep -q '^hwclock' "$tmp/log" || fail "hwclock without an RTC"
: >"$tmp/dev/rtc0"
start periodic
grep -qx "hwclock -w -u -f $tmp/dev/rtc0" "$tmp/log" || fail "the RTC not set from the network"
start unsync
[ "$(cat "$tmp/run/oneauto-clock")" = network ] || fail "unsync changed the state"
echo "ok $t"

t=requests_one_byte_root_only # the FIFO: root's directory, oneauto may only write; p, r, and nothing else
card
start
await ready
f=$tmp/run/oneauto-power/request
[ "$(stat -c %a "$tmp/run/oneauto-power")" = 755 ] && [ "$(stat -c '%A' "$f")" = prw--w---- ] || fail "$(ls -la "$tmp/run/oneauto-power")"
grep -qxF "chgrp oneauto $f" "$tmp/log" || fail "the FIFO is not group oneauto's"
# Junk with no p or r in it: a longer write is read a byte at a time, each one a request of its own.
for junk in x P R '' '$(halt)' 'echo; ls -l /'; do ask "$junk"; done
/bin/sleep 0.3
! grep -qE '^(poweroff|reboot)' "$tmp/log" || fail "acted on junk"
ask p
await 'power off, asked by OneAuto'
ask r
await 'reboot, asked by OneAuto'
/bin/sleep 0.1
[ "$(grep -oE '^(poweroff|reboot)' "$tmp/log" | tr '\n' ' ')" = 'poweroff reboot ' ] || fail "once each, in order"
echo "ok $t"

t=forget_removes_the_hotspot_passphrase # security audit M1: k removes root's ap.conf (a new one at the next start)
card
st=$tmp/run/oneauto-wireless/state
mkdir -p "$st"
printf 'ssid=OneAuto-1a2b\npsk=ABCDEFGHIJKLMNOPQRST\n' >"$st/ap.conf"
echo keep >"$st/other"
start
await ready
ask k
await 'a new hotspot passphrase at the next start, asked by OneAuto'
[ ! -e "$st/ap.conf" ] && [ -f "$st/other" ] || fail "$(ls -la "$st")"
ask k
/bin/sleep 0.3
[ "$(grep -cF 'a new hotspot passphrase' "$tmp/kmsg")" = 2 ] || fail "a second k, with no ap.conf left"
! grep -qE '^(poweroff|reboot)' "$tmp/log" || fail "k powered off or rebooted"
echo "ok $t"

t=request_o_starts_the_obd_broker # S-H2: as obd, in root's obd:oneauto 0750 directory; without the binary, said
ask o
await 'no OBD broker in this image'
grep -q 'oneauto-obd' "$script" || fail "no broker start"
grep -qF 'setpriv --nnp chpst -u obd:obd /usr/sbin/oneauto-obd "$o/sock"' "$script" || fail "the broker is not started as obd"
grep -qF 'mkdir -m 0750 "$o" && chown obd:oneauto "$o"' "$script" || fail "the broker's directory is not obd:oneauto 0750"
echo "ok $t"

t=request_s_starts_the_sensor_process # drive: as sensors, in root's sensors:oneauto 0750 directory; without the binary, said
ask s
await 'no sensor process in this image'
grep -qF 'setpriv --nnp chpst -u sensors:sensors /usr/sbin/oneauto-sensors "$o/sock"' "$script" || fail "the sensor process is not started as sensors"
grep -qF 'mkdir -m 0750 "$o" && chown sensors:oneauto "$o"' "$script" || fail "its directory is not sensors:oneauto 0750"
echo "ok $t"

t=request_f_starts_the_radio_process # f-radio: as radio, in root's radio:oneauto 0750 directory; without the binary, said
ask f
await 'no radio process in this image'
grep -qF 'setpriv --nnp chpst -u radio:radio /usr/sbin/oneauto-radio "$o/sock"' "$script" || fail "the radio process is not started as radio"
grep -qF 'mkdir -m 0750 "$o" && chown radio:oneauto "$o"' "$script" || fail "its directory is not radio:oneauto 0750"
echo "ok $t"

t=request_u_starts_the_bluetooth_decoder # M5: as btaudio, in root's btaudio:oneauto 0750 directory, GStreamer's registry
# the squashfs's and never updated; without the binary, said
ask u
await 'no Bluetooth decoder in this image'
grep -qF 'setpriv --nnp chpst -u btaudio:btaudio /usr/sbin/oneauto-btaudio "$o/sock"' "$script" || fail "the decoder is not started as btaudio"
grep -qF 'mkdir -m 0750 "$o" && chown btaudio:oneauto "$o"' "$script" || fail "its directory is not btaudio:oneauto 0750"
grep -qF 'GST_REGISTRY=/usr/lib/gstreamer-1.0/registry.bin GST_REGISTRY_UPDATE=no' "$script" || fail "its GStreamer registry could be rebuilt"
echo "ok $t"

t=request_e_starts_the_local_music_decoder # decoder isolation: as mediad, in root's mediad:oneauto 0750 directory, GStreamer's
# registry the squashfs's and never updated; without the binary, said
ask e
await 'no local music decoder in this image'
grep -qF 'setpriv --nnp chpst -u mediad:mediad /usr/sbin/oneauto-mediad "$o/sock"' "$script" || fail "the local music decoder is not started as mediad"
grep -qF 'mkdir -m 0750 "$o" && chown mediad:oneauto "$o"' "$script" || fail "its directory is not mediad:oneauto 0750"
grep -qF 'GST_REGISTRY=/usr/lib/gstreamer-1.0/registry.bin GST_REGISTRY_UPDATE=no' "$script" || fail "its GStreamer registry could be rebuilt"
echo "ok $t"

t=request_z_starts_usb_drive_mode_and_l_ends_it # USB drive mode: root's oneauto-storage-mode, one pid file, TERM to end it
ask z
await 'no USB drive mode in this image'
grep -qF '/usr/sbin/oneauto-storage-mode </dev/null >/dev/null 2>>"$kmsg" &' "$script" || fail "USB drive mode is not started in the background"
mkdir -p "$tmp/sbin" "$tmp/run/oneauto-late"
printf '#!/bin/sh\necho "storage-mode started" >>%s/log\ntrap "echo storage-mode term >>%s/log; exit 0" TERM\nwhile :; do sleep 0.05; done\n' "$tmp" "$tmp" >"$tmp/sbin/oneauto-storage-mode"
chmod +x "$tmp/sbin/oneauto-storage-mode"
ask z
i=0; until grep -q '^storage-mode started' "$tmp/log"; do [ $i -lt 100 ] || fail "not started"; /bin/sleep 0.05; i=$((i + 1)); done
sp=$(pgrep -f "$tmp/sbin/oneauto-storage-mode" | head -n 1)
echo "$sp" >"$tmp/run/oneauto-late/storage-mode.pid"
ask l
i=0; until grep -q '^storage-mode term' "$tmp/log"; do [ $i -lt 100 ] || fail "l did not end it"; /bin/sleep 0.05; i=$((i + 1)); done
echo "ok $t"

t=request_h_starts_the_hdmi_display_helper # root starts it only to open the DDC bus and /dev/cec0; it drops itself to hdmi
ask h
await 'no display helper in this image'
grep -qF '/usr/sbin/oneauto-hdmi "$o/sock"' "$script" || fail "the display helper is not started"
grep -qF 'mkdir -m 0750 "$o" && chown hdmi:oneauto "$o"' "$script" || fail "its directory is not hdmi:oneauto 0750"
! grep -E 'chpst -u hdmi' "$script" || fail "the helper must open its devices as root first, then drop itself"
echo "ok $t"

t=request_y_starts_the_map_reader # g-mapproc: as maps, in root's maps:oneauto 0750 directory; without the binary, said
ask y
await 'no map reader in this image'
grep -qF 'setpriv --nnp chpst -u maps:maps /usr/sbin/oneauto-maps "$o/sock"' "$script" || fail "the map reader is not started as maps"
grep -qF 'mkdir -m 0750 "$o" && chown maps:oneauto "$o"' "$script" || fail "its directory is not maps:oneauto 0750"
echo "ok $t"

t=request_v_starts_the_speech_helper # as speech, in root's speech:oneauto 0750 directory; without the binary, said
ask v
await 'no speech helper in this image'
grep -qF 'setpriv --nnp chpst -u speech:speech /usr/sbin/oneauto-speechd "$o/sock"' "$script" || fail "the speech helper is not started as speech"
grep -qF 'mkdir -m 0750 "$o" && chown speech:oneauto "$o"' "$script" || fail "its directory is not speech:oneauto 0750"
echo "ok $t"

t=request_q_starts_the_navigation_helper # as navd:oneauto, in root's navd:oneauto 0750 directory; without the binary, said
ask q
await 'no navigation helper in this image'
grep -qF 'setpriv --nnp chpst -u navd:oneauto /usr/sbin/oneauto-navd "$o/sock"' "$script" || fail "the navigation helper is not started as navd"
grep -qF 'mkdir -m 0750 "$o" && chown navd:oneauto "$o"' "$script" || fail "its directory is not navd:oneauto 0750"
echo "ok $t"

t=request_x_copies_the_track_to_a_usb_drive # g-mapproc: the newest GPX, read as oneauto, onto the first USB drive, writable only for the copy; never over a file or through a link
mkdir -p "$tmp/data/tracks" "$tmp/run/media/usb-1" "$tmp/proc"
printf '<?xml version="1.0"?>\n<gpx>1</gpx>\n' >"$tmp/data/tracks/track-20261201T080000Z.gpx"
printf '<?xml version="1.0"?>\n<gpx>2</gpx>\n' >"$tmp/data/tracks/track-20261201T090000Z.gpx"
echo "/dev/sda1 $tmp/run/media/usb-1 vfat ro,nodev,nosuid,noexec 0 0" >"$tmp/proc/mounts"
u=$tmp/run/media/usb-1/oneauto-tracks
ask x
await 'track: track-20261201T090000Z.gpx on usb-1'
cmp -s "$tmp/data/tracks/track-20261201T090000Z.gpx" "$u/track-20261201T090000Z.gpx" || fail "not the newest track"
grep -q "setpriv --nnp chpst -u oneauto:oneauto head -c 4194304 $tmp/data/tracks/track-20261201T090000Z.gpx" "$tmp/log" || fail "not read as oneauto"
grep -q "mount -o remount,rw,nodev,nosuid,noexec,noatime $tmp/run/media/usb-1" "$tmp/log" && grep -q "mount -o remount,ro,nodev,nosuid,noexec,noatime $tmp/run/media/usb-1" "$tmp/log" || fail "not writable for the copy alone"
ask x
await 'is on usb-1 already'
rm -rf "$u" && ln -s "$tmp/etc" "$u"
ask x
await 'track: no USB drive, or a link on it'
[ ! -e "$tmp/etc/track-20261201T090000Z.gpx" ] || fail "written through a link"
rm -f "$u"
echo "ok $t"

t=request_g_sets_the_clock_from_gnss # drive: the process's file, read as sensors; aged by the uptimes; bounded; never over an RTC
g=$tmp/run/oneauto-sensors
mkdir -p "$g"
echo '1796120142 497' >"$g/clock"
ask g
state_is gnss
[ "$(cat "$tmp/now")" = 1796120145 ] || fail "the clock is $(cat "$tmp/now"), not the fix plus its 3 s"
grep -q 'setpriv --nnp chpst -u sensors:sensors head -c 32' "$tmp/log" || fail "the file was not read as sensors"
echo '1796120999 497' >"$g/clock"
ask g
/bin/sleep 0.3
[ "$(cat "$tmp/now")" = 1796120145 ] || fail "a second fix set the clock again"
echo "ok $t"

t=gnss_clock_refuses_bad_files
for bad in '1796120142 480' 'abc 497' '99 497' '9999999999 497' '1796120142' '$(reboot) 497'; do
  card
  start
  await ready
  mkdir -p "$tmp/run/oneauto-sensors" && printf '%s\n' "$bad" >"$tmp/run/oneauto-sensors/clock"
  ask g
  await 'GNSS time'
  [ "$(cat "$tmp/now")" = 1000 ] || [ "$(cat "$tmp/now")" = 1780000000 ] || fail "'$bad' set the clock to $(cat "$tmp/now")"
  ! grep -q '^reboot' "$tmp/log" || fail "'$bad' ran something"
done
echo "ok $t"

t=request_t_sets_the_clock_from_rds # f-radio: the radio's file, read as radio, aged by the uptimes; the lowest source: GNSS replaces it
card '1795941000\n'
start
state_is saved
await ready
mkdir -p "$tmp/run/oneauto-radio" && echo '1796000000 480' >"$tmp/run/oneauto-radio/clock"
ask t
state_is rds
[ "$(cat "$tmp/now")" = 1796000020 ] || fail "the clock is $(cat "$tmp/now"), not the CT plus its 20 s"
[ "$(cat "$tmp/run/oneauto-clock-base")" = 1795941000 ] || fail "M4: a guess (RDS) moved the base, the last trusted time"
grep -q 'setpriv --nnp chpst -u radio:radio head -c 32' "$tmp/log" || fail "the file was not read as radio"
mkdir -p "$tmp/run/oneauto-sensors" && echo '1796000100 497' >"$tmp/run/oneauto-sensors/clock"
ask g
state_is gnss
echo "ok $t"

t=rds_clock_is_bounded_and_never_over_the_network # L1's bounds (sntp::sane) against the saved time; too old; the helper's SNTP set it
for bad in net '1827600000 480' '1795700000 480' '1796000000 400'; do
  card '1795941000\n'
  start
  state_is saved
  await ready
  mkdir -p "$tmp/run/oneauto-radio" && echo "${bad%net}" >"$tmp/run/oneauto-radio/clock"
  [ "$bad" != net ] || { echo '1796000000 480' >"$tmp/run/oneauto-radio/clock" && mkdir -p "$tmp/run/oneauto-net" && echo 'network 1795990000' >"$tmp/run/oneauto-net/clock"; }
  ask t
  await 'RDS time'
  [ "$(cat "$tmp/now")" = 1795941000 ] || fail "'$bad' set the clock to $(cat "$tmp/now")"
done
echo "ok $t"

t=request_w_starts_the_network_helper # N-1: root's net:oneauto 0750 directory, the saved networks bound only when it is new
# M2 (security review 0.10.0): only when ui-up said internet=on this boot (oneauto-modules' token in root's oneauto-late).
ask w
await 'Wi-Fi internet was off at start-up'
! grep -q 'no network helper in this image' "$tmp/kmsg" || fail "started with the boot's switch off"
mkdir -p "$tmp/run/oneauto-late" && echo on >"$tmp/run/oneauto-late/internet"
ask w
await 'no network helper in this image'
grep -qF '/usr/sbin/oneauto-net </dev/null >/dev/null 2>>"$kmsg" &' "$script" || fail "no helper start"
grep -qF 'mkdir -m 0750 "$n" && mkdir -m 0700 "$n/state" && chown net:net "$n/state"' "$script" &&
  grep -qF 'chown net:oneauto "$n" ||' "$script" || fail "the helper's directory is not net:oneauto 0750 with a private state/"
# H1 (security review 0.12.0): the directory becomes net's only after root's last step inside it (the bind).
awk '/mount -o bind "\$s\/net" "\$n\/state"/ { b = NR } /chown net:oneauto "\$n"/ { c = NR } END { exit !(b && c > b) }' "$script" ||
  fail "root works inside the helper's directory after it is net's"
grep -qF 'mount -o bind "$s/net" "$n/state"' "$script" || fail "the saved networks are not root's wireless state's net/"
# The bind happens only in the branch that made the directory (no net process could have planted anything yet).
awk '/if \[ ! -d "\$n" \]; then/ { inside = 1 } inside && /mount -o bind/ { found = 1 } /^  fi$/ { inside = 0 } END { exit !found }' "$script" ||
  fail "the bind is not inside the first-start branch"
grep -qF '! pidof oneauto-net >/dev/null || return 0' "$script" || fail "two helpers could run"
# M3: the DNS file in root's own directory, the file net's, made before the helper starts (it writes it in place).
grep -qF 'mkdir -m 0755 "$dns"' "$script" && grep -qF 'chown net:net "$dns/resolv.conf"' "$script" || fail "no root-owned DNS directory with net's file"
echo "ok $t"

t=power_off_waits_for_an_update_write # M1 (security review 0.12.0): p and r wait while the update helper writes a slot
mkdir -p "$tmp/run/oneauto-update"
printf 'version 0.12.0\nstate installing 0.12.1 10 100\n' >"$tmp/run/oneauto-update/status"
: >"$tmp/log"
ask p
await 'an update is being written: power off when it ends'
/bin/sleep 0.3
! grep -q '^poweroff' "$tmp/log" || fail "powered off during the write"
printf 'version 0.12.0\nstate ready 0.12.1\n' >"$tmp/run/oneauto-update/status"
i=0; until grep -q '^poweroff' "$tmp/log"; do [ $i -lt 100 ] || fail "no power-off after the write ended"; /bin/sleep 0.05; i=$((i + 1)); done
rm -rf "${tmp:?}/run/oneauto-update"
echo "ok $t"

t=start_functions_leave_helper_directories_alone # H1 (security review 0.12.0): root never writes, chowns or chmods below
# a helper's directory: a link and a FIFO a compromised helper planted in its own directory stay as they are at its start
mkdir -p "$tmp/sbin" "$tmp/h1"
printf 'secret\n' >"$tmp/h1/f" && chmod 0600 "$tmp/h1/f"
for h in obd sensors radio mesh btaudio mediad maps hdmi; do
  printf '#!/bin/sh\nexit 0\n' >"$tmp/sbin/oneauto-$h" && chmod +x "$tmp/sbin/oneauto-$h"
  mkdir -p "$tmp/run/oneauto-$h" && ln -sf "$tmp/h1/f" "$tmp/run/oneauto-$h/sock" && mkfifo "$tmp/run/oneauto-$h/fifo"
done
: >"$tmp/log"
ask o && await 'OBD broker started'
ask s && await 'sensor process started'
ask f && await 'radio process started'
ask n && await 'mesh messenger started'
ask u && await 'Bluetooth decoder started'
ask e && await 'local music decoder started'
ask y && await 'map reader started'
ask h && await 'display helper started'
mkdir -p "$tmp/run/oneauto-speech" && ln -sf "$tmp/h1/f" "$tmp/run/oneauto-speech/sock" && mkfifo "$tmp/run/oneauto-speech/fifo"
printf '#!/bin/sh\nexit 0\n' >"$tmp/sbin/oneauto-speechd" && chmod +x "$tmp/sbin/oneauto-speechd"
ask v && await 'speech helper started'
mkdir -p "$tmp/run/oneauto-navd" && ln -sf "$tmp/h1/f" "$tmp/run/oneauto-navd/sock" && mkfifo "$tmp/run/oneauto-navd/fifo"
printf '#!/bin/sh\nexit 0\n' >"$tmp/sbin/oneauto-navd" && chmod +x "$tmp/sbin/oneauto-navd"
ask q && await 'navigation helper started'
[ -p "$tmp/run/oneauto-navd/fifo" ] && [ -L "$tmp/run/oneauto-navd/sock" ] || fail "navd's plants were touched"
[ -p "$tmp/run/oneauto-speech/fifo" ] && [ -L "$tmp/run/oneauto-speech/sock" ] || fail "speech's plants were touched"
[ "$(cat "$tmp/h1/f")" = secret ] && [ "$(stat -c %a "$tmp/h1/f")" = 600 ] || fail "a planted link's target was changed"
! grep -E "^(chown|chgrp|chmod) .*$tmp/run/oneauto-(obd|sensors|radio|mesh|btaudio|mediad|maps|hdmi|speech|navd)" "$tmp/log" || fail "root changed something in a helper's directory"
for h in obd sensors radio mesh btaudio mediad maps hdmi; do
  [ -p "$tmp/run/oneauto-$h/fifo" ] && [ -L "$tmp/run/oneauto-$h/sock" ] || fail "$h's plants were touched"
done
rm -rf "${tmp:?}/sbin"
echo "ok $t"

t=support_copy_never_follows_links_or_fifos # H1, root's b: only a regular bundle is read (as oneauto, bounded)
mkdir -p "$tmp/data/support"
ln -s "$tmp/h1/f" "$tmp/data/support/support-1.txt"
mkfifo "$tmp/data/support/support-2.txt"
: >"$tmp/log"
ask b
await 'support: no bundle'
! grep -q '^mount .*vfat' "$tmp/log" || fail "p1 mounted for a link or a FIFO"
echo "ok $t"

t=support_copy_limited # L3 (security review 0.12.0): one copy every 10 minutes, the newest 3 kept on p1
mkdir -p "$tmp/dev" "$tmp/run/oneauto-support.mnt/ONEAUTO-SUPPORT" && : >"$tmp/dev/mmcblk0p1"
for k in 1 2 3 4; do : >"$tmp/run/oneauto-support.mnt/ONEAUTO-SUPPORT/support-179594100$k.txt"; done
rm -f "$tmp/data/support/support-1.txt" "$tmp/data/support/support-2.txt"
printf 'bundle\n' >"$tmp/data/support/support-1795941999.txt"
ask b
await 'support: support-1795941999.txt on the boot partition'
[ "$(cd "$tmp/run/oneauto-support.mnt/ONEAUTO-SUPPORT" && echo *)" = 'support-1795941003.txt support-1795941004.txt support-1795941999.txt' ] ||
  fail "not the newest 3: $(ls "$tmp/run/oneauto-support.mnt/ONEAUTO-SUPPORT")"
ask b
await 'support: one copy every 10 minutes; not now'
rm -rf "${tmp:?}/run/oneauto-support.mnt" "${tmp:?}/data/support" "${tmp:?}/dev/mmcblk0p1"
echo "ok $t"

t=holds_nothing_on_data # init's ::shutdown unmounts the data partition with this still running: no file of it open, no cwd in it
card '1795941000\n'
start
state_is saved
await ready
for d in /proc/[0-9]*; do
  [ "$(cut -d' ' -f5 "$d/stat" 2>/dev/null)" = "$pid" ] || continue
  ! ls -l "$d/fd" "$d/cwd" 2>/dev/null | grep -qF "$tmp/data" || fail "${d#/proc/} holds the data partition: $(ls -l "$d/fd" "$d/cwd")"
done
! grep -E '^(chown|chgrp)' "$tmp/log" | grep -qF "$tmp/data" || fail "root changed something on the data partition"
echo "ok $t"

# devices: a stand-in sysfs with the header's GPIO chip at 512 (each pin's directory there already, as export makes
# it), I2C bus 1's new_device, configfs's overlays, and the UART5 overlay in the image.
devices_sys() {
  local p
  mkdir -p "$tmp/sys/class/gpio/gpiochip512" "$tmp/sys/bus/i2c/devices/i2c-1" "$tmp/sys/kernel/config/device-tree/overlays" "$tmp/share"
  echo pinctrl-bcm2711 >"$tmp/sys/class/gpio/gpiochip512/label" && echo 512 >"$tmp/sys/class/gpio/gpiochip512/base"
  for p in 5 16 17 19 20 21 22 24 26 27; do mkdir -p "$tmp/sys/class/gpio/gpio$((512 + p))" && echo in >"$tmp/sys/class/gpio/gpio$((512 + p))/direction" && echo 0 >"$tmp/sys/class/gpio/gpio$((512 + p))/value"; done
  : >"$tmp/sys/class/gpio/export" && : >"$tmp/sys/bus/i2c/devices/i2c-1/new_device"
  printf 'DTBO' >"$tmp/share/oneauto-uart5.dtbo"
}

t=hw_file_brings_up_the_devices_added # at start: the clock module's driver, UART5, the inputs, keep-power high, the amplifier low
card
devices_sys
echo '1 1 17 27 22 16 20' >"$tmp/data/hw"
start
await ready
await 'keep-power on GPIO 27, high'
grep -qxF "setpriv --nnp chpst -u oneauto:oneauto head -c 32 $tmp/data/hw" "$tmp/log" || fail "the hw file was not read as oneauto, 32 bytes"
[ "$(cat "$tmp/sys/bus/i2c/devices/i2c-1/new_device")" = 'ds3231 0x68' ] || fail "no clock module driver"
[ "$(cat "$tmp/sys/kernel/config/device-tree/overlays/oneauto-uart5/dtbo")" = DTBO ] || fail "no UART5 overlay"
[ "$(cat "$tmp/run/oneauto-power/gpio")" = "$(printf 'ignition 17 529\nreverse 16 528\nlights 20 532')" ] || fail "inputs: $(cat "$tmp/run/oneauto-power/gpio")"
[ "$(stat -c %a "$tmp/run/oneauto-power/gpio")" = 644 ] || fail "the inputs' list is not 0644"
[ "$(cat "$tmp/sys/class/gpio/gpio529/direction")" = in ] && [ "$(cat "$tmp/sys/class/gpio/gpio539/direction")" = high ] && [ "$(cat "$tmp/sys/class/gpio/gpio534/direction")" = low ] || fail "directions"
[ "$(cut -d' ' -f1 "$tmp/run/oneauto-power/outputs" | tr '\n' ' ')" = 'remote keep-power ' ] || fail "outputs: $(cat "$tmp/run/oneauto-power/outputs")"
# Asked again (d): nothing twice.
ask d
/bin/sleep 0.3
[ "$(wc -l <"$tmp/run/oneauto-power/outputs")" = 2 ] || fail "an output set up twice"
echo "ok $t"

t=amplifier_follows_oneautos_audio # f-install: "a" after the audio device opens, "m" before it closes
ask a
await 'amplifier remote-on (GPIO 22) on'
[ "$(cat "$tmp/sys/class/gpio/gpio534/value")" = 1 ] || fail "the amplifier is not on"
ask m
await 'amplifier remote-on (GPIO 22) off'
[ "$(cat "$tmp/sys/class/gpio/gpio534/value")" = 0 ] || fail "the amplifier is not off"
[ "$(cat "$tmp/sys/class/gpio/gpio539/value")" = 0 ] || fail "keep-power touched"
card
devices_sys
echo '0 0 17 27 0 16 20' >"$tmp/data/hw" # no amplifier pin: "a" does nothing
start
await 'keep-power on GPIO 27, high'
ask a
ask d
/bin/sleep 0.3
! grep -q 'amplifier remote-on' "$tmp/kmsg" || fail "an amplifier without a pin"
echo "ok $t"

t=parts_file_brings_up_the_knob_and_the_fan # vehicle parts: three inputs, one output given to oneauto, a list for OneAuto
card
devices_sys
echo '19 26 21 24 1 0' >"$tmp/data/parts"
start
await ready
await 'the second knob on GPIO 19, 26 and 21'
await 'fan on GPIO 24, high'
/bin/sleep 0.3
grep -qxF "setpriv --nnp chpst -u oneauto:oneauto head -c 64 $tmp/data/parts" "$tmp/log" || fail "the parts file was not read as oneauto, 64 bytes"
[ "$(cat "$tmp/run/oneauto-power/parts")" = "$(printf 'knob 531 538 533\nfan 536')" ] || fail "parts list: $(cat "$tmp/run/oneauto-power/parts")"
[ "$(cat "$tmp/sys/class/gpio/gpio531/direction")" = in ] && [ "$(cat "$tmp/sys/class/gpio/gpio536/direction")" = high ] || fail "directions"
grep -qxF "chown oneauto:oneauto $tmp/sys/class/gpio/gpio536/value" "$tmp/log" || fail "the fan's value file was not given to oneauto"
# Junk, a repeated pin and a pin that is not free are refused; nothing is set up twice.
for bad in 'junk' '19 19 21 0 0 0' '19 26 21 3 0 0' '1 2 3'; do
  echo "$bad" >"$tmp/data/parts"
  ask i
  /bin/sleep 0.3
done
grep -q "GPIO 3 is not a free pin" "$tmp/kmsg" || fail "a pin that is not free was not refused"
echo "ok $t"

t=parts_never_touch_a_pin_an_output_has # review 1/2: the keep-power latch, the amp remote; the fan only on a free pin
# hw: ignition 17, keep-power latch 27, amplifier remote 22. Every parts line below wants one of those two outputs.
parts_card() {
  card
  devices_sys
  echo '0 0 17 27 22 16 20' >"$tmp/data/hw"
  echo "$1" >"$tmp/data/parts"
  start
  await 'keep-power on GPIO 27, high'
}
parts_card '27 26 21 0 0 0' # a knob pin on the latch: the Pi would lose its power
await 'GPIO 27 is an output this boot; the knob refused'
[ "$(cat "$tmp/sys/class/gpio/gpio539/direction")" = high ] || fail "the latch was made an input"
parts_card '19 22 21 0 0 0' # on the amplifier's remote
await 'GPIO 22 is an output this boot; the knob refused'
[ "$(cat "$tmp/sys/class/gpio/gpio534/direction")" = low ] || fail "the remote was made an input"
for pin in 27 22; do
  parts_card "0 0 0 $pin 0 0" # the fan on either: refused, and oneauto gets no write access to that value file
  await "the fan's pin is not set up"
  /bin/sleep 0.2
  ! grep -q "^chown oneauto:oneauto .*/gpio$((512 + pin))/value" "$tmp/log" || fail "oneauto was given GPIO $pin's value"
  ! grep -q '^fan' "$tmp/run/oneauto-power/parts" || fail "the fan was listed on GPIO $pin"
  ! grep -q '^fan ' "$tmp/run/oneauto-power/outputs" || fail "a second role on GPIO $pin"
done
echo "ok $t"

t=parts_numbers_with_a_leading_zero_are_junk # review 2: "08" is bad octal in $(( )) and aborts a root daemon (busybox ash, dash)
parts_card '0 0 0 08 0 0'
await 'the parts file has junk'
await ready
for bad in '08 0 0 0 0 0' '0 0 0 09 0 0' '0 0 0 024 0 0' '05 26 21 0 0 0' '0 0 0 00 0 0'; do
  echo "$bad" >"$tmp/data/parts"
  : >"$tmp/kmsg"
  ask i
  await 'the parts file has junk'
done
echo '0 0 0 24 0 0' >"$tmp/data/parts" # still alive: the next good line is served
ask i
await 'fan on GPIO 24, high'
echo "ok $t"

t=fan_starts_on_and_comes_back_when_oneauto_is_gone # review 5: root's pin is high; the watcher puts it back if OneAuto's gone
card
devices_sys
echo '0 0 0 24 0 0' >"$tmp/data/parts"
: >"$tmp/oneauto-up"
start
await 'fan on GPIO 24, high'
/bin/sleep 0.3
[ "$(cat "$tmp/sys/class/gpio/gpio536/direction")" = high ] || fail "the fan pin does not start high"
echo 0 >"$tmp/sys/class/gpio/gpio536/value" # OneAuto lowers it
/bin/sleep 0.3
[ "$(cat "$tmp/sys/class/gpio/gpio536/value")" = 0 ] || fail "the watcher fought a running OneAuto"
rm "$tmp/oneauto-up" # a crash
/bin/sleep 0.3
[ "$(cat "$tmp/sys/class/gpio/gpio536/value")" = 1 ] || fail "the fan stayed off with no OneAuto"
rm -f "$tmp/oneauto-up"
echo "ok $t"

t=hw_file_junk_and_taken_pins_are_refused
for bad in 'x' '1 1 17' '1 1 17 27 22 16 20 5 9' '1 1 17 27 22 16 $(reboot)' '1 1 1234 27 22 16 20'; do
  card
  devices_sys
  printf '%s\n' "$bad" >"$tmp/data/hw"
  start
  await 'devices: the hw file'
  [ ! -s "$tmp/sys/bus/i2c/devices/i2c-1/new_device" ] || fail "'$bad' started a driver"
  ! grep -q '^reboot' "$tmp/log" || fail "'$bad' ran something"
done
card
devices_sys
echo '0 0 2 17 0 16 20' >"$tmp/data/hw" # GPIO 2 is I2C; the keep-power output on the ignition's... 17, now not an input
start
await 'GPIO 2 is not a free pin'
await 'keep-power on GPIO 17'
card
devices_sys
echo '0 0 17 16 0 16 20' >"$tmp/data/hw"
start
await 'GPIO 16 is an input; keep-power refused'
[ ! -s "$tmp/run/oneauto-power/outputs" ] || fail "an output on an input's pin"
[ ! -e "$tmp/sys/kernel/config/device-tree/overlays/oneauto-uart5" ] || fail "UART5 on, not asked for"
# L4 (security review 0.12.0): an input from an earlier line this boot never becomes an output.
card
devices_sys
echo '0 0 17 0 0 16 20' >"$tmp/data/hw"
start
await 'clock from'
await ready
echo '0 0 0 17 0 0 0' >"$tmp/data/hw"
ask d
await 'GPIO 17 was an input this boot; keep-power refused'
[ ! -s "$tmp/run/oneauto-power/outputs" ] || fail "an earlier input made an output"
echo "ok $t"

t=release_after_a_power_off_only # init's shutdown line: the outputs low after p, untouched after r
card
devices_sys
echo '0 0 17 27 22 16 20' >"$tmp/data/hw"
start
await 'keep-power on GPIO 27, high'
echo 1 >"$tmp/sys/class/gpio/gpio539/value" && echo 1 >"$tmp/sys/class/gpio/gpio534/value"
start release
[ "$(cat "$tmp/sys/class/gpio/gpio539/value")" = 1 ] || fail "released with no power-off asked"
ask p
await 'power off, asked by OneAuto'
start release
[ "$(cat "$tmp/sys/class/gpio/gpio539/value")$(cat "$tmp/sys/class/gpio/gpio534/value")" = 00 ] || fail "not released"
grep -q '^mount -o remount,ro' "$tmp/log" || fail "the data partition was not made read-only first"
[ "$(grep -o 'remote\|keep-power' "$tmp/kmsg" | tail -2 | tr '\n' ' ')" = 'remote keep-power ' ] || fail "the amplifier is not released first"
grep -qxF "::shutdown:/bin/sh -c 'timeout -s KILL 10 /usr/sbin/oneauto-power release </dev/null'" buildroot/board/oneauto/rootfs-overlay/etc/inittab || fail "inittab does not release"
echo "ok $t"

t=ignition_backstop_powers_off_after_2_hours_off # M1 (security review 0.12.0): root's own, from the maintainer's p1 word;
# time scaled through the uptime (sleep is a stand-in); on starts the count again; the pin can't become an output
backstop_card() {
  card
  devices_sys
  mkdir -p "$tmp/run/oneauto-power.p1" && : >"$tmp/dev/mmcblk0p1"
  printf '%s\r\n' "$1" >"$tmp/run/oneauto-power.p1/oneauto-ignition.txt"
}
backstop_card '17 high'
echo 1 >"$tmp/sys/class/gpio/gpio529/value"
echo '0 0 0 17 0 0 0' >"$tmp/data/hw" # OneAuto's keep-power on the backstop's pin: refused
start
await 'ignition backstop: GPIO 17, on when high; off for 120 minutes powers off'
await 'GPIO 17 was an input this boot; keep-power refused'
grep -q '^mount -t vfat -o ro,' "$tmp/log" && grep -q '^umount ' "$tmp/log" || fail "p1 not mounted read-only and unmounted"
[ "$(cat "$tmp/sys/class/gpio/gpio529/direction")" = in ] || fail "the pin is not an input"
echo '8000.00 0' >"$tmp/proc/uptime" # on all along: nothing
/bin/sleep 0.3
echo 0 >"$tmp/sys/class/gpio/gpio529/value" # off from 8000 s
/bin/sleep 0.3
echo '15300.00 0' >"$tmp/proc/uptime" # 7300 s off
await 'ignition backstop: off for 120 minutes and still on: power off'
grep -q '^poweroff' "$tmp/log" && [ -f "$tmp/run/oneauto-power/off" ] || fail "no power-off, or no release after it"
# Low means on: 0 is on, and on for hours is nothing.
backstop_card '17 low'
start
await 'on when low'
echo '99999.00 0' >"$tmp/proc/uptime"
/bin/sleep 0.3
! grep -q '^poweroff' "$tmp/log" || fail "powered off with the ignition on"
for bad in '17' '17 on' '2 high' '17 high x' 'x high'; do
  backstop_card "$bad"
  start
  await 'refused'
  ! grep -q 'on when' "$tmp/kmsg" || fail "'$bad' was taken"
done
card
mkdir -p "$tmp/run/oneauto-power.p1" && : >"$tmp/dev/mmcblk0p1"
start
await 'ignition backstop: off (no oneauto-ignition.txt on the boot partition)'
echo "ok $t"


t=parts_under_busybox_ash # the image's /bin/sh is busybox ash: parts() and what it calls, run by it where it is installed
# (ash fails "08" in $(( )) as bad octal, where dash and bash say 8 or too). The applets' stubs are functions: ash runs those first.
if command -v busybox >/dev/null; then
  busybox sh -n "$script" || fail "busybox sh -n"
  bb=$tmp/bb && mkdir -p "$bb"
  { sed -n '/^free_pin() /p' "$script"; for f in gpio_base gpio_export gpio_out fan_watch parts; do sed -n "/^$f() {/,/^}/p" "$script"; done; } >"$bb/fns"
  cat >"$bb/run" <<EOF
log() { echo "\$*" >>$bb/log; }
chown() { echo "chown \$*" >>$bb/log; }
timeout() { shift 3; "\$@"; }
setpriv() { shift 4; "\$@"; }
. $bb/fns
fan_watch() { :; }
sys=$bb/sys d=$bb/d data=$bb/data pins='5 16 17 19 20 21 22 24 26 27' ign=17 rev=16 lights=20
parts
echo done >>$bb/log
EOF
  bbrun() { # PARTS-LINE: a fresh fake sysfs with the latch (27) and the remote (22) already outputs
    rm -rf "${bb:?}/sys" "${bb:?}/d" "${bb:?}/data" "$bb/log" && mkdir -p "$bb/sys/class/gpio/gpiochip512" "$bb/d" "$bb/data" && : >"$bb/sys/class/gpio/export"
    echo pinctrl-bcm2711 >"$bb/sys/class/gpio/gpiochip512/label" && echo 512 >"$bb/sys/class/gpio/gpiochip512/base"
    for p in 5 16 17 19 20 21 22 24 26 27; do mkdir -p "$bb/sys/class/gpio/gpio$((512 + p))" && echo in >"$bb/sys/class/gpio/gpio$((512 + p))/direction" && echo 0 >"$bb/sys/class/gpio/gpio$((512 + p))/value"; done
    printf 'keep-power 27 539\nremote 22 534\n' >"$bb/d/outputs" && echo high >"$bb/sys/class/gpio/gpio539/direction" && echo low >"$bb/sys/class/gpio/gpio534/direction"
    echo "$1" >"$bb/data/parts"
    busybox sh "$bb/run" >"$bb/out" 2>&1 || true
    : >>"$bb/log"
  }
  for bad in '0 0 0 08 0 0' '0 0 0 09 0 0' '08 0 0 0 0 0'; do
    bbrun "$bad"
    grep -q 'the parts file has junk' "$bb/log" && grep -qx "done" "$bb/log" || fail "ash, '$bad': $(cat "$bb/out" "$bb/log")"
  done
  bbrun '0 0 0 24 0 0'
  grep -q 'fan on GPIO 24, high' "$bb/log" && [ "$(cat "$bb/d/parts")" = 'fan 536' ] || fail "ash: the fan on a free pin: $(cat "$bb/out" "$bb/log")"
  bbrun '0 0 0 27 0 0'
  ! grep -q '^chown' "$bb/log" && [ ! -s "$bb/d/parts" ] && [ "$(cat "$bb/sys/class/gpio/gpio539/direction")" = high ] || fail "ash: the fan on the latch: $(cat "$bb/log")"
  bbrun '0 0 0 22 0 0'
  ! grep -q '^chown' "$bb/log" || fail "ash: the fan on the remote: $(cat "$bb/log")"
  bbrun '27 26 21 0 0 0'
  grep -q 'GPIO 27 is an output this boot; the knob refused' "$bb/log" && [ "$(cat "$bb/sys/class/gpio/gpio539/direction")" = high ] || fail "ash: the knob on the latch: $(cat "$bb/log")"
  echo "ok $t"
else
  echo "skip $t (no busybox)"
fi

stop
