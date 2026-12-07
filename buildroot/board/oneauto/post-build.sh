#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Buildroot post-build script ($1 = target dir; $2 = "dev" in the dev image, BR2_ROOTFS_POST_SCRIPT_ARGS) (R73).
set -eu
board=$(dirname "$0")
t=$1
# swap SRC OLD NEW DEST: SRC with its one line OLD as NEW, into DEST (0755); the build fails unless OLD is there once.
swap() {
  if ! awk -v old="$2" -v new="$3" '$0 == old { print new; n++; next } { print } END { exit n != 1 }' "$1" >"$4.tmp"; then
    rm -f "$4.tmp"; echo "post-build.sh: $1 lacks its one line '$2'" >&2; exit 1
  fi
  chmod 0755 "$4.tmp" && mv -f "$4.tmp" "$4"
}
# The data partition's mount point (fstab).
mkdir -p "$t/var/lib/oneauto"
# devices: the GNSS module's UART5 overlay, which oneauto-power applies at run time (configfs) once GNSS is added.
mkdir -p "$t/usr/share/oneauto"
"$HOST_DIR/bin/dtc" -@ -q -I dts -O dtb -o "$t/usr/share/oneauto/oneauto-uart5.dtbo" "$board/oneauto-uart5.dtso"
# 0.12 (f-vehnet): the CAN HAT's overlay, which oneauto-canup applies at run time (configfs) at the first CAN request.
"$HOST_DIR/bin/dtc" -@ -q -I dts -O dtb -o "$t/usr/share/oneauto/oneauto-can-hat.dtbo" "$board/oneauto-can-hat.dtso"
# R129, R138: BlueZ keeps its keys in /var/lib/bluetooth, and / is read-only: they go to the data partition, in root's state there, which
# oneauto-dirs binds at /run/oneauto-wireless/state at sysinit (oneauto-wireless makes bluetooth/, root 0700). BlueZ's
# install made a directory here.
rm -rf "$t/var/lib/bluetooth" && ln -s /run/oneauto-wireless/state/bluetooth "$t/var/lib/bluetooth"
# Spec 7.10: only what OneAuto runs, where Buildroot has no option for it. GStreamer's plugins are the pipeline's
# (appsrc ! h264parse ! v4l2h264dec ! appsink) and pbtypes, -base's types plugin; then M6's audio ones (Task 9): the
# containers, parsers and tags, parsebin and decodebin, conversion, Vorbis, and gst-libav's decoders; M6's v4l2codecs
# (R153); and local video's containers and videoconvert (Task 16). Then each libgst* and libstdc++ that no
# remaining file names (a NEEDED entry holds the name) goes, until none does: libstdc++ came only with nvcodec.
keep=' app coreelements videoparsersbad video4linux2 pbtypes playback typefindfunctions audioconvert audioresample ogg vorbis isomp4 wavparse audioparsers id3demux apetag aiff asf libav v4l2codecs matroska avi flv mpegtsdemux mpegpsdemux videoconvertscale '
for p in "$t"/usr/lib/gstreamer-1.0/libgst*.so; do
  [ -e "$p" ] || continue
  n=${p##*/libgst}
  case $keep in *" ${n%.so} "*) ;; *) rm -f "$p" ;; esac
