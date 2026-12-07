#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# The QEMU raspi4b smoke test of the Buildroot image (plan Task 5, research §6.1–6.3). It boots copies of
# OUT/images/sdcard.img, never the image itself, with the kernel, DTB and cmdline.txt from the copy's p1. Each boot:
# "Run /sbin/init", "oneauto started" within 120 s, the no-display line, one start in the 30 s after it
# (no_respawn_storm), and no panic, Oops or EXT4-fs error. A second boot of the same card may be at most 0.5 s
# slower to "oneauto started", and no boot writes a GStreamer registry on the data partition: it is the squashfs's (S-M5).
# R116's layout: p1 boot, p2 extended (p5 data, p6 root A), p3 root B, p4 media from root B's end. The image ends
# after root A's squashfs (image_ends_after_root_a), and card a is 8 GiB, so every boot of it runs from a card far
# larger than the image.
# - car: OneAuto's output goes to /dev/null, so its log is read from the data partition, and the console shows no login: prompt
#   (qemu_car_has_no_login_prompt).
# - dev: OneAuto logs on the console. As root there: the mounts, OneAuto's ids and no-new-privs, and the registry
#   and font cache build times; then poweroff. Then a card with the data partition zeroed still starts OneAuto on
#   defaults (qemu_boots_without_data), and a card with a throwaway certificate and key on p1 has them moved to the data
#   partition (qemu_imports_cert_from_boot).
# Both: p1 holds the bootloader update with R59's settings (QEMU ignores recovery.bin; the hardware checklist checks
# it), and the certificate import runs and logs its line on every boot. The FAT debug log: without oneauto-debug on p1,
# p1 stays unmounted and OneAuto logs at info (dev measures the one look at p1); with it, a card gets ONEAUTO-LOG/1 on
# p1 (qemu_debug_log_on_p1: car by the 10 s copies before a power cut, dev at poweroff), and OneAuto starts no later.
# dev also puts a wifi.txt on that card: QEMU has no Wi-Fi, so only the wpa_supplicant.conf it makes is checked.
# QEMU 10.0 has no HDMI, V3D, VCHIQ, PCIe or Ethernet: G1, the display, decode, USB and audio are hardware checks.
# car also boots a card with the data partition zeroed (qemu_car_boots_without_data). R111: dev's second boot plants a
# FIFO, a link to one, a directory and a huge file where OneAuto and its libraries open files there (planted_data_files).
# M6 (R142, R146): card a's first boot makes p4 (at 4300 MiB, to 1 MiB short of the card's end) after ui-up, and the
# second keeps it; the 256 MiB copies are too small for the layout and say so. car cuts the power on the format and
# boots again (it resumes); dev checks the read-only mount and the module lock, then reflashes card a and finds its
# file again. With ONEAUTO_OLD_IMAGE (an image from before R116, in the volume), dev also boots that on a card, puts a
# file on its p4 (at 256 MiB), reflashes it with this image and checks the old exFAT is left alone, unread, and a new
# p4 made (reflash_over_old_layout). dev times mounting the data partition by device against by label.
# Task 13: dev times gst::init on both boots (R158) and decodes the CI's audio fixtures from p4 with the image's
# GStreamer (media_check_on_image; tools/make-media-fixtures.sh into the volume's /build/media-fixtures first). Both:
# the media thread starts only after SPLASH_WAIT, QEMU having no display (media_thread_after_first_frame), and
# ONEAUTO_M5_STARTED (the base image's car start on the same host) gates the car's first start (G1), and
# ONEAUTO_BOOT_BUDGET (default 8 s on an arm64 host, 15 s elsewhere: QEMU's TCG on an x86 VPS is slower) caps it outright (boot_budget).
# Consoles and cards are kept in /build/smoke/<profile> in the oneauto-br volume, or $ONEAUTO_BR_VOLUME's as in br.sh.
# Tested by tools/test-qemu-smoke.sh.
# Usage: tools/qemu-smoke.sh [car|dev]   (after tools/br.sh build [dev])
set -euo pipefail
image=oneauto-buildroot:trixie
if [ "${BR_INNER:-}" != 1 ]; then
  root="$(cd "$(dirname "$0")/.." && pwd)"
  docker build -q -t "$image" -f "$root/tools/docker/Dockerfile.buildroot" "$root/tools/docker" >/dev/null
  # shellcheck disable=SC2086  # ONEAUTO_DOCKER_ARGS and ONEAUTO_NICE are word lists (tools/ci.sh)
  exec docker run --rm --name "oneauto-qemu-smoke-$$" ${ONEAUTO_DOCKER_ARGS:-} -v "${ONEAUTO_BR_VOLUME:-oneauto-br}:/build" -v "$root/tools/qemu-smoke.sh:/usr/local/bin/qemu-smoke.sh:ro" \
    -e BR_INNER=1 -e ONEAUTO_M5_STARTED -e ONEAUTO_SMOKE_SLACK -e ONEAUTO_BOOT_BUDGET -e ONEAUTO_OLD_IMAGE "$image" ${ONEAUTO_NICE:-} qemu-smoke.sh "$@"
fi

# What OneAuto prints (main.rs, display/kms.rs and run.rs, settings.rs; tools/test-qemu-smoke.sh checks them).
started='\] oneauto started [0-9.]+s after boot'
nodisplay='\] display: no display connected \(no DRM card has one, and none is vc4\); trying again in 5s'
defaults='\] settings: /var/lib/oneauto/settings.toml: .*; using defaults'
# The decoder's start, past gst::init: QEMU has no VCHIQ, so no v4l2 decoder (display/run.rs, video/decode.rs).
nodecoder='\] video decoder: GStreamer element missing: v4l2h264dec'
# The pair OneAuto resolves (main.rs current_cert_paths, as each session does): /etc's baked one, or the data
# partition's once imported.
etccert='\] head-unit certificate /etc/oneauto/headunit.crt / key /etc/oneauto/headunit.key at start'
datacert='\] head-unit certificate /var/lib/oneauto/headunit.crt / key /var/lib/oneauto/headunit.key at start'
# oneauto-import-cert's lines, on the kernel console.
nocert='\] oneauto-import-cert: no headunit.crt or headunit.key on /dev/mmcblk1p1'
imported='\] oneauto-import-cert: imported headunit.crt and headunit.key into /var/lib/oneauto and deleted them from /dev/mmcblk1p1'
nodatacert='\] oneauto-import-cert: the data partition \(p5\) is not mounted at /var/lib/oneauto; nothing imported'
# oneauto-logcopy's and oneauto-wifi's lines (the debug card).
logon='\] oneauto-logcopy: on: copying the logs to ONEAUTO-LOG/1 on /dev/mmcblk1p1 every 10 s'
nowlan='\] oneauto-wifi: wpa_supplicant.conf written, but there is no wlan0'
# R104: oneauto-modules loads cfg80211 in QEMU too (R142), so QEMU checks oneauto-wifi's regulatory.db reload (it needs
# no Wi-Fi chip).
regdb='\] oneauto-wifi: regulatory.db loaded'
# R59 (legacy/image/m4-tune.sh) and m4c F1's DISABLE_HDMI=1, which post-image.sh writes into pieeprom.upd (R83).
r59='BOOT_ORDER=0xf1 NET_INSTALL_ENABLED=0 NET_INSTALL_AT_POWER_ON=0 ENABLE_SELF_UPDATE=0 FREEZE_VERSION=1 DISABLE_HDMI=1'
# Not a bare 'panic': the command line's panic=5 (N-2) would match.
errors='Kernel panic|Oops|Internal error|EXT4-fs error'
# The loader's radio line (R142: oneauto-modules loads them, then locks, then starts the launcher), oneauto-wireless's
# lines (R128), and OneAuto's while BlueZ has no adapter: QEMU has no radios, so the AP gives up on wlan0 once, and the
# launcher is done (tools/test-qemu-smoke.sh checks they are what the code prints).
wlmodules='\] oneauto-modules: radio modules loaded \(wireless=on\) [0-9.]+s'
modsoff='\] oneauto-modules: module loading off [0-9.]+s'
nowifi='\] wireless: off \(no Wi-Fi chip\) [0-9.]+s'
noadapter='\] wireless: no Bluetooth adapter \(hci0\); waiting for one'
# R134: the banners of the radio and firewall modules (IPv6, Bluetooth, cfg80211, brcmfmac, nf_tables, mmcnr's host).
# None may come before OneAuto's start: the kernel loads no module by itself, and only explicit modprobe calls do.
# M6 (R142): USB storage's too (SCSI's and the two USB drivers'); exFAT prints nothing as it loads.
modload='\] (NET: Registered PF_INET6 protocol family|Bluetooth: |cfg80211: |usbcore: registered new interface driver (brcmfmac|usb-storage|uas)|brcmfmac: |nf_tables: |mmc-bcm2835 |SCSI subsystem initialized)'
# M6: what oneauto-modules and oneauto-storage log (rootfs-overlay/usr/sbin/oneauto-modules, crates/oneauto-storage's
# run.rs; tools/test-qemu-smoke.sh checks them). The card is mmcblk1 in QEMU; p4_made checks p4's size.
modsui='\] oneauto-modules: ui-up [0-9.]+s'
modsnoui='\] oneauto-modules: no ui-up from OneAuto'
# Every kernel-log line the late loader and the helpers it starts print (oneauto-usb in dev); none may come before
# OneAuto's start. The kernel's timestamp is part of it: dev's console has OneAuto's own "wireless:" lines too.
helpers='\[ *[0-9]+\.[0-9]+\] (oneauto-(modules|storage|power|usb): |wireless: )'
# docs/design/power-clock.md: oneauto-power's request FIFO is up.
powerready='\] oneauto-power: ready'
created='\] oneauto-storage: created p4 on mmcblk1: type da, [0-9]+ sectors'
formatting='\] oneauto-storage: formatting mmcblk1p4'
flipped='\] oneauto-storage: mmcblk1p4 is type 07'
mounted='\] oneauto-storage: mounted mmcblk1p4 at /run/media/internal \(exfat\)'
adopted='\] oneauto-storage: adopted the exFAT at 4300 MiB as p4 on mmcblk1: type 07, [0-9]+ sectors'
noroom="\\] oneauto-storage: mmcblk1: too small for OneAuto's layout \\([0-9]+ MiB; it needs [0-9]+ MiB\\): no media partition, nothing written"
# B-H5: an exFAT the helper can't adopt, left as it is; the maintainer's word (oneauto-format-media on p1) formats it.
kept="\\] oneauto-storage: mmcblk1: no p4 over an exFAT that can't be adopted at 4300 MiB: not changed, not mounted"
asked='\] oneauto-storage: mmcblk1: the user asked for a format \(oneauto-format-media on p1\)'
# R116: the kernel's partition scan of an image's card, before the helper adds p4: its list starts with a space, and
# the console may end it with a CR.
layout='\] +mmcblk1: p1 p2 < p5 p6 > p3.?$'
# Task 13: the media thread's first line in QEMU (no display: it waits out SPLASH_WAIT, media/run.rs), and
# media-check's lines (media/pipeline.rs).
mediawait='\] no frame on screen within 3s; starting the media thread anyway'
# w2-reliability: the health layer's wait for the first frame (QEMU has no display: SPLASH_WAIT), and any watchdog line;
# OneAuto's ui-up (after the health start); the OBD poller's first line (tier 3); dev's USB-C link script.
healthwait='\] no frame on screen within 3s; starting the health layer anyway'
watchdogline='\] watchdog: '
uiupwritten='\] /run/oneauto/ui-up written'
vehicleline='\] vehicle: '
# N-1: Wi-Fi internet's lines: the loader's set for it, root starting the helper, OneAuto's thread. None of them with
# the switch off (the default).
netmodules='\] oneauto-modules: (Wi-Fi|firewall) modules loaded \(internet=on\)'
nethelper='\] oneauto-power: network helper started'
netline='\] net: Wi-Fi internet on'
usbline='\] oneauto-usb: '
# media-check's line: the audio, the audio and then the video, or the video alone (a file with no sound).
checkaudio='audio [^→]+ [0-9]+→[0-9]+ [0-9]+ samples \((avdec_[a-z0-9]+|vorbisdec|no decoder)\)'
checkvideo='video [a-z0-9]+ [0-9]+x[0-9]+ [0-9]+ frames \([a-z0-9_]+\)'
checked="^media-check: /run/media/internal/fixtures/[^ ]+: ($checkaudio(; $checkvideo)?|$checkvideo)\$"
gstinit='^media-check: gst init [0-9.]+ ms$'

case "${1:-car}" in car | dev) profile=${1:-car} ;; *) echo "usage: tools/qemu-smoke.sh [car|dev]" >&2; exit 2 ;; esac
out=/build/out-$profile w=/build/smoke/$profile
[ -f "$out/images/sdcard.img" ] || { echo "qemu-smoke: no $out/images/sdcard.img: run tools/br.sh build $profile" >&2; exit 1; }
rm -rf "$w" && mkdir -p "$w"
t=setup qpid=
trap '[ -z "$qpid" ] || kill "$qpid" 2>/dev/null' EXIT
fail() { echo "FAIL $t: $*" >&2; exit 1; }

# card NAME [SIZE]: a copy of the image as $w/NAME.img, padded to a power of two (QEMU's SD model needs one), or to
# SIZE MiB (written 512M), which must be one and hold the image.
card() {
  local img=$w/$1.img size p=1
  cp "$out/images/sdcard.img" "$img"
  size=$(stat -c %s "$img")
  while [ $p -lt "$size" ]; do p=$((p * 2)); done
  if [ -n "${2:-}" ]; then
    p=$((${2%M} << 20))
    if [ $((p & (p - 1))) != 0 ] || [ "$p" -lt "$size" ]; then fail "card $1 $2: not a power of two that holds the image"; fi
  fi
  truncate -s $p "$img"
}
# part NAME N: partition N's start and size, in 512-byte sectors.
part() { sfdisk -d "$w/$1.img" | sed -n "s|^$w/$1.img$2 : start= *\([0-9]*\), size= *\([0-9]*\),.*|\1 \2|p"; }

