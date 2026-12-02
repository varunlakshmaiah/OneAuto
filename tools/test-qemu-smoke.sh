#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Static checks of tools/qemu-smoke.sh (plan Task 5): its QEMU command line, what it adds to the image's cmdline,
# and that the log lines it waits for are the ones OneAuto prints (checked against the Rust source and a real
# QEMU console). No QEMU needed (tools/ci-shell.sh); tools/qemu-smoke.sh car|dev is the real run.
# shellcheck disable=SC2016,SC2154  # the script's own lines hold $... literally; the patterns come from an eval
set -euo pipefail
cd "$(dirname "$0")/.."
s=tools/qemu-smoke.sh
t=setup
fail() { echo "FAIL $t: $*" >&2; exit 1; }
[ -x $s ] || fail "$s missing or not executable"
# code: the script without its comments.
code=$(grep -v '^[[:space:]]*#' $s)
has() { grep -qF -- "$1" <<<"$code" || fail "$s lacks '$1'"; }

t=qemu_command_line # research §6.2
has 'qemu-system-aarch64 -M raspi4b -nographic -no-reboot -kernel "$w/Image" -dtb "$w/qemu.dtb"'
has '-drive "file=$w/$2.img,if=sd,format=raw" -append "$append"'
has 'timeout 300 qemu-system-aarch64'
# Only for the test: the console (the car's cmdline has none) and the kernel's info lines, which loglevel=0 hides.
has 'append="$(tr -d '\''\n'\'' <"$w/cmdline.txt") earlycon=pl011,mmio32,0xfe201000 console=ttyAMA0,115200 loglevel=7 printk.time=1"'
# The kernel, DTB, cmdline and overlays come from the copy's p1, so the test boots what the card holds.
has 'mcopy -i "$p1" ::a/Image ::a/bcm2711-rpi-4-b.dtb ::config.txt ::a/cmdline.txt "$w/"'
has "grep -vx -e vc4-kms-v3d-pi4 -e disable-wifi -e oneauto-mmcnr"
echo "ok $t"

t=qemu_applies_disable_bt # R127: the card's config.txt keeps Bluetooth on, and QEMU has none: ttyAMA0 must be the PL011
! grep -q 'dtoverlay=disable-bt' buildroot/board/oneauto/config.txt || fail "config.txt turns Bluetooth off itself"
has 'ovs=("$out/images/rpi-firmware/overlays/disable-bt.dtbo")'
has 'console=ttyAMA0,115200 loglevel=7'
echo "ok $t"

# The same volume as br.sh, so a parallel branch smokes its own build.
has '-v "${ONEAUTO_BR_VOLUME:-oneauto-br}:/build"'
t=modules_after_start_every_boot # R134: no radio or firewall module before OneAuto's start, car and dev
[ "$(grep -cF 'modules_after "$x"' <<<"$code")" = 3 ] || fail "modules_after is not run after each kind of boot"
has 'grep -qx '"'"'modprobe-path:\[\]'"'"' <<<"$o"'
has 'for m in $(grep -v "^[#!]" /etc/oneauto/modules)'
[ -f buildroot/board/oneauto/rootfs-overlay/etc/oneauto/modules ] || fail "no module list for the explicit loads"
echo "ok $t"

t=modules_after_reads_the_timestamp_anywhere # the console can put ifup's dots before a kernel line
prog=$(sed -n "s/^  early=.*\"\$modload\".*awk -v s=\"\$1\" '\(.*\)' || true)\$/\1/p" $s)
[ -n "$prog" ] || fail "no modules_after awk program in $s"
got=$(printf '%s\n' '.[    7.823801] Bluetooth: Core ver 2.22' '[    2.100000] Bluetooth: Core ver 2.22' | awk -v s=3.77 "$prog")
[ "$got" = '[    2.100000] Bluetooth: Core ver 2.22' ] || fail "modules_after flags: $got"
echo "ok $t"

t=boots_copies_only # never the build's own sdcard.img, which the next release ships
has 'cp "$out/images/sdcard.img" "$img"'
! grep -qE 'file=[^ ]*out-[a-z]+/images' <<<"$code" || fail "QEMU boots an image in the build output"
grep -qE 'p=\$\(\(p \* 2\)\)' <<<"$code" || fail "no padding to a power of two"
echo "ok $t"