done
elfdirs="$t/bin $t/sbin $t/lib $t/usr/bin $t/usr/sbin $t/usr/lib"
gone=1
while [ -n "$gone" ]; do
  gone=
  for l in "$t"/usr/lib/libgst*.so* "$t"/usr/lib/libstdc++.so* "$t"/lib/libstdc++.so*; do
    [ -e "$l" ] || [ -L "$l" ] || continue
    n=${l##*/}; n=${n%%.so*}.so
    # shellcheck disable=SC2086  # the directories, one word each
    grep -rlF -- "$n" $elfdirs 2>/dev/null | grep -qvF "/$n" && continue
    rm -f "$l" && gone=1
  done
done
# 0.19.0: the C++ programs and libraries (espeak-ng, libcamera, dream, AIS-catcher) need libstdc++.so.6, and the speech
# helper dlopens espeak-ng, so nothing in a static NEEDED list may have kept it. If any file names it and it is gone,
# put the toolchain's back (post-build.sh runs with STAGING_DIR in the environment); the build fails if it is still missing.
# shellcheck disable=SC2086  # the directories, one word each
if grep -rlF -- libstdc++.so $elfdirs 2>/dev/null | grep -qvF "/libstdc++.so"; then
  if ! [ -e "$t/usr/lib/libstdc++.so.6" ] && [ -n "${STAGING_DIR:-}" ]; then
    cp -a "$STAGING_DIR"/usr/lib/libstdc++.so.6 "$STAGING_DIR"/usr/lib/libstdc++.so.6.[0-9]* "$t/usr/lib/"
    rm -f "$t"/usr/lib/libstdc++.so.6.*-gdb.py
  fi
  [ -e "$t/usr/lib/libstdc++.so.6" ] || { echo "post-build.sh: files need libstdc++.so.6 and the target has none" >&2; exit 1; }
fi
rm -f "$t"/usr/bin/pcre2test "$t"/usr/bin/pcre2grep "$t"/usr/bin/gi-compile-repository "$t"/usr/bin/gi-decompile-typelib \
  "$t"/usr/bin/gi-inspect-typelib "$t"/usr/bin/gio "$t"/usr/bin/gio-querymodules "$t"/usr/bin/gdbus "$t"/usr/bin/gsettings \
  "$t"/usr/bin/aserver
# M5: hostapd has no control socket (R118), and only the system bus runs: dbus-daemon and dbus-uuidgen stay, and dev
# keeps dbus-send and dbus-monitor for triage.
rm -f "$t"/usr/bin/hostapd_cli "$t"/usr/bin/dbus-launch "$t"/usr/bin/dbus-run-session "$t"/usr/bin/dbus-test-tool \
  "$t"/usr/bin/dbus-cleanup-sockets "$t"/usr/bin/dbus-update-activation-environment
[ "${2:-}" = dev ] || rm -f "$t"/usr/bin/dbus-send "$t"/usr/bin/dbus-monitor
# M6 (R146): exfatprogs for mkfs.exfat alone; the Pi never checks, relabels or dumps an exFAT (its mounts are read-only).
# devices: of librtlsdr's tools only rtl_sdr (f-radio: the radio process reads its raw I/Q; rtl_tcp is a network
# server); rtl_433 links the library itself.
# 0.19.0: faad2 installs its command-line decoder; only its libraries (libfaad_drm, which dream loads) are wanted.
rm -f "$t"/usr/bin/faad
for f in "$t"/usr/bin/rtl_*; do case ${f##*/} in rtl_433 | rtl_sdr) ;; *) rm -f "$f" ;; esac; done
rm -f "$t"/usr/sbin/fsck.exfat "$t"/usr/sbin/tune.exfat "$t"/usr/sbin/exfatlabel "$t"/usr/sbin/dump.exfat "$t"/usr/sbin/exfat2img
# The radio firmware of the Pi 4 B only, its CYW43455's (about 2 MB of other boards' goes). brcmfmac and btbcm ask for
# the board's name (.raspberrypi,4-model-b), then the chip's; those are links to the brcm/ and cypress/ files kept here.
fw=$t/lib/firmware
if [ -d "$fw/brcm" ]; then
  keep='brcm/BCM4345C0.hcd brcm/BCM4345C0.raspberrypi,4-model-b.hcd cypress/cyfmac43455-sdio.bin cypress/cyfmac43455-sdio.clm_blob'
  for e in bin clm_blob txt; do keep="$keep brcm/brcmfmac43455-sdio.$e brcm/brcmfmac43455-sdio.raspberrypi,4-model-b.$e"; done
  (cd "$fw" && find . ! -type d ! -name 'regulatory.db*' | sed 's|^\./||') | while IFS= read -r f; do
    case " $keep " in *" $f "*) ;; *) rm -f "$fw/$f" ;; esac
  done
  find "$fw" -mindepth 1 -type d -empty -delete
  # Each one there, links resolving: an output that installed the package before its _BT option was set has no .hcd,
  # and Buildroot never reinstalls it for that (0.7.0-pre1's dev image; hci0 ran the chip's ROM firmware).
  for f in $keep; do
    [ -e "$fw/$f" ] || { echo "post-build.sh: no /lib/firmware/$f (make brcmfmac_sdio-firmware-rpi-reinstall)" >&2; exit 1; }
  done
fi
# Slint asks for a sans face, regular and bold: DejaVu Sans's other faces go.
if [ -d "$t/usr/share/fonts/dejavu" ]; then
  find "$t/usr/share/fonts/dejavu" -type f ! -name DejaVuSans.ttf ! -name DejaVuSans-Bold.ttf -delete