card a 8192M
read -r s1 _ < <(part a 1)
# R116: p5 the data partition, p6 root A, p3 root B; p4 starts at root B's end (the storage helper's P4_START), and on
# an 8 GiB card runs to 1 MiB short of its end, rounded down to 4 MiB (p4_sectors).
read -r s5 n5 < <(part a 5)
read -r s6 n6 < <(part a 6)
read -r sb nb < <(part a 3)
P4=$((sb + nb)) n4=$(( ((8192 << 11) - (sb + nb) - 2048) / 8192 * 8192 ))
p1=$w/a.img@@$((s1 * 512))
# N-2: the kernel, DTB, cmdline.txt and overlays are slot A's, in a/ (docs/design/ota-design.md §3); config.txt is the sector.
mcopy -i "$p1" ::a/Image ::a/bcm2711-rpi-4-b.dtb ::config.txt ::a/cmdline.txt "$w/"
# Task 13: the CI audio fixtures (tools/make-media-fixtures.sh, made into the volume's /build/media-fixtures) on card
# a's p1, for dev's media_check_on_image to copy onto p4; not the comparison sources, the damaged files, or the videos
# R115 refuses by design (tests/media_video.rs checks they fail and say why).
fixtures=()
if [ "$profile" = dev ] && [ -d /build/media-fixtures ]; then
  for f in /build/media-fixtures/*; do
    case ${f##*/} in src-*.s32 | bad-* | flv1.flv | msmpeg4v3.avi | theora.ogv | vp9-1440p.webm | wmv2.wmv) ;; *) fixtures+=("$f") ;; esac
  done
  mmd -i "$p1" ::fixtures && mcopy -i "$p1" "${fixtures[@]}" ::fixtures/
fi

t=image_ends_after_root_a # R116: the image writes up to root A's squashfs; the 2 GiB slots are table entries
img=$(stat -c %s "$out/images/sdcard.img") sq=$(stat -c %s "$out/images/rootfs.squashfs")
[ "$img" = $((s6 * 512 + sq)) ] || fail "sdcard.img is $img B, not root A's start + the squashfs ($((s6 * 512)) + $sq)"
[ "$n6 $nb" = '4194304 4194304' ] || fail "root A and root B are $n6 and $nb sectors, not 2 GiB each"
[ "$(sfdisk -d "$w/a.img" | sed -n "s|^$w/a.img2 : .*type=\([0-9a-f]*\)\$|\1|p")" = f ] || fail "p2 is not the extended partition: $(sfdisk -d "$w/a.img")"
echo "ok $t: $((img >> 20)) MiB; root A (p6) at $((s6 / 2048)) MiB holds the $((sq >> 20)) MiB squashfs; p4 from $((P4 / 2048)) MiB; card a is 8 GiB"

t=p1_has_eeprom_update # R83: a static check of the card; the hardware checklist sees the bootloader apply it
mcopy -i "$p1" ::recovery.bin ::pieeprom.upd ::pieeprom.sig "$w/" || fail "p1 lacks recovery.bin, pieeprom.upd or pieeprom.sig"
python3 "$out/images/rpi-eeprom/rpi-eeprom-config" "$w/pieeprom.upd" >"$w/pieeprom.conf"
for k in $r59; do grep -qx "$k" "$w/pieeprom.conf" || fail "pieeprom.upd lacks $k: $(cat "$w/pieeprom.conf")"; done
[ "$(head -n 1 "$w/pieeprom.sig")" = "$(sha256sum <"$w/pieeprom.upd" | cut -d' ' -f1)" ] || fail "pieeprom.sig is not pieeprom.upd's sha256"
cmp -s "$w/recovery.bin" "$out/images/rpi-eeprom/recovery.bin" || fail "p1's recovery.bin is not the release's"
echo "ok $t: $(tr '\n' ' ' <"$w/pieeprom.conf"); p1 has $(mdir -i "$p1" :: | sed -n 's/^ *\([0-9 ]*\) bytes free$/\1/p') bytes free"
# The firmware applies config.txt's overlays and QEMU doesn't run it, so the test does, less three: vc4-kms-v3d-pi4
# turns on the HVS and HDMI, which QEMU lacks (an external abort at boot). disable-wifi turns off mmcnr, the controller
# QEMU puts the SD card on, and oneauto-mmcnr leaves mmcnr to bcm2835-mmc, a module (R136): without it sdhci-iproc,
# built in, takes mmcnr and QEMU's card. The card keeps Bluetooth on (R111), and QEMU has none, so the test adds
# disable-bt from the build (p1 holds only config.txt's overlays): it makes the PL011 ttyAMA0, the console below (R127).
ovs=("$out/images/rpi-firmware/overlays/disable-bt.dtbo")
while read -r o; do
  mcopy -i "$p1" "::a/overlays/$o.dtbo" "$w/" && ovs+=("$w/$o.dtbo")
done < <(sed -n 's/^dtoverlay=\([^,]*\).*/\1/p' "$w/config.txt" | grep -vx -e vc4-kms-v3d-pi4 -e disable-wifi -e oneauto-mmcnr)
# QEMU's PM block resets the machine the moment a watchdog is started (its model of PM_RSTC: a full-reset config is a
# reset now), and OneAuto's health layer starts /dev/watchdog after the first frame (w2-reliability). So the test turns
# the PM node off: no bcm2835-wdt, OneAuto runs without a watchdog ("no such device"), and poweroff still prints
# "reboot: Power down" for halt_dev. The watchdog itself is a hardware check (the hardware test plan, item 37).
printf '/dts-v1/;\n/plugin/;\n&{/soc/watchdog@7e100000} { status = "disabled"; };\n' >"$w/qemu-no-wdt.dtso"
"$out/build/linux-custom/scripts/dtc/dtc" -q -@ -I dts -O dtb -o "$w/qemu-no-wdt.dtbo" "$w/qemu-no-wdt.dtso"
ovs+=("$w/qemu-no-wdt.dtbo")
"$out/build/linux-custom/scripts/dtc/fdtoverlay" -i "$w/bcm2711-rpi-4-b.dtb" -o "$w/qemu.dtb" "${ovs[@]}"
# Only for the test: the console from the first instruction on, and the kernel's info lines ("Run /sbin/init"),
# which loglevel=0 hides, with their times.
append="$(tr -d '\n' <"$w/cmdline.txt") earlycon=pl011,mmio32,0xfe201000 console=ttyAMA0,115200 loglevel=7 printk.time=1"
echo "qemu-smoke $profile: -append \"$append\"; overlays: ${ovs[*]##*/}"

# boot NAME CARD: QEMU on $w/CARD.img, its console in $con ($w/NAME.log), its input on fd 3; 300 s at most.
boot() {
  con=$w/$1.log
  : >"$con"
  rm -f "$w/in" && mkfifo "$w/in" && exec 3<>"$w/in"
  timeout 300 qemu-system-aarch64 -M raspi4b -nographic -no-reboot -kernel "$w/Image" -dtb "$w/qemu.dtb" \
    -drive "file=$w/$2.img,if=sd,format=raw" -append "$append" <"$w/in" >"$con" 2>&1 &
  qpid=$! t0=$SECONDS
}
stop() { kill "$qpid" 2>/dev/null || true; wait "$qpid" 2>/dev/null || true; qpid=; exec 3>&-; }
errs() { ! grep -E -- "$errors" "$con" || fail "an error on the console ($con)"; }
# await SECONDS ERE: until the console matches; fails at once on an error or if QEMU is gone.
await() {
  local end=$((SECONDS + $1))
  until grep -qE -- "$2" "$con"; do
    errs
    kill -0 "$qpid" 2>/dev/null || fail "QEMU exited before '$2' ($con)"
    [ $SECONDS -lt $end ] || fail "no '$2' within $1 s ($con)"
    sleep 0.5
  done
}
# hold SECONDS: lets the guest run, failing on an error.
hold() { local end=$((SECONDS + $1)); while [ $SECONDS -lt $end ]; do errs; sleep 1; done; }
# starts FILE: the uptime of each OneAuto start in FILE.
starts() { grep -aoE "$started" "$1" | sed -E 's/.* ([0-9.]+)s after boot/\1/'; }
# The 0.5 s start-time gates (second boot, import, debug flag, M5's start). ONEAUTO_SMOKE_SLACK widens them on a host
# whose other load swings TCG's times by more than that (the shared x86_64 server; docs/dev/buildroot.md).
slack=${ONEAUTO_SMOKE_SLACK:-0.5}
# within A B LIMIT: B - A <= LIMIT (seconds, two decimals).
within() { awk -v a="$1" -v b="$2" -v l="$3" 'BEGIN { exit !(b - a <= l) }'; }
# modules_after START: no radio or firewall module's banner on the console before START, OneAuto's start (R134). The
# kernel's timestamp is found anywhere in the line: the console sometimes puts a stray character before it.
modules_after() {
  local early
  # The timestamp wherever the line has it: ifup's "Waiting for interface eth0" dots, or a stray console character, can
  # come first on the console; a line with none counts as early.
  early=$(grep -aE -- "$modload" "$con" | awk -v s="$1" '{ t = -1; if (match($0, /\[ *[0-9]+\.[0-9]+\]/)) t = substr($0, RSTART + 1, RLENGTH - 2) } t + 0 <= s + 0' || true)
  [ -z "$early" ] || fail "a module loaded before oneauto started at ${1}s: $early ($con)"
}
init_at() { sed -nE 's/^\[ *([0-9.]+)\] Run \/sbin\/init.*/\1/p' "$con" | head -n 1; }
# media_after FILE (media_thread_after_first_frame, G1): OneAuto's media thread waited for the first frame, which
# QEMU never draws: its first line is SPLASH_WAIT (3 s, so at least 2 whole seconds of the log's clock) after the start.
media_after() {
  local a b
  a=$(grep -aE -- "$started" "$1" | head -n 1 | sed -nE 's/.*T[0-9]+:([0-9]+):([0-9]+)Z .*/\1 \2/p')
  b=$(grep -aE -- "$mediawait" "$1" | head -n 1 | sed -nE 's/.*T[0-9]+:([0-9]+):([0-9]+)Z .*/\1 \2/p')
  if [ -z "$a" ] || [ -z "$b" ]; then fail "no start or no media thread line in $1"; fi
  awk -v a="$a" -v b="$b" 'BEGIN { split(a, x, " "); split(b, y, " "); exit !(y[1] * 60 + y[2] - x[1] * 60 - x[2] >= 2) }' ||
    fail "the media thread started at :$b, OneAuto at :$a: it did not wait for the first frame ($1)"
}
# health_after LOG [N] (watchdog_after_first_frame, w2-reliability): in OneAuto's run from its Nth start in LOG (the
# first), the health layer waited for the first frame, and the watchdog's first line comes after that wait.
health_after() {
  local from l h wd
  from=$(grep -anE -- "$started" "$1" | sed -n "${2:-1}s/:.*//p")
  [ -n "$from" ] || fail "no start ${2:-1} in $1"
  l=$(tail -n +"$from" "$1")
  h=$(grep -naE -- "$healthwait" <<<"$l" | head -n 1 | cut -d: -f1)
  wd=$(grep -naE -- "$watchdogline" <<<"$l" | head -n 1 | cut -d: -f1)
  if [ -z "$h" ] || [ -z "$wd" ] || [ "$wd" -le "$h" ]; then fail "the watchdog did not start after the first frame's wait ($1)"; fi
}
# storage_after START (storage_after_ui_up, R142): the loader saw ui-up, and no line of the loader or a helper it starts
# (the storage helper, oneauto-power, the wireless launcher) comes before START, OneAuto's start; oneauto-power started.
storage_after() {
  local early
  ! grep -qaE -- "$modsnoui" "$con" || fail "oneauto-modules went on without ui-up ($con)"
  grep -qaE -- "$modsui" "$con" || fail "no oneauto-modules ui-up line ($con)"
  early=$(grep -aE -- "$helpers" "$con" | awk -v s="$1" '{ t = -1; if (match($0, /\[ *[0-9]+\.[0-9]+\]/)) t = substr($0, RSTART + 1, RLENGTH - 2) } t + 0 <= s + 0' || true)
  [ -z "$early" ] || fail "the loader or a helper ran before oneauto started at ${1}s: $early ($con)"
  grep -qaE -- "$powerready" "$con" || fail "oneauto-power did not start ($con)"
}
# p4of CARD: p4's start, size and type as sfdisk reads CARD's table; serial CARD: p4's exFAT volume serial.
p4of() { sfdisk -d "$w/$1.img" | sed -n "s|^$w/$1.img4 : start= *\([0-9]*\), size= *\([0-9]*\), type=\([0-9a-f]*\)\$|\1 \2 \3|p"; }
serial() { dd if="$w/$1.img" bs=512 skip="$P4" count=1 status=none | od -An -tx1 -j100 -N4 | tr -d ' \n'; }
# sector CARD N: sector N of CARD (or of the image, for CARD -), in hex.
sector() { local f=$w/$1.img; [ "$1" != - ] || f=$out/images/sdcard.img; dd if="$f" bs=512 skip="$2" count=1 status=none | od -An -tx1 | tr -d ' \n'; }
# p4_made CARD: p4 at root B's end, to 1 MiB short of the 8 GiB card's end, as type 7; sector 0 the image's but for
# entry 4 (R146), and the EBRs of p5 and p6 the image's (the helper writes sector 0 only).
p4_made() {
  [ "$(p4of "$1")" = "$P4 $n4 7" ] || fail "p4 on $1 is '$(p4of "$1")', not $P4 $n4 7: $(sfdisk -d "$w/$1.img")"
  cmp -s -n 494 "$out/images/sdcard.img" "$w/$1.img" || fail "sector 0's bytes 0-493 (p1-p3) changed on $1"
  [ "$(dd if="$w/$1.img" bs=1 skip=510 count=2 status=none | od -An -tx1 | tr -d ' ')" = 55aa ] || fail "no 0x55AA on $1"
  local e
  for e in $((s5 - 8192)) $((s6 - 8192)); do [ "$(sector "$1" $e)" = "$(sector - $e)" ] || fail "the EBR at sector $e changed on $1"; done
}
# datafs CMD: debugfs CMD on the data partition (p5; s5 and n5 are its start and size) as the card holds it now (a copy,
# with the journal of a killed guest replayed). datafs CMD [CARD]: on card a, or CARD.
datafs() {
  dd if="$w/${2:-a}.img" of="$w/data.img" bs=512 skip="$s5" count="$n5" status=none
  e2fsck -fy "$w/data.img" >/dev/null 2>&1 || true
  debugfs -R "$1" "$w/data.img" 2>/dev/null
}
inode() { awk '$NF == "gst-registry.bin" { print $1 }'; }

