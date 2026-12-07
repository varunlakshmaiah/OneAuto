#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Checks of the root filesystem (R73, research §5.6): inittab, fstab, mdev.conf, users, the OneAuto launcher (run with
# stubs) and post-build.sh (run on a stand-in target directory). No Buildroot needed (tools/ci-shell.sh).
# shellcheck disable=SC2016  # the defconfig lines hold Make's $(...) literally
set -euo pipefail
cd "$(dirname "$0")/../../.."
board=buildroot/board/oneauto
ov=$board/rootfs-overlay
inittab=$ov/etc/inittab
fstab=$ov/etc/fstab
mdev=$ov/etc/mdev.conf
launcher=$ov/usr/bin/oneauto-run
unit=legacy/system/oneauto.service
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
export TZ=UTC # for the font directories' mtimes
t=setup
fail() { echo "FAIL $t: $*" >&2; exit 1; }
# has FILE LINE...: each LINE is a whole line of FILE.
has() { local f=$1 l; shift; for l; do grep -qxF -- "$l" "$f" || fail "$f lacks '$l'"; done; }
# lines FILE: FILE without comments and blank lines.
lines() { grep -vE '^[[:space:]]*(#|$)' "$1"; }
for f in "$inittab" "$fstab" "$mdev" "$launcher" $board/{users.table,users-dev.table,inittab.dev,busybox.fragment,post-build.sh,genimage.cfg}; do
  [ -f "$f" ] || fail "$f missing"
done
[ -x "$launcher" ] || fail "$launcher is not executable"
# target DIR [dev]: post-build.sh on a stand-in target with the skeleton parts it changes and the overlay's inittab,
# font directories with sub-second mtimes, and a host fc-cache that records how it ran and what it found.
mkdir -p "$tmp/host/bin"
cat >"$tmp/host/bin/fc-cache" <<'EOF2'
#!/bin/sh
echo "FONTCONFIG_FILE=$FONTCONFIG_FILE $*" >"$2/fc-cache.args"; stat -c '%y' "$2/usr/share/fonts" "$2/usr/share/fonts/dejavu" >"$2/fc-cache.mtimes"
mkdir -p "$2/var/cache/fontconfig" && touch "$2/var/cache/fontconfig/3830d5c3ddfd5cd38a049b759396e72e-le64.cache-9"
EOF2
chmod +x "$tmp/host/bin/fc-cache"
# devices: post-build.sh compiles the UART5 overlay with the host's dtc; here its source is copied as it is.
cat >"$tmp/host/bin/dtc" <<'EOF2'
#!/bin/sh
while [ $# -gt 2 ]; do shift; done
cp "$2" "$1"
EOF2
chmod +x "$tmp/host/bin/dtc"
# The builds here have no secrets/: as CI's, they say so (post-build.sh fails any other build without the pair).
export ONEAUTO_NO_CERT=1
target() {
  mkdir -p "$1/etc/init.d" "$1/var/lib" "$1/usr/share/locale/de" "$1/usr/share/fonts/dejavu" "$1/usr/bin" "$1/usr/lib/gstreamer-1.0"
  # Spec 7.10's trims: plugins and libraries whose files name the libraries they link, as a NEEDED entry does.
  local f
  # M6's audio ones (Task 9) and v4l2codecs (R153) beside the pipeline's, and plugins nothing names (flac, mpg123, the
  # a52/dts decoders).
  for f in app coreelements videoparsersbad video4linux2 pbtypes nvcodec coretracers basedebug dsd ipcpipeline codectimestamper \
    playback typefindfunctions audioconvert audioresample ogg vorbis isomp4 wavparse audioparsers id3demux apetag aiff asf libav \
    v4l2codecs matroska avi flv mpegtsdemux mpegpsdemux videoconvertscale theora flac mpg123 a52dec dtsdec realmedia dvdsub; do
    echo "libgstbase-1.0.so.0" >"$1/usr/lib/gstreamer-1.0/libgst$f.so"
  done
  echo "libgstcuda-1.0.so.0 libgstcodecs-1.0.so.0 libstdc++.so.6" >"$1/usr/lib/gstreamer-1.0/libgstnvcodec.so"
  # M6 (R153): v4l2codecs links gst-plugins-bad's codecs library, which links neither CUDA nor libstdc++.
  echo "libgstcodecs-1.0.so.0 libgstbase-1.0.so.0" >"$1/usr/lib/gstreamer-1.0/libgstv4l2codecs.so"
  echo "libgstreamer-1.0.so.0" >"$1/usr/lib/libgstbase-1.0.so.0.2413.0"; ln -sf libgstbase-1.0.so.0.2413.0 "$1/usr/lib/libgstbase-1.0.so.0"
  echo "libgstreamer-1.0.so.0" >"$1/usr/lib/libgstreamer-1.0.so.0.2413.0"
  echo "libstdc++.so.6" >"$1/usr/lib/libgstcuda-1.0.so.0"; echo "libgstbase-1.0.so.0" >"$1/usr/lib/libgstcodecs-1.0.so.0"
  echo "libstdc++.so.6" >"$1/usr/lib/libstdc++.so.6.0.33"; ln -sf libstdc++.so.6.0.33 "$1/usr/lib/libstdc++.so.6"
  echo "libgstreamer-1.0.so.0 libgstbase-1.0.so.0" >"$1/usr/bin/oneauto"
  for f in pcre2test pcre2grep gi-compile-repository gi-decompile-typelib gio gdbus gsettings aserver hostapd_cli \
    dbus-launch dbus-run-session dbus-test-tool dbus-cleanup-sockets dbus-update-activation-environment dbus-monitor \
    dbus-send dbus-daemon dbus-uuidgen readsb; do : >"$1/usr/bin/$f"; done
  # 0.15.0: the aircraft and vessel decoders (package/readsb, package/ais-catcher); AIS-catcher is C++.
  echo "libstdc++.so.6" >"$1/usr/bin/AIS-catcher"
  # 0.19.0: dream (C++) and faad2's command-line decoder, which post-build.sh removes.
  echo "libstdc++.so.6" >"$1/usr/bin/dream"
  : >"$1/usr/bin/faad"
  # faad2's DRM library, which dream dlopen()s by its unversioned name (libfaad_drm.so): it must survive post-build.sh.
  : >"$1/usr/lib/libfaad_drm.so.2"; ln -sf libfaad_drm.so.2 "$1/usr/lib/libfaad_drm.so"
  # exfatprogs' tools (package/exfatprogs).
  mkdir -p "$1/usr/sbin"
  for f in mkfs.exfat fsck.exfat tune.exfat exfatlabel dump.exfat exfat2img; do : >"$1/usr/sbin/$f"; done
  # brcmfmac_sdio-firmware-rpi's layout: chip files, and per-board links to them.
  mkdir -p "$1/lib/firmware/brcm" "$1/lib/firmware/cypress" "$1/lib/firmware/synaptics"
  for f in brcm/BCM4345C0.hcd brcm/BCM43430A1.hcd brcm/brcmfmac43455-sdio.txt brcm/brcmfmac43430-sdio.bin \
    cypress/cyfmac43455-sdio.bin cypress/cyfmac43455-sdio.clm_blob cypress/cyfmac43430-sdio.bin synaptics/SYN43430B0.hcd \
    regulatory.db regulatory.db.p7s; do : >"$1/lib/firmware/$f"; done
  for b in raspberrypi,4-model-b raspberrypi,3-model-b-plus; do
    ln -sf BCM4345C0.hcd "$1/lib/firmware/brcm/BCM4345C0.$b.hcd"
    ln -sf ../cypress/cyfmac43455-sdio.bin "$1/lib/firmware/brcm/brcmfmac43455-sdio.$b.bin"
    ln -sf ../cypress/cyfmac43455-sdio.clm_blob "$1/lib/firmware/brcm/brcmfmac43455-sdio.$b.clm_blob"
    ln -sf brcmfmac43455-sdio.txt "$1/lib/firmware/brcm/brcmfmac43455-sdio.$b.txt"
  done
  ln -sf ../cypress/cyfmac43455-sdio.bin "$1/lib/firmware/brcm/brcmfmac43455-sdio.bin"
  ln -sf ../cypress/cyfmac43455-sdio.clm_blob "$1/lib/firmware/brcm/brcmfmac43455-sdio.clm_blob"
  for f in DejaVuSans DejaVuSans-Bold DejaVuSans-Oblique DejaVuSans-BoldOblique DejaVuSans-ExtraLight; do
    : >"$1/usr/share/fonts/dejavu/$f.ttf"
  done
  touch -d '2026-11-28 05:06:45.619280555' "$1/usr/share/fonts/dejavu" "$1/usr/share/fonts"
  ln -s ../tmp "$1/var/cache"; touch "$1/etc/init.d/rcS"; cp "$inittab" "$1/etc/inittab"; cp "$launcher" "$1/usr/bin/oneauto-run"
  # The overlay's root scripts, as Buildroot copies them before post-build.sh.
  mkdir -p "$1/usr/sbin" && cp -p "$ov"/usr/sbin/* "$1/usr/sbin/"
  # BlueZ's install makes a directory; an earlier post-build.sh left the link.
  [ -L "$1/var/lib/bluetooth" ] || mkdir -p "$1/var/lib/bluetooth"
  # N-1: ca-certificates' layout (the bundle, a copy per certificate, and a link and a hash link to each), and
  # Buildroot's resolv.conf link into /tmp.
  mkdir -p "$1/etc/ssl/certs" "$1/usr/share/ca-certificates/mozilla"
  echo cert >"$1/usr/share/ca-certificates/mozilla/Test_Root.crt"
  ln -sf ../../../usr/share/ca-certificates/mozilla/Test_Root.crt "$1/etc/ssl/certs/Test_Root.pem"
  ln -sf Test_Root.pem "$1/etc/ssl/certs/12345678.0"
  echo cert >"$1/etc/ssl/certs/ca-certificates.crt"
  ln -sfn ../tmp/resolv.conf "$1/etc/resolv.conf"
  # wireless-regdb's files with content, which the dev image checks for (R104).
  if [ "${2:-}" = dev ]; then echo db >"$1/lib/firmware/regulatory.db" && echo sig >"$1/lib/firmware/regulatory.db.p7s"; fi
  HOST_DIR=$tmp/host sh $board/post-build.sh "$@" >"$tmp/post-build.out" 2>&1 || fail "post-build.sh $*: $(cat "$tmp/post-build.out")"
}
target "$tmp/car"
ONEAUTO_DEV_PUBKEY='ssh-ed25519 AAAAtest dev@bench' target "$tmp/dev" dev

t=inittab_minimal_respawn # R73: what rcS did, minus everything OneAuto doesn't need
cat >"$tmp/want" <<'EOF'
::sysinit:/bin/mount -t proc proc /proc
::sysinit:/bin/mount -a
::sysinit:/usr/sbin/oneauto-dirs
::sysinit:/usr/sbin/oneauto-dev-perms
::sysinit:/usr/sbin/oneauto-logcopy check
::once:/bin/sh -c '/sbin/mdev -d; for u in /sys/bus/usb/devices/*/uevent; do [ -e "$u" ] && echo add >"$u"; done'
null::once:/usr/sbin/oneauto-import-cert
null::once:/usr/sbin/oneauto-modules
null::respawn:/usr/bin/oneauto-run
::shutdown:/usr/bin/killall -q oneauto-run oneauto oneauto-logcopy oneauto-wireless bluetoothd hostapd udhcpd dbus-daemon
::shutdown:/bin/sleep 1
::shutdown:/bin/sh -c 'timeout -s KILL 2 chpst -u oneauto:oneauto kill -9 -1 </dev/null >/dev/null 2>&1'
::shutdown:/bin/sh -c '[ -c /dev/watchdog ] && printf V >/dev/watchdog; timeout -s KILL 2 chpst -u oneauto:oneauto touch /var/lib/oneauto/clean-shutdown </dev/null >/dev/null 2>&1'
::shutdown:/bin/sh -c 'timeout -s KILL 60 /usr/sbin/oneauto-logcopy copy </dev/null'
::shutdown:/bin/sh -c 'timeout -s KILL 10 /usr/sbin/oneauto-power release </dev/null'
::shutdown:/usr/sbin/oneauto-update shutdown
::shutdown:/bin/umount -a -r
EOF
lines "$tmp/car/etc/inittab" | diff - "$tmp/want" >"$tmp/diff" || fail "car inittab: $(cat "$tmp/diff")"
# The car image: no getty, no SSH, no DHCP.
! lines "$tmp/car/etc/inittab" | grep -qE 'getty|login|dropbear|udhcpc|ifup|rcS' || fail "the car inittab starts a login, SSH or DHCP"
echo "ok $t"

t=car_has_no_console_output # the DT's stdout-path makes a serial port the console even without console=
# init gives a "null" line /dev/null for stdin, stdout and stderr; OneAuto logs to the data partition (logging.rs).
[ "$(grep -c '^[^#]*:respawn:.*oneauto-run' "$tmp/car/etc/inittab")" = 1 ] || fail "oneauto-run is started more than once"
! grep -q /dev/console "$launcher" || fail "the launcher writes to the console"
# The dev image keeps OneAuto's stderr on the serial console.
has "$tmp/dev/etc/inittab" '::respawn:/usr/bin/oneauto-run'
[ "$(grep -c '^[^#]*:respawn:.*oneauto-run' "$tmp/dev/etc/inittab")" = 1 ] || fail "the dev inittab starts oneauto-run more than once"
echo "ok $t"

t=dev_inittab_starts_network_ssh_getty # Task 1's carry: rcS never runs, so nothing else starts them
# The dev inittab is the car's, plus inittab.dev.
lines "$inittab" | grep -vx 'null::respawn:/usr/bin/oneauto-run' | grep -vxFf <(lines "$tmp/dev/etc/inittab") &&
  fail "the dev inittab lacks car lines"
has "$tmp/dev/etc/inittab" '::sysinit:/bin/mount -t devpts devpts /dev/pts' '::once:/sbin/ifup -a' \
  '::respawn:/usr/sbin/dropbear -F -E -R -s' 'console::respawn:/sbin/getty -L console 115200 vt100'
grep -qE '^::sysinit:/bin/mkdir -p .*/run/dropbear' "$tmp/dev/etc/inittab" || fail "no /run/dropbear for the host keys"
# dropbear -s: key-only, root too (R103: root's password is empty for the serial console, and -s refuses every
# password); no -B (blank passwords). The key comes from $ONEAUTO_DEV_PUBKEY at build time, for dev and root.
[ "$(grep -c '^[^#]*:/usr/sbin/dropbear' "$tmp/dev/etc/inittab")" = 1 ] || fail "a second dropbear line"
has $board/users-dev.table 'dev -1 dev -1 * /home/dev /bin/sh oneauto OneAuto dev'
has $board/dev.fragment \
  'BR2_ROOTFS_USERS_TABLES="$(BR2_EXTERNAL_ONEAUTO_PATH)/board/oneauto/users.table $(BR2_EXTERNAL_ONEAUTO_PATH)/board/oneauto/users-dev.table"'
[ "$(cat "$tmp/dev/home/dev/.ssh/authorized_keys")" = 'ssh-ed25519 AAAAtest dev@bench' ] || fail "authorized_keys"
[ "$(stat -c %a "$tmp/dev/home/dev/.ssh") $(stat -c %a "$tmp/dev/home/dev/.ssh/authorized_keys")" = "700 600" ] ||
  fail "~dev/.ssh is not 700 with a 600 authorized_keys"
[ "$(cat "$tmp/dev/root/.ssh/authorized_keys")" = 'ssh-ed25519 AAAAtest dev@bench' ] || fail "root's authorized_keys"
[ "$(stat -c %a "$tmp/dev/root/.ssh") $(stat -c %a "$tmp/dev/root/.ssh/authorized_keys")" = "700 600" ] ||
  fail "/root/.ssh is not 700 with a 600 authorized_keys"
grep -qF -- '-e ONEAUTO_DEV_PUBKEY' tools/br.sh || fail "br.sh does not pass ONEAUTO_DEV_PUBKEY into the container"
# Without a key the dev image still builds (serial login only), says so, and keeps no key from an earlier build.
for h in home/dev root; do
  mkdir -p "$tmp/nokey/$h/.ssh"; echo 'ssh-ed25519 AAAAstale old@bench' >"$tmp/nokey/$h/.ssh/authorized_keys"
done
ONEAUTO_DEV_PUBKEY='' target "$tmp/nokey" dev
grep -q ONEAUTO_DEV_PUBKEY "$tmp/post-build.out" || fail "no warning without ONEAUTO_DEV_PUBKEY"
for h in home/dev root; do
  [ ! -e "$tmp/nokey/$h/.ssh/authorized_keys" ] || fail "a stale $h authorized_keys survived a build without a key"
done
[ ! -e "$tmp/car/home" ] || fail "the car image has a /home"
echo "ok $t"

t=dev_wifi_after_oneauto # Wi-Fi from wifi.txt, dev only, started after OneAuto (and it waits for it)
has "$tmp/dev/etc/inittab" '::once:/usr/sbin/oneauto-wifi'
w=$(grep -n '^::once:/usr/sbin/oneauto-wifi$' "$tmp/dev/etc/inittab" | cut -d: -f1)
r=$(grep -n '^::respawn:/usr/bin/oneauto-run$' "$tmp/dev/etc/inittab" | cut -d: -f1)
[ "$w" -gt "$r" ] || fail "init starts oneauto-wifi before OneAuto"
! grep -E '^[^#]*:(sysinit|wait):.*oneauto-wifi' "$tmp/dev/etc/inittab" || fail "OneAuto would wait for the Wi-Fi"
sed 2d "$tmp/dev/usr/sbin/oneauto-wifi" | cmp -s - $board/oneauto-wifi || fail "dev lacks oneauto-wifi (line 2 is the --script hook)"
[ -x "$tmp/dev/usr/sbin/oneauto-wifi" ] || fail "oneauto-wifi is not executable"
[ ! -e "$tmp/car/usr/sbin/oneauto-wifi" ] || fail "the car image has oneauto-wifi"
! grep -q wifi "$tmp/car/etc/inittab" || fail "the car inittab starts Wi-Fi"
# R104: a dev rootfs without the regulatory database fails the build (cfg80211 needs it for country= and 5 GHz).
for f in regulatory.db regulatory.db.p7s; do
  rm -rf "$tmp/noreg" && mkdir -p "$tmp/noreg/etc/init.d" "$tmp/noreg/var" "$tmp/noreg/usr/bin" "$tmp/noreg/usr/share/fonts" \
    "$tmp/noreg/lib/firmware" && cp "$inittab" "$tmp/noreg/etc/inittab" && echo x >"$tmp/noreg/lib/firmware/regulatory.db" &&
    echo x >"$tmp/noreg/lib/firmware/regulatory.db.p7s" && rm "$tmp/noreg/lib/firmware/$f"
  ! HOST_DIR=$tmp/host sh $board/post-build.sh "$tmp/noreg" dev >"$tmp/out" 2>&1 || fail "a dev image without $f built"
  grep -qF "no /lib/firmware/$f" "$tmp/out" || fail "no message naming $f: $(cat "$tmp/out")"
done
echo "ok $t"

t=dev_host_key_on_data # R103: dropbear's host keys in root's 0700 directory on the data partition, bound on /run/dropbear before OneAuto
hk=$(grep -F 'mount -o bind' "$tmp/dev/etc/inittab")
case $hk in "::sysinit:/bin/sh -c '"*"'") ;; *) fail "the host key line is not a sysinit sh -c line: $hk" ;; esac
[ "$(grep -nF "$hk" "$tmp/dev/etc/inittab" | cut -d: -f1)" -gt \
  "$(grep -nE '^::sysinit:/bin/mkdir -p .*/run/dropbear' "$tmp/dev/etc/inittab" | cut -d: -f1)" ] ||
  fail "the bind comes before /run/dropbear is made"