fi
# R85a: fontconfig's cache is built here, into /var/cache/fontconfig, the target fonts.conf's first cachedir, so no
# boot scans the fonts (about 2 s cold in QEMU). Buildroot's /var/cache links to ../tmp, a tmpfs; on the read-only
# squashfs, a cache fontconfig must still build goes to $XDG_CACHE_HOME instead, a tmpfs (R111). A cache records its font
# directory's mtime to the nanosecond, and squashfs keeps whole seconds, so those go first. The host fc-cache reads
# its own config unless told the target's (a path under --sysroot).
rm -rf "$t/var/cache" && mkdir "$t/var/cache"
find "$t/usr/share/fonts" -type d -exec sh -c 'for d; do touch -d "@$(stat -c %Y "$d")" "$d"; done' sh {} +
FONTCONFIG_FILE=/etc/fonts/fonts.conf "$HOST_DIR/bin/fc-cache" --sysroot "$t" -f -v
# S-M5: GStreamer's registry is built here, into the read-only squashfs, so no boot reads one off the data partition (a
# crafted one would run in its C parser at every boot) or rebuilds one: the plugins are the image's. It is OneAuto's own
# gst::init (--media-check --init-only) under qemu-aarch64 with the target as its prefix, so the registry names the
# plugins at /usr/lib/gstreamer-1.0. On the Pi only the two v4l2 plugins, which list their devices as they load, are
# scanned again, in memory (the file can't be written there). Once OneAuto is in: Buildroot's second pass (R74).
if [ -x "$t/usr/bin/oneauto" ]; then
  reg=$t/usr/lib/gstreamer-1.0/registry.bin
  rm -f "$reg"
  if ! env -i PATH=/usr/bin:/bin HOME=/nonexistent GST_REGISTRY="$reg" GST_REGISTRY_FORK=no \
    qemu-aarch64 -L "$t" "$t/usr/bin/oneauto" --media-check --init-only >"$t.gst-registry.log" 2>&1 || [ ! -s "$reg" ]; then
    cat "$t.gst-registry.log" >&2; echo "post-build.sh: the GStreamer registry was not built" >&2; exit 1
  fi
  chmod 0644 "$reg"
  echo "post-build.sh: GStreamer registry $(wc -c <"$reg") B: $(cat "$t.gst-registry.log")"
fi
# R89: the maintainer's head-unit certificate, baked in from the repo's git-ignored secrets/ (br.sh mounts the repo at
# /src/oneauto). post-fakeroot.sh makes them root:oneauto 0640. The target directory outlives builds, so an earlier
# build's pair goes first. The subject is logged, never the key. Without both files the build fails: a dev image once
# went to the Pi without them, and every phone session failed at TLS. ONEAUTO_NO_CERT=1 builds one anyway (CI, QEMU).
s=${ONEAUTO_SECRETS:-/src/oneauto/secrets}
rm -f "$t/etc/oneauto/headunit.crt" "$t/etc/oneauto/headunit.key"
if [ -r "$s/headunit.crt" ] && [ -r "$s/headunit.key" ]; then
  # A pair OneAuto can't load fails the build, not the car: the cert parses, and the key's public half is the cert's.
  subj=$(openssl x509 -noout -subject -enddate -in "$s/headunit.crt" | tr '\n' ' ')
  [ -n "$subj" ] || { echo "post-build.sh: $s/headunit.crt is not a certificate" >&2; exit 1; }
  [ "$(openssl x509 -noout -pubkey -in "$s/headunit.crt")" = "$(openssl pkey -pubout -in "$s/headunit.key" 2>/dev/null)" ] ||
    { echo "post-build.sh: $s/headunit.key is not headunit.crt's key" >&2; exit 1; }
  install -D -m 0640 "$s/headunit.crt" "$t/etc/oneauto/headunit.crt"
  install -D -m 0640 "$s/headunit.key" "$t/etc/oneauto/headunit.key"
  echo "post-build.sh: head-unit certificate baked in: $subj" >&2
elif [ "${ONEAUTO_NO_CERT:-}" = 1 ]; then
  echo "post-build.sh: WARNING: $s lacks headunit.crt or headunit.key: no head-unit certificate in this image" \
    "(ONEAUTO_NO_CERT=1; copy a pair onto the boot partition, R84)" >&2