# up NAME CARD: a boot to OneAuto's start and 30 s past it, on the console (dev). Sets x, its start.
up() {
  boot "$1" "$2"
  t="$1: boots"
  await 120 'Run /sbin/init'
  await 125 "$started"
  x=$(starts "$con" | head -n 1)
  within 0 "$x" 120 || fail "oneauto started ${x}s after boot"
  await 60 "$nodisplay"
  t=no_respawn_storm
  hold 30
  [ "$(starts "$con" | wc -l)" = 1 ] || fail "OneAuto started $(starts "$con" | wc -l) times in 30 s ($con)"
  t=modules_after_start
  # The debug card too: oneauto-modules loads the Wi-Fi modules its oneauto-wifi uses, after OneAuto's ui-up (R142).
  modules_after "$x"
  t=storage_after_ui_up
  storage_after "$x"
  t=usb_link_after_ui_up # dev-xp: oneauto-modules starts oneauto-usb after the lock (QEMU's DT keeps the port off: it says so)
  grep -qaE -- "$usbline" "$con" || fail "oneauto-usb did not run ($con)"
  t=media_thread_after_first_frame
  media_after "$con"
  t=watchdog_after_first_frame
  health_after "$con"
  echo "ok $1: Run /sbin/init at $(init_at)s, oneauto started at ${x}s, no display, one start in 30 s, no module, helper or media thread before it"
}

# as_root CMDS [SECONDS]: runs CMDS in the dev console's root shell and prints their output, between markers the
# echoed command line doesn't contain (random: callers run this in a subshell); 120 s at most, or SECONDS.
as_root() {
  local m=$RANDOM$RANDOM
  printf 'echo "M-""BEGIN:%s:"; %s; echo "M-""END:%s:"\n' "$m" "$1" "$m" >&3
  await "${2:-120}" "^M-END:$m:"
  sed -n "/^M-BEGIN:$m:/,/^M-END:$m:/p" "$con" | tr -d '\r' | grep -v '^M-'
}

# devchecks NAME: the running dev image's security settings (Review Focus; ⚠️2 of Task 4's review). Sets reg, the
# registry's inode on the data partition: none (S-M5).
devchecks() {
  local o
  t="$1: devchecks"
  await 30 'login:'
  printf 'root\n' >&3
  await 30 $'(^|\r)# '
  # shellcheck disable=SC2016  # expanded by the guest's shell
  o=$(as_root 'grep -E " / | /var/lib/oneauto | /run/dropbear " /proc/mounts; grep -E "^(Uid|Gid|Groups|CapInh|CapPrm|CapEff|CapBnd|NoNewPrivs):" /proc/$(pidof oneauto)/status; echo "setid-files: $(find / -xdev -type f -perm /6000 2>/dev/null | wc -l)"; ls -ian /var/lib/oneauto | cat; ls -nd /var/lib/oneauto/dropbear | cat; ls -ln /usr/lib/gstreamer-1.0/registry.bin | cat; tr "\0" "\n" </proc/$(pidof oneauto)/environ | grep "^GST_REGISTRY="; cat /etc/oneauto-dev; echo "root-dev: $(basename "$(readlink /sys/dev/block/$(awk "\$5 == \"/\" { print \$3 }" /proc/self/mountinfo))")"; ls -ln /run/oneauto-update/request | cat')
  printf '%s\n' "$o" >"$w/$1.checks"
  grep -qE '^/dev/root / squashfs ro[ ,]' <<<"$o" || fail "/ is not the read-only squashfs: $o"
  grep -qx 'root-dev: mmcblk1p6' <<<"$o" || fail "/ is not root A, p6 (R116): $o"
  local dataopts opt
  dataopts=$(awk '$2 == "/var/lib/oneauto" { print $4 }' <<<"$o")
  for opt in rw nosuid nodev noexec noatime; do [[ ",$dataopts," == *",$opt,"* ]] || fail "the data partition lacks $opt: $dataopts"; done
  grep -qE $'^Uid:\t1001\t1001\t1001\t1001$' <<<"$o" || fail "OneAuto is not uid 1001: $o"
  grep -qE $'^Gid:\t1001\t1001\t1001\t1001$' <<<"$o" || fail "OneAuto is not gid 1001: $o"
  grep -qE $'^NoNewPrivs:\t1$' <<<"$o" || fail "OneAuto has no NoNewPrivs: $o"
  # The update helper's request pipe: OneAuto's group may write it (a boot umask once left it root's alone).
  grep -qE '^prw--w---- +1 +0 +1001 ' <<<"$o" || fail "OneAuto can't write the update request pipe: $o"
  # L8: one group, no capabilities, and no setuid or setgid file on the squashfs (post-fakeroot.sh).
  grep -qE $'^Groups:\t1001 ?$' <<<"$o" || fail "OneAuto's groups are not 1001 alone: $o"
  for c in CapInh CapPrm CapEff; do grep -qE "^$c:"$'\t''0+$' <<<"$o" || fail "OneAuto has $c: $o"; done
  grep -qx 'setid-files: 0' <<<"$o" || fail "a setuid or setgid file on the root: $o"
  # R103: dropbear's host keys on the data partition (p5, R116), in root's 0700 directory bound on /run/dropbear;
  # the dev marker.
  grep -qE '^/dev/mmcblk1p5 /var/lib/oneauto ext4 ' <<<"$o" || fail "/var/lib/oneauto is not p5, by device: $o"
  grep -qE '^/dev/mmcblk1p5 /run/dropbear ext4 ' <<<"$o" || fail "/run/dropbear is not bound from the data partition: $o"
  grep -qE '^drwx------ +[0-9]+ 0 +0 .* /var/lib/oneauto/dropbear$' <<<"$o" || fail "the data partition's dropbear directory is not root's 0700: $o"
  grep -qF 'OneAuto dev image (R103)' <<<"$o" || fail "no /etc/oneauto-dev: $o"
  reg=$(inode <<<"$o")
  [ -z "$reg" ] || fail "a GStreamer registry on the data partition (S-M5): $o"
  grep -qE '^-rw-r--r-- +1 0 +0 .* /usr/lib/gstreamer-1.0/registry.bin$' <<<"$o" || fail "no root 0644 registry in the squashfs: $o"
  grep -qx 'GST_REGISTRY=/usr/lib/gstreamer-1.0/registry.bin' <<<"$o" || fail "OneAuto's GST_REGISTRY is not the squashfs's: $o"
  echo "ok $1: / ro squashfs from p6, data p5 $dataopts, OneAuto uid/gid 1001 with NoNewPrivs, its registry the squashfs's"
}

# halt_dev: poweroff, whose init shutdown lines stop OneAuto and unmount the data partition; QEMU exits at the power-down.
halt_dev() { printf 'poweroff\n' >&3; await 60 'reboot: |System halted'; stop; }