t=log_lines_are_oneautos # the patterns match what OneAuto prints, so the test can't wait for an invented line
eval "$(grep -E '^(started|nodisplay|defaults|errors|etccert|datacert|nodecoder)=' $s)"
src() { grep -qF -- "$2" "crates/oneauto/src/$1" || fail "crates/oneauto/src/$1 no longer prints '$2'"; }
src main.rs 'log::info!("oneauto started {:.2}s after boot"'
src main.rs 'log::info!("head-unit certificate {cert} / key {key} at start");'
src display/kms.rs '"no display connected (no DRM card has one, and none is vc4)"'
src display/run.rs 'log::log!(level, "display: {e}; trying again in {retry:?}")'
src display/run.rs 'const RETRY: Duration = Duration::from_secs(5);'
src settings.rs 'log::info!("settings: {}: {e}; using defaults", path.display())'
src settings.rs 'pub const SETTINGS_PATH: &str = "/var/lib/oneauto/settings.toml";'
src display/run.rs 'log::error!("video decoder: {e}; trying again in {RETRY:?}");'
src video/decode.rs '#[error("GStreamer element missing: {0}")]'
src video/decode.rs '("v4l2h264dec", "v4l2h264dec (gstreamer1.0-plugins-good)"),'
# Lines from the first dev boot (2026-11-28), as the console showed them.
match() { grep -qE -- "$1" <<<"$2" || fail "'$1' does not match: $2"; }
match "$started" '(none) login: Waiting for interface eth0 to appear[1970-01-01T00:00:02Z INFO  oneauto] oneauto started 2.73s after boot'
match "$nodisplay" '..[1970-01-01T00:00:07Z ERROR oneauto::display::run] display: no display connected (no DRM card has one, and none is vc4); trying again in 5s'
match "$etccert" '[1970-01-01T00:00:02Z INFO  oneauto] head-unit certificate /etc/oneauto/headunit.crt / key /etc/oneauto/headunit.key at start'
match "$datacert" '[1970-01-01T00:00:02Z INFO  oneauto] head-unit certificate /var/lib/oneauto/headunit.crt / key /var/lib/oneauto/headunit.key at start'
match "$defaults" '[1970-01-01T00:00:02Z INFO  oneauto::settings] settings: /var/lib/oneauto/settings.toml: No such file or directory (os error 2); using defaults'
match "$nodecoder" '[1970-01-01T00:00:03Z ERROR oneauto::display::run] video decoder: GStreamer element missing: v4l2h264dec (gstreamer1.0-plugins-good); trying again in 5s'
for l in '[    0.396166] Kernel panic - not syncing: Attempted to kill init! exitcode=0x0000000b' \
  '[    0.390897] Internal error: synchronous external abort: 0000000096000050 [#1]  SMP' '[    3.1] EXT4-fs error (device mmcblk1p5): ext4_lookup:1785: inode #2'; do
  match "$errors" "$l"
done
! grep -qE -- "$errors" <<<'[    0.000000] Kernel command line: root=PARTUUID=0ea0be4b-06 rootfstype=squashfs ro rootwait panic=5 quiet loglevel=0' ||
  fail "the error pattern matches the kernel command line"
echo "ok $t"

t=import_lines_are_the_scripts # R83, R84: what oneauto-import-cert logs, and R59 as post-image.sh writes it
eval "$(grep -E '^(nocert|imported|nodatacert|r59)=' $s)"
imp=buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-import-cert
for e in "$nocert" "$imported" "$nodatacert"; do
  # The script's message with its variables as on the card (the data partition is mmcblk1p5 in QEMU), behind the
  # kernel's timestamp.
  sed -n 's/.*echo "\([^"]*\)".*/\1/p; s/.*log "\([^"$]*\$data[^"]*\)".*/\1/p' $imp |
    sed 's|\$data|/var/lib/oneauto|g; s|\$p1|/dev/mmcblk1p1|g; s|^|[    1.000000] oneauto-import-cert: |' | grep -qE -- "$e" ||
    fail "'$e' matches nothing $imp logs"
done
[ "$r59" = "$(sed -n "s/^want='\(.*\)'$/\1/p" buildroot/board/oneauto/post-image.sh)" ] || fail "r59 is not post-image.sh's"
echo "ok $t"