else
  echo "post-build.sh: $s lacks headunit.crt or headunit.key, or the build can't read them: no head-unit certificate," \
    "so no phone could connect. Copy the pair into the checkout's secrets/ (0600, the build's user's), or set" \
    "ONEAUTO_NO_CERT=1 for a build without one (CI, QEMU)." >&2
  exit 1
fi
# N-1 (docs/design/network-design.md): /etc/resolv.conf links to the network helper's file, not to Buildroot's
# ../tmp/resolv.conf: /tmp is everyone's, so OneAuto could have named the DNS servers. M3 (security review 0.10.0): in
# root's own /run/oneauto-dns (0755; inittab.dev, oneauto-power), the file net's: the dev image's root DHCP script writes
# through this link, and net can change the file's text but never where it points. (post-fakeroot.sh trims the CA certificates to their bundle: ca-certificates makes the bundle
# again from its copies at every target-finalize, so they stay here.)
ln -sfn /run/oneauto-dns/resolv.conf "$t/etc/resolv.conf"
# N-2 (docs/design/ota-design.md): what the update helper and the release tool read from the read-only root. release: this
# build's version (the workspace's), its name (the commit br.sh records), its kind, and the oldest version an update to
# it may install over (update-from). update-keys: the public keys any of which may sign an update (tools/release-ota.sh
# writes the board's file on its first run; without it, no update can be installed). update-url: the signed index's
# address for this kind (GitHub Releases of the main repository, design D7).
kind=car
[ "${2:-}" != dev ] || kind=dev
# The workspace's Cargo.toml: br.sh mounts the repo at /src/oneauto; the shell tests run in the checkout.
toml=/src/oneauto/Cargo.toml
[ -f "$toml" ] || toml=$board/../../../Cargo.toml
ver=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$toml" | head -n 1)
build=$(sed 's/^\([0-9a-f]\{12\}\)[0-9a-f]*/\1/' "${BASE_DIR:-/nonexistent}/oneauto-commit" 2>/dev/null | head -n 1)
mkdir -p "$t/etc/oneauto"
printf 'version %s\nbuild %s\nkind %s\nfrom %s\n' "${ver:?no version in Cargo.toml}" "${build:-unknown}" "$kind" \
  "$(grep -v '^#' "$board/update-from")" >"$t/etc/oneauto/release"
if [ -f "$board/update-keys" ]; then
  grep -E '^[0-9a-f]{64}$' "$board/update-keys" >"$t/etc/oneauto/update-keys" ||
    { echo "post-build.sh: $board/update-keys has no key line (64 hex digits)" >&2; exit 1; }
else
  : >"$t/etc/oneauto/update-keys"
  echo "post-build.sh: WARNING: no $board/update-keys: this image takes no update (tools/release-ota.sh makes it)" >&2