if [ "$profile" = dev ]; then
  up dev-1 a
  devchecks dev-1
  reg1=$reg x1=$x
  t=kernel_hardened # S-M6: the cmdline's sysctls are set, and /run and /tmp are noexec (dev's own exec tmpfs at
  # /run/oneauto-dev, root's 0755); OneAuto can neither read the kernel log nor see kernel addresses
  # shellcheck disable=SC2016  # expanded by the guest's shell
  o=$(as_root 'for k in kernel/kptr_restrict kernel/dmesg_restrict kernel/unprivileged_bpf_disabled kernel/perf_event_paranoid kernel/io_uring_disabled fs/protected_symlinks fs/protected_hardlinks fs/protected_fifos fs/protected_regular; do echo "$k=$(cat /proc/sys/$k)"; done; grep -E " /run | /tmp | /run/oneauto-dev " /proc/mounts; ls -ldn /run/oneauto-dev | cat; chpst -u oneauto:oneauto dmesg >/dev/null 2>&1 && echo oneauto-reads-dmesg; chpst -u oneauto:oneauto head -n 3 /proc/kallsyms | awk "{ print \"kallsyms: \" \$1 }"')
  printf '%s\n' "$o" >"$w/dev-1.hardening"
  for k in kernel/kptr_restrict=2 kernel/dmesg_restrict=1 kernel/unprivileged_bpf_disabled=1 kernel/perf_event_paranoid=2 kernel/io_uring_disabled=2 \
    fs/protected_symlinks=1 fs/protected_hardlinks=1 fs/protected_fifos=2 fs/protected_regular=2; do
    grep -qx "$k" <<<"$o" || fail "not $k: $o"
  done
  for m in /run /tmp; do grep -qE "^tmpfs $m tmpfs [^ ]*nosuid,nodev,noexec" <<<"$o" || fail "$m is not nosuid,nodev,noexec: $o"; done
  { grep -qE '^tmpfs /run/oneauto-dev tmpfs rw,nosuid,nodev,' <<<"$o" && ! grep -qE '^tmpfs /run/oneauto-dev .*noexec' <<<"$o"; } ||
    fail "no exec tmpfs at /run/oneauto-dev: $o"
  grep -qE '^drwxr-xr-x +[0-9]+ 0 +0 .* /run/oneauto-dev$' <<<"$o" || fail "/run/oneauto-dev is not root's 0755: $o"
  ! grep -q oneauto-reads-dmesg <<<"$o" || fail "oneauto reads the kernel log: $o"
  # No /proc/kallsyms at all (no KALLSYMS) is as good as zeros.
  k=$(grep '^kallsyms: ' <<<"$o" || true)
  [ -z "$k" ] || ! grep -qvE '^kallsyms: 0+$' <<<"$k" || fail "oneauto sees kernel addresses: $o"
  echo "ok $t: $(grep -c = <<<"$o") sysctls as the cmdline says, /run and /tmp noexec, no kernel log or addresses for oneauto"
  t=kernel_sees_the_layout # R116: the kernel's scan of card a before p4 exists: p2 extended, with p5 and p6 in it
  grep -qaE -- "$layout" "$con" || fail "no '$layout' ($con)"
  echo "ok $t: $(grep -aoE 'mmcblk1: p1 p2 < p5 p6 > p3' "$con" | head -n 1), / from p6"
  t=import_ran_beside_oneauto
  grep -qE -- "$nocert" "$con" || fail "no oneauto-import-cert line ($con)"
  grep -qaE -- "$etccert" "$con" || fail "OneAuto did not resolve /etc's pair without one on the data partition ($con)"
  # R85: what the first boot's registry and font cache cost, here (TCG, slower than a Pi 4), and R84's import with
  # nothing on p1. With R85a's cache in the squashfs, an empty XDG_CACHE_HOME gets no cache file; the cold scan is
  # timed with that cachedir left out of fonts.conf. First, the crng: QEMU has no RNG200, and fontconfig's first
  # getrandom() would otherwise wait for it (about 1.5 s of kernel time, which Task 5's 2 s cold scan included).
  # shellcheck disable=SC2016  # expanded by the guest's shell
  as_root 'dd if=/dev/random of=/dev/null bs=1 count=1 2>/dev/null; for i in 1 2; do GST_REGISTRY=/tmp/r.bin time gst-inspect-1.0 >/dev/null; done; for i in 1 2; do XDG_CACHE_HOME=/tmp/c time fc-list >/dev/null; done; echo "new-cache-files: $(ls -A /tmp/c/fontconfig 2>/dev/null | wc -l)"; ls /var/cache/fontconfig | cat; sed "\|<cachedir>/var/cache/fontconfig</cachedir>|d" /etc/fonts/fonts.conf >/tmp/cold.conf; FONTCONFIG_FILE=/tmp/cold.conf XDG_CACHE_HOME=/tmp/d time fc-list >/dev/null; time /usr/sbin/oneauto-import-cert' >"$w/dev-1.times"
  echo "registry built then reused (gst-inspect-1.0), fc-list twice, fc-list cold, the import with p1 empty: $(grep '^real' "$w/dev-1.times" | paste -sd ' ')"
  t=font_cache_prebuilt # R85a
  secs() { grep '^real' "$w/dev-1.times" | sed -n "$1p" | awk '{ sub(/m/, "", $2); sub(/s/, "", $3); print $2 * 60 + $3 }'; }
  fc1=$(secs 3) cold=$(secs 5)
  # A stale cache shows as a new cache file; the times follow the host's load, so the gate is the cold scan's.
  grep -qx 'new-cache-files: 0' "$w/dev-1.times" || fail "fontconfig wrote a cache of its own ($w/dev-1.times)"
  awk -v s="$fc1" -v c="$cold" 'BEGIN { exit !(s < c) }' || fail "the first fc-list took ${fc1}s, a cold scan ${cold}s ($w/dev-1.times)"
  grep -qE -- '-le64\.cache-[0-9]+$' "$w/dev-1.times" || fail "no cache in /var/cache/fontconfig ($w/dev-1.times)"
  ! grep -q fontconfig "$w/dev-1.checks" || fail "a font cache on the data partition ($w/dev-1.checks)"
  echo "ok $t: the first fc-list took ${fc1}s and wrote no cache; a cold scan takes ${cold}s"
  # R158: gst::init alone as OneAuto runs it (S-M5: the squashfs's registry), three times, as oneauto; the median, in ms.
  initonly='for i in 1 2 3; do chpst -u oneauto:oneauto env GST_REGISTRY=/usr/lib/gstreamer-1.0/registry.bin XDG_CACHE_HOME=/run/oneauto/cache oneauto --media-check --init-only; done'
  init_ms() { as_root "$initonly" | tee "$w/$1.gst-init" | grep -E -- "$gstinit" | sed -E 's/.* ([0-9.]+) ms$/\1/' | sort -n | sed -n 2p; }
  g1=$(init_ms dev-1)
  [ -n "$g1" ] || fail "no gst init time: $(cat "$w/dev-1.gst-init")"
  t=registry_prebuilt # S-M5: what the squashfs's registry saves: gst::init with no registry (a full scan, as a registry on
  # /run would cost at every boot), three times, against the prebuilt one's
  # shellcheck disable=SC2016  # expanded by the guest's shell
  cold=$(as_root 'for i in 1 2 3; do chpst -u oneauto:oneauto env GST_REGISTRY=/tmp/cold-$i.bin XDG_CACHE_HOME=/run/oneauto/cache oneauto --media-check --init-only; done' |
    tee "$w/dev-1.gst-cold" | grep -E -- "$gstinit" | sed -E 's/.* ([0-9.]+) ms$/\1/' | sort -n | sed -n 2p)
  [ -n "$cold" ] || fail "no cold gst init time: $(cat "$w/dev-1.gst-cold")"
  awk -v g="$g1" -v c="$cold" 'BEGIN { exit !(g < c) }' || fail "gst::init took ${g1} ms with the squashfs's registry, ${cold} ms with none"
  echo "ok $t: gst::init ${g1} ms with the squashfs's registry, ${cold} ms with none (medians of 3, TCG)"
  t=no_debug_flag_no_p1 # without oneauto-debug: p1 unmounted, info level, no copies; and what the one look costs
  # shellcheck disable=SC2016  # expanded by the guest's shell
  o=$(as_root 'echo "p1-mounts: $(grep -c mmcblk1p1 /proc/mounts)"; ls /run | cat; tr "\0" "\n" </proc/$(pidof oneauto)/environ | grep -E "^(RUST_LOG|GST_DEBUG)"; a=$(cut -d" " -f1 /proc/uptime); for i in 1 2 3 4 5 6 7 8 9 10; do /usr/sbin/oneauto-logcopy check; done; echo "check-10x: $a $(cut -d" " -f1 /proc/uptime)"')
  printf '%s\n' "$o" >"$w/dev-1.debug"
  grep -qx 'p1-mounts: 0' <<<"$o" || fail "p1 is mounted: $o"
  ! grep -qE '^oneauto-(debug|gst)' <<<"$o" || fail "debug-log files in /run without the flag: $o"
  [ "$(grep -E '^(RUST_LOG|GST_DEBUG)' <<<"$o")" = RUST_LOG=info ] || fail "OneAuto's log levels: $o"
  check=$(sed -n 's/^check-10x: //p' <<<"$o" | awk '{ printf "%.1f", ($2 - $1) * 100 }')
  echo "ok $t: p1 unmounted, RUST_LOG=info; oneauto-logcopy check without the flag: ${check} ms each (10 runs, TCG)"
  t=kernel_never_autoloads # R134, R142: an empty modprobe path, and only the modules /etc/oneauto/modules lists
  # oneauto-modules loads the storage set, then (wireless=on, the default) the radio list, then turns loading off.
  # shellcheck disable=SC2016  # expanded by the guest's shell
  o=$(as_root 'echo "modprobe-path:[$(cat /proc/sys/kernel/modprobe)]"; echo "modules: $(wc -l </proc/modules)"; echo "modules_disabled: $(cat /proc/sys/kernel/modules_disabled)"; for m in $(cut -d" " -f1 /proc/modules); do sed "s/^!//; s/-/_/g" /etc/oneauto/modules | grep -qx "$m" || echo "unlisted: $m"; done; for m in exfat ntfs3 sd_mod uas usb_storage scsi_mod; do grep -q "^$m " /proc/modules && echo "storage: $m"; done; ls -ldn /run/oneauto-late /run/oneauto-late/modules-ready | cat')
  printf '%s\n' "$o" >"$w/dev-1.modules"
  grep -qx 'modprobe-path:\[\]' <<<"$o" || fail "the kernel can still load modules by itself: $o"
  ! grep -q '^unlisted: ' <<<"$o" || fail "a module /etc/oneauto/modules doesn't list is loaded: $o"
  [ "$(grep -c '^storage: ' <<<"$o")" = 6 ] || fail "the storage modules aren't all loaded: $o"
  echo "ok $t: no modprobe path; $(sed -n 's/^modules: //p' <<<"$o") modules loaded, all listed, the storage set among them"
  t=modules_locked # R142: no module can load for the rest of the boot; the state is root's
  grep -qx 'modules_disabled: 1' <<<"$o" || fail "module loading is still on: $o"
  grep -qE '^drwxr-xr-x +[0-9]+ 0 +0 .* /run/oneauto-late$' <<<"$o" || fail "/run/oneauto-late is not root's 0755: $o"
  grep -qE '^-.* 0 +0 .* /run/oneauto-late/modules-ready$' <<<"$o" || fail "no root modules-ready: $o"
  echo "ok $t: kernel.modules_disabled=1; /run/oneauto-late root's 0755 with modules-ready"
  t=feature_processes_on_first_use # 0.12: the CAN, mesh, radio and Bluetooth decoder processes (and the radio's
  # workers) start only when OneAuto first asks root for them (oneauto-power's c, n, f, u): none at idle after boot. The idle list is kept for review.
  # shellcheck disable=SC2016  # expanded by the guest's shell
  o=$(as_root 'for p in /proc/[0-9]*; do cat "$p/comm" 2>/dev/null; done | sort | uniq -c | tr -s " " | tr "\n" ";"; echo; cut -d" " -f1 /proc/modules | sort | tr "\n" " "; echo')
  printf '%s\n' "$o" >"$w/dev-1.idle"
  ! grep -qE '(^|;) ?[0-9]+ (oneauto-can|oneauto-mesh|oneauto-radio|oneauto-btaudio|oneauto-mediad|oneauto-maps|oneauto-speechd|oneauto-navd|rtl_433|rtl_sdr);' <<<"$o" || fail "a feature process runs at idle: $o"
  echo "ok $t: $(grep -m 1 ' oneauto;' <<<"$o")"
  echo "idle modules: $(tail -n 1 <<<"$o")"
  t=mounts_are_read_only # R144: p4 read-only, nodev, nosuid, noexec, noatime, as root's; the raw node root's 600
  await 120 "$mounted"
  # shellcheck disable=SC2016  # expanded by the guest's shell
  o=$(as_root 'grep " /run/media/" /proc/mounts; ls -ldn /run/media /run/media/internal | cat; ls -ln /dev/mmcblk1p4 | cat')
  printf '%s\n' "$o" >"$w/dev-1.media"
  grep -qE '^/dev/mmcblk1p4 /run/media/internal exfat ro,nosuid,nodev,noexec,noatime,' <<<"$o" || fail "p4's mount: $o"
  # g-mapproc: the volumes are the map reader's (uid 1012), read-only, and group oneauto's to read.
  for opt in nosymfollow uid=1012 gid=1001 fmask=0137 dmask=0027 iocharset=utf8; do
    grep -qE "^/dev/mmcblk1p4 .*[ ,]${opt}[ ,]" <<<"$o" || fail "p4 lacks $opt: $o"
  done
  [ "$(grep -cE '^[^ ]+ /run/media/' <<<"$o")" = 1 ] || fail "a mount under /run/media besides p4's: $o"
  grep -qE '^drwxr-xr-x +[0-9]+ 0 +0 .* /run/media$' <<<"$o" || fail "/run/media is not root's 0755: $o"
  # The exFAT's root, as the mount options make it: the map reader's (1012), readable by group oneauto (1001) too.
  grep -qE '^drwxr-x--- +[0-9]+ 1012 +1001 .* /run/media/internal$' <<<"$o" || fail "p4's root is not 1012:1001 0750: $o"
  grep -qE '^brw------- +1 0 +0 .* /dev/mmcblk1p4$' <<<"$o" || fail "/dev/mmcblk1p4 is not root's 600: $o"
  echo "ok $t: $(grep ' /run/media/internal ' <<<"$o" | cut -d' ' -f1-4)"
  t=wireless_no_radios # QEMU has none: one give-up line, the launcher done, BlueZ up with no adapter once, no AP listener
  # shellcheck disable=SC2016  # expanded by the guest's shell
  o=$(as_root 'echo "off: $(cat /run/oneauto-wireless/wireless-off)"; for p in hostapd udhcpd dbus-daemon bluetoothd oneauto-wireless; do echo "$p: $(pidof $p | wc -w)"; done; ls /run/oneauto-wireless | cat; ls -nd /var/lib/oneauto/wireless /run/oneauto-wireless/state/bluetooth | cat; grep -c " /run/oneauto-wireless/state " /proc/mounts; awk "FNR > 1 && (\$4 == \"0A\" || FILENAME ~ /udp/) { print \"listen: \" FILENAME \" \" \$2 }" /proc/net/tcp /proc/net/udp')
  printf '%s\n' "$o" >"$w/dev-1.wireless"
  grep -qx 'off: no Wi-Fi chip' <<<"$o" || fail "the launcher's reason: $o"
  for p in 'hostapd: 0' 'udhcpd: 0' 'dbus-daemon: 1' 'bluetoothd: 1' 'oneauto-wireless: 1'; do grep -qx "$p" <<<"$o" || fail "not '$p': $o"; done
  grep -qx 'wireless-off' <<<"$o" || fail "no wireless-off in /run/oneauto-wireless: $o"
  ! grep -qE '^(ap-ready|hostapd.conf)$' <<<"$o" || fail "an AP's files without an AP: $o"
  grep -qE '^drwx------ +[0-9]+ 0 +0 .* /var/lib/oneauto/wireless$' <<<"$o" || fail "the data partition's wireless/ is not root's 0700: $o"
  grep -qE '^drwx------ +[0-9]+ 0 +0 .* /run/oneauto-wireless/state/bluetooth$' <<<"$o" || fail "the state's bluetooth/ is not root's 0700: $o"
  grep -qx 1 <<<"$o" || fail "the data partition's wireless/ is not bound at /run/oneauto-wireless/state (R138): $o"
  ! grep -qE '^listen: .*:(15A1|0043)$' <<<"$o" || fail "an AP listener without an AP: $o"
  [ "$(grep -cE -- "$wlmodules" "$con")" = 1 ] || fail "not one 'radio modules loaded' line ($con)"
  [ "$(grep -cE -- "$nowifi" "$con")" = 1 ] || fail "not one 'no Wi-Fi chip' line ($con)"
  # The launcher starts once module loading is off: its first line comes after the loader's lock.
  [ "$(grep -naE -- "$modsoff" "$con" | cut -d: -f1)" -lt "$(grep -naE -- '\[ *[0-9]+\.[0-9]+\] wireless: ' "$con" | head -n 1 | cut -d: -f1)" ] ||
    fail "the launcher ran before module loading was off ($con)"
  [ "$(grep -caE -- "$noadapter" "$con")" = 1 ] || fail "OneAuto's no-adapter line is not there exactly once ($con)"
  echo "ok $t: $(grep -c '^listen: ' <<<"$o") listeners, none on 5277 or 67; the launcher gave up on wlan0 once, its bluetoothd watcher stays; BlueZ has no adapter, said once"
  t=image_hostapd_reads_each_width # R145: the launcher's own hostapd_conf, then the image's hostapd, which gets past the
  # file to the nl80211 driver (no wlan0 here). 0.7.0-pre1's noscan stopped all three widths at "Failed to initialize
  # interface": its hostapd lacked OpenWrt's patch, which the image now carries, so the same key passes.
  # shellcheck disable=SC2016  # expanded by the guest's shell
  o=$(as_root 'sed -n "/^hostapd_conf() {/,/^}/p" /usr/sbin/oneauto-wireless >/tmp/hc; for m in 80 40 20; do (etc=/etc ssid=OneAuto-0000 c=IN sta=2 psk=AAAAAAAAAAAAAAAAAAAA; . /tmp/hc; hostapd_conf $m) >/tmp/hc.$m; timeout 10 hostapd /tmp/hc.$m >/tmp/ho.$m 2>&1; echo "$m: parse=$(grep -cE "^Line [0-9]+:|errors found|Failed to initialize interface" /tmp/ho.$m) driver=$(grep -c driver /tmp/ho.$m) lines=$(grep -c "" /tmp/hc.$m) noscan=$(grep -cx noscan=1 /tmp/hc.$m)"; done; cat /tmp/ho.20')
  printf '%s\n' "$o" >"$w/dev-1.hostapd"
  for m in 80 40 20; do
    grep -qxE "$m: parse=0 driver=[1-9][0-9]* lines=2[0-9] noscan=1" <<<"$o" || fail "the image's hostapd refused the $m MHz hostapd.conf: $o"
  done
  echo "ok $t: past each file, noscan=1 included (OpenWrt's patch), to the driver at 80, 40 and 20 MHz ($(grep -m 1 'driver' <<<"$o"))"
  t=dirs_sysinit_cost # R138: what oneauto-dirs adds before OneAuto, timed on a copy of it 10 times, less the loop's own cost
  # shellcheck disable=SC2016  # expanded by the guest's shell
  o=$(as_root 'mkdir -p /tmp/dc/data && sed "s|^run=/run data=/var/lib/oneauto\$|run=/tmp/dc/run data=/tmp/dc/data|" /usr/sbin/oneauto-dirs >/tmp/dc/d && a=$(cut -d" " -f1 /proc/uptime); for i in 1 2 3 4 5 6 7 8 9 10; do rm -rf /tmp/dc/run; mkdir /tmp/dc/run; sh /tmp/dc/d; umount /tmp/dc/run/oneauto-wireless/state; done; b=$(cut -d" " -f1 /proc/uptime); for i in 1 2 3 4 5 6 7 8 9 10; do rm -rf /tmp/dc/run; mkdir /tmp/dc/run; umount /tmp/dc/none 2>/dev/null; done; echo "dirs-10x: $a $b $(cut -d" " -f1 /proc/uptime)"; ls -nd /tmp/dc/data/wireless | cat')
  grep -qE '^drwx------ +[0-9]+ 0 +0 .* /tmp/dc/data/wireless$' <<<"$o" || fail "the copy made no root 0700 state: $o"
  dirs_ms=$(sed -n 's/^dirs-10x: //p' <<<"$o" | awk '{ printf "%.1f", (($2 - $1) - ($3 - $2)) * 100 }')
  echo "ok $t: ${dirs_ms} ms a run (10 runs less the loop's own, TCG)"
  t=data_mount_by_device # R116: fstab's device lines against the LABEL= they replaced, 20 mounts of each, the second
  # of two interleaved rounds (the first warms the cache). By device includes QEMU's failed first try (mmcblk0p5);
  # the Pi has none.
  # shellcheck disable=SC2016  # expanded by the guest's shell
  o=$(as_root 'mkdir -p /tmp/m; lab() { i=0; while [ $i -lt 20 ]; do mount -t ext4 LABEL=oneauto-data /tmp/m && umount /tmp/m || echo MOUNT-FAILED; i=$((i + 1)); done; }; dev() { i=0; while [ $i -lt 20 ]; do { mount -t ext4 /dev/mmcblk0p5 /tmp/m 2>/dev/null || mount -t ext4 /dev/mmcblk1p5 /tmp/m; } && umount /tmp/m || echo MOUNT-FAILED; i=$((i + 1)); done; }; lab; dev; a=$(cut -d" " -f1 /proc/uptime); lab; b=$(cut -d" " -f1 /proc/uptime); dev; echo "mounts-20x: $a $b $(cut -d" " -f1 /proc/uptime)"')
  ! grep -q MOUNT-FAILED <<<"$o" || fail "a mount failed: $o"
  read -r ma mb mc <<<"$(sed -n 's/^mounts-20x: //p' <<<"$o")"
  lab_ms=$(awk -v a="$ma" -v b="$mb" 'BEGIN { printf "%.1f", (b - a) * 50 }') dev_ms=$(awk -v b="$mb" -v c="$mc" 'BEGIN { printf "%.1f", (c - b) * 50 }')
  awk -v l="$lab_ms" -v d="$dev_ms" 'BEGIN { exit !(d <= l) }' || fail "a mount by device took ${dev_ms} ms, by label ${lab_ms} ms"
  echo "ok $t: ${dev_ms} ms a mount by device, ${lab_ms} ms by LABEL= (20 each, TCG)"
  t=baked_cert_readable_by_oneauto_only # R89, when the build had secrets/'s pair
  o=$(as_root 'ls -ln /etc/oneauto 2>&1 | cat; chpst -u oneauto:oneauto cat /etc/oneauto/headunit.key >/dev/null && echo oneauto-reads-key')
  printf '%s\n' "$o" >"$w/dev-1.cert"
  if grep -q 'No such file' <<<"$o"; then
    echo "SKIP $t: no certificate baked into this image (secrets/ lacked the pair)"
  else
    for f in crt key; do
      grep -qE "^-rw-r----- +1 0 +1001 .* headunit\.$f\$" <<<"$o" || fail "/etc/oneauto/headunit.$f is not root:oneauto 0640: $o"
    done
    grep -qx oneauto-reads-key <<<"$o" || fail "oneauto cannot read the baked key: $o"
    echo "ok $t: /etc/oneauto/headunit.{crt,key} root:1001 0640, readable by oneauto"
  fi
  halt_dev
  t=p4_created_to_card_end # R146: the first boot made p4 as 0xDA, formatted it, flipped it to 7 and mounted it
  for l in "$created" "$formatting" "$flipped" "$mounted"; do grep -qaE -- "$l" "$w/dev-1.log" || fail "no '$l' ($w/dev-1.log)"; done
  p4_made a
  ser=$(serial a)
  echo "ok $t: $(p4of a); exFAT serial $ser; p1-p3 as the image's"
  up dev-2 a
  devchecks dev-2
  t=p4_kept_second_boot # R146: mounted, never formatted again
  await 120 "$mounted"
  ! grep -qaE -- "$formatting|$created" "$con" || fail "the second boot formatted p4 again ($con)"
  echo "ok $t: mounted, no format"
  t=registry_second_boot_within_20ms # R158, S-M5: the second boot loads the same squashfs registry, no rebuild
  g2=$(init_ms dev-2)
  [ -n "$g2" ] || fail "no gst init time: $(cat "$w/dev-2.gst-init")"
  within "$(awk -v a="$g1" 'BEGIN { print a / 1000 }')" "$(awk -v a="$g2" 'BEGIN { print a / 1000 }')" 0.02 ||
    fail "gst::init took ${g2} ms on the second boot, ${g1} ms on the first"
  echo "ok $t: gst::init ${g1} ms on the first boot, ${g2} ms on the second (medians of 3, TCG)"
  t=media_check_on_image # Task 13, R140: each audio fixture decodes with the image's GStreamer and FFmpeg, as oneauto,
  # from the internal exFAT
  if [ ${#fixtures[@]} = 0 ]; then
    echo "SKIP $t: no /build/media-fixtures in the volume (tools/make-media-fixtures.sh)"
  else
    as_root 'mkdir -p /tmp/p1 && mount -t vfat -o ro /dev/mmcblk1p1 /tmp/p1 && mount -o remount,rw /run/media/internal && cp -r /tmp/p1/fixtures /run/media/internal/ && sync && mount -o remount,ro /run/media/internal && umount /tmp/p1 && echo copied' >"$w/dev-2.copy"
    grep -qx copied "$w/dev-2.copy" || fail "could not copy the fixtures onto p4: $(cat "$w/dev-2.copy")"
    # shellcheck disable=SC2016  # expanded by the guest's shell
    as_root 'cd /run/media/internal/fixtures && chpst -u oneauto:oneauto env GST_REGISTRY=/usr/lib/gstreamer-1.0/registry.bin XDG_CACHE_HOME=/run/oneauto/cache oneauto --media-check /run/media/internal/fixtures/*; echo "rc=$?"' 600 >"$w/dev-2.media-check"
    if [ "$(grep -cE -- "$checked" "$w/dev-2.media-check")" != ${#fixtures[@]} ] || ! grep -qx rc=0 "$w/dev-2.media-check"; then
      fail "not every fixture decoded: $(cat "$w/dev-2.media-check")"
    fi
    echo "ok $t: ${#fixtures[@]} files: $(grep -E -- "$checked" "$w/dev-2.media-check" | sed -E 's|^media-check: /run/media/internal/fixtures/([^:]+): audio [^→]+ ([0-9]+)→([0-9]+) ([0-9]+) samples \(([^)]+)\)$|\1 \5 \4|' | paste -sd ';' -)"
  fi
  t=second_boot_reuses_registry
  within "$x1" "$x" "$slack" || fail "the second boot started OneAuto at ${x}s, the first at ${x1}s"
  [ -z "$reg$reg1" ] || fail "a boot wrote a GStreamer registry on the data partition (inodes '$reg1', '$reg')"
  ! grep -q 'mmcblk1p5): recovery complete' "$con" || fail "the data partition was not unmounted cleanly at poweroff ($con)"
  echo "ok $t: oneauto started at ${x1}s then ${x}s, no registry on the data partition, the data partition clean after poweroff"
  t=explicit_modules_load # R134: /etc/oneauto/modules loads in order with no autoload, and is all the firewall needs
  # shellcheck disable=SC2016  # expanded by the guest's shell
  # R142: oneauto-modules loaded them all at boot (wireless=on) and turned loading off, so each modprobe here finds its
  # module already in; the sets it loads by name ("!" lines: storage with R164's ntfs3, power and clock, OBD's USB
  # serial) come on top. Presence, not a count: each branch's set adds to it.
  o=$(as_root 'n=0; for m in $(grep -v "^[#!]" /etc/oneauto/modules); do n=$((n + 1)); modprobe "$m" || echo "failed: $m"; done; echo "listed: $n loaded: $(wc -l </proc/modules)"; cut -d" " -f1 /proc/modules | sed "s/^/in: /"; [ -e /proc/sys/net/ipv6 ] && echo ipv6-on; printf "table inet t {\n chain i {\n  type filter hook input priority 0; policy accept;\n  ct state established,related accept\n  iifname \"lo\" udp dport 67 accept\n }\n}\n" >/tmp/t.nft && nft -f /tmp/t.nft && nft list table inet t | grep -c accept; for a in ecdh-nist-p256 stdrng jitterentropy_rng sha512 sha3-256; do grep -qE "^name +: $a\$" /proc/crypto && echo "crypto: $a"; done')
  printf '%s\n' "$o" >"$w/dev-2.modules"
  ! grep -q '^failed: ' <<<"$o" || fail "modprobe failed: $o"
  n=$(sed -n 's/^listed: \([0-9]*\) loaded: .*/\1/p' <<<"$o")
  for m in $(grep -v '^[#!]' "$out/target/etc/oneauto/modules" | tr - _) exfat ntfs3 sd_mod uas usb_storage scsi_mod scsi_common \
    i2c_bcm2835 rtc_ds1307 pwm_bcm2835 usbserial ftdi_sio ch341 cp210x pl2303 cdc_acm; do
    grep -qx "in: $m" <<<"$o" || fail "$m is not loaded: $o"
  done
  ! grep -qx ipv6-on <<<"$o" || fail "IPv6 came up: $o"
  grep -qx 3 <<<"$o" || fail "the inet ruleset with ct state did not load: $o"
  [ "$(grep -c '^crypto: ' <<<"$o")" = 5 ] || fail "Bluetooth pairing's crypto is not all there: $o"
  modules_after "$x"
  echo "ok $t: $n modules, in order, no autoload, no IPv6; an inet table with ct state loads; pairing's crypto is there"
  t=planted_data_files # R111: what an earlier boot's OneAuto could leave on the data partition hangs neither fontconfig nor gst::init
  # fontconfig as OneAuto runs it (its environment, as oneauto), with a FIFO and a link to one under the squashfs
  # cache's names in the data partition's old cache directory: nothing it opens is on the data partition any more.
  # shellcheck disable=SC2016  # expanded by the guest's shell
  o=$(as_root 'e=$(tr "\0" "\n" </proc/$(pidof oneauto)/environ | grep -E "^(HOME|XDG_[A-Z_]*|FONTCONFIG_[A-Z]*)=" | sort); echo "$e"; c=/var/lib/oneauto/cache/fontconfig; mkdir -p $c && mkfifo /tmp/planted; i=0; for f in $(ls /var/cache/fontconfig | grep cache-); do i=$((i + 1)); if [ $i = 1 ]; then mkfifo $c/$f; else ln -s /tmp/planted $c/$f; fi; done; env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin $e chpst -u oneauto:oneauto timeout 10 fc-list >/dev/null; echo "fc-list: $? planted: $i"; rm -rf /var/lib/oneauto/cache')
  printf '%s\n' "$o" >"$w/dev-2.planted"
  grep -qx 'XDG_CACHE_HOME=/run/oneauto/cache' <<<"$o" || fail "OneAuto's XDG_CACHE_HOME is not on the tmpfs: $o"
  ! grep -q '=/var/lib/oneauto' <<<"$o" || fail "OneAuto's fontconfig paths are on the data partition: $o"
  grep -qxE 'fc-list: 0 planted: [2-9]' <<<"$o" || fail "fontconfig with what the data partition holds: $o"
  # gst::init as OneAuto runs it: each kind at the data partition's old registry name, then OneAuto killed, and init
  # starts it again. The new one must get past gst::init (a decoder line after its start line); since S-M5 nothing
  # reads that name at all, so the last plant is still there as planted.
  for kind in p l d -; do
    n=$(starts "$con" | wc -l)
    # shellcheck disable=SC2016  # expanded by the guest's shell
    o=$(as_root 'r=/var/lib/oneauto/gst-registry.bin; rm -rf $r; case '"$kind"' in p) mkfifo $r ;; l) ln -s /tmp/planted $r ;; d) mkdir -p $r/x ;; -) dd of=$r bs=1048576 count=0 seek=8192 2>/dev/null ;; esac; echo "planted: $(ls -ldn $r | cut -c1) $(ls -ldn $r | awk "{ print \$5 }")"; killall oneauto')
    grep -qx "planted: $kind .*" <<<"$o" || fail "the plant at the registry: $o"
    end=$((SECONDS + 60))
    until [ "$(starts "$con" | wc -l)" -gt "$n" ] && grep -aE -- "$started|$nodecoder" "$con" | tail -n 1 | grep -qE -- "$nodecoder"; do
      errs
      [ $SECONDS -lt $end ] || fail "$o at the registry: no decoder line after OneAuto's next start ($con)"
      sleep 0.5
    done
  done
  o=$(as_root 'ls -ln /var/lib/oneauto | grep gst-registry; ls -ln /tmp/planted | cut -c1')
  printf '%s\n' "$o" >>"$w/dev-2.planted"
  grep -qE '^-.* 8589934592 .* gst-registry\.bin$' <<<"$o" || fail "the last plant was touched (S-M5: nothing reads it): $o"
  ! grep -q 'junk' <<<"$o" || fail "something was moved aside: $o"
  [ "$(tail -n 1 <<<"$o")" = p ] || fail "the link's target was touched: $o"
  echo "ok $t: fc-list with OneAuto's $(grep -m 1 '^XDG_CACHE_HOME=' "$w/dev-2.planted") past FIFOs in the data partition's old cache;" \
    "OneAuto past gst::init after a FIFO, a link to one, a directory and 8 GiB at the registry"
  t=obd_poller_after_ui_up # tier 3: nothing of it with connect at start off; with it on, its first line after ui-up
  ! grep -qaE -- "$vehicleline" "$con" || fail "the OBD poller ran with connect at start off ($con)"
  n=$(starts "$con" | wc -l)
  o=$(as_root 'printf "vehicle_connect_at_start = true\n" >>/var/lib/oneauto/settings.toml && chown oneauto:oneauto /var/lib/oneauto/settings.toml && killall oneauto && echo restarted')
  grep -qx restarted <<<"$o" || fail "could not set connect at start and restart OneAuto: $o"
  end=$((SECONDS + 60))
  until [ "$(starts "$con" | wc -l)" -gt "$n" ] && tail -n +"$(grep -anE -- "$started" "$con" | sed -n "$((n + 1))s/:.*//p")" "$con" | grep -qaE -- "$vehicleline"; do
    errs
    [ $SECONDS -lt $end ] || fail "no OBD poller line after OneAuto's restart with connect at start on ($con)"
    sleep 0.5
  done
  l=$(tail -n +"$(grep -anE -- "$started" "$con" | sed -n "$((n + 1))s/:.*//p")" "$con")
  u=$(grep -naE -- "$uiupwritten" <<<"$l" | head -n 1 | cut -d: -f1) v=$(grep -naE -- "$vehicleline" <<<"$l" | head -n 1 | cut -d: -f1)
  if [ -z "$u" ] || [ "$v" -le "$u" ]; then fail "the OBD poller ran before ui-up ($con)"; fi
  echo "ok $t: $(grep -aE -- "$vehicleline" <<<"$l" | head -n 1 | sed 's/.*\] //'), after ui-up"
  t=obd_broker_restricted # S-H2: OneAuto's first start of the vehicle module asks root for the broker: uid and gid obd
  # (1002), one group, no new privileges, its seccomp filter, in root's obd:oneauto 0750 directory
  # shellcheck disable=SC2016  # expanded by the guest's shell
  o=$(as_root 'i=0; while ! pidof oneauto-obd >/dev/null && [ $i -lt 20 ]; do sleep 0.5; i=$((i + 1)); done; p=$(pidof oneauto-obd); grep -E "^(Uid|Gid|Groups|NoNewPrivs|Seccomp|CapEff):" /proc/$p/status; ls -ldn /run/oneauto-obd /run/oneauto-obd/sock | cat')
  printf '%s\n' "$o" >"$w/dev-2.obd"
  for want in $'^Uid:\t1002\t1002\t1002\t1002$' $'^Gid:\t1002\t1002\t1002\t1002$' $'^Groups:\t1002 ?$' $'^NoNewPrivs:\t1$' $'^Seccomp:\t2$' $'^CapEff:\t0+$'; do
    grep -qE "$want" <<<"$o" || fail "the OBD broker is not as restricted as it should be ($want): $o"
  done
  grep -qE '^drwxr-x--- +[0-9]+ 1002 +1001 .* /run/oneauto-obd$' <<<"$o" || fail "/run/oneauto-obd is not obd:oneauto 0750: $o"
  echo "ok $t: uid and gid 1002, one group, no new privileges, seccomp on, /run/oneauto-obd obd:oneauto 0750"
  t=network_helper_restricted # N-1: Wi-Fi internet switched on (this boot loaded the radio for wireless AA): OneAuto
  # asks root, root starts oneauto-net, which drops to uid and gid net (1003), no group, only the network and time
  # (0.12: read once its filter is on, so a status taken mid-drop on a loaded host doesn't count)
  # capabilities (three ambient, for wpa_supplicant and udhcpc), no new privileges, its seccomp filter; its directory
  # net:oneauto 0750 with a private state/. QEMU has no Wi-Fi: it says so and loads no firewall table.
  # shellcheck disable=SC2016  # expanded by the guest's shell
  # M2 (security review 0.10.0): this boot's ui-up said internet=off, so root refuses a request for the helper; the
  # smoke then plays a boot that said on (root's token), and OneAuto, restarted with the switch on, gets it started.
  o=$(as_root 'cat /run/oneauto-late/internet; printf w >/run/oneauto-power/request; sleep 1; echo "refused: $(dmesg | grep -c "Wi-Fi internet was off at start-up")"; pidof oneauto-net || echo "no helper"')
  printf '%s\n' "$o" >"$w/dev-2.net-off"
  for want in '^off$' '^refused: [1-9]' '^no helper$'; do
    grep -qE "$want" <<<"$o" || fail "root started the network helper with Wi-Fi internet off at start-up ($want): $o"
  done
  # pre2 (the dev image's Ethernet had no nameserver on the Pi): a lease's DNS server through Buildroot's own DHCP script,
  # as eth0's udhcpc runs it (QEMU's raspi4b has no Ethernet), lands in the file /etc/resolv.conf names: root's directory.
  # shellcheck disable=SC2016  # expanded by the guest's shell
  o=$(as_root 'interface=qemu0 ip=10.0.2.15 subnet=255.255.255.0 dns=10.0.2.3 /usr/share/udhcpc/default.script bound >/dev/null 2>&1; readlink /etc/resolv.conf; grep -c "^nameserver 10.0.2.3 # qemu0$" /etc/resolv.conf')
  printf '%s\n' "$o" >"$w/dev-2.dns"
  { grep -qx /run/oneauto-dns/resolv.conf <<<"$o" && grep -qx 1 <<<"$o"; } || fail "the DHCP script's DNS server is not in /etc/resolv.conf: $o"
  # shellcheck disable=SC2016  # expanded by the guest's shell
  o=$(as_root 'echo on >/run/oneauto-late/internet && printf "wifi_internet = true\n" >>/var/lib/oneauto/settings.toml && chown oneauto:oneauto /var/lib/oneauto/settings.toml && killall oneauto; i=0; while ! grep -q "^Seccomp:.2" /proc/$(pidof oneauto-net)/status 2>/dev/null && [ $i -lt 40 ]; do sleep 0.5; i=$((i + 1)); done; p=$(pidof oneauto-net); grep -E "^(Uid|Gid|Groups|NoNewPrivs|Seccomp|CapEff|CapAmb|CapBnd):" /proc/$p/status; ls -ldn /run/oneauto-net /run/oneauto-net/state | cat; sleep 3; echo "status: $(grep ^phase /run/oneauto-net/status)"; echo "dns: $(grep -c "^nameserver 10.0.2.3 # qemu0$" /etc/resolv.conf)"; echo "tables: $(nft list tables | tr "\n" " ")"')
  printf '%s\n' "$o" >"$w/dev-2.net"
  for want in $'^Uid:\t1003\t1003\t1003\t1003$' $'^Gid:\t1003\t1003\t1003\t1003$' $'^Groups:\t ?$' $'^NoNewPrivs:\t1$' $'^Seccomp:\t2$' \
    $'^CapEff:\t0+2003400$' $'^CapAmb:\t0+3400$' $'^CapBnd:\t0+2003400$' '^status: phase no-radio$' '^dns: 1$'; do
    grep -qE "$want" <<<"$o" || fail "the network helper is not as it should be ($want): $o"
  done
  grep -qE '^drwxr-x--- +[0-9]+ 1003 +1001 .* /run/oneauto-net$' <<<"$o" || fail "/run/oneauto-net is not net:oneauto 0750: $o"
  grep -qE '^drwx------ +[0-9]+ 1003 +1003 .* /run/oneauto-net/state$' <<<"$o" || fail "the saved networks' directory is not net's 0700: $o"
  ! grep -q oneauto_net <<<"$o" || fail "a firewall table with no client interface: $o"
  grep -qaE -- "$nethelper" "$con" || fail "no 'network helper started' line ($con)"
  echo "ok $t: refused with Wi-Fi internet off at start-up (M2); then uid and gid 1003, no group, CapEff net_admin, net_raw, net_bind_service and sys_time (three ambient), no new privileges, seccomp on, /run/oneauto-net net:oneauto 0750, no radio in QEMU"
  t=helper_sandboxes # the dev image's oneauto-sandbox-check (buildroot/board/oneauto/oneauto-sandbox-check, with
  # oneauto-sandbox-probe): each restricted helper started by its request byte, then its uid and gid, capabilities,
  # NoNewPrivs, seccomp mode 2, address-space limit, the verdicts of its seccomp filters on a network socket and an exec
  # (read with ptrace from the process itself), OneAuto's uid connecting to its socket, and its still being alive. Helpers
  # that need a device (sensors, radio, mesh) are SKIP in QEMU. The table goes to the log; any FAIL fails the smoke.
  # shellcheck disable=SC2016  # expanded by the guest's shell
  o=$(as_root 'oneauto-sandbox-check; echo "sandbox-rc: $?"' 300)
  printf '%s\n' "$o" >"$w/dev-2.sandbox"
  echo "$t:"; grep -E '^(SANDBOX-CHECK|PASS|FAIL|SKIP) ' <<<"$o" | sed 's/^/  /'
  grep -qx 'sandbox-rc: 0' <<<"$o" || fail "a helper is not as restricted as its code says: $(grep -E '^FAIL ' <<<"$o" | head -n 5 | tr '\n' ';') ($w/dev-2.sandbox)"
  [ "$(grep -c '^PASS ' <<<"$o")" -ge 60 ] || fail "too few sandbox checks ran: $(grep -c '^PASS ' <<<"$o") ($w/dev-2.sandbox)"
  echo "ok $t: $(grep -E '^SANDBOX-CHECK  [0-9]' <<<"$o" | sed 's/^SANDBOX-CHECK  //')"
  t=reflash_keeps_media # R146: a file put on p4 (from the Mac in life; a root remount here), then the card reflashed
  o=$(as_root 'mount -o remount,rw /run/media/internal && echo m6-keep >/run/media/internal/keep.txt && sync && mount -o remount,ro /run/media/internal && cat /run/media/internal/keep.txt')
  grep -qx m6-keep <<<"$o" || fail "could not put a file on p4: $o"
  halt_dev
  t=p4_kept_second_boot
  [ "$(serial a)" = "$ser" ] || fail "p4's exFAT serial is $(serial a), was $ser: formatted again"
  echo "ok $t: the same exFAT (serial $ser)"
  t=reflash_keeps_media
  dd if="$out/images/sdcard.img" of="$w/a.img" conv=notrunc status=none
  [ -z "$(p4of a)" ] || fail "the reflash left p4 in the table"
  up reflash a
  devchecks reflash
  await 120 "$mounted"
  grep -qaE -- "$adopted" "$con" || fail "p4 was not adopted ($con)"
  ! grep -qaE -- "$formatting" "$con" || fail "the reflashed card's p4 was formatted ($con)"
  o=$(as_root 'cat /run/media/internal/keep.txt')
  grep -qx m6-keep <<<"$o" || fail "keep.txt is gone after the reflash: $o"
  [ "$(serial a)" = "$ser" ] || fail "p4's exFAT serial changed across the reflash"
  echo "ok $t: adopted, keep.txt still there, serial $ser"
  stop
  t=reflash_keeps_an_exfat_it_cannot_adopt # B-H5: card a's exFAT with its checksum broken, then the card reflashed:
  # nothing written, nothing mounted, the Media screen's note. Then the maintainer's oneauto-format-media on p1 formats it.
  v=$(dd if="$w/a.img" bs=1 skip=$((P4 * 512 + 300)) count=1 status=none | od -An -tu1 | tr -d ' ')
  # shellcheck disable=SC2059  # the octal escape is the format
  printf "\\$(printf %o $((v ^ 1)))" | dd of="$w/a.img" bs=1 seek=$((P4 * 512 + 300)) conv=notrunc status=none
  dd if="$out/images/sdcard.img" of="$w/a.img" conv=notrunc status=none
  sum4() { dd if="$w/a.img" bs=512 skip="$P4" count=8192 status=none | sha256sum; }
  before4=$(sum4)
  up keep a
  devchecks keep
  t=reflash_keeps_an_exfat_it_cannot_adopt
  await 120 "$kept"
  # shellcheck disable=SC2016  # expanded by the guest's shell
  o=$(as_root 'cat /run/oneauto-late/storage/mmcblk1p4; echo; echo "media-mounts: $(grep -c " /run/media/" /proc/mounts)"')
  printf '%s\n' "$o" >"$w/keep.media"
  grep -qF "The music partition couldn't be read. It was not changed." <<<"$o" || fail "the Media screen's note: $o"
  grep -qx 'media-mounts: 0' <<<"$o" || fail "something is mounted under /run/media: $o"
  ! grep -qaE -- "$created|$formatting|$adopted" "$con" || fail "the exFAT it can't adopt was made, formatted or adopted ($con)"
  halt_dev
  [ -z "$(p4of a)" ] || fail "entry 4 was written: $(p4of a)"
  [ "$(sum4)" = "$before4" ] || fail "the exFAT's first 4 MiB changed"
  : >"$w/oneauto-format-media" && mcopy -i "$w/a.img@@$((s1 * 512))" "$w/oneauto-format-media" ::
  up asked a
  t=reflash_keeps_an_exfat_it_cannot_adopt
  await 180 "$mounted"
  for l in "$asked" "$created" "$formatting" "$flipped"; do grep -qaE -- "$l" "$con" || fail "no '$l' after the maintainer's word ($con)"; done
  stop
  p4_made a
  echo "ok $t: left as it was (no entry 4, its first 4 MiB the same, the note on the Media screen); formatted on the maintainer's word"
  if [ -n "${ONEAUTO_OLD_IMAGE:-}" ]; then
    # R116's migration: the old image on a card of its own makes its p4 at 256 MiB, gets a file, and is reflashed.
    # Its kernel is this build's (the same tree and config), with its own cmdline.txt (root A was p2).
    t=reflash_over_old_layout
    [ -f "$ONEAUTO_OLD_IMAGE" ] || fail "no $ONEAUTO_OLD_IMAGE in the volume"
    cp "$ONEAUTO_OLD_IMAGE" "$w/old.img" && truncate -s 8G "$w/old.img"
    mcopy -i "$w/old.img@@$((s1 * 512))" ::cmdline.txt "$w/old-cmdline.txt"
    grep -q 'root=PARTUUID=0ea0be4b-02 ' "$w/old-cmdline.txt" || fail "$ONEAUTO_OLD_IMAGE is not the old layout: $(cat "$w/old-cmdline.txt")"
    new_append=$append append="$(tr -d '\n' <"$w/old-cmdline.txt")${append#"$(tr -d '\n' <"$w/cmdline.txt")"}"
    boot old-1 old
    append=$new_append
    await 120 'Run /sbin/init'
    await 240 "$mounted"
    await 60 ' timeout!' # ifup's dots for the eth0 QEMU lacks (about 15 s) would land in the shell's lines
    await 30 'login:'
    printf 'root\n' >&3
    await 30 $'(^|\r)# '
    o=$(as_root 'mount -o remount,rw /run/media/internal && echo r116-old >/run/media/internal/old.txt && sync && mount -o remount,ro /run/media/internal && cat /run/media/internal/old.txt')
    grep -qx r116-old <<<"$o" || fail "could not put a file on the old p4: $o"
    halt_dev
    old4=$(p4of old)
    [ "${old4%% *} ${old4##* }" = '524288 7' ] || fail "the old image's p4 is '$old4', not at 256 MiB, type 7"
    oldsum=$(dd if="$w/old.img" bs=512 skip=524288 count=8192 status=none | sha256sum)
    dd if="$out/images/sdcard.img" of="$w/old.img" conv=notrunc status=none
    [ -z "$(p4of old)" ] || fail "the reflash left p4 in the table"
    up old-2 old
    devchecks old-2
    await 120 "$mounted"
    grep -qaE -- "$created" "$con" || fail "no new p4 made on the reflashed card ($con)"
    ! grep -qaE -- "$adopted" "$con" || fail "the old exFAT was adopted ($con)"
    o=$(as_root 'grep " /run/media/" /proc/mounts; ls -A /run/media/internal | cat')
    printf '%s\n' "$o" >"$w/old-2.media"
    [ "$(grep -cE '^[^ ]+ /run/media/' <<<"$o")" = 1 ] || fail "not one mount under /run/media: $o"
    ! grep -qx old.txt <<<"$o" || fail "the old p4's file is on the new one: $o"
    o=$(as_root 'mount -o remount,rw /run/media/internal && echo r116-new >/run/media/internal/new.txt && sync && mount -o remount,ro /run/media/internal && cat /run/media/internal/new.txt')
    grep -qx r116-new <<<"$o" || fail "could not put a file on the new p4: $o"
    halt_dev
    p4_made old
    [ "$(dd if="$w/old.img" bs=512 skip=524288 count=8192 status=none | sha256sum)" = "$oldsum" ] ||
      fail "the old exFAT's first 4 MiB changed (it is inside root A now: nothing may write it; storage's tests show nothing reads it)"
    t=reflash_over_old_layout # (up and devchecks named their own steps meanwhile)
    echo "ok $t: the old p4 at 256 MiB ($old4) untouched and unmounted; a new one made, $(p4of old)"
    # Then the card holds both: an exFAT at the new start with a file, and the old one at 256 MiB. A re-flash adopts
    # the first and leaves the second alone.
    t=reflash_adopts_new_start_not_256mib
    newser=$(serial old)
    dd if="$out/images/sdcard.img" of="$w/old.img" conv=notrunc status=none
    [ -z "$(p4of old)" ] || fail "the reflash left p4 in the table"
    up old-3 old
    devchecks old-3
    await 120 "$mounted"
    grep -qaE -- "$adopted" "$con" || fail "the exFAT at the new start was not adopted ($con)"
    ! grep -qaE -- "$formatting|$created" "$con" || fail "the reflashed card's p4 was made or formatted again ($con)"
    o=$(as_root 'grep " /run/media/" /proc/mounts; ls -A /run/media/internal | cat; cat /run/media/internal/new.txt')
    printf '%s\n' "$o" >"$w/old-3.media"
    [ "$(grep -cE '^[^ ]+ /run/media/' <<<"$o")" = 1 ] || fail "not one mount under /run/media: $o"
    grep -qx r116-new <<<"$o" || fail "new.txt is gone after the reflash: $o"
    ! grep -qx old.txt <<<"$o" || fail "the old exFAT's file shows: $o"
    halt_dev
    [ "$(serial old)" = "$newser" ] || fail "the new-start exFAT's serial changed across the reflash"
    p4_made old
    [ "$(dd if="$w/old.img" bs=512 skip=524288 count=8192 status=none | sha256sum)" = "$oldsum" ] || fail "the old exFAT's first 4 MiB changed"
    t=reflash_adopts_new_start_not_256mib
    echo "ok $t: adopted at $((P4 / 2048)) MiB (serial $newser, new.txt there), the old exFAT at 256 MiB untouched and unmounted"
  else
    echo "SKIP reflash_over_old_layout, reflash_adopts_new_start_not_256mib: set ONEAUTO_OLD_IMAGE to an image from before R116 in the volume"
  fi
  card nop3
  dd if=/dev/zero of="$w/nop3.img" bs=512 seek="$s5" count="$n5" conv=notrunc status=none
  up nop3 nop3
  t=qemu_boots_without_data
  await 10 "$defaults"
  ! grep -q 'mmcblk1p5): mounted' "$con" || fail "a zeroed data partition was mounted"
  grep -qE -- "$nodatacert" "$con" || fail "the import did not stop for the missing data partition ($con)"
  echo "ok $t: oneauto started at ${x}s on defaults"
  stop
  # R84: a throwaway self-signed pair made here, never the maintainer's.
  card cert
  pc=$w/cert.img@@$((s1 * 512))
  openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=oneauto-qemu-smoke \
    -keyout "$w/headunit.key" -out "$w/headunit.crt" 2>/dev/null
  mcopy -i "$pc" "$w/headunit.crt" "$w/headunit.key" ::
  up cert cert
  devchecks cert
  t=card_too_small_for_layout # R116: a 256 MiB copy: one line, the Media screen's note, sector 0 the image's
  [ "$(grep -caE -- "$noroom" "$con")" = 1 ] || fail "not one 'too small' line ($con)"
  o=$(as_root 'cat /run/oneauto-late/storage/mmcblk1p4')
  grep -qE '^This card is too small for OneAuto: it has [0-9]+ MiB and needs [0-9]+ MiB \(8 GB or larger\)\. No internal storage\.$' <<<"$o" || fail "the note: $o"
  [ "$(sector cert 0)" = "$(sector - 0)" ] || fail "sector 0 changed on the 256 MiB card"
  echo "ok $t: $o"
  t=qemu_imports_cert_from_boot
  grep -qE -- "$imported" "$con" || fail "no import line ($con)"
  o=$(as_root 'ls -ln /var/lib/oneauto/headunit.crt /var/lib/oneauto/headunit.key | cat; cd /var/lib/oneauto && sha256sum headunit.crt headunit.key')
  printf '%s\n' "$o" >"$w/cert.import"
  for f in crt key; do
    grep -qE "^-rw------- +1 1001 +1001 .* /var/lib/oneauto/headunit\.$f\$" <<<"$o" || fail "headunit.$f is not 0600 1001:1001: $o"
  done
  [ "$(grep 'headunit\.' <<<"$o" | grep -v '^-' | sort)" = "$(cd "$w" && sha256sum headunit.crt headunit.key | sort)" ] ||
    fail "the data partition's pair is not the one put on p1: $o"
  halt_dev
  ! mdir -b -i "$pc" :: | grep -i headunit || fail "the pair is still on p1"
  within "$x1" "$x" "$slack" || fail "with a pair to import OneAuto started at ${x}s, at ${x1}s without"
  at=$(grep -aE -- "$imported" "$con" | sed -nE 's/.*\[ *([0-9.]+)\] oneauto-import-cert:.*/\1/p' | head -n 1)
  echo "ok $t: 0600 1001:1001 on the data partition, gone from p1, imported at ${at}s; oneauto started at ${x}s (${x1}s without)"
  # The same card again: with no ONEAUTO_CERT from the launcher, OneAuto now resolves the data partition's pair over /etc's.
  up cert-2 cert
  t=imported_cert_used_next
  grep -qaE -- "$datacert" "$con" || fail "OneAuto did not resolve the data partition's pair ($con)"
  echo "ok $t: $(grep -aoE -- "head-unit certificate /var/lib[^ ]* / key [^ ]*" "$con" | head -n 1)"
  stop
  # The FAT debug log and wifi.txt. A throwaway network, never the maintainer's: its psk must show up nowhere but the config.
  card debug
  pd=$w/debug.img@@$((s1 * 512)) psk=smoke-psk-$RANDOM$RANDOM
  printf 'ssid=OneAuto Smoke\r\npsk=%s\r\ncountry=gb\r\n' "$psk" >"$w/wifi.txt"
  : >"$w/oneauto-debug"
  mcopy -i "$pd" "$w/wifi.txt" "$w/oneauto-debug" ::
  printf 'country=GB\ndisable_btm=1\nnetwork={\n\tssid=%s\n\tscan_ssid=1\n\tpsk="%s"\n}\n' "$(printf 'OneAuto Smoke' | od -An -v -tx1 | tr -d ' \n')" "$psk" >"$w/wpa.want"
  up debug debug
  devchecks debug
  t=qemu_debug_log_on_p1
  grep -qE -- "$logon" "$con" || fail "no oneauto-logcopy line ($con)"
  # shellcheck disable=SC2016  # expanded by the guest's shell
  o=$(as_root 'cat /run/oneauto-debug; tr "\0" "\n" </proc/$(pidof oneauto)/environ | grep -E "^(RUST_LOG|GST_DEBUG)" | sort; ls -ln /run/oneauto-gst.log /run/wpa_supplicant.conf | cat; md5sum /run/wpa_supplicant.conf; echo "wifi-status: $(cat /run/oneauto-wifi-status)"')
  printf '%s\n' "$o" >"$w/debug.checks2"
  [ "$(head -n 1 <<<"$o")" = 1 ] || fail "not boot 1: $o"
  [ "$(grep -E '^(RUST_LOG|GST_DEBUG)' <<<"$o" | tr '\n' ' ')" = 'GST_DEBUG=2,v4l2*:3 GST_DEBUG_FILE=/run/oneauto-gst.log GST_DEBUG_NO_COLOR=1 RUST_LOG=info,oneauto=debug,aa_session=debug,aa_channels=debug,aa_wireless=debug ' ] ||
    fail "OneAuto's log levels: $o"
  grep -qE '^-rw------- +1 1001 +1001 .* /run/oneauto-gst.log$' <<<"$o" || fail "GStreamer's log is not oneauto's 0600: $o"
  t=qemu_wifi_txt_config
  grep -qE -- "$nowlan" "$con" || fail "no oneauto-wifi line ($con)"
  grep -qE -- "$regdb" "$con" || fail "regulatory.db was not loaded: $(grep -aoE 'oneauto-wifi: regulatory.*' "$con")"
  grep -qx 'wifi-status: no Wi-Fi chip' <<<"$o" || fail "the Wi-Fi status: $o"
  for v in "$psk" 'OneAuto Smoke'; do ! grep -qaF -- "$v" "$con" || fail "the console shows the psk or the SSID ($con)"; done
  grep -qE '^-rw------- +1 0 +0 .* /run/wpa_supplicant.conf$' <<<"$o" || fail "wpa_supplicant.conf is not root's 0600: $o"
  [ "$(sed -n 's|^\([0-9a-f]\{32\}\)  */run/wpa_supplicant.conf$|\1|p' <<<"$o")" = "$(md5sum <"$w/wpa.want" | cut -d' ' -f1)" ] || fail "wpa_supplicant.conf is not $(cat "$w/wpa.want")"
  echo "ok $t: root 0600, as expected; $(grep -aoE 'oneauto-wifi: .*' "$con" | tr -d '\r' | head -n 1)"
  halt_dev
  t=qemu_debug_log_on_p1
  within "$x1" "$x" "$slack" || fail "with the flag OneAuto started at ${x}s, at ${x1}s without"
  rm -rf "$w/debug-log" && mkdir "$w/debug-log"
  mcopy -s -i "$pd" ::ONEAUTO-LOG "$w/debug-log/" || fail "no ONEAUTO-LOG on p1"
  d=$w/debug-log/ONEAUTO-LOG/1
  for f in oneauto.log gst.log dmesg.txt uptime.txt boot.txt; do [ -f "$d/$f" ] || fail "ONEAUTO-LOG/1 lacks $f: $(ls "$d")"; done
  grep -qE -- "$started" "$d/oneauto.log" || fail "oneauto.log has no start"
  grep -q ' DEBUG ' "$d/oneauto.log" || fail "oneauto.log has no debug line"
  grep -q 'Run /sbin/init' "$d/dmesg.txt" || fail "dmesg.txt has no Run /sbin/init"
  grep -qE -- "$started" "$d/boot.txt" || fail "boot.txt has no start"
  # The poweroff copy ran after the 30 s the boot held.
  awk '{ exit !($1 > 30) }' "$d/uptime.txt" || fail "uptime.txt is $(cat "$d/uptime.txt"): no copy at poweroff"
  ! grep -rqF -- "$psk" "$con" "$w/debug-log" || fail "the psk is on the console or in ONEAUTO-LOG"
  echo "ok $t: ONEAUTO-LOG/1 holds $(cd "$d" && echo *) (oneauto.log $(wc -l <"$d/oneauto.log") lines," \
    "$(grep -c ' DEBUG ' "$d/oneauto.log") at debug; gst.log $(stat -c %s "$d/gst.log") B); oneauto started at ${x}s (${x1}s without); the psk only in the config"
  # The timed AP test window (dev only): with no radios it still ends, writes its outcome on the data partition and reboots, and its
  # file is gone from p1, so the next boot is the client's. One minute, the shortest.
  card aptest
  pd=$w/aptest.img@@$((s1 * 512))
  printf '1\n' >"$w/oneauto-ap-test" && mcopy -i "$pd" "$w/oneauto-ap-test" ::
  boot aptest aptest
  t=qemu_ap_test_window_ends
  await 120 '\] oneauto-ap-test: on: an AP boot for 1 min'
  await 60 '\] wireless: off \(no Wi-Fi chip\)'
  await 120 '\] oneauto-ap-test: outcome in /run/oneauto-wireless/state/ap-test/ap-test-1\.txt; rebooting to the Wi-Fi client'
  await 60 'reboot: Restarting system'
  stop
  ! mdir -i "$pd" ::oneauto-ap-test >/dev/null 2>&1 || fail "oneauto-ap-test is still on p1"
  o=$(datafs 'cat /wireless/ap-test/ap-test-1.txt' aptest)
  printf '%s\n' "$o" >"$w/aptest.outcome"
  for l in '== wireless: lines (kernel log)' 'wireless-off: no Wi-Fi chip' '== nft list ruleset' 'table inet oneauto {' \
    'modules_disabled: 1' '== listeners (netstat -ltnu)'; do
    grep -qF -- "$l" <<<"$o" || fail "the outcome lacks '$l' ($w/aptest.outcome)"
  done
  echo "ok $t: an AP boot (debug log on), the outcome on the data partition ($(wc -l <<<"$o") lines), a reboot, and p1 without the flag"
else
  # carup NAME N: the Nth boot of card a. OneAuto's log reaches the card when the guest writes it back: 30 s after
  # the page is first dirtied, plus 5 s for the flusher and 5 s for the journal. A line logged at x + 30 s is
  # written by x + 70 s, so the boot runs to x + 80 s and the log then covers the 30 s after the start.
  carup() {
    boot "$1" a
    t="$1: boots"
    await 120 'Run /sbin/init'
    until x=$(datafs 'cat /oneauto.log' | starts - | sed -n "$2p") && [ -n "$x" ]; do
      errs
      [ $((SECONDS - t0)) -lt 170 ] || fail "no start $2 in OneAuto's log on the data partition after 170 s"
      sleep 5
    done
    within 0 "$x" 120 || fail "oneauto started ${x}s after boot"
    # The console is init's: anything typed is echoed, but no getty or shell may read it.
    printf '\necho "M-""SHELL"\n' >&3
    hold $((${x%.*} + 81 - (SECONDS - t0)))
    t=qemu_car_has_no_login_prompt
    ! grep -q 'login:' "$con" || fail "a login: prompt on the car console ($con)"
    ! grep -q '^M-SHELL' "$con" || fail "a shell answered on the car console ($con)"
    stop
    datafs 'cat /oneauto.log' >"$w/$1.oneauto.log"
    t=no_respawn_storm
    [ "$(starts "$w/$1.oneauto.log" | wc -l)" = "$2" ] || fail "OneAuto started $(starts "$w/$1.oneauto.log" | wc -l) times in $2 boots"
    tail -n +"$(grep -anE "$started" "$w/$1.oneauto.log" | sed -n "$2s/:.*//p")" "$w/$1.oneauto.log" |
      grep -qaE "$nodisplay" || fail "no no-display line after start $2 ($w/$1.oneauto.log)"
    reg=$(datafs 'ls -l /' | inode)
    [ -z "$reg" ] || fail "a GStreamer registry on the data partition (S-M5)"
    t=import_ran_beside_oneauto
    grep -qE -- "$nocert" "$con" || fail "no oneauto-import-cert line ($con)"
    t=modules_after_start
    modules_after "$x"
    t=wireless_no_radios
    [ "$(grep -cE -- "$wlmodules" "$con")" = 1 ] || fail "not one 'radio modules loaded' line ($con)"
    [ "$(grep -cE -- "$nowifi" "$con")" = 1 ] || fail "not one 'no Wi-Fi chip' line ($con)"
    # The data partition's log holds every boot: this one's lines, from its start on.
    [ "$(tail -n +"$(grep -anE "$started" "$w/$1.oneauto.log" | sed -n "$2s/:.*//p")" "$w/$1.oneauto.log" | grep -caE -- "$noadapter")" = 1 ] ||
      fail "OneAuto's no-adapter line is not there exactly once after start $2 ($w/$1.oneauto.log)"
    t=storage_after_ui_up
    storage_after "$x"
    t=media_thread_after_first_frame
    media_after "$w/$1.oneauto.log"
    t=watchdog_after_first_frame
    health_after "$w/$1.oneauto.log" "$2"
    t=obd_poller_waits
    ! grep -qaE -- "$vehicleline" "$w/$1.oneauto.log" || fail "the OBD poller ran with connect at start off ($w/$1.oneauto.log)"
    t=wifi_internet_off_starts_nothing # N-1: the switch off (the default): no module, helper or thread of it
    ! grep -qaE -- "$netmodules|$nethelper" "$con" || fail "Wi-Fi internet's modules or helper with its switch off ($con)"
    ! grep -qaE -- "$netline" "$w/$1.oneauto.log" || fail "OneAuto's Wi-Fi internet thread ran with its switch off ($w/$1.oneauto.log)"
    echo "ok $1: Run /sbin/init at $(init_at)s, oneauto started at ${x}s, no display, one start, no login prompt," \
      "no registry on the data partition, no module, helper or media thread before the start"
  }
  carup car-1 1
  reg1=$reg x1=$x
  t=p4_created_to_card_end # R146, after a power cut 80 s past OneAuto's start
  for l in "$created" "$formatting" "$flipped" "$mounted"; do grep -qaE -- "$l" "$con" || fail "no '$l' ($con)"; done
  p4_made a
  ser=$(serial a)
  echo "ok $t: $(p4of a); exFAT serial $ser; p1-p3 as the image's"
  t=oneauto_frame_line_unchanged # G1: M6 adds nothing before the first frame. QEMU's times follow the host, so the
  # baseline is M5's image on this host (docs/dev/buildroot.md: 4.52 s, the median of six, on the quiet Mac).
  if [ -n "${ONEAUTO_M5_STARTED:-}" ]; then
    within "$ONEAUTO_M5_STARTED" "$x1" "$slack" || fail "oneauto started at ${x1}s, M5's image at ${ONEAUTO_M5_STARTED}s"
    echo "ok $t: ${x1}s, M5's ${ONEAUTO_M5_STARTED}s"
  else
    echo "SKIP $t: oneauto started at ${x1}s; set ONEAUTO_M5_STARTED to M5's median on this host to compare"
  fi
  t=boot_budget # G1's guard: "oneauto started N s after boot" (QEMU has no display, so the first frame is the hardware
  # check's: docs/dev/boot-times.md, tools/soak.sh) must stay inside a budget. M5's image started at 4.52 s under TCG on the quiet Mac
  # and the Pi's is 2.80 s; the default 8 s fails a real regression (a new always-on process or boot-path work) and
  # not host noise. ONEAUTO_BOOT_BUDGET tightens or widens it for this host.
  # The 8 s was measured on an arm64 Mac; an x86 host emulates the whole CPU and needs the wider 15 s (still a regression
  # guard: M5's image starts in about 4.5 s there).
  budget=${ONEAUTO_BOOT_BUDGET:-$([ "$(uname -m)" = aarch64 ] && echo 8 || echo 15)}
  within 0 "$x1" "$budget" || fail "oneauto started at ${x1}s after boot, over the ${budget} s budget"
  echo "ok $t: ${x1}s of the ${budget} s budget"
  carup car-2 2
  t=second_boot_reuses_registry
  within "$x1" "$x" "$slack" || fail "the second boot started OneAuto at ${x}s, the first at ${x1}s"
  [ -z "$reg$reg1" ] || fail "a boot wrote a GStreamer registry on the data partition"
  echo "ok $t: oneauto started at ${x1}s then ${x}s (killed, not shut down, in between), no registry on the data partition"
  t=p4_kept_second_boot # R146
  grep -qaE -- "$mounted" "$con" || fail "p4 not mounted on the second boot ($con)"
  ! grep -qaE -- "$formatting|$created" "$con" || fail "the second boot formatted p4 again ($con)"
  [ "$(serial a)" = "$ser" ] || fail "p4's exFAT serial is $(serial a), was $ser"
  echo "ok $t: mounted, no format, the same exFAT (serial $ser)"
  # The shipped init with the data partition zeroed: no log to read OneAuto's start from, so init and the import's line, and 30 s
  # with no panic (init dying is one), stand in for dev's qemu_boots_without_data.
  card nop3
  dd if=/dev/zero of="$w/nop3.img" bs=512 seek="$s5" count="$n5" conv=notrunc status=none
  boot nop3 nop3
  t=qemu_car_boots_without_data
  await 120 'Run /sbin/init'
  await 60 "$nodatacert"
  hold 30
  ! grep -q 'mmcblk1p5): mounted' "$con" || fail "a zeroed data partition was mounted"
  echo "ok $t: Run /sbin/init at $(init_at)s, the import stopped for the missing data partition, 30 s with no panic"
  stop
  # R146: a power cut while p4 is formatted. The helper writes 0xDA, logs "formatting", runs mkfs.exfat, then flips to
  # 7; QEMU is killed at that line (polled every 50 ms), so the cut lands inside the format. The next boot sees 0xDA,
  # formats again, flips and mounts.
  card cut 8192M
  boot cut cut
  t=p4_format_resumes_after_cut
  await 120 'Run /sbin/init'
  end=$((SECONDS + 180))
  until grep -qaE -- "$formatting" "$con"; do
    errs; kill -0 "$qpid" 2>/dev/null || fail "QEMU exited before '$formatting' ($con)"
    [ $SECONDS -lt $end ] || fail "no '$formatting' within 180 s ($con)"
    sleep 0.05
  done
  # timeout(1) can't pass a SIGKILL on: QEMU, its child, gets it first, and is gone (or a zombie) before the table is read.
  c=$(cat "/proc/$qpid/task/$qpid/children" 2>/dev/null || true)
  # shellcheck disable=SC2086  # QEMU's pid, or nothing
  kill -KILL $c "$qpid"; wait "$qpid" 2>/dev/null || true; qpid=; exec 3>&-
  for _ in $(seq 50); do { [ -n "$c" ] && [ -e "/proc/$c" ] && [ "$(cut -d' ' -f3 "/proc/$c/stat" 2>/dev/null)" != Z ]; } || break; sleep 0.1; done
  [ "$(p4of cut)" = "$P4 $n4 da" ] || fail "the cut came after the flip (rerun): p4 is '$(p4of cut)'"
  boot cut-2 cut
  await 120 'Run /sbin/init'
  await 180 "$mounted"
  grep -qaE -- "$formatting" "$con" || fail "the second boot didn't format p4 ($con)"
  grep -qaE -- "$flipped" "$con" || fail "the second boot didn't flip p4 to 7 ($con)"
  ! grep -qaE -- "$created" "$con" || fail "the second boot wrote a new p4 entry ($con)"
  hold 5
  stop
  p4_made cut
  echo "ok $t: the cut left p4 type da; the next boot formatted it, flipped it to 7 and mounted it"
  # The FAT debug log in the car: the 10 s copies reach p1 before a power cut.
  card debug
  pd=$w/debug.img@@$((s1 * 512))
  : >"$w/oneauto-debug" && mcopy -i "$pd" "$w/oneauto-debug" ::
  boot debug debug
  t=qemu_debug_log_on_p1
  await 120 'Run /sbin/init'
  await 30 "$logon"
  rm -rf "$w/debug-log"
  until mkdir -p "$w/debug-log" && mcopy -n -s -i "$pd" ::ONEAUTO-LOG "$w/debug-log/" 2>/dev/null &&
    x=$(starts "$w/debug-log/ONEAUTO-LOG/1/oneauto.log" 2>/dev/null | tail -n 1) && [ -n "$x" ]; do
    errs
    [ $((SECONDS - t0)) -lt 170 ] || fail "no oneauto started in p1's ONEAUTO-LOG/1/oneauto.log after 170 s"
    rm -rf "$w/debug-log"; sleep 5
  done
  hold 15
  stop
  t=card_too_small_for_layout # R116: a 256 MiB copy: one line, sector 0 the image's
  [ "$(grep -caE -- "$noroom" "$con")" = 1 ] || fail "not one 'too small' line ($con)"
  [ "$(sector debug 0)" = "$(sector - 0)" ] || fail "sector 0 changed on the 256 MiB card"
  echo "ok $t"
  t=qemu_debug_log_on_p1
  rm -rf "$w/debug-log" && mkdir "$w/debug-log" && mcopy -s -i "$pd" ::ONEAUTO-LOG "$w/debug-log/"
  d=$w/debug-log/ONEAUTO-LOG/1
  for f in oneauto.log gst.log dmesg.txt uptime.txt boot.txt; do [ -f "$d/$f" ] || fail "ONEAUTO-LOG/1 lacks $f: $(ls "$d")"; done
  grep -q ' DEBUG ' "$d/oneauto.log" || fail "oneauto.log has no debug line"
  within "$x1" "$x" "$slack" || fail "with the flag OneAuto started at ${x}s, at ${x1}s without"
  echo "ok $t: after a power cut ONEAUTO-LOG/1 holds $(cd "$d" && echo *) (uptime $(cut -d' ' -f1 "$d/uptime.txt") s at the last copy);" \
    "oneauto started at ${x}s (${x1}s without)"
fi
echo "qemu-smoke $profile: all passed; consoles in $w"