t=wireless_lines_are_the_launchers # R128: the no-radio patterns match what oneauto-modules, oneauto-wireless and aa-wireless print
eval "$(grep -E '^(wlmodules|modsoff|nowifi|noadapter)=' $s)"
wl=buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-wireless mods=buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-modules
for l in "off 'no Wi-Fi chip'" 'echo "wireless: $* ${up}s"'; do grep -qF -- "$l" $wl || fail "$wl no longer has '$l'"; done
for l in 'log "radio modules loaded (wireless=on)"' 'log "module loading off"'; do grep -qF -- "$l" $mods || fail "$mods no longer has '$l'"; done
grep -qF '"wireless: no Bluetooth adapter (hci0); waiting for one"' crates/aa-wireless/src/run.rs || fail "aa-wireless's no-adapter line changed"
match "$wlmodules" '[    8.123456] oneauto-modules: radio modules loaded (wireless=on) 8.12s'
match "$modsoff" '[    8.523456] oneauto-modules: module loading off 8.52s'
match "$nowifi" '[   18.200000] wireless: off (no Wi-Fi chip) 18.20s'
match "$noadapter" '[1970-01-01T00:00:09Z INFO  aa_wireless::run] wireless: no Bluetooth adapter (hci0); waiting for one'
echo "ok $t"

t=storage_lines_are_the_helpers # M6: the loader's and the helper's lines the smoke waits for are the ones they print
eval "$(grep -E '^(modsui|modsnoui|created|formatting|flipped|mounted|adopted|noroom|layout|kept|asked)=' $s)"
run=crates/oneauto-storage/src/run.rs mods=buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-modules
for f in 'format!("created p4 on {card}: type da, {sectors} sectors")' 'format!("formatting {p4}")' 'format!("{p4} is type 07")' \
  'format!("mounted {dev} at {} ({fstype})", at.display())' \
  'format!("adopted the {} at {} MiB as p4 on {card}: type {kind:02x}, {sectors} sectors", sniff(&area).0.name(), P4_START / 2048)' \
  'format!("{card}: too small for OneAuto'"'"'s layout ({have} MiB; it needs {need} MiB): no media partition, nothing written")' \
  'format!("{card}: no p4 over {what} at {} MiB: not changed, not mounted (oneauto-format-media on p1 formats it)", P4_START / 2048)' \
  '"an exFAT that can'"'"'t be adopted"' 'format!("{card}: the user asked for a format (oneauto-format-media on p1)")'; do
  grep -qF -- "$f" $run || fail "$run no longer logs $f"
done
grep -qF 'Fs::Exfat => "exFAT",' crates/oneauto-storage/src/sniff.rs || fail "the exFAT's log name changed"
grep -qF 'let msg = format!("oneauto-storage: {line} {up}s\n");' crates/oneauto-storage/src/sys.rs || fail "the helper's log prefix changed"
grep -qxF 'log() { up=; read -r up _ <"$proc/uptime"; echo "oneauto-modules: $* ${up}s" >>"$kmsg"; }' $mods || fail "the loader's log line changed"
grep -qx 'if \[ -e "$run/oneauto/ui-up" \]; then log ui-up; else log "no ui-up from OneAuto in 30 s; going on"; fi' $mods ||
  fail "the loader no longer logs ui-up"
# Each as the kernel console shows it in QEMU (card mmcblk1, an 8 GiB card a's p4 of 7962624 sectors).
k='[   12.345678] '
match "$modsui" "${k}oneauto-modules: ui-up 7.51s"
match "$modsnoui" "${k}oneauto-modules: no ui-up from OneAuto in 30 s; going on 31.20s"
match "$created" "${k}oneauto-storage: created p4 on mmcblk1: type da, 7962624 sectors 8.02s"
match "$formatting" "${k}oneauto-storage: formatting mmcblk1p4 8.10s"
match "$flipped" "${k}oneauto-storage: mmcblk1p4 is type 07 9.90s"
match "$mounted" "${k}oneauto-storage: mounted mmcblk1p4 at /run/media/internal (exfat) 10.01s"
match "$adopted" "${k}oneauto-storage: adopted the exFAT at 4300 MiB as p4 on mmcblk1: type 07, 7962624 sectors 8.02s"
match "$noroom" "${k}oneauto-storage: mmcblk1: too small for OneAuto's layout (256 MiB; it needs 4365 MiB): no media partition, nothing written 8.00s"
match "$kept" "${k}oneauto-storage: mmcblk1: no p4 over an exFAT that can't be adopted at 4300 MiB: not changed, not mounted (oneauto-format-media on p1 formats it) 8.00s"
match "$asked" "${k}oneauto-storage: mmcblk1: the user asked for a format (oneauto-format-media on p1) 8.00s"
# The kernel's partition scan line (block/partitions/msdos.c puts the extended partition's logical ones in < >).
# As QEMU's console showed it (the list starts with a space; a CR may end the line).
match "$layout" '[    1.372704]  mmcblk1: p1 p2 < p5 p6 > p3'
match "$layout" $'[    1.372704]  mmcblk1: p1 p2 < p5 p6 > p3\r'
! grep -qE -- "$layout" <<<'[    1.372704]  mmcblk1: p1 p2 < p5 p6 > p3 p4' || fail "the layout pattern takes a card with p4"
# R116: P4_START is root B's end, 4300 MiB, as the adopted pattern says; the smoke reads it from the image's table.
grep -qF 'pub const P4_START: u32 = TABLE[2].start + TABLE[2].sectors;' crates/oneauto-storage/src/plan.rs || fail "P4_START is not root B's end"
p3e=$(sed -n 's/^    Entry { boot: 0, kind: 0x83, start: \([0-9_]*\), sectors: \([0-9_]*\) },$/\1 \2/p' crates/oneauto-storage/src/mbr.rs | tr -d _)
[ "$(( (${p3e% *} + ${p3e#* }) / 2048 ))" = 4300 ] || fail "root B ends at $p3e, not 4300 MiB"
echo "ok $t"