fi
sed "s/{kind}/$kind/" "$board/update-url" | grep -v '^#' >"$t/etc/oneauto/update-url"
# Never read: init doesn't run rcS, and OneAuto runs in the C locale. Buildroot already drops docs and man pages.
rm -rf "$t/etc/init.d" "$t/usr/share/locale"
if [ "${2:-}" = dev ]; then
  # The dev inittab: the car's, with OneAuto's output on the serial console, and what rcS would start (R71, R78).
  { sed 's/^null::respawn:/::respawn:/' "$board/rootfs-overlay/etc/inittab"; cat "$board/inittab.dev"; } >"$t/etc/inittab"
  # Wi-Fi from wifi.txt on p1, also udhcpc's script for wlan0; and the USB-C port as a network link to a Mac, whose
  # modules (modules.dev) follow the car's in the one module list.
  install -D -m 0755 "$board/oneauto-wifi" "$t/usr/sbin/oneauto-wifi"
  install -D -m 0755 "$board/oneauto-usb" "$t/usr/sbin/oneauto-usb"
  # The QEMU smoke's per-helper sandbox checks (tools/qemu-smoke.sh); its probe binary comes from build-br-app.sh, dev only.
  install -D -m 0755 "$board/oneauto-sandbox-check" "$t/usr/sbin/oneauto-sandbox-check"
  mkdir -p "$t/etc/oneauto" && cat "$board/rootfs-overlay/etc/oneauto/modules" "$board/modules.dev" >"$t/etc/oneauto/modules"
  # The timed AP test window (oneauto-ap-test on p1). oneauto-logcopy's one look at p1 at sysinit takes the test's file
  # too (its debug flag for this boot), and the loader's dev check the test's mark (its oneauto-ap for this boot).
  # Dev copies only: the car's stay as the overlay has them.
  install -D -m 0755 "$board/oneauto-ap-test" "$t/usr/sbin/oneauto-ap-test"
  # shellcheck disable=SC2016  # the scripts' own lines, $ and all
  swap "$board/rootfs-overlay/usr/sbin/oneauto-logcopy" '  if [ -e "$mnt/oneauto-debug" ]; then' \
    '  if [ -e "$mnt/oneauto-ap-test" ] && /usr/sbin/oneauto-ap-test take "$mnt" || [ -e "$mnt/oneauto-debug" ]; then' \
    "$t/usr/sbin/oneauto-logcopy"
  # shellcheck disable=SC2016  # the scripts' own lines, $ and all
  swap "$board/rootfs-overlay/usr/sbin/oneauto-modules" '    [ ! -e "$mnt/oneauto-ap" ] || ap=1' \
    '    [ ! -e "$mnt/oneauto-ap" ] && [ ! -e "$run/oneauto-ap-test" ] || ap=1' "$t/usr/sbin/oneauto-modules"
  # R104: without the regulatory database country= is ignored and 5 GHz stays off (wireless-regdb puts it here).
  for f in regulatory.db regulatory.db.p7s; do
    [ -s "$t/lib/firmware/$f" ] || { echo "post-build.sh: the dev image has no /lib/firmware/$f (BR2_PACKAGE_WIRELESS_REGDB)" >&2; exit 1; }
  done
  # The key logs in as dev, and as root for tools/dev-push.sh (R103); / is the read-only squashfs, so it is baked in.
  for h in home/dev root; do
    if [ -n "${ONEAUTO_DEV_PUBKEY:-}" ]; then
      mkdir -p "$t/$h/.ssh" && chmod 700 "$t/$h/.ssh"
      (umask 077 && printf '%s\n' "$ONEAUTO_DEV_PUBKEY" >"$t/$h/.ssh/authorized_keys")
    else
      # The target directory outlives builds: no key from an earlier one.
      rm -f "$t/$h/.ssh/authorized_keys"
    fi
  done
  [ -n "${ONEAUTO_DEV_PUBKEY:-}" ] ||
    echo "post-build.sh: ONEAUTO_DEV_PUBKEY is empty: no SSH login in this dev image, only the serial console" >&2
  # R103: the launcher runs a binary tools/dev-push.sh put in /run/oneauto-dev, if there is one (oneauto-run.dev in
  # place of the car's one line), and /etc/oneauto-dev tells dev-push.sh this is a dev image.
  awk -v dev="$board/oneauto-run.dev" '$0 == "unpriv /usr/bin/oneauto" { while ((r = (getline l <dev)) > 0) print l; if (r == 0) n++; next }
    { print } END { exit n != 1 }' "$board/rootfs-overlay/usr/bin/oneauto-run" >"$t/usr/bin/oneauto-run" ||
    { echo "post-build.sh: oneauto-run lacks its one 'unpriv /usr/bin/oneauto' line for oneauto-run.dev" >&2; exit 1; }
  chmod 0755 "$t/usr/bin/oneauto-run"
  echo 'OneAuto dev image (R103): tools/dev-push.sh pushes to it' >"$t/etc/oneauto-dev"
  # R103: tools/dev-push.sh --script NAME puts the repo's copy of one of these (dev-scripts) in /run/oneauto-dev/scripts,
  # and the image's copy runs it instead, until a reboot: a hook after its first line. /run is root's (fstab mode=0755)
  # and dev-push.sh makes that directory as root, so only root can put a script there.
  grep -v '^#' "$board/dev-scripts" | while read -r s _; do
    f=$t$s n=${s##*/}
    [ -f "$f" ] || { echo "post-build.sh: dev-scripts names $s, which the dev image lacks" >&2; exit 1; }
    hook="o=/run/oneauto-dev/scripts/$n; [ \"\$0\" = \"\$o\" ] || [ ! -f \"\$o\" ] || exec /bin/sh \"\$o\" \"\$@\""
    [ "$(sed -n 2p "$f")" != "$hook" ] || continue
    { sed -n 1p "$f"; echo "$hook"; sed 1d "$f"; } >"$f.new" && chmod 0755 "$f.new" && mv -f "$f.new" "$f"
  done
fi