! grep -qF 'mount -o bind' "$tmp/car/etc/inittab" || fail "the car inittab binds the host keys"
# The command, with the data partition and /run/dropbear under $tmp/hk, and stat printing $STAT (no root-owned files here).
# R142a: no globbing (set -f) and stat's fields, not a parse of ls.
case $hk in *"sh -c 'set -f; "*) ;; *) fail "the host key line globs: $hk" ;; esac
! grep -q 'ls -n' <<<"$hk" || fail "the host key line parses ls"
mkdir -p "$tmp/hk/bin" "$tmp/hk/data"
hc=${hk#"::sysinit:/bin/sh -c '"}; hc=${hc%"'"}
hc=$(sed "s|/var/lib/oneauto|$tmp/hk/data|g; s|/run/dropbear|$tmp/hk/rd|g" <<<"$hc")
printf '#!/bin/sh\n[ -n "$STAT" ] || exit 1; echo "$STAT"\n' >"$tmp/hk/bin/stat"
printf '#!/bin/sh\necho "mount $*" >>"$LOG"\n' >"$tmp/hk/bin/mount"; chmod +x "$tmp/hk/bin/"*
hostkey() { : >"$tmp/hk/log"; STAT=$1 LOG=$tmp/hk/log PATH="$tmp/hk/bin:$PATH" sh -c "$hc" || true; }
hostkey 'directory 0 700'
[ "$(cat "$tmp/hk/log")" = "mount -o bind $tmp/hk/data/dropbear $tmp/hk/rd" ] || fail "root's 0700 directory not bound: $(cat "$tmp/hk/log")"
[ "$(/bin/ls -ld "$tmp/hk/data/dropbear" | cut -c1-10)" = drwx------ ] || fail "the key directory is not made 0700"
for l in 'directory 1001 700' 'directory 0 755' 'regular file 0 700' ''; do
  hostkey "$l"
  [ ! -s "$tmp/hk/log" ] || fail "bound '$l' (oneauto's, open, not a directory, or no data partition)"
done
# A link, even one stat would call root's 0700 directory (a glob-like target, which set -f keeps unexpanded).
rm -rf "$tmp/hk/data/dropbear" && ln -s '/*/*/*/*/*/*/*/*' "$tmp/hk/data/dropbear"
hostkey 'directory 0 700'
[ ! -s "$tmp/hk/log" ] || fail "bound a link"
rm -f "$tmp/hk/data/dropbear"
echo "ok $t"

t=car_unaffected_by_dev # R103: post-build.sh leaves the car's files as the overlay has them, whatever the dev key
ONEAUTO_DEV_PUBKEY='ssh-ed25519 AAAAtest dev@bench' target "$tmp/car-key"
# --no-dereference: some links (/var/lib/bluetooth) point to the data partition, not in the stand-in.
diff -r --no-dereference -x fc-cache.args -x fc-cache.mtimes "$tmp/car" "$tmp/car-key" >"$tmp/diff" 2>&1 || fail "the dev key changed the car: $(cat "$tmp/diff")"
cmp -s "$tmp/car/usr/bin/oneauto-run" "$launcher" || fail "post-build.sh changed the car's oneauto-run"
cmp -s "$tmp/car/etc/inittab" "$inittab" || fail "post-build.sh changed the car's inittab"
for f in root home etc/oneauto-dev usr/sbin/oneauto-wifi usr/sbin/oneauto-ap-test usr/sbin/oneauto-usb usr/sbin/oneauto-sandbox-check usr/sbin/oneauto-sandbox-probe; do [ ! -e "$tmp/car/$f" ] || fail "the car image has /$f"; done
# The AP test window's hooks are dev's copies only: the car's root scripts are the overlay's, byte for byte.
for f in "$ov"/usr/sbin/*; do cmp -s "$f" "$tmp/car/usr/sbin/${f##*/}" || fail "post-build.sh changed the car's ${f##*/}"; done
! grep -rq 'oneauto-ap-test' "$tmp/car/usr" "$tmp/car/etc" || fail "the car image mentions oneauto-ap-test"
# The car's module list is the overlay's, untouched (dev's adds the USB gadget's).
mkdir -p "$tmp/car-mod/etc/oneauto" && cp $ov/etc/oneauto/modules "$tmp/car-mod/etc/oneauto/modules" && target "$tmp/car-mod"
cmp -s "$tmp/car-mod/etc/oneauto/modules" $ov/etc/oneauto/modules || fail "post-build.sh changed the car's etc/oneauto/modules"
# No dev-push --script hook in any car file.
! grep -rlF oneauto-dev/scripts "$tmp/car" >"$tmp/hooked" || fail "the car image has the --script hook: $(cat "$tmp/hooked")"
# No push path, no SSH server, no root key.
! grep -q oneauto-dev "$launcher" || fail "the car's oneauto-run has the push path"
! grep -qx dropbear $board/car-packages.txt || fail "car-packages.txt has dropbear"
! grep -q '^BR2_PACKAGE_DROPBEAR=y' buildroot/configs/oneauto_rpi4_defconfig || fail "the car defconfig has dropbear"
echo "ok $t"