t=helper_lines_are_the_helpers # the late helpers' lines storage_after looks for are the ones they print
eval "$(grep -E '^(helpers|powerready)=' $s)"
pw=buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-power
grep -qxF 'log() { echo "oneauto-power: $*" >>"$kmsg"; }' $pw || fail "oneauto-power's log line changed"
grep -qx 'log ready' $pw || fail "oneauto-power no longer logs ready"
k='[   12.345678] '
match "$powerready" "${k}oneauto-power: ready"
for l in 'oneauto-modules: ui-up 7.51s' 'oneauto-storage: formatting mmcblk1p4 8.10s' 'oneauto-power: clock from none: 2026-11-29T08:30:00Z' 'wireless: firewall 9.01s' \
  'oneauto-usb: the USB-C port is not in device mode (no dtoverlay=dwc2 in config.txt): no USB network'; do
  match "$helpers" "$k$l"
done
! grep -qE -- "$helpers" <<<"${k}oneauto-import-cert: no headunit.crt" || fail "the import's line counts as a late helper's"
! grep -qE -- "$helpers" <<<'[1970-01-01T00:00:13Z INFO  aa_wireless::run] wireless: no D-Bus yet' || fail "OneAuto's own wireless line counts as the launcher's"
echo "ok $t"

t=late_start_lines_are_oneautos # the health layer's wait, the watchdog, ui-up, the OBD poller and oneauto-usb, as printed
eval "$(grep -E '^(healthwait|watchdogline|uiupwritten|vehicleline|usbline)=' $s)"
src health/mod.rs 'log::warn!("no frame on screen within {SPLASH_WAIT:?}; starting the health layer anyway");'
src health/mod.rs 'log::info!("watchdog: {} armed: the Pi resets {:?} after a loop stalls past its limit", cfg.device.display(), watchdog::HW_TIMEOUT);'
src main.rs 'Ok(()) => log::info!("{UI_UP} written"),'
grep -qF 'log::info!("vehicle: {source:?}, {}", elm.version());' crates/oneauto-obd/src/run.rs || fail "the OBD poller's first line changed"
grep -qxF 'log() { echo "oneauto-usb: $*" >>"$kmsg"; }' buildroot/board/oneauto/oneauto-usb || fail "oneauto-usb's log line changed"
k='[2026-11-29T08:30:04Z WARN  oneauto::health] '
match "$healthwait" "${k}no frame on screen within 3s; starting the health layer anyway"
match "$watchdogline" '[2026-11-29T08:30:04Z WARN  oneauto::health::watchdog] watchdog: /dev/watchdog: no such device; running without one'
match "$uiupwritten" '[2026-11-29T08:30:04Z INFO  oneauto] /run/oneauto/ui-up written'
match "$vehicleline" '[2026-11-29T08:30:05Z INFO  oneauto_obd::run] vehicle: Simulated, ELM327 v1.5'
match "$usbline" '[   12.345678] oneauto-usb: the USB-C port is not in device mode (no dtoverlay=dwc2 in config.txt): no USB network'
for c in watchdog_after_first_frame obd_poller_waits obd_poller_after_ui_up usb_link_after_ui_up; do
  grep -qE "^ *t=$c( |\$)" $s || fail "$s has no $c"