t=dev_ap_test_hooks # the timed AP test window: its script, and one line each in dev's oneauto-logcopy and loader
cmp -s $board/oneauto-ap-test "$tmp/dev/usr/sbin/oneauto-ap-test" || fail "no oneauto-ap-test in dev"
[ -x "$tmp/dev/usr/sbin/oneauto-ap-test" ] || fail "dev's oneauto-ap-test is not executable"
d=$(diff "$ov/usr/sbin/oneauto-logcopy" "$tmp/dev/usr/sbin/oneauto-logcopy" | grep '^[<>]' || true)
[ "$d" = '<   if [ -e "$mnt/oneauto-debug" ]; then
>   if [ -e "$mnt/oneauto-ap-test" ] && /usr/sbin/oneauto-ap-test take "$mnt" || [ -e "$mnt/oneauto-debug" ]; then' ] ||
  fail "dev's oneauto-logcopy: $d"
d=$(diff "$ov/usr/sbin/oneauto-modules" "$tmp/dev/usr/sbin/oneauto-modules" | grep '^[<>]' || true)
[ "$d" = '<     [ ! -e "$mnt/oneauto-ap" ] || ap=1
>     [ ! -e "$mnt/oneauto-ap" ] && [ ! -e "$run/oneauto-ap-test" ] || ap=1' ] || fail "dev's loader: $d"
for f in oneauto-logcopy oneauto-modules; do [ -x "$tmp/dev/usr/sbin/$f" ] || fail "dev's $f is not executable"; done
# A second post-build.sh run (br.sh build runs it twice) patches the overlay's file again, not its own output.
ONEAUTO_DEV_PUBKEY='ssh-ed25519 AAAAtest dev@bench' HOST_DIR=$tmp/host sh $board/post-build.sh "$tmp/dev" dev >"$tmp/post-build.out" 2>&1 ||
  fail "post-build.sh dev, again: $(cat "$tmp/post-build.out")"
[ "$(grep -c 'oneauto-ap-test take' "$tmp/dev/usr/sbin/oneauto-logcopy")" = 1 ] || fail "patched twice"
echo "ok $t"

t=only_mkfs_exfat_kept # R146: the storage helper formats p4; nothing checks, labels or dumps an exFAT on the Pi
for p in car dev; do
  [ -f "$tmp/$p/usr/sbin/mkfs.exfat" ] || fail "$p: mkfs.exfat removed"
  for f in fsck.exfat tune.exfat exfatlabel dump.exfat exfat2img; do [ ! -e "$tmp/$p/usr/sbin/$f" ] || fail "$p: $f kept"; done
done
grep -qF '"/usr/sbin/mkfs.exfat"' crates/oneauto-storage/src/sys.rs || fail "the helper doesn't run /usr/sbin/mkfs.exfat"
echo "ok $t"

t=dev_usb_link # the USB-C link to a Mac: dev only, started by the late loader after ui-up, its modules after the car's
# R142: oneauto-modules starts it (and loads its modules) after ui-up; init has no line for it.
! grep -q oneauto-usb "$tmp/dev/etc/inittab" || fail "init starts oneauto-usb itself"
[ -x "$tmp/dev/usr/sbin/oneauto-usb" ] || fail "dev has no oneauto-usb"
[ -x "$tmp/dev/usr/sbin/oneauto-sandbox-check" ] || fail "dev has no oneauto-sandbox-check"
grep -qx '  "$sbin/oneauto-usb" &' "$tmp/dev/usr/sbin/oneauto-modules" || fail "dev's loader does not start oneauto-usb"
[ "$(cat "$tmp/dev/etc/oneauto/modules")" = "$(cat $ov/etc/oneauto/modules $board/modules.dev)" ] ||
  fail "dev's module list is not the car's then modules.dev"
! grep -q oneauto-usb "$tmp/car/etc/inittab" || fail "the car inittab starts the USB link"
# SSH on the link: dropbear listens on every address (no -p).
grep -E '^::respawn:/usr/sbin/dropbear ' $board/inittab.dev | grep -qv -- ' -p' || fail "dropbear listens on one address only"
echo "ok $t"

t=dev_script_hook # R103: each of dev-scripts' scripts runs /run/oneauto-dev/scripts/NAME instead, if there is one
n=0
while read -r i src; do
  n=$((n + 1)) f=$tmp/dev$i name=${i##*/}
  [ "$(sed 2d "$f")" = "$(cat "$src")" ] || fail "dev's $i is not the repo's $src with one line added"
  [ "$(sed -n 2p "$f")" = "o=/run/oneauto-dev/scripts/$name; [ \"\$0\" = \"\$o\" ] || [ ! -f \"\$o\" ] || exec /bin/sh \"\$o\" \"\$@\"" ] ||
    fail "dev's $i line 2: $(sed -n 2p "$f")"
  [ -x "$f" ] || fail "dev's $i is not executable"
  # It runs the pushed copy with the same arguments, or else goes on as itself.
  mkdir -p "$tmp/scripts" && sed "2s#/run/oneauto-dev/scripts/#$tmp/scripts/#" "$f" >"$tmp/hooked.sh"
  printf '#!/bin/sh\necho "pushed $*"\n' >"$tmp/scripts/$name"
  [ "$(sh "$tmp/hooked.sh" bound x)" = 'pushed bound x' ] || fail "the hook did not run the pushed $name"
  rm "$tmp/scripts/$name"; { head -n 2 "$tmp/hooked.sh"; echo 'echo own'; } >"$tmp/own.sh"
  [ "$(sh "$tmp/own.sh")" = own ] || fail "the hook ran something with no pushed $name"
done < <(grep -v '^#' $board/dev-scripts)
[ "$n" -ge 1 ] || fail "dev-scripts lists no script"
# Run twice on one target (the overlay outlives builds), it adds the hook once.
cp -a "$tmp/dev" "$tmp/dev-again"
HOST_DIR=$tmp/host sh $board/post-build.sh "$tmp/dev-again" dev >"$tmp/post-build.out" 2>&1 || fail "post-build.sh again: $(cat "$tmp/post-build.out")"
[ "$(grep -c oneauto-dev/scripts "$tmp/dev-again/usr/sbin/oneauto-wifi")" = 1 ] || fail "a second post-build.sh added the hook again"
echo "ok $t"

t=radio_firmware_pi4b_only # the CYW43455's files and the names brcmfmac and btbcm ask for on a Pi 4 B
for p in car dev; do
  got=$(cd "$tmp/$p/lib/firmware" && find . ! -type d | sed 's|^\./||' | LC_ALL=C sort | tr '\n' ' ')
  want='brcm/BCM4345C0.hcd brcm/BCM4345C0.raspberrypi,4-model-b.hcd brcm/brcmfmac43455-sdio.bin brcm/brcmfmac43455-sdio.clm_blob brcm/brcmfmac43455-sdio.raspberrypi,4-model-b.bin brcm/brcmfmac43455-sdio.raspberrypi,4-model-b.clm_blob brcm/brcmfmac43455-sdio.raspberrypi,4-model-b.txt brcm/brcmfmac43455-sdio.txt cypress/cyfmac43455-sdio.bin cypress/cyfmac43455-sdio.clm_blob regulatory.db regulatory.db.p7s '
  [ "$got" = "$want" ] || fail "$p firmware: $got"
  for f in $got; do [ -e "$tmp/$p/lib/firmware/$f" ] || fail "$p lib/firmware/$f points nowhere"; done
  [ ! -e "$tmp/$p/lib/firmware/synaptics" ] || fail "$p keeps an empty firmware directory"
done
# A file it keeps that isn't there fails the build. 0.7.0-pre1's dev image had no BCM4345C0.hcd: its output dir had
# installed brcmfmac_sdio-firmware-rpi before the defconfig set its Bluetooth option, and Buildroot never reinstalls a
# package for that. hci0 then ran the chip's ROM firmware.
for f in brcm/BCM4345C0.hcd cypress/cyfmac43455-sdio.bin; do
  rm -rf "$tmp/nofw" && mkdir -p "$tmp/nofw/etc/init.d" "$tmp/nofw/var" "$tmp/nofw/usr/bin" "$tmp/nofw/usr/share/fonts" "$tmp/nofw/lib" &&
    cp "$inittab" "$tmp/nofw/etc/inittab" && cp -a "$tmp/car/lib/firmware" "$tmp/nofw/lib/" && rm "$tmp/nofw/lib/firmware/$f"
  ! HOST_DIR=$tmp/host sh $board/post-build.sh "$tmp/nofw" >"$tmp/out" 2>&1 || fail "an image without $f built"
  grep -qF "no /lib/firmware/$f" "$tmp/out" || fail "no message naming $f: $(cat "$tmp/out")"
done
echo "ok $t"

t=var_lib_bluetooth_is_data_symlink # R129: / is read-only, so BlueZ's keys live on the data partition (the launcher makes the directory)
for p in car dev; do
  [ "$(readlink "$tmp/$p/var/lib/bluetooth")" = /run/oneauto-wireless/state/bluetooth ] || fail "$p /var/lib/bluetooth is not the link to the data partition's state (R138)"
done
echo "ok $t"

t=mdev_loads_no_module # R134: hotplug never loads hci_uart or brcmfmac before ui-up: no $MODALIAS rule
! grep -q MODALIAS "$mdev" || fail "$mdev has a MODALIAS rule"
echo "ok $t"

t=busybox_has_setpriv_chpst # Buildroot's BusyBox config has SETPRIV on and CHPST off
has $board/busybox.fragment CONFIG_SETPRIV=y CONFIG_CHPST=y CONFIG_FEATURE_MOUNT_LABEL=y CONFIG_DESKTOP=y CONFIG_TIMEOUT=y CONFIG_TOUCH=y \
  '# CONFIG_INETD is not set' '# CONFIG_DNSD is not set' CONFIG_UDHCPD=y CONFIG_MODPROBE=y CONFIG_BB_SYSCTL=y
has buildroot/configs/oneauto_rpi4_defconfig \
  'BR2_PACKAGE_BUSYBOX_CONFIG_FRAGMENT_FILES="$(BR2_EXTERNAL_ONEAUTO_PATH)/board/oneauto/busybox.fragment"'
echo "ok $t"

# owner DEVNAME [SUBSYSTEM [TYPE [PRODUCT]]]: the maintainer and mode mdev gives the node, as mdev.c does it: the first rule
# wins whose device regex matches the whole DEVNAME and whose ENV=regex; parts match anywhere in the value
# (env_matches() runs an unanchored regexec); an unset variable never matches; no rule is root:root 660.
owner() {
  awk -v dev="$1" -v subsystem="${2-}" -v type="${3-}" -v product="${4-}" '
    /^[[:space:]]*(#|$)/ { next }
    {
      n = split($1, part, ";"); ok = dev ~ ("^(" part[n] ")$")
      for (i = 1; i < n; i++) {
        name = substr(part[i], 1, index(part[i], "=") - 1)
        v = name == "SUBSYSTEM" ? subsystem : name == "TYPE" ? type : name == "PRODUCT" ? product : ""
        if (v == "" || v !~ substr(part[i], length(name) + 2)) ok = 0
      }
      if (ok) { print $2, $3; found = 1; exit }
    }
    END { if (!found) print "root:root 660" }' "$mdev"
}
# command DEVNAME [SUBSYSTEM [TYPE [PRODUCT]]]: the command field of the rule that wins, if any.
command() {
  awk -v dev="$1" -v subsystem="${2-}" -v type="${3-}" -v product="${4-}" '
    /^[[:space:]]*(#|$)/ { next }
    {
      n = split($1, part, ";"); ok = dev ~ ("^(" part[n] ")$")
      for (i = 1; i < n; i++) {
        name = substr(part[i], 1, index(part[i], "=") - 1)
        v = name == "SUBSYSTEM" ? subsystem : name == "TYPE" ? type : name == "PRODUCT" ? product : ""
        if (v == "" || v !~ substr(part[i], length(name) + 2)) ok = 0
      }
      if (ok) { print $4; exit }
    }' "$mdev"
}
is() { local got; got=$(owner "${@:2}"); [ "$got" = "$1" ] || fail "mdev gives $2 ${*:3}: $got, not $1"; }

t=mdev_rules_mirror_udev_rule # research §5.6; legacy/system/70-oneauto-usb.rules and the unit's DeviceAllow list
rule=$(grep -v '^#' legacy/system/70-oneauto-usb.rules)
group=$(sed -nE 's/.*GROUP="([^"]+)".*/\1/p' <<<"$rule") mode=$(sed -nE 's/.*MODE="0?([0-7]+)".*/\1/p' <<<"$rule")
hub=$((16#$(sed -nE 's/.*ATTR\{bDeviceClass\}!="([0-9a-f]+)".*/\1/p' <<<"$rule")))
[ "$group $mode $hub" = "oneauto 660 9" ] || fail "70-oneauto-usb.rules: group $group, mode $mode, hub class $hub"
# M3 (cameras review): the CSI camera's sub-devices and heap, which libcamera opens, are OneAuto's too.
for d in dri/card0 dri/renderD128 video10 video19 media0 media3 v4l-subdev0 v4l-subdev12 vcsm-cma dma_heap/linux,cma dma_heap/system snd/pcmC0D0p snd/controlC0 input/event0; do
  is "root:$group $mode" "$d"
done
is "root:root 660" vchiq
is "root:root 660" vcio
is "root:root 660" v4l-subdevice
# USB uevents carry TYPE=class/subclass/protocol (drivers/usb/core/driver.c), in decimal. S-M2: not the udev rule's
# any-device grant any more: a device stays root's 600 until oneauto-usbperm has seen its interfaces, and an Android
# accessory (18d1:2d00 to 2d05, PRODUCT in hex without leading zeros) is OneAuto's at once.
for c in 0/0/0 239/2/1 19/0/0 255/9/1; do
  is "root:root 600" bus/usb/001/005 usb $c 22d9/2769/100
  [ "$(command bus/usb/001/005 usb $c 22d9/2769/100)" = @/usr/sbin/oneauto-usbperm ] || fail "no oneauto-usbperm for a $c device"
done
for p in 18d1/2d00/100 18d1/2d01/1 18d1/2d05/419; do is "root:$group $mode" bus/usb/001/005 usb 0/0/0 $p; done
is "root:root 600" bus/usb/001/005 usb 0/0/0 18d1/2d06/100
is "root:root 600" bus/usb/001/005 usb 0/0/0 18d1/4ee7/100
is "root:root 660" bus/usb/001/001 usb "$hub/0/0"
is "root:root 660" bus/usb/001/001 usb "$hub/0/1"
is "root:root 660" bus/usb/002/003 usb "$hub/0/3"
# mdev -d's initial scan sets only $SUBSYSTEM (mdev.c fileAction), so a hub there gets the non-hub rule (root's 600,
# the helper: it skips hubs): inittab re-announces the USB devices once mdev listens, and the hotplug path then applies
# the hub rule.
is "root:root 600" bus/usb/001/001 usb
grep -qF '/sys/bus/usb/devices/*/uevent; do [ -e "$u" ] && echo add' "$inittab" || fail "inittab does not re-announce the USB devices"
# Unmatched nodes are root:root 660, so the base nodes keep Buildroot's rules (package/busybox/mdev.conf).
is "root:root 666" null; is "root:root 666" zero; is "root:root 444" urandom; is "root:root 444" random
is "root:tty 666" tty; is "root:tty 666" ptmx; is "root:root 660" ttyAMA0; is "root:root 640" mem
# S-M3: the firmware mailbox (any property tag, OTP writes included) is root's alone.
is "root:root 660" vcio
! grep -q MODALIAS "$mdev" || fail "a modprobe rule, with no modules"
echo "ok $t"

t=mdev_gives_usb_serial_to_the_obd_broker # S-H2: the OBD-II adapters are the broker's group alone; the console UART root's
for d in ttyUSB0 ttyUSB12 ttyACM0 ttyACM3; do is "root:obd 660" "$d"; done
! grep -qE '^tty(USB|ACM)[^[:space:]]*[[:space:]]+[^[:space:]]*oneauto' "$mdev" || fail "oneauto still gets an OBD adapter's tty"
grep -qx 'obd 1002 obd 1002 \* - - - OneAuto OBD broker' $board/users.table || fail "no obd user"
{ grep -qF '"$rel/${d##*/}"' tools/build-br-app.sh && grep -q 'usr/sbin/oneauto-obd' tools/build-br-app.sh; } || fail "the broker is not installed"
is "root:root 660" ttyAMA0; is "root:root 660" ttyS0
for m in usbserial ftdi_sio ch341 cp210x pl2303 cdc-acm; do grep -qx "!$m" "$ov/etc/oneauto/modules" || fail "no late module $m"; done
grep -qx 'load usbserial ftdi_sio ch341 cp210x pl2303 cdc-acm' $ov/usr/sbin/oneauto-modules || fail "oneauto-modules does not load them"
echo "ok $t"

t=mdev_gives_the_sensors_their_buses # drive: bus 1, the extra UARTs, a u-blox receiver (by its helper) and the RTL-SDR
is "root:sensors 660" i2c-1
for d in i2c-0 i2c-20 i2c-21 i2c-11; do is "root:root 660" "$d"; done # the HDMI DDC buses and the rest stay root's (R108)
for d in ttyAMA1 ttyAMA3 ttyAMA5; do is "root:sensors 660" "$d"; done
is "root:root 660" ttyAMA0
[ "$(command ttyACM0)" = @/usr/sbin/oneauto-ttyperm ] || fail "no oneauto-ttyperm for a ttyACM"
is "root:radio 660" bus/usb/001/006 usb 255/255/255 bda/2838/100
is "root:root 600" bus/usb/001/006 usb 255/255/255 bda/2832/100
grep -qx 'sensors 1004 sensors 1004 \* - - - OneAuto sensor process' $board/users.table || fail "no sensors user"
grep -q 'usr/sbin/oneauto-sensors' tools/build-br-app.sh || fail "the sensor process is not installed"
grep -qx 'radio 1011 radio 1011 \* - - - OneAuto radio process' $board/users.table || fail "no radio user"
grep -q 'usr/sbin/oneauto-radio' tools/build-br-app.sh || fail "the radio process is not installed"
grep -qx 'maps 1012 maps 1012 \* - - - OneAuto map reader' $board/users.table || fail "no maps user"
grep -q 'usr/sbin/oneauto-maps' tools/build-br-app.sh || fail "the map reader is not installed"
grep -qx 'btaudio 1013 btaudio 1013 \* - - - OneAuto Bluetooth music decoder' $board/users.table || fail "no btaudio user"
grep -q 'usr/sbin/oneauto-btaudio' tools/build-br-app.sh || fail "the Bluetooth decoder is not installed"
grep -qx 'mediad 1015 mediad 1015 \* - - - OneAuto local music decoder' $board/users.table || fail "no mediad user"
grep -q 'usr/sbin/oneauto-mediad' tools/build-br-app.sh || fail "the local music decoder is not installed"
grep -qx 'hdmi 1014 hdmi 1014 \* - - - OneAuto HDMI display helper' $board/users.table || fail "no hdmi user"
grep -q 'usr/sbin/oneauto-hdmi' tools/build-br-app.sh || fail "the HDMI display helper is not installed"
grep -qx 'speech 1016 speech 1016 \* - - - OneAuto speech helper' $board/users.table || fail "no speech user"
grep -q 'usr/sbin/oneauto-speechd' tools/build-br-app.sh || fail "the speech helper is not installed"
grep -qx 'navd 1017 oneauto 1001 \* - - - OneAuto route and search helper' $board/users.table || fail "no navd user"
grep -q 'usr/sbin/oneauto-navd' tools/build-br-app.sh || fail "the navigation helper is not installed"
# 0.12: the CAN process's and the mesh messenger's users and binaries.
grep -qx 'can 1005 can 1005 \* - - - OneAuto CAN process' $board/users.table || fail "no can user"
grep -q 'usr/sbin/oneauto-can' tools/build-br-app.sh || fail "the CAN process is not installed"
grep -qx 'mesh 1010 mesh 1010 \* - - - OneAuto mesh messenger' $board/users.table || fail "no mesh user"
grep -q 'usr/sbin/oneauto-mesh' tools/build-br-app.sh || fail "the mesh messenger is not installed"
# oneauto-ttyperm: a u-blox (1546) ttyACM goes to group sensors, anything else stays; an odd name is refused.
# H1 (security review 0.12.0): ttyACM2 (a link) and ttyACM3 (a FIFO), u-blox by their vendor, are left alone.
tp=$tmp/ttyperm; mkdir -p "$tp/bin" "$tp/dev" "$tp/victim"
for n in 0 1 2 3; do mkdir -p "$tp/sys/class/tty/ttyACM$n/device"; echo 1546 >"$tp/sys/class/tty/ttyACM$n/idVendor"; done
echo 0403 >"$tp/sys/class/tty/ttyACM1/idVendor"
if ! { mknod "$tp/dev/ttyACM0" c 1 3 && mknod "$tp/dev/ttyACM1" c 1 3 && : >"$tp/victim/f" && ln -s "$tp/victim/f" "$tp/dev/ttyACM2" &&
  mkfifo "$tp/dev/ttyACM3"; }; then fail "no stand-in device nodes (mknod needs root: the CI image's)"; fi
printf '#!/bin/sh\necho "chgrp $*" >>%s/log\n' "$tp" >"$tp/bin/chgrp"; chmod +x "$tp/bin/chgrp"
sed -e "s|/sys/class/tty|$tp/sys/class/tty|; s|>>/dev/kmsg|>>$tp/kmsg|; s|\"/dev/\$MDEV\"|\"$tp/dev/\$MDEV\"|g" $ov/usr/sbin/oneauto-ttyperm >"$tp/run"
for n in ttyACM0 ttyACM1 'ttyACM0/../../x' ttyUSB0 ttyACM2 ttyACM3; do MDEV=$n ACTION=add PATH="$tp/bin:$PATH" sh "$tp/run"; done
[ "$(cat "$tp/log")" = "chgrp sensors $tp/dev/ttyACM0" ] || fail "oneauto-ttyperm: $(cat "$tp/log")"
echo "ok $t"

t=ttyperm_owner_roles # g-batch 7: OneAuto's serial-roles file, read as oneauto, over the vendor: a CH340 board set to mesh
tr=$tmp/ttyroles; mkdir -p "$tr/bin" "$tr/dev"
for n in 0 1 2 3; do mkdir -p "$tr/sys/class/tty/ttyUSB$n/device"; mknod "$tr/dev/ttyUSB$n" c 1 3 || fail "no stand-in device node (mknod needs root: the CI image's)"; done
echo 1a86 >"$tr/sys/class/tty/ttyUSB0/idVendor"; echo 1a86 >"$tr/sys/class/tty/ttyUSB1/idVendor"
echo 10c4 >"$tr/sys/class/tty/ttyUSB2/idVendor"; echo 1a86 >"$tr/sys/class/tty/ttyUSB3/idVendor"
printf '#!/bin/sh\necho "chgrp $*" >>%s/log\n' "$tr" >"$tr/bin/chgrp"
printf '#!/bin/sh\necho "$*" >>%s/read\n[ "$1 $2 $3 $4" = "--nnp chpst -u oneauto:oneauto" ] || exit 99\nshift 4\nexec "$@"\n' "$tr" >"$tr/bin/setpriv"
chmod +x "$tr/bin/chgrp" "$tr/bin/setpriv"
# ttyUSB0 a CH340 set to mesh, ttyUSB1 a CH340 left to auto, ttyUSB2 a CP210x set to OBD; "ttyUSB3=meshy" is no role.
echo "ttyUSB0=mesh ttyUSB2=obd ttyUSB3=meshy" >"$tr/serial-roles"
sed -e "s|/sys/class/tty|$tr/sys/class/tty|; s|>>/dev/kmsg|>>$tr/kmsg|; s|\"/dev/\$MDEV\"|\"$tr/dev/\$MDEV\"|g; s|/var/lib/oneauto|$tr|" \
  $ov/usr/sbin/oneauto-ttyperm >"$tr/run"
for n in ttyUSB0 ttyUSB1 ttyUSB2 ttyUSB3; do MDEV=$n ACTION=add PATH="$tr/bin:$PATH" sh "$tr/run"; done
[ "$(cat "$tr/log")" = "chgrp mesh $tr/dev/ttyUSB0" ] || fail "oneauto-ttyperm: $(cat "$tr/log")"
grep -qxF -e "--nnp chpst -u oneauto:oneauto head -c 1024 $tr/serial-roles" "$tr/read" || fail "the roles not read as oneauto: $(cat "$tr/read")"
# A link in the file's place is not followed.
rm "$tr/serial-roles" "$tr/log" "$tr/read"; echo "ttyUSB1=mesh" >"$tr/x"; ln -s "$tr/x" "$tr/serial-roles"
MDEV=ttyUSB1 ACTION=add PATH="$tr/bin:$PATH" sh "$tr/run"
{ [ ! -e "$tr/log" ] && [ ! -e "$tr/read" ]; } || fail "oneauto-ttyperm followed a link"
echo "ok $t"

t=early_perms_match_mdev_conf # m4c I1: oneauto-dev-perms, on a stand-in /dev and /sys, with chgrp and chmod logged
perms=$ov/usr/sbin/oneauto-dev-perms
[ -x "$perms" ] || fail "$perms missing or not executable"
r=$tmp/perms; mkdir -p "$tmp/pbin" "$r"/dev/{dri,dma_heap,snd,input,bus/usb/001,bus/usb/002} "$r/sys/bus/usb/devices"
for c in chgrp chmod; do printf '#!/bin/sh\nm=$1; shift; for f; do echo "%s $m $f" >>"$LOG"; done\n' $c >"$tmp/pbin/$c"; chmod +x "$tmp/pbin/$c"; done
nodes='dri/card0 dri/card1 dri/renderD128 video10 video31 dma_heap/linux,cma dma_heap/system snd/controlC0 snd/pcmC0D0p
  snd/timer input/event0 input/event3 bus/usb/001/001 bus/usb/001/004 bus/usb/002/001 bus/usb/002/002 bus/usb/002/007'
# Nodes OneAuto doesn't open: mdev.conf leaves them root's. S-M3: the firmware mailbox among them. S-M2: a USB stick.
others='input/mice null tty ttyAMA0 mmcblk0p1 video-not-a-node vcio bus/usb/002/003'
for n in $nodes $others; do touch "$r/dev/$n"; done
# usb DIR BUS DEV CLASS VID:PID [INTERFACE...]: a USB device in sysfs, configured, with its interfaces (class:sub:proto,
# hex), each a directory DIR:1.N of its own, which has no devnum.
usb() {
  local d=$r/sys/bus/usb/devices/$1 n=0 i
  mkdir -p "$d"; echo "$2" >"$d/busnum"; echo "$3" >"$d/devnum"; echo "$4" >"$d/bDeviceClass"
  echo "${5%:*}" >"$d/idVendor"; echo "${5#*:}" >"$d/idProduct"; echo 1 >"$d/bConfigurationValue"
  shift 5
  for i; do
    mkdir -p "$d/$(basename "$d"):1.$n"; IFS=: read -r c sc p <<<"$i"
    echo "$c" >"$d/$(basename "$d"):1.$n/bInterfaceClass"; echo "$sc" >"$d/$(basename "$d"):1.$n/bInterfaceSubClass"; echo "$p" >"$d/$(basename "$d"):1.$n/bInterfaceProtocol"
    n=$((n + 1))
  done
  printf '%2d\n' "$n" >"$d/bNumInterfaces"
}
# A phone (MTP), an Android accessory, a USB stick, and an RNDIS one: the stick stays root's (S-M2).
usb usb1 1 1 09 1d6b:0002 09:00:00; usb 1-1 1 4 00 22d9:2769 06:01:01 ff:42:01; usb usb2 2 1 09 1d6b:0003 09:00:00
usb 2-1 2 2 ef 18d1:2d01 ff:ff:00 ff:42:01; usb 2-2 2 3 00 0781:5583 08:06:50; usb 2-3 2 7 ef 04e8:6863 02:02:ff 0a:00:00
# The stand-in nodes are plain files (no mknod without root), so the copy run here takes any file for a node. It reads
# oneauto-usbperm's policy from the root it is given.
mkdir -p "$r/usr/sbin" && cp "$ov/usr/sbin/oneauto-usbperm" "$r/usr/sbin/"
sed 's/\[ -c "\$f" \]/[ -e "$f" ]/' "$perms" >"$tmp/perms.sh"
! cmp -s "$perms" "$tmp/perms.sh" || fail "oneauto-dev-perms no longer tests [ -c \"\$f\" ]"
LOG=$tmp/perms.log PATH=$tmp/pbin:$PATH sh "$tmp/perms.sh" "$r" || fail "oneauto-dev-perms failed"
# Each touched node: chgrp oneauto, then chmod 660 (never wider on the way), and exactly what mdev.conf gives it.
touched=$(sed -n "s#^chgrp oneauto $r/dev/##p" "$tmp/perms.log")
[ "$(sed -n "s#^chmod 660 $r/dev/##p" "$tmp/perms.log")" = "$touched" ] || fail "chgrp and chmod differ: $(cat "$tmp/perms.log")"
[ "$(head -n 1 "$tmp/perms.log")" = "chgrp oneauto $r/dev/dri/card0" ] || fail "chmod before chgrp: $(head -n 2 "$tmp/perms.log")"
want=$(tr ' ' '\n' <<<"$nodes" | grep -v -e '^$' -e 'bus/usb/00[12]/001' | sort)
[ "$(sort <<<"$touched")" = "$want" ] || fail "touched: $(tr "\n" " " <<<"$touched"), want: $(tr "\n" " " <<<"$want")"
for n in $touched; do
  case $n in
    # S-M2: the accessory is mdev's own grant; the phones are the helper's, by the same policy.
    bus/usb/002/002) is "root:oneauto 660" "$n" usb 239/2/1 18d1/2d01/100 ;;
    bus/usb/*) [ "$(command "$n" usb 0/0/0 22d9/2769/100)" = @/usr/sbin/oneauto-usbperm ] || fail "mdev runs no helper for $n" ;;
    *) is "root:oneauto 660" "$n" ;;
  esac
done
# The hubs it skips are root's in mdev.conf too.
is "root:root 660" bus/usb/001/001 usb 9/0/1
grep -qx '::sysinit:/usr/sbin/oneauto-dev-perms' "$inittab" || fail "inittab does not run oneauto-dev-perms before OneAuto"
echo "ok $t"

t=coldplug_beside_oneauto # m4c I1, R96: OneAuto waits for proc, mount -a, /run/oneauto, the permissions and the debug flag check, never for mdev's scan
init_lines=$(lines "$inittab")
# The sysinit lines (init runs them in turn and waits for each) are exactly these, in this order.
[ "$(grep -E '^[^:]*::sysinit:' <<<"$init_lines")" = "$(printf '%s\n' '::sysinit:/bin/mount -t proc proc /proc' \
  '::sysinit:/bin/mount -a' '::sysinit:/usr/sbin/oneauto-dirs' \
  '::sysinit:/usr/sbin/oneauto-dev-perms' '::sysinit:/usr/sbin/oneauto-logcopy check')" ] || fail "sysinit: $(grep sysinit <<<"$init_lines")"
# The data partition is in fstab, which mount -a mounts in the foreground: OneAuto never starts on defaults while it
# mounts.
grep -qE '^/dev/mmcblk0p5[[:space:]]+/var/lib/oneauto[[:space:]]' "$fstab" || fail "fstab does not mount the data partition"
! grep -qE '&[^&]' <<<"$(grep sysinit <<<"$init_lines")" || fail "a sysinit line backgrounds something"
# mdev -d's scan, then the USB re-announce once it returns, in one once line (BusyBox init starts once lines before
# respawn ones, and waits for neither).
grep -qxF "::once:/bin/sh -c '/sbin/mdev -d; for u in /sys/bus/usb/devices/*/uevent; do [ -e \"\$u\" ] && echo add >\"\$u\"; done'" \
  <<<"$init_lines" || fail "no once line with mdev -d, then the re-announce"
[ "$(grep -c 'mdev' <<<"$init_lines")" = 1 ] || fail "mdev runs more than once"
echo "ok $t"

t=early_perms_unchanged # R144: the early pass gives OneAuto no disk, card or partition node
r=$tmp/perms-block; rm -rf "$r"; mkdir -p "$r/dev" "$r/sys/bus/usb/devices"
for n in sda sda1 sdb sdaa1 mmcblk0 mmcblk0p1 mmcblk0p3 mmcblk0p4 mmcblk1p4; do touch "$r/dev/$n"; done
: >"$tmp/perms-block.log"
LOG=$tmp/perms-block.log PATH=$tmp/pbin:$PATH sh "$tmp/perms.sh" "$r" || fail "oneauto-dev-perms failed"
[ ! -s "$tmp/perms-block.log" ] || fail "oneauto-dev-perms touched a block node: $(cat "$tmp/perms-block.log")"
echo "ok $t"

t=mdev_sd_rule_runs_helper_root_only # R147: USB disks and partitions are root's 600, and each event runs the helper
sd=$(grep -E '^sd' "$mdev")
# L11: in the background (the shell's &, system(3) runs it with sh), so a drive that answers slowly never holds mdev,
# and with it the phone's node, behind the helper's reads; the helper's flock takes the events one at a time.
[ "$sd" = "$(printf 'sd[a-z][a-z]?[0-9]*\troot:root 600 */usr/sbin/oneauto-storage hotplug &')" ] || fail "the sd rule: '$sd'"
for d in sda sdb1 sdz sdaa sdzz15 sdab99; do is "root:root 600" "$d" block; done
# mdev runs the command for add and remove ("*"), with the uevent's ACTION, MDEV, DEVTYPE and PARTNAME.
[ "$(grep -c '^[^#].*oneauto-storage' "$mdev")" = 1 ] || fail "oneauto-storage runs from more than one rule"
echo "ok $t"

t=raw_block_nodes_root_only # R144: no rule gives a disk, card or partition node to oneauto
for d in sda sda1 sdb sdzz15 mmcblk0 mmcblk0p1 mmcblk0p2 mmcblk0p3 mmcblk0p4 mmcblk1p4 mmcblk0boot0; do
  o=$(owner "$d" block)
  case $o in *oneauto*) fail "mdev gives $d to oneauto: $o" ;; esac
done
is "root:root 600" mmcblk0p4 block; is "root:root 600" mmcblk1p4 block
echo "ok $t"

t=usbperm_policy # S-M2: which USB devices OneAuto may open raw: a phone's probe candidates, never storage, audio or HID
up=$ov/usr/sbin/oneauto-usbperm
[ -x "$up" ] || fail "$up missing or not executable"
r=$tmp/up; rm -rf "$r"; mkdir -p "$r/sys/bus/usb/devices" "$r/dev/bus/usb/003"
# policy VID:PID INTERFACE...: the helper's verdict on a configured device with those interfaces.
policy() { usb 9-9 3 9 00 "$@" >/dev/null; sh -c '. "$1"; usb_policy "$2"' sh "$up" "$r/sys/bus/usb/devices/9-9"; rm -rf "$r/sys/bus/usb/devices/9-9"; }
verdict() { local got; got=$(policy "${@:2}"); [ "${got%% *}" = "$1" ] || fail "$*: $got"; }
verdict grant 22d9:2769 06:01:01                    # a phone, MTP
verdict grant 18d1:4ee7 ff:ff:00 ff:42:01           # MTP and ADB
verdict grant 04e8:6863 02:02:ff 0a:00:00           # RNDIS, as older phones show it
verdict grant 2717:ff40 e0:01:03 0a:00:00 06:01:01  # RNDIS and PTP
verdict grant 12d1:107e 08:06:50 ff:ff:ff           # a phone with a driver CD
verdict grant 22d9:2769                             # configured with no interface: only the control endpoint
verdict deny 0781:5583 08:06:50                     # a USB stick
verdict deny 05ac:110a 01:01:20 01:02:20 03:00:00   # a DAC with volume keys
verdict deny 046d:c31c 03:01:01 03:00:00            # a keyboard
verdict deny 046d:0825 0e:01:00 0e:02:00 01:01:00   # a webcam
verdict deny 0403:6001 ff:ff:ff                     # FTDI: an OBD adapter's USB serial chip
for v in 1a86:7523 10c4:ea60 067b:2303; do verdict deny $v ff:ff:ff; done
verdict deny 0483:5740 02:02:01 0a:00:00            # CDC ACM: a modem or a serial port
verdict deny 1209:0001 fe:01:02                     # DFU
# Not yet configured, or not all its interfaces there: wait.
usb 9-9 3 9 00 22d9:2769 06:01:01; : >"$r/sys/bus/usb/devices/9-9/bConfigurationValue"
[ "$(sh -c '. "$1"; usb_policy "$2"' sh "$up" "$r/sys/bus/usb/devices/9-9")" = wait ] || fail "an unconfigured device is decided"
echo 1 >"$r/sys/bus/usb/devices/9-9/bConfigurationValue"; echo 2 >"$r/sys/bus/usb/devices/9-9/bNumInterfaces"
[ "$(sh -c '. "$1"; usb_policy "$2"' sh "$up" "$r/sys/bus/usb/devices/9-9")" = wait ] || fail "a device with interfaces to come is decided"
rm -rf "$r/sys/bus/usb/devices/9-9"
# As mdev runs it (@, after the node): it goes to the background at once, waits for the interfaces, then grants a
# phone; never a stick. ACTION, MDEV and DEVPATH outside their shapes are refused.
mkdir -p "$tmp/upbin"; for c in chgrp chmod; do printf '#!/bin/sh\necho "%s $*" >>"$LOG"\n' $c >"$tmp/upbin/$c"; chmod +x "$tmp/upbin/$c"; done
: >"$r/dev/bus/usb/003/009"; : >"$r/dev/bus/usb/003/010"; : >"$tmp/up.log"
mkdir -p "$r/sys/devices/p/3-9"
( sleep 0.5; d=$r/sys/devices/p/3-9; echo 22d9 >"$d/idVendor"; echo 00 >"$d/bDeviceClass"; mkdir -p "$d/3-9:1.0"; echo 06 >"$d/3-9:1.0/bInterfaceClass"
  echo 01 >"$d/3-9:1.0/bInterfaceSubClass"; echo 01 >"$d/3-9:1.0/bInterfaceProtocol"; echo ' 1' >"$d/bNumInterfaces"; echo 1 >"$d/bConfigurationValue" ) &
s0=$SECONDS
ACTION=add MDEV=bus/usb/003/009 DEVPATH=/devices/p/3-9 LOG=$tmp/up.log PATH=$tmp/upbin:$PATH timeout 5 sh "$up" "$r" || fail "the helper failed"
[ $((SECONDS - s0)) -le 1 ] || fail "the helper held mdev for $((SECONDS - s0)) s"
for _ in $(seq 50); do grep -q chmod "$tmp/up.log" && break; sleep 0.1; done
[ "$(cat "$tmp/up.log")" = "$(printf 'chgrp oneauto %s\nchmod 660 %s' "$r/dev/bus/usb/003/009" "$r/dev/bus/usb/003/009")" ] || fail "the phone: $(cat "$tmp/up.log")"
mkdir -p "$r/sys/devices/p/3-10"; usb_dir=$r/sys/devices/p/3-10
echo 0781 >"$usb_dir/idVendor"; echo 00 >"$usb_dir/bDeviceClass"; mkdir -p "$usb_dir/3-10:1.0"; echo 08 >"$usb_dir/3-10:1.0/bInterfaceClass"
echo 06 >"$usb_dir/3-10:1.0/bInterfaceSubClass"; echo 50 >"$usb_dir/3-10:1.0/bInterfaceProtocol"; echo ' 1' >"$usb_dir/bNumInterfaces"; echo 1 >"$usb_dir/bConfigurationValue"
: >"$tmp/up.log"
ACTION=add MDEV=bus/usb/003/010 DEVPATH=/devices/p/3-10 LOG=$tmp/up.log PATH=$tmp/upbin:$PATH timeout 5 sh "$up" "$r"
sleep 1; [ ! -s "$tmp/up.log" ] || fail "the stick: $(cat "$tmp/up.log")"
for e in "ACTION=remove MDEV=bus/usb/003/009 DEVPATH=/devices/p/3-9" "ACTION=add MDEV=../../etc/x DEVPATH=/devices/p/3-9" \
  "ACTION=add MDEV=bus/usb/003/009 DEVPATH=/devices/../../etc" "ACTION=add MDEV=bus/usb/003/009 DEVPATH=/tmp/x"; do
  : >"$tmp/up.log"
  # shellcheck disable=SC2086  # $e is NAME=value words
  env $e LOG="$tmp/up.log" PATH="$tmp/upbin:$PATH" timeout 5 sh "$up" "$r"; sleep 0.3
  [ ! -s "$tmp/up.log" ] || fail "$e: $(cat "$tmp/up.log")"
done
echo "ok $t"

t=vcio_is_roots # S-M3: the firmware mailbox takes any tag (OTP writes too): OneAuto reads hwmon's sysfs instead
! grep -qE '^vcio[[:space:]]' "$mdev" || fail "$mdev gives vcio an owner"
is "root:root 660" vcio
! grep -q vcio "$perms" || fail "oneauto-dev-perms gives vcio to oneauto"
echo "ok $t"

t=watchdog_rule # the health layer feeds the hardware watchdog as oneauto; opened at tier 2, after mdev's scan
is "root:oneauto 660" watchdog; is "root:oneauto 660" watchdog0
is "root:root 660" watchdogx
! grep -q watchdog "$perms" || fail "oneauto-dev-perms runs before the first frame; the watchdog is opened after it"
echo "ok $t"

t=shutdown_stops_the_watchdog # the magic close once OneAuto is stopped, then the deliberate-reboot marker as oneauto
sd=$(sed -n 's/^::shutdown://p' "$inittab")
[ "$(grep -n 'printf V >/dev/watchdog' <<<"$sd" | cut -d: -f1)" = 4 ] || fail "the magic close is not right after the kills and their sleep: $sd"
# S-M4: every oneauto process gone first, as oneauto itself (kill -1 reaches only its own uid), bounded.
[ "$(sed -n 3p <<<"$sd")" = "/bin/sh -c 'timeout -s KILL 2 chpst -u oneauto:oneauto kill -9 -1 </dev/null >/dev/null 2>&1'" ] || fail "no kill of oneauto's processes before the magic close: $sd"
mkdir -p "$tmp/sd/data" "$tmp/sdbin"
# chpst runs the rest as given (no oneauto user here) and says whom it ran it as.
printf '#!/bin/sh
echo "chpst $1 $2" >>"$LOG"; shift 2; exec "$@"
' >"$tmp/sdbin/chpst"; chmod +x "$tmp/sdbin/chpst"
cmd=$(grep 'printf V' <<<"$sd" | sed "s|^/bin/sh -c '||; s|'\$||; s|-c /dev/watchdog|-e $tmp/sd/watchdog|; s|/dev/watchdog|$tmp/sd/watchdog|; s|/var/lib/oneauto/|$tmp/sd/data/|")
: >"$tmp/sd/watchdog"; : >"$tmp/sd.log"
LOG=$tmp/sd.log PATH=$tmp/sdbin:$PATH sh -c "$cmd" || fail "the shutdown line failed: $cmd"
[ "$(cat "$tmp/sd/watchdog")" = V ] || fail "no magic close: $(cat "$tmp/sd/watchdog")"
[ -e "$tmp/sd/data/clean-shutdown" ] || fail "no marker"
has "$tmp/sd.log" "chpst -u oneauto:oneauto"
# No watchdog (QEMU) and no data partition: nothing fails, and nothing is said on the console.
rm -f "$tmp/sd/watchdog"; rm -rf "$tmp/sd/data"
LOG=$tmp/sd.log PATH=$tmp/sdbin:$PATH sh -c "$cmd" >"$tmp/sd.out" 2>&1 || true; [ ! -s "$tmp/sd.out" ] || fail "said: $(cat "$tmp/sd.out")"
[ ! -e "$tmp/sd/watchdog" ] || fail "made a watchdog file"
# Review R-I1: init waits for each shutdown line, so nothing oneauto planted may hold this one: a FIFO at the marker,
# or a oneauto-uid child stopped (SIGSTOP ignores TERM). Each returns within the line's own 2 s bound.
mkdir -p "$tmp/sd/data" "$tmp/sdstop"; mkfifo "$tmp/sd/data/clean-shutdown"
printf '#!/bin/sh\nkill -STOP $$\nshift 2; exec "$@"\n' >"$tmp/sdstop/chpst"; chmod +x "$tmp/sdstop/chpst"
for bin in "$tmp/sdbin" "$tmp/sdstop"; do
  s0=$(date +%s); LOG=$tmp/sd.log PATH=$bin:$PATH timeout -s KILL 10 sh -c "$cmd" >/dev/null 2>&1 || true
  [ $(($(date +%s) - s0)) -le 4 ] || fail "the shutdown line waited $(($(date +%s) - s0)) s with ${bin##*/}"
done
echo "ok $t"

t=power_clock_nodes # review P-I1, R108: no GPIO chip (a line request takes a pin from its peripheral) and no I2C bus;
# drive: the header's bus 1 alone goes to the sensor process's group (never oneauto's), for the IMU
for n in gpiochip0 gpiochip1 i2c-6 i2c-20 i2c-21 gpiomem rtc0; do is "root:root 660" "$n"; done
is "root:sensors 660" i2c-1
[ "$(grep -E '^[^#]*(gpiochip|i2c)' "$mdev")" = "$(printf 'i2c-1\troot:sensors 660')" ] || fail "mdev.conf gives a GPIO chip or another I2C bus away"
echo "ok $t"

t=power_helper_after_ui_up_and_shutdown_unmounts # oneauto-power never delays OneAuto, and init's shutdown unmounts the data partition
init_lines=$(lines "$inittab")
# R142: the one late loader starts it, after ui-up and the late modules; init has no line for it.
# devices: its one shutdown line, release (the keep-power output after a power-off), starts nothing.
release="::shutdown:/bin/sh -c 'timeout -s KILL 10 /usr/sbin/oneauto-power release </dev/null'"
! grep -vxF "$release" <<<"$init_lines" | grep -q oneauto-power || fail "init starts oneauto-power itself"
grep -qx '"$sbin/oneauto-power" &' $ov/usr/sbin/oneauto-modules || fail "oneauto-modules does not start oneauto-power"
[ -x $ov/usr/sbin/oneauto-power ] || fail "oneauto-power missing or not executable"
# Its poweroff (BusyBox: SIGUSR2 to init) runs the shutdown lines, whatever other branches add: OneAuto stopped before
# The data partition is unmounted, umount -a -r last, and oneauto-power in none of them (test-power.sh checks it holds nothing on the data partition).
sd=$(grep '::shutdown:' <<<"$init_lines")
[ "$(tail -n 1 <<<"$sd")" = '::shutdown:/bin/umount -a -r' ] || fail "umount -a -r is not the last shutdown line: $sd"
grep -qE '^::shutdown:/usr/bin/killall .*oneauto( |$)' <<<"$(sed '$d' <<<"$sd")" || fail "OneAuto isn't stopped before umount: $sd"
! grep -vxF "$release" <<<"$sd" | grep -q oneauto-power || fail "a shutdown line waits on oneauto-power"
echo "ok $t"

# The launcher, with stubs: setpriv and chpst log their arguments and run the rest; OneAuto dumps its environment,
# runs $RUNFOR seconds and fails; mkdir fails, as it does without the data partition; sleep only logs.
mkdir "$tmp/bin"
cat >"$tmp/bin/setpriv" <<'EOF'
#!/bin/sh
echo "setpriv $*" >>"$LOG"; [ "$1" = --nnp ] && shift; exec "$@"
EOF
cat >"$tmp/bin/chpst" <<'EOF'
#!/bin/sh
echo "chpst $*" >>"$LOG"
while [ $# -gt 1 ]; do case $1 in -u | -d | -m) shift 2 ;; *) break ;; esac; done
case $1 in /usr/bin/oneauto | */oneauto-dev/oneauto) ;; *) exit 1 ;; esac
[ "${2:-}" != --version ] || { echo "oneauto 9.9.9 (test)"; exit 0; }
env >"$ENVOUT"; /bin/sleep "$RUNFOR"; exit 3
EOF
printf '#!/bin/sh\necho "sleep $*" >>"$LOG"\n' >"$tmp/bin/sleep"
chmod +x "$tmp/bin/"*
launch() { # RUNFOR
  : >"$tmp/log"; rm -f "$tmp/env"
  LOG=$tmp/log ENVOUT=$tmp/env RUNFOR=$1 PATH="$tmp/bin:$PATH" sh "$launcher" >"$tmp/out" 2>&1 ||
    fail "oneauto-run exited non-zero: $(cat "$tmp/out")"
  [ -f "$tmp/env" ] || fail "OneAuto was not started: $(cat "$tmp/log" "$tmp/out")"
}

t=oneauto_run_drops_privileges # R73: the unit's User=, NoNewPrivileges= and Environment=; R82a: a data limit
launch 0
# R82a: -d (RLIMIT_DATA), not -m: -m also sets RLIMIT_AS and RLIMIT_STACK, and glibc sizes default thread stacks from
# RLIMIT_STACK. RLIMIT_DATA counts every thread stack (8 MiB, virtual), hence 2 GiB, not MemoryMax's 512M; chpst parses
# it with xatoi_positive (libbb/xatonum.c), so at most INT_MAX: 2 GiB less one byte.
mem=2147483647
[ "$mem" -le $(((1 << 31) - 1)) ] || fail "chpst -d $mem is over INT_MAX: chpst would exit"
has "$tmp/log" "setpriv --nnp chpst -u oneauto:oneauto -d $mem /usr/bin/oneauto"
# Every Environment= of the phase-1 unit, but its registry: Pi OS's plugins change with apt, so that one stays on the
# data partition, and the image's is in the squashfs (S-M5).
while read -r e; do has "$tmp/env" "$e"; done < <(sed -n 's/^Environment=//p' $unit | grep -v '^GST_REGISTRY=')
[ "$(sed -n 's/^Environment=//p' $unit | wc -l)" -ge 3 ] || fail "the unit's Environment= lines were not read"
# R97: no fixed audio device, so the audio_out setting picks the card, a USB DAC first.
! grep -q '^ONEAUTO_AUDIO_OUT=' "$tmp/env" || fail "the launcher sets ONEAUTO_AUDIO_OUT; the audio_out setting picks the card (R97)"
grep -q '^#!/bin/sh' "$launcher" || fail "the launcher is not a /bin/sh script"
echo "ok $t"

t=oneauto_run_debug_log # with oneauto-debug on p1 (oneauto-logcopy check wrote /run/oneauto-debug): debug levels
! grep -qE '^GST_DEBUG' "$tmp/env" || fail "GStreamer debug without the flag: $(grep GST_DEBUG "$tmp/env")"
has "$tmp/env" RUST_LOG=info
# The launcher's /run, moved to a stand-in; chown is a stub (no oneauto user here).
mkdir -p "$tmp/run"
sed "s|/run/|$tmp/run/|g" "$launcher" >"$tmp/launcher-debug"
printf '#!/bin/sh\necho "chown $*" >>"$LOG"\n' >"$tmp/bin/chown"; chmod +x "$tmp/bin/chown"
echo 1 >"$tmp/run/oneauto-debug"
dbg() { : >"$tmp/log"; LOG=$tmp/log ENVOUT=$tmp/env RUNFOR=0 PATH="$tmp/bin:$PATH" sh "$tmp/launcher-debug" >"$tmp/out" 2>&1 || fail "$(cat "$tmp/out")"; }
dbg
has "$tmp/env" RUST_LOG=info,oneauto=debug,aa_session=debug,aa_channels=debug,aa_wireless=debug 'GST_DEBUG=2,v4l2*:3' GST_DEBUG_NO_COLOR=1 "GST_DEBUG_FILE=$tmp/run/oneauto-gst.log"
# Hardware: a bare debug level (or nusb's) logged every USB transfer, and audio and video stuttered.
! grep -E '^RUST_LOG=' "$tmp/env" | tr ',' '\n' | grep -qE '^(RUST_LOG=)?(debug|trace)$|^nusb=(debug|trace)$|=trace$' ||
  fail "debug mode logs USB transfers: $(grep RUST_LOG "$tmp/env")"
has "$tmp/log" "chown oneauto:oneauto $tmp/run/oneauto-gst.log"
[ "$(stat -c %a "$tmp/run/oneauto-gst.log")" = 600 ] || fail "GStreamer's log is not 0600"
# A restart keeps the last run's GStreamer log, and starts a new one.
echo last-run >"$tmp/run/oneauto-gst.log"
dbg
[ "$(cat "$tmp/run/oneauto-gst.prev.log")" = last-run ] || fail "the last run's GStreamer log is not kept"
[ ! -s "$tmp/run/oneauto-gst.log" ] || fail "the new GStreamer log is not empty"
has "$tmp/log" "setpriv --nnp chpst -u oneauto:oneauto -d $mem /usr/bin/oneauto"
echo "ok $t"

t=oneauto_run_counts_exits # health::store's process restarts: each exit, with its status, in root's /run
rm -f "$tmp/run/oneauto-exits"
dbg; dbg
[ "$(cat "$tmp/run/oneauto-exits")" = "2 3" ] || fail "exits: $(cat "$tmp/run/oneauto-exits")"
echo garbage >"$tmp/run/oneauto-exits"
dbg
[ "$(cat "$tmp/run/oneauto-exits")" = "1 3" ] || fail "a bad file is not a fresh count: $(cat "$tmp/run/oneauto-exits")"
echo "ok $t"

t=car_ignores_a_watchdog_switch # review R-M2: init passes cmdline.txt's name=value words on; the car never stops it
: >"$tmp/log"; rm -f "$tmp/env"
ONEAUTO_WATCHDOG=off LOG=$tmp/log ENVOUT=$tmp/env RUNFOR=0 PATH="$tmp/bin:$PATH" sh "$launcher" >"$tmp/out" 2>&1 || fail "$(cat "$tmp/out")"
[ -f "$tmp/env" ] || fail "OneAuto was not started"
! grep -q '^ONEAUTO_WATCHDOG=' "$tmp/env" || fail "the car's OneAuto got $(grep '^ONEAUTO_WATCHDOG=' "$tmp/env")"
# S-M6: nor can it turn off the system-call filter
ONEAUTO_SANDBOX=off LOG=$tmp/log ENVOUT=$tmp/env RUNFOR=0 PATH="$tmp/bin:$PATH" sh "$launcher" >"$tmp/out" 2>&1 || fail "$(cat "$tmp/out")"
! grep -q '^ONEAUTO_SANDBOX=' "$tmp/env" || fail "the car's OneAuto got $(grep '^ONEAUTO_SANDBOX=' "$tmp/env")"
echo "ok $t"

t=oneauto_run_leaves_cert_to_oneauto # OneAuto picks the data partition's pair or /etc's per session (main.rs cert_paths), so an
# import is used from the next connection; an environment set at launch would pin it.
! grep -qE '^ONEAUTO_(CERT|KEY)=' "$tmp/env" || fail "the launcher sets the certificate: $(grep ONEAUTO_ "$tmp/env")"
echo "ok $t"

t=oneauto_run_rate_limits_respawn # a crash at start: one try a second at most, as RestartSec=1
launch 0
has "$tmp/log" 'sleep 1'
launch 1.2
! grep -q '^sleep' "$tmp/log" || fail "slept after a 1.2 s run"
echo "ok $t"

t=dev_push_path # R103: dev's launcher runs a binary dev-push.sh put in /run/oneauto-dev, as oneauto, else its own
dl=$tmp/dev/usr/bin/oneauto-run
[ -x "$dl" ] || fail "dev's oneauto-run is not executable"
# The car's launcher with its one unpriv line swapped for oneauto-run.dev, and nothing else changed.
n=$(grep -nxF 'unpriv /usr/bin/oneauto' "$launcher" | cut -d: -f1)
[ "$(grep -cxF 'unpriv /usr/bin/oneauto' "$launcher")" = 1 ] || fail "the launcher has not one unpriv /usr/bin/oneauto line"
{ head -n $((n - 1)) "$launcher"; cat $board/oneauto-run.dev; tail -n +$((n + 1)) "$launcher"; } | cmp -s - "$dl" ||
  fail "dev's oneauto-run is not the car's with oneauto-run.dev"
# S-M6: /run and /tmp are nosuid,nodev,noexec in both images; the pushed binary runs from /run/oneauto-dev, dev's own
# exec tmpfs (inittab.dev), root's 0755, which a reboot drops.
for m in /run /tmp; do
  ro=$(lines "$fstab" | awk -v m=$m '$2 == m { print $3, $4 }')
  [[ $ro == "tmpfs "* && ",${ro#tmpfs }," == *,nosuid,* && ",${ro#tmpfs }," == *,nodev,* && ",${ro#tmpfs }," == *,noexec,* ]] ||
    fail "$m is not a tmpfs with nosuid,nodev,noexec: $ro"
done
grep -qxF "::sysinit:/bin/sh -c 'mkdir -m 0755 /run/oneauto-dev && mount -t tmpfs -o mode=0755,nosuid,nodev tmpfs /run/oneauto-dev'" $board/inittab.dev ||
  fail "dev mounts no exec tmpfs at /run/oneauto-dev"
! grep -q /run/oneauto-dev "$inittab" || fail "the car's inittab makes /run/oneauto-dev"
[ -f "$tmp/dev/etc/oneauto-dev" ] || fail "dev has no /etc/oneauto-dev for dev-push.sh"
# Run, with /run and /dev/kmsg moved under $tmp.
mkdir -p "$tmp/drun/oneauto-dev"; pushed=$tmp/drun/oneauto-dev/oneauto
sed "s|/run/|$tmp/drun/|g; s|/dev/kmsg|$tmp/kmsg|g" "$dl" >"$tmp/dev-launcher"
dlaunch() {
  : >"$tmp/log"; : >"$tmp/kmsg"; rm -f "$tmp/env"
  LOG=$tmp/log ENVOUT=$tmp/env RUNFOR=0 PATH="$tmp/bin:$PATH" sh "$tmp/dev-launcher" >"$tmp/out" 2>&1 || fail "$(cat "$tmp/out")"
  [ -f "$tmp/env" ] || fail "OneAuto was not started: $(cat "$tmp/log")"
}
dlaunch
has "$tmp/log" "setpriv --nnp chpst -u oneauto:oneauto -d $mem /usr/bin/oneauto"
has "$tmp/kmsg" 'oneauto-run: running /usr/bin/oneauto, built in'
! grep -q -- --version "$tmp/log" || fail "ran a --version at boot, with nothing pushed"
echo pushed >"$pushed"; chmod 0644 "$pushed"
dlaunch
has "$tmp/log" "setpriv --nnp chpst -u oneauto:oneauto -d $mem /usr/bin/oneauto"
chmod 0755 "$pushed"
dlaunch
has "$tmp/log" "setpriv --nnp chpst -u oneauto:oneauto -d $mem $pushed --version" "setpriv --nnp chpst -u oneauto:oneauto -d $mem $pushed"
has "$tmp/kmsg" "oneauto-run: running $pushed, pushed: oneauto 9.9.9 (test)"
! grep -q 'chpst.* /usr/bin/oneauto$' "$tmp/log" || fail "ran the built-in binary too"
has "$tmp/env" RUST_LOG=info GST_REGISTRY=/usr/lib/gstreamer-1.0/registry.bin
# The watchdog for a debugger: fed unless root left the switch in /run/oneauto-dev.
! grep -q '^ONEAUTO_WATCHDOG=' "$tmp/env" || fail "the dev image's watchdog is off by default"
: >"$tmp/drun/oneauto-dev/no-watchdog"
dlaunch
has "$tmp/env" ONEAUTO_WATCHDOG=off
: >"$tmp/drun/oneauto-dev/no-sandbox"
dlaunch
has "$tmp/env" ONEAUTO_SANDBOX=off
echo "ok $t"

t=registry_in_squashfs_font_cache_on_tmpfs # S-M5: the registry is the image's (post-build.sh), never the data partition's,
# and no boot builds it. R111: what fontconfig opens before the first frame is on the tmpfs, which no earlier boot can
# have left anything on.
launch 0
has "$tmp/env" GST_REGISTRY=/usr/lib/gstreamer-1.0/registry.bin XDG_CACHE_HOME=/run/oneauto/cache
grep -qF 'qemu-aarch64 -L "$t" "$t/usr/bin/oneauto" --media-check --init-only' $board/post-build.sh || fail "post-build.sh builds no registry"
grep -qE '^ +qemu-system-arm qemu-user ' tools/docker/Dockerfile.buildroot || fail "the build image has no qemu-aarch64 for the registry"
[ "$(lines "$fstab" | awk '$2 == "/run" { print $3 }')" = tmpfs ] || fail "/run is not a tmpfs"
# L6 (security review 0.12.0): /run and /tmp have a size cap.
for m in /run /tmp; do lines "$fstab" | awk -v m=$m '$2 == m && $4 ~ /(^|,)size=32m(,|$)/ { f = 1 } END { exit !f }' || fail "$m has no 32 MiB cap"; done
# Nothing is made for it: fontconfig writes nothing there with the squashfs cache valid, and makes it if it must.
! grep -q mkdir "$tmp/log" || fail "the launcher makes a directory: $(cat "$tmp/log")"
[ -d "$tmp/car/var/lib/oneauto" ] || fail "no /var/lib/oneauto mount point"
# fontconfig writes to its first writable cachedir. Buildroot's /var/cache is ../tmp, a tmpfs; read-only, any cache
# fontconfig must still build goes to $XDG_CACHE_HOME/fontconfig, on /run.
[ -d "$tmp/car/var/cache" ] || fail "no /var/cache"
[ ! -L "$tmp/car/var/cache" ] || fail "/var/cache is still a link to /tmp"
echo "ok $t"

t=font_cache_built_at_build_time # R85a: no boot scans the fonts; the target's fonts.conf names /var/cache/fontconfig
for p in car dev; do
  [ "$(cat "$tmp/$p/fc-cache.args")" = "FONTCONFIG_FILE=/etc/fonts/fonts.conf --sysroot $tmp/$p -f -v" ] ||
    fail "$p: fc-cache ran as: $(cat "$tmp/$p/fc-cache.args")"
  [ -f "$tmp/$p/var/cache/fontconfig/3830d5c3ddfd5cd38a049b759396e72e-le64.cache-9" ] || fail "$p: the cache is not kept"
  # squashfs keeps whole seconds, and fontconfig compares the nanoseconds too: they were zero when the cache was made.
  # (The font trim deletes files first, which moves dejavu's mtime to now, so only the zero nanoseconds are fixed.)
  [ "$(grep -c '^[0-9-]* [0-9:]*\.000000000 +0000$' "$tmp/$p/fc-cache.mtimes")" = 2 ] ||
    fail "$p: font directory mtimes at fc-cache time: $(cat "$tmp/$p/fc-cache.mtimes")"
done
for d in etc/init.d usr/share/locale; do [ ! -e "$tmp/car/$d" ] || fail "$d left (rcS never runs; OneAuto runs in C)"; done
echo "ok $t"

t=net_resolv_and_ca_bundle # N-1: DNS from the network helper's directory, never /tmp; the image's CA bundle alone
for p in car dev; do
  # M3 (security review 0.10.0): root's own directory, never net's (root's dev DHCP script writes through the link).
  [ "$(readlink "$tmp/$p/etc/resolv.conf")" = /run/oneauto-dns/resolv.conf ] || fail "$p: resolv.conf -> $(readlink "$tmp/$p/etc/resolv.conf")"
  # The target keeps ca-certificates' copies (it makes the bundle from them at each target-finalize); the copy packed
  # into the image (post-fakeroot.sh) has the bundle alone.
  [ -e "$tmp/$p/usr/share/ca-certificates/mozilla/Test_Root.crt" ] || fail "$p: post-build.sh removed the copies the bundle is made from"
  sh $board/post-fakeroot.sh "$tmp/$p" || fail "post-fakeroot.sh failed"
  [ "$(cd "$tmp/$p/etc/ssl/certs" && echo *)" = ca-certificates.crt ] || fail "$p: $(ls -la "$tmp/$p/etc/ssl/certs")"
  [ ! -e "$tmp/$p/usr/share/ca-certificates" ] || fail "$p: the per-certificate copies are in the image"
done
has "$ov/etc/oneauto/wpa-net.conf" ctrl_interface=/run/oneauto-net/wpa update_config=0 disable_btm=1
! grep -qE '^(network=|p2p|wps|ctrl_interface_group)' "$ov/etc/oneauto/wpa-net.conf" || fail "wpa-net.conf holds a network or another interface"
echo "ok $t"

t=image_trims # spec 7.10: the pipelines' plugins, the libraries something still links, two fonts, no stray tools
for p in car dev; do
  [ "$(cd "$tmp/$p/usr/lib/gstreamer-1.0" && echo *)" = \
    'libgstaiff.so libgstapetag.so libgstapp.so libgstasf.so libgstaudioconvert.so libgstaudioparsers.so libgstaudioresample.so libgstavi.so libgstcoreelements.so libgstflv.so libgstid3demux.so libgstisomp4.so libgstlibav.so libgstmatroska.so libgstmpegpsdemux.so libgstmpegtsdemux.so libgstogg.so libgstpbtypes.so libgstplayback.so libgsttypefindfunctions.so libgstv4l2codecs.so libgstvideo4linux2.so libgstvideoconvertscale.so libgstvideoparsersbad.so libgstvorbis.so libgstwavparse.so' ] ||
    fail "$p: plugins left: $(ls "$tmp/$p/usr/lib/gstreamer-1.0")"
  [ "$(LC_COLLATE=C; cd "$tmp/$p/usr/lib" && echo lib*)" = \
    'libfaad_drm.so libfaad_drm.so.2 libgstbase-1.0.so.0 libgstbase-1.0.so.0.2413.0 libgstcodecs-1.0.so.0 libgstreamer-1.0.so.0.2413.0 libstdc++.so.6 libstdc++.so.6.0.33' ] ||
    fail "$p: libraries left: $(ls "$tmp/$p/usr/lib")"
  # 0.19.0: Dream's AAC decoder is faad2's libfaad_drm, opened by that name: a working link to the versioned file stays.
  [ -L "$tmp/$p/usr/lib/libfaad_drm.so" ] || fail "$p: no libfaad_drm.so link for dream"
  [ -e "$tmp/$p/usr/lib/libfaad_drm.so" ] || fail "$p: libfaad_drm.so points nowhere"
  # dbus-daemon and dbus-uuidgen run the system bus (Task 9); dev keeps dbus-send and dbus-monitor for triage.
  # 0.15.0: readsb and AIS-catcher, which oneauto-radio runs, stay (C collation: AIS-catcher sorts first).
  tools='AIS-catcher dbus-daemon dbus-uuidgen dream oneauto oneauto-run readsb'
  [ $p = car ] || tools='AIS-catcher dbus-daemon dbus-monitor dbus-send dbus-uuidgen dream oneauto oneauto-run readsb'
  [ "$(LC_COLLATE=C; cd "$tmp/$p/usr/bin" && echo *)" = "$tools" ] || fail "$p: tools left: $(LC_COLLATE=C; cd "$tmp/$p/usr/bin" && echo *)"
  [ "$(cd "$tmp/$p/usr/share/fonts/dejavu" && echo *)" = 'DejaVuSans-Bold.ttf DejaVuSans.ttf' ] ||
    fail "$p: fonts left: $(ls "$tmp/$p/usr/share/fonts/dejavu")"
done
# libstdc++ stays while a kept file links it.
echo "libstdc++.so.6" >>"$tmp/car/usr/bin/oneauto"
echo "libstdc++.so.6" >"$tmp/car/usr/lib/libstdc++.so.6.0.33"
HOST_DIR=$tmp/host sh $board/post-build.sh "$tmp/car" >"$tmp/post-build.out" 2>&1 || fail "post-build.sh: $(cat "$tmp/post-build.out")"
cmp -s "$tmp/car/usr/share/oneauto/oneauto-uart5.dtbo" $board/oneauto-uart5.dtso || fail "no UART5 overlay in /usr/share/oneauto"
[ -f "$tmp/car/usr/lib/libstdc++.so.6.0.33" ] || fail "libstdc++ removed though oneauto links it"
echo "ok $t"

t=post_build_keeps_audio_plugins # M6 Tasks 9 and 16: local audio's and video's plugins stay; decoders gst-libav replaces go
for p in car dev; do
  for f in playback typefindfunctions audioconvert audioresample ogg vorbis isomp4 wavparse audioparsers id3demux apetag aiff asf libav \
    matroska avi flv mpegtsdemux mpegpsdemux videoconvertscale; do
    [ -f "$tmp/$p/usr/lib/gstreamer-1.0/libgst$f.so" ] || fail "$p: libgst$f.so removed"
  done
  # R115: no Theora, whatever a build leaves in the target.
  for f in flac mpg123 a52dec dtsdec theora; do [ ! -e "$tmp/$p/usr/lib/gstreamer-1.0/libgst$f.so" ] || fail "$p: libgst$f.so kept"; done
done
echo "ok $t"

t=fstab_data_by_device_nofail # R72, R116: the data partition (p5) nodev,nosuid,noexec; OneAuto runs on defaults without it
# By device, not LABEL= (which probed every block device, root B's garbage too): the card is mmcblk0 on the Pi and
# mmcblk1 in QEMU (tools/qemu-smoke.sh), and the line for the device that isn't there fails at once, quietly (nofail).
data=$(lines "$fstab" | awk '$2 == "/var/lib/oneauto"')
[ "$(awk '{ print $1 }' <<<"$data" | tr '\n' ' ')" = "/dev/mmcblk0p5 /dev/mmcblk1p5 /dev/sda5 " ] || fail "data lines: $data"
while read -r spec _ type opts dump pass; do
  [ "$type $dump $pass" = "ext4 0 0" ] || fail "$spec's line: $type $dump $pass"
  for o in rw noatime nodev nosuid noexec errors=remount-ro nofail; do
    [[ ",$opts," == *",$o,"* ]] || fail "$spec lacks $o"
  done
done <<<"$data"
! lines "$fstab" | grep -q 'LABEL=' || fail "fstab still mounts by label"
# BusyBox mount -a goes on after a failure, and the data lines are last anyway. nofail is a BusyBox flag only with
# DESKTOP: without it ext4 would get "nofail" and refuse the mount (busybox.fragment).
[ "$(lines "$fstab" | tail -n 3)" = "$data" ] || fail "the data lines are not the last fstab lines"
for m in /sys /run /tmp; do lines "$fstab" | awk -v m=$m '$2 == m { f = 1 } END { exit !f }' || fail "no $m in fstab"; done
! lines "$fstab" | awk '$2 == "/proc" || $2 == "/" { f = 1 } END { exit !f }' || fail "fstab mounts / or /proc"
echo "ok $t"

t=data_owner_is_oneauto # genimage makes the data partition's root directory, so it gets oneauto's fixed ids
read -r name uid group gid _ < <(lines $board/users.table)
[ "$name $group" = "oneauto oneauto" ] || fail "users.table: $name $group"
[[ $uid =~ ^[0-9]+$ && $gid =~ ^[0-9]+$ ]] || fail "oneauto's uid and gid are not fixed: $uid $gid"
awk '$1 == "image" && $2 == "data.ext4" { p = 1 } p && /^}/ { exit } p' $board/genimage.cfg |
  grep -qE "^[[:space:]]*root-owner = \"$uid:$gid\"$" || fail "the data partition's root-owner is not $uid:$gid"
echo "ok $t"

t=eeprom_update_on_p1 # R83: R59's settings, as phase 1 applies them; tools/qemu-smoke.sh reads the card's back
r59=$(sed -n 's/^ *local want=(\(.*\))$/\1/p' legacy/image/m4-tune.sh)
[ "$r59" = 'BOOT_ORDER=0xf1 NET_INSTALL_ENABLED=0 NET_INSTALL_AT_POWER_ON=0 ENABLE_SELF_UPDATE=0 FREEZE_VERSION=1' ] ||
  fail "legacy/image/m4-tune.sh's R59 values: $r59"
# Phase 1 never set DISABLE_HDMI; the Buildroot image adds it (m4c F1: the monitor's first signal is vc4's).
[ "$(sed -n "s/^want='\(.*\)'$/\1/p" $board/post-image.sh)" = "$r59 DISABLE_HDMI=1" ] ||
  fail "post-image.sh's EEPROM values are not R59's plus DISABLE_HDMI=1"
for f in recovery.bin pieeprom.upd pieeprom.sig; do
  awk '$1 == "image" && $2 == "boot.vfat" { p = 1 } p && /^}/ { exit } p' $board/genimage.cfg |
    grep -qF "file $f { image = \"rpi-eeprom/$f\" }" || fail "p1 lacks $f"
done
has buildroot/configs/oneauto_rpi4_defconfig BR2_PACKAGE_RPI_EEPROM=y
has $board/car-packages.txt rpi-eeprom
# Task 6a minor 4: a reproducible pieeprom.upd, so no clock time in its timestamp.
has $board/post-image.sh 'ts=${SOURCE_DATE_EPOCH:-1793318400}'
! grep -nE '\bdate +[-+]' $board/post-image.sh || fail "post-image.sh reads the clock"
echo "ok $t"

t=cert_baked_from_secrets # R89: a throwaway pair; the real one is the maintainer's, in the git-ignored secrets/
grep -qx 'secrets/' .gitignore || fail "secrets/ is not git-ignored"
# Without secrets/ (as here: the repo is at /src, not /src/oneauto) the image has none, and the build says so; these
# tests build as CI does, with ONEAUTO_NO_CERT=1 (above).
grep -q 'WARNING: .* lacks headunit.crt or headunit.key' "$tmp/post-build.out" || fail "no warning without secrets/"
{ [ ! -e "$tmp/car/etc/oneauto/headunit.crt" ] && [ ! -e "$tmp/car/etc/oneauto/headunit.key" ]; } || fail "a certificate without secrets/"
echo "ok $t"

t=no_cert_fails_the_build # a dev image once went out without the pair, and every phone session failed at TLS
for p in car dev; do
  mkdir -p "$tmp/nocert-$p/etc/init.d" "$tmp/nocert-$p/var" "$tmp/nocert-$p/usr/share/fonts" && cp "$inittab" "$tmp/nocert-$p/etc/inittab"
  ! ONEAUTO_NO_CERT='' HOST_DIR=$tmp/host sh $board/post-build.sh "$tmp/nocert-$p" $p >"$tmp/out" 2>&1 || fail "a $p image without the pair built"
  grep -q "no head-unit certificate.*ONEAUTO_NO_CERT=1" "$tmp/out" || fail "$p: the failure does not say why: $(cat "$tmp/out")"
done
grep -qF -- '-e ONEAUTO_NO_CERT' tools/br.sh || fail "br.sh does not pass ONEAUTO_NO_CERT into the build"
mkdir "$tmp/secrets"
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=oneauto-test-only \
  -keyout "$tmp/secrets/headunit.key" -out "$tmp/secrets/headunit.crt" 2>/dev/null
ONEAUTO_SECRETS=$tmp/secrets target "$tmp/baked"
for f in crt key; do
  cmp -s "$tmp/secrets/headunit.$f" "$tmp/baked/etc/oneauto/headunit.$f" || fail "headunit.$f not baked in"
done
grep -q 'head-unit certificate baked in: subject=CN *= *oneauto-test-only notAfter=' "$tmp/post-build.out" ||
  fail "the subject is not logged: $(cat "$tmp/post-build.out")"
! grep -q 'PRIVATE KEY' "$tmp/post-build.out" || fail "the key is in the build log"
# Only one file: none baked, and an earlier build's pair goes; without ONEAUTO_NO_CERT=1 that fails the build too.
mv "$tmp/secrets/headunit.key" "$tmp/key"
ONEAUTO_SECRETS=$tmp/secrets target "$tmp/baked"
for f in crt key; do [ ! -e "$tmp/baked/etc/oneauto/headunit.$f" ] || fail "headunit.$f left with headunit.key missing"; done
grep -q WARNING "$tmp/post-build.out" || fail "no warning with headunit.key missing"
! ONEAUTO_NO_CERT='' ONEAUTO_SECRETS=$tmp/secrets HOST_DIR=$tmp/host sh $board/post-build.sh "$tmp/baked" >"$tmp/out" 2>&1 ||
  fail "an image with headunit.key missing built"
# post-fakeroot.sh (run as root here, as fakeroot root in the build): root:oneauto 0640.
mv "$tmp/key" "$tmp/secrets/headunit.key"
ONEAUTO_SECRETS=$tmp/secrets target "$tmp/baked"
sh $board/post-fakeroot.sh "$tmp/baked" || fail "post-fakeroot.sh failed"
for f in crt key; do
  [ "$(stat -c '%u:%g %a' "$tmp/baked/etc/oneauto/headunit.$f")" = "0:1001 640" ] || fail "headunit.$f is not root:1001 0640"
done
sh $board/post-fakeroot.sh "$tmp/car" || fail "post-fakeroot.sh fails without a pair"
# No new setuid: dbus's activation helper (4750 root in dbus's permission table) is gone from both images.
# R141: and BusyBox (4755 in busybox.mk's table) is not setuid either, with its other bits kept.
for p in baked car; do
  mkdir -p "$tmp/$p/usr/libexec" && : >"$tmp/$p/usr/libexec/dbus-daemon-launch-helper" && chmod 4750 "$tmp/$p/usr/libexec/dbus-daemon-launch-helper"
  mkdir -p "$tmp/$p/bin" && : >"$tmp/$p/bin/busybox" && chmod 4755 "$tmp/$p/bin/busybox"
  sh $board/post-fakeroot.sh "$tmp/$p" || fail "post-fakeroot.sh failed"
  [ ! -e "$tmp/$p/usr/libexec/dbus-daemon-launch-helper" ] || fail "$p keeps dbus-daemon-launch-helper"
  [ "$(stat -c %a "$tmp/$p/bin/busybox")" = 755 ] || fail "$p's busybox is $(stat -c %a "$tmp/$p/bin/busybox"), not 755"
done
# Task 6a minor 2: a pair OneAuto couldn't load fails the build: another key, then a cert that doesn't parse.
mkdir -p "$tmp/bad/etc/init.d" "$tmp/bad/var" "$tmp/bad/usr/share/fonts" && cp "$inittab" "$tmp/bad/etc/inittab"
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out "$tmp/secrets/headunit.key" 2>/dev/null
! ONEAUTO_SECRETS=$tmp/secrets HOST_DIR=$tmp/host sh $board/post-build.sh "$tmp/bad" >"$tmp/out" 2>&1 || fail "baked a mismatched key"
grep -q "headunit.key is not headunit.crt's key" "$tmp/out" || fail "mismatch not named: $(cat "$tmp/out")"
echo garbage >"$tmp/secrets/headunit.crt"
! ONEAUTO_SECRETS=$tmp/secrets HOST_DIR=$tmp/host sh $board/post-build.sh "$tmp/bad" >"$tmp/out" 2>&1 || fail "baked a bad cert"
grep -q "headunit.crt is not a certificate" "$tmp/out" || fail "bad cert not named: $(cat "$tmp/out")"
! grep -q 'PRIVATE KEY' "$tmp/out" || fail "the key is in the build log"
has buildroot/configs/oneauto_rpi4_defconfig \
  'BR2_ROOTFS_POST_FAKEROOT_SCRIPT="$(BR2_EXTERNAL_ONEAUTO_PATH)/board/oneauto/post-fakeroot.sh"'
echo "ok $t"

t=ota_release_files # N-2 (docs/design/ota-design.md §7): what the update helper and the release tool read from the root
v=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
[ "$(cat "$tmp/car/etc/oneauto/release")" = "$(printf 'version %s\nbuild unknown\nkind car\nfrom 0.1.0' "$v")" ] ||
  fail "car release: $(cat "$tmp/car/etc/oneauto/release")"
[ "$(sed -n 3p "$tmp/dev/etc/oneauto/release")" = 'kind dev' ] || fail "dev release: $(cat "$tmp/dev/etc/oneauto/release")"
for p in car dev; do
  [ "$(cat "$tmp/$p/etc/oneauto/update-url")" = "https://github.com/varunlakshmaiah/OneAuto/releases/latest/download/oneauto-$p.idx" ] ||
    fail "$p update-url: $(cat "$tmp/$p/etc/oneauto/update-url")"
done
# The keys: the board's file when tools/release-ota.sh has made it; without it an empty list and a warning.
if [ -f $board/update-keys ]; then
  [ -s "$tmp/car/etc/oneauto/update-keys" ] || fail "no keys in the image"
else
  { [ ! -s "$tmp/car/etc/oneauto/update-keys" ] && grep -q 'takes no update' "$tmp/post-build.out"; } || fail "no warning without update-keys"
fi
# The helper starts after the first frame, with the other late helpers; its tryboot hook is the shutdown line just
# before the unmount (it unmounts itself when it restarts), in the car's inittab and so in dev's.
grep -qx '"$sbin/oneauto-update" serve </dev/null >/dev/null 2>&1 &' $ov/usr/sbin/oneauto-modules || fail "oneauto-modules does not start it"
for p in car dev; do
  [ "$(lines "$tmp/$p/etc/inittab" | grep '^::shutdown:' | tail -n 2 | head -n 1)" = '::shutdown:/usr/sbin/oneauto-update shutdown' ] ||
    fail "$p: the tryboot hook is not just before umount -a -r"
done
echo "ok $t"

t=power_bytes_and_ui_up_tokens # merge 3: the one list of what OneAuto may ask root through oneauto-power's FIFO, and
# of ui-up's words, with each side's: OneAuto's byte() and write_ui_up, and the root scripts that act on them. N-2's
# updater adds neither (its own helper and FIFO, oneauto-update).
pw=$ov/usr/sbin/oneauto-power
allb=$(sed -nE 's/^    ([a-zA-Z])\) .*/\1/p' "$pw" | LC_ALL=C sort)
[ -z "$(echo "$allb" | uniq -d)" ] || fail "oneauto-power has two arms for one request byte: $(echo "$allb" | uniq -d | tr -d '\n')"
bytes=$(echo "$allb" | tr -d '\n')
# 0.12: f-install's amplifier (a, m) and support bundle (b), f-vehnet's CAN (c), f-mesh's mesh (n: m was taken),
# f-radio's radio (f) and RDS clock (t), the HDMI display helper (h), g-mapproc's map reader (y) and GPX copy (x), M5's Bluetooth decoder (u), the HDMI display helper (h), the speech helper (v), the navigation helper (q), the dashcam drive's pairing (j) and forgetting (J: every lowercase letter was taken), the vehicle parts' pins (i); USB drive mode's start (z) and end (l), see docs/design/request-bytes.md:
# each its own byte.
[ "$bytes" = Jabcdefghijklmnopqrstuvwxyz ] || fail "oneauto-power acts on '$bytes', not Jabcdefghijklmnopqrstuvwxyz"
asked=$(sed -n '/^fn byte(r: Request)/,/^}/p' crates/oneauto/src/power/mod.rs | sed -nE "s/.*=> b'([a-zA-Z])',.*/\1/p" | LC_ALL=C sort | tr -d '\n')
[ "$asked" = "$bytes" ] || fail "OneAuto asks '$asked', oneauto-power takes '$bytes'"
# ui-up: wireless=on|off, country=XX, hotspot=new (with a fresh passphrase), internet=on (N-1).
written=$(sed -n '/^pub fn write_ui_up/,/^}/p' crates/oneauto/src/boot.rs | grep -oE '(wireless|country|hotspot|internet)=' | sort -u | tr -d '\n')
[ "$written" = "country=hotspot=internet=wireless=" ] || fail "write_ui_up writes '$written'"
read_by() { grep -hoE "(wireless|country|hotspot|internet)=[*a-z]*\)" "$@" | sed 's/=.*/=/' | sort -u | tr -d '\n'; }
[ "$(read_by $ov/usr/sbin/oneauto-modules)" = "internet=wireless=" ] || fail "oneauto-modules reads $(read_by $ov/usr/sbin/oneauto-modules)"
[ "$(read_by $ov/usr/sbin/oneauto-wireless)" = "country=hotspot=wireless=" ] || fail "oneauto-wireless reads $(read_by $ov/usr/sbin/oneauto-wireless)"
[ "$(read_by $ov/usr/sbin/oneauto-modules $ov/usr/sbin/oneauto-wireless)" = "$written" ] || fail "a ui-up word nobody reads, or read and never written"
echo "ok $t: oneauto-power takes J a b c d e f g h i j k l m n o p q r s t u v w x y z, as OneAuto asks; ui-up says country hotspot internet wireless, each read by root"