done
echo "ok $t"

t=media_lines_are_oneautos # Task 13: the media thread's line in QEMU, and media-check's, as OneAuto prints them
eval "$(grep -E '^(mediawait|checkaudio|checkvideo|checked|gstinit)=' $s)"
src media/run.rs 'log::warn!("no frame on screen within {SPLASH_WAIT:?}; starting the media thread anyway");'
src screen.rs 'pub const SPLASH_WAIT: Duration = Duration::from_secs(3);'
src media/pipeline.rs 'format!("audio {codec} {rate}\u{2192}{out} {frames} samples ({decoder})")'
src media/pipeline.rs 'println!("media-check: {f}: {line}")'
src media/pipeline.rs 'println!("media-check: gst init {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);'
match "$mediawait" '[1970-01-01T00:00:06Z WARN  oneauto::media::run] no frame on screen within 3s; starting the media thread anyway'
match "$checked" 'media-check: /run/media/internal/fixtures/flac-s24-96k.flac: audio FLAC 96000→''96000 192000 samples (avdec_flac)'
match "$checked" 'media-check: /run/media/internal/fixtures/pcm-s16-44k1.wav: audio PCM 44100→''44100 88200 samples (no decoder)'
# A codec name with a space, as WMA's (the first image run).
match "$checked" 'media-check: /run/media/internal/fixtures/wmav2.wma: audio WMA v2 44100→''44100 88197 samples (avdec_wmav2)'
# A video with its sound, and one with none (the first image run with the video fixtures).
match "$checked" 'media-check: /run/media/internal/fixtures/h264-hi10p.mkv: audio AAC 48000→''48000 97280 samples (avdec_aac); video h264 640x360 60 frames (avdec_h264)'
match "$checked" 'media-check: /run/media/internal/fixtures/h264-noaudio.mp4: video h264 640x360 60 frames (avdec_h264)'
src media/pipeline.rs 'let video = shown.as_ref().map(|(i, d)| format!("video {} {}x{} {pictures} frames ({d})", i.codec, i.w, i.h));'
match "$gstinit" 'media-check: gst init 41.7 ms'
! grep -qE -- "$checked" <<<'media-check: /run/media/internal/fixtures/x.mp3: error no audio format' || fail "an error line passes"
# The base image's start reaches the container, for oneauto_frame_line_unchanged, and so does the gates' slack,
# which is 0.5 s unless set.
has '-e ONEAUTO_M5_STARTED -e ONEAUTO_SMOKE_SLACK'
has 'slack=${ONEAUTO_SMOKE_SLACK:-0.5}'
! grep -qE '" 0\.5 \|\| fail' <<<"$code" || fail "a start-time gate ignores the slack"
echo "ok $t"

t=m6_checks_present # plan Tasks 5 and 13
for c in storage_after_ui_up p4_created_to_card_end mounts_are_read_only p4_kept_second_boot reflash_keeps_media \
  p4_format_resumes_after_cut card_too_small_for_layout modules_locked oneauto_frame_line_unchanged \
  media_check_on_image registry_second_boot_within_20ms media_thread_after_first_frame \
  image_ends_after_root_a kernel_sees_the_layout data_mount_by_device reflash_over_old_layout \
  reflash_adopts_new_start_not_256mib reflash_keeps_an_exfat_it_cannot_adopt; do
  grep -qE "^ *t=$c( |\$)" $s || fail "$s has no $c"
done
# R116: an 8 GiB card a and power-cut card, far larger than the image; p4 where the image's table says.
has 'card a 8192M'
has 'card cut 8192M'
has 'P4=$((sb + nb))'
has '[ "$(p4of "$1")" = "$P4 $n4 7" ]'
has '-e ONEAUTO_OLD_IMAGE'
# The power cut kills QEMU itself: timeout(1), its parent, can't pass a SIGKILL on (the first run formatted on).
has 'c=$(cat "/proc/$qpid/task/$qpid/children" 2>/dev/null || true)'
has 'kill -KILL $c "$qpid"'
# The 256 MiB cards stay plain: too small for the layout.
grep -qE '^ *card (nop3|cert|debug)$' <<<"$code" || fail "a plain 256 MiB card is gone"
echo "ok $t"

t=car_has_no_login_prompt # Review Focus 5: even with console=ttyAMA0 added
has "! grep -q 'login:' \"\$con\""
echo "ok $t"
