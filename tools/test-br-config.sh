#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Static checks of the Buildroot external tree and tools/br.sh (R69-R72, R79): no Buildroot needed (tools/ci-shell.sh).
# br.sh config and check-kernel check the real .config files against these files; this suite pins what they must say.
# shellcheck disable=SC2016  # the defconfig lines hold Make's $(...) literally
set -euo pipefail
cd "$(dirname "$0")/.."
car=buildroot/configs/oneauto_rpi4_defconfig
board=buildroot/board/oneauto
dev=$board/dev.fragment
frag=$board/linux.fragment
br=tools/br.sh
# R70: Pi OS Lite 2026-10-06's kernel and firmware (release_notes.txt); the firmware's extra/git_hash is this kernel.
kver=cff533aec2fa601846766b32ff57204e0a61bed7
fwver=6f0881cba8bea8ec24956a5718714730e9936ec5
sig=0ea0be4b
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
t=setup
fail() { echo "FAIL $t: $*" >&2; exit 1; }
# has FILE LINE...: each LINE is a whole line of FILE.
has() { local f=$1 l; shift; for l; do grep -qxF -- "$l" "$f" || fail "$f lacks '$l'"; done; }
for f in "$car" "$dev" "$br" buildroot/external.desc buildroot/external.mk buildroot/Config.in "$frag" $board/{config.txt,cmdline.txt,genimage.cfg,post-image.sh,check-config.sh,merge-fragment.awk,pins.mk}; do [ -f "$f" ] || fail "$f missing"; done

t=br_version_pinned_with_sha256
grep -qE '^BR_VERSION=2025\.02\.[0-9]+$' "$br" || fail "no 2025.02.x BR_VERSION in $br"
grep -qE '^BR_SHA256=[0-9a-f]{64}$' "$br" || fail "no BR_SHA256 in $br"
grep -q 'sha256sum -c' "$br" || fail "fetch does not check the hash"
echo "ok $t"

t=car_defconfig_has_no_network_or_shell
# The car denylist br.sh applies to .config (check-config.sh) holds for the defconfig too.
sh $board/check-config.sh "$car" "$car" car >"$tmp/out" 2>&1 || fail "$(cat "$tmp/out")"
# Default y in Buildroot, so they must be off explicitly; raspberrypi's post-build.sh adds a tty1 getty, so the scripts are ours.
has "$car" '# BR2_TARGET_GENERIC_GETTY is not set' '# BR2_PACKAGE_IFUPDOWN_SCRIPTS is not set' '# BR2_TARGET_ENABLE_ROOT_LOGIN is not set' \
  'BR2_ROOTFS_POST_BUILD_SCRIPT="$(BR2_EXTERNAL_ONEAUTO_PATH)/board/oneauto/post-build.sh"' \
  'BR2_ROOTFS_POST_IMAGE_SCRIPT="$(BR2_EXTERNAL_ONEAUTO_PATH)/board/oneauto/post-image.sh"'
echo "ok $t"

t=dev_fragment_adds_ssh_and_serial
has "$dev" BR2_PACKAGE_DROPBEAR=y BR2_TARGET_GENERIC_GETTY=y 'BR2_TARGET_GENERIC_GETTY_PORT="console"' \
  BR2_PACKAGE_IFUPDOWN_SCRIPTS=y 'BR2_SYSTEM_DHCP="eth0"' BR2_PACKAGE_ALSA_UTILS=y BR2_PACKAGE_EVTEST=y \
  BR2_PACKAGE_LIBDRM=y BR2_PACKAGE_LIBDRM_INSTALL_TESTS=y
grep -q 'dev.fragment' "$br" || fail "br.sh config dev does not merge the fragment"
echo "ok $t"

t=no_libsbc_yet # RB5, w1-calls: CVSD needs no codec library, and the system partition has no room for libsbc, so no
# image has it (mSBC's code waits for it: OneAuto offers mSBC only when libsbc.so.1 opens)
! grep -q 'BR2_PACKAGE_SBC=y' "$dev" || fail "dev.fragment adds libsbc: the system partition has no room"
! grep -q 'BR2_PACKAGE_SBC=y' "$car" || fail "the car defconfig has libsbc before B-4 passed"
echo "ok $t"

t=dev_fragment_adds_wifi # dev: wifi.txt's client (the car's wpa_supplicant since N-1), and Bluetooth triage tools
has "$dev" BR2_PACKAGE_BLUEZ5_UTILS_CLIENT=y BR2_PACKAGE_BLUEZ5_UTILS_MONITOR=y \
  'BR2_LINUX_KERNEL_CONFIG_FRAGMENT_FILES="$(BR2_EXTERNAL_ONEAUTO_PATH)/board/oneauto/linux.fragment $(BR2_EXTERNAL_ONEAUTO_PATH)/board/oneauto/linux-dev.fragment"'
# The firmware and the regulatory database are the car's now (R110); dev.fragment doesn't repeat them.
! grep -qE 'BRCMFMAC|WIRELESS_REGDB|PACKAGE_IW=|WPA_SUPPLICANT' "$dev" || fail "$dev repeats a car wireless package"
! grep -q 'linux-dev' "$car" || fail "the car defconfig has the dev kernel fragment"
# The dev kernel: linux.fragment with linux-dev.fragment over it (Buildroot merges them in that order; check-kernel dev
# checks the result with merge-fragment.awk). The radios are the car's modules (R111), so dev adds only packet sockets,
# the signed regulatory.db (R104), and the NCM function of the USB-C gadget (oneauto-usb; the gadget set is the car's, below).
kd=$board/linux-dev.fragment
[ "$(grep -E '^(# )?CONFIG_' "$kd" | tr '\n' ' ')" = "CONFIG_PACKET=y CONFIG_BCMGENET=y CONFIG_CFG80211_REQUIRE_SIGNED_REGDB=y CONFIG_CFG80211_USE_KERNEL_REGDB_KEYS=y CONFIG_CRYPTO_SHA256=y CONFIG_USB_CONFIGFS_NCM=y " ] ||
  fail "$kd sets more than packet sockets, Ethernet, the signed regulatory.db and the NCM function (the gadget set is the car's): $(grep -E '^(# )?CONFIG_' "$kd")"
# R104: regulatory.db (signed) loads with the kernel's keys; oneauto-wifi reads it again with iw once cfg80211 is in.
# N-1: the car's wpa_supplicant has SAE now; dev's wifi.txt client keeps the WPA2 configuration it was verified with
# (its WPA3-only status still says so), and Settings' Network page joins WPA3.
grep -qF 'iw reg reload' $board/oneauto-wifi || fail "oneauto-wifi does not reload regulatory.db"
grep -qF 'iw dev wlan0 set power_save off' $board/oneauto-wifi || fail "oneauto-wifi does not turn power save off"
awk -f $board/merge-fragment.awk "$frag" "$kd" >"$tmp/kdev"
has "$tmp/kdev" CONFIG_CFG80211=m CONFIG_BRCMFMAC=m CONFIG_DRM_VC4=y CONFIG_BT=m CONFIG_PACKET=y CONFIG_BCMGENET=y
dups=$(sed -nE 's/^(# )?(CONFIG_[A-Za-z0-9_]+)(=.*| is not set)$/\2/p' "$tmp/kdev" | sort | uniq -d)
[ -z "$dups" ] || fail "kernel symbols set twice: $dups"
# Buildroot's merge_config.sh takes a symbol's new value from `grep -w SYMBOL fragment`, so a comment naming a symbol
# the same fragment sets corrupts it (that dropped CFG80211 from the first dev kernel).
for f in "$frag" "$kd"; do
  while read -r s; do
    [ "$(grep -cw "$s" "$f")" = 1 ] || fail "$f names $s on more than its own line"
  done < <(sed -nE 's/^(# )?(CONFIG_[A-Za-z0-9_]+)(=.*| is not set)$/\2/p' "$f")
done
grep -qF 'awk -f "$board/merge-fragment.awk" "$frag" "$board/linux-dev.fragment"' "$br" || fail "check-kernel dev does not check linux-dev.fragment"
echo "ok $t"

t=kernel_radio_drivers_are_modules # R111: nothing radio-related is built in, so the Image doesn't grow by the drivers
for s in BT BT_RFCOMM BT_HCIUART CFG80211 BRCMFMAC NF_TABLES; do
  for f in "$frag" "$tmp/kdev"; do
    has "$f" "CONFIG_$s=m"
    ! grep -qx "CONFIG_$s=y" "$f" || fail "$f builds $s in"
  done
done
# Their bool parts and hooks (R111), and the inet table's IPv6, which it depends on.
has "$frag" CONFIG_BT_BREDR=y CONFIG_BT_HCIUART_BCM=y CONFIG_SERIAL_DEV_BUS=y CONFIG_SERIAL_DEV_CTRL_TTYPORT=y \
  CONFIG_BRCMFMAC_SDIO=y CONFIG_PWRSEQ_SIMPLE=y CONFIG_GPIO_RASPBERRYPI_EXP=y CONFIG_NETFILTER=y CONFIG_NF_TABLES_INET=y \
  CONFIG_NF_CONNTRACK=m CONFIG_NFT_CT=m CONFIG_IPV6=m
# external.mk still drops every other module bcm2711_defconfig has, and keeps the fragment's.
grep -qF "\$(SED) 's/^\(CONFIG_[A-Za-z0-9_]*\)=m\$\$/# \1 is not set/'" buildroot/external.mk || fail "the fixup does not drop modules"
grep -qF '$(call KCONFIG_SET_OPT,$(s),m)' buildroot/external.mk || fail "the fixup does not keep the fragment's modules"
grep -qF ' $(LINUX_KCONFIG_FRAGMENT_FILES))' buildroot/external.mk || fail "the fixup does not read the fragments' modules"
# The car's defconfig names linux.fragment alone, so the car keeps only its modules; dev's adds linux-dev.fragment's.
has "$car" 'BR2_LINUX_KERNEL_CONFIG_FRAGMENT_FILES="$(BR2_EXTERNAL_ONEAUTO_PATH)/board/oneauto/linux.fragment"'
! grep -qF 'KCONFIG_DISABLE_OPT,CONFIG_MODULES' buildroot/external.mk || fail "the fixup still turns modules off"
echo "ok $t"

t=kernel_media_drivers_are_modules # G1, R142, R143, R164: USB storage, exFAT and NTFS load after ui-up; HFS+ is left out
for s in SCSI BLK_DEV_SD USB_STORAGE USB_UAS EXFAT_FS NTFS3_FS; do
  for f in "$frag" "$tmp/kdev"; do
    has "$f" "CONFIG_$s=m"
    ! grep -qx "CONFIG_$s=y" "$f" || fail "$f builds $s in"
  done
done
for s in NTFS_FS HFSPLUS_FS SCSI_ISCSI_ATTRS; do has "$tmp/kdev" "# CONFIG_$s is not set"; done
echo "ok $t"
t=kernel_partition_parsers_built_in # R147: a drive's MBR or GPT (Mac drives) is read as it appears
for f in "$frag" "$tmp/kdev"; do has "$f" CONFIG_MSDOS_PARTITION=y CONFIG_EFI_PARTITION=y; done
echo "ok $t"
t=usb_gadget_modules # USB drive mode (the car) and the USB-C network link (dev): modules, loaded only with dtoverlay=dwc2
# The gadget set is the car's, as modules: the core built in, the controller (peripheral only), configfs and mass storage
# loadable, bcm2711's other configfs functions off. Deliberately changed from 0.18, which had no gadget support at all.
has "$frag" CONFIG_USB_GADGET=y CONFIG_USB_DWC2=m CONFIG_USB_DWC2_PERIPHERAL=y CONFIG_USB_CONFIGFS=m CONFIG_USB_CONFIGFS_MASS_STORAGE=y '# CONFIG_USB_CONFIGFS_NCM is not set'
gadget_off=$(for f in SERIAL ACM OBEX NCM ECM ECM_SUBSET RNDIS EEM F_LB_SS F_FS F_UAC1 F_UAC2 F_MIDI F_MIDI2 F_HID F_UVC F_PRINTER; do printf '# CONFIG_USB_CONFIGFS_%s is not set ' "$f"; done)
[ "$(grep -E 'CONFIG_USB_CONFIGFS_' "$frag" | grep -v 'CONFIG_USB_CONFIGFS_MASS_STORAGE=y' | tr '\n' ' ')" = "$gadget_off" ] || fail "$frag: a configfs function beyond mass storage: $(grep CONFIGFS_ "$frag")"
! grep -v '^#' $board/config.txt | grep -q dwc2 || fail "the car's config.txt turns the USB-C port on (it is a boot option)"
# The dev kernel adds NCM; modules.dev has only dev's two; the car's list has the gadget set, never loaded from the list.
has "$tmp/kdev" CONFIG_USB_GADGET=y CONFIG_USB_DWC2=m CONFIG_USB_DWC2_PERIPHERAL=y CONFIG_USB_CONFIGFS=m CONFIG_USB_CONFIGFS_NCM=y CONFIG_USB_CONFIGFS_MASS_STORAGE=y
[ "$(grep -v '^#' $board/modules.dev | tr '\n' ' ')" = '!u_ether !usb_f_ncm ' ] || fail "modules.dev: $(cat $board/modules.dev)"
[ "$(tail -n 3 $board/rootfs-overlay/etc/oneauto/modules | tr '\n' ' ')" = '!dwc2 !libcomposite !usb_f_mass_storage ' ] || fail "the car's module list has no gadget set"
grep -v '^#' $board/modules.dev | tr -d '!' | while read -r m; do ! grep -qx "!\?$m" $board/rootfs-overlay/etc/oneauto/modules || fail "the car's list has $m"; done
has $board/config-dev.txt '[all]' enable_uart=1 dtoverlay=dwc2,dr_mode=peripheral
# check-kernel dev audits the DT with dev's lines, and counts modules.dev among the kernel's modules; the audit lets
# the controller's node have a module driver.
grep -qF 'dev=("$board/config-dev.txt")' "$br" || fail "check-kernel dev does not audit config-dev.txt's overlay"
grep -qF 'tools/br-dt-audit.sh "$out" "$cfgtxt" "${dev[@]}"' "$br" || fail "check-kernel does not pass dev's lines to the DT audit"
grep -qF 'grep -v '"'"'^#'"'"' "$board/modules.dev"' "$br" || fail "check-kernel dev does not count modules.dev"
grep -qF "r'/soc/usb@7e980000': 'dev image only" tools/br-dt-audit.sh || fail "the DT audit does not allow dwc2 as a module"
echo "ok $t"

t=kernel_modules_unsigned # R111: the modules come from the read-only root; BusyBox modprobe reads no xz
has "$frag" CONFIG_MODULES=y '# CONFIG_MODULE_SIG is not set' '# CONFIG_MODULE_COMPRESS is not set'
# G1: the Image grows by module support only, not by every built-in's export table, symbol versions, wireless
# extensions, device coredumps, or netfilter's ingress, egress, netdev and ARP hooks.
has "$frag" CONFIG_TRIM_UNUSED_KSYMS=y '# CONFIG_MODVERSIONS is not set' '# CONFIG_CFG80211_WEXT is not set' \
  '# CONFIG_ALLOW_DEV_COREDUMP is not set' '# CONFIG_NETFILTER_INGRESS is not set' '# CONFIG_NETFILTER_EGRESS is not set' \
  '# CONFIG_NF_TABLES_NETDEV is not set' '# CONFIG_NF_TABLES_ARP is not set'
# Module parts nothing here uses: RFCOMM TTYs, Bluetooth's debugfs, brcmfmac's USB bus and debug output.
has "$frag" '# CONFIG_BT_RFCOMM_TTY is not set' '# CONFIG_BT_DEBUGFS is not set' '# CONFIG_BRCMFMAC_USB is not set' \
  '# CONFIG_BRCMDBG is not set'
echo "ok $t"

t=kernel_never_autoloads # R134: only explicit modprobe calls load a module, from one list that is the kernel's modules
has "$frag" 'CONFIG_MODPROBE_PATH=""'
ml=$board/rootfs-overlay/etc/oneauto/modules
[ -f "$ml" ] || fail "$ml missing"
grep -v '^#' "$ml" >"$tmp/ml"
[ -z "$(sed 's/^!//; s/-/_/g' "$tmp/ml" | sort | uniq -d)" ] || fail "$ml names a module twice"
! grep -qvE '^!?[a-z0-9_-]+$' "$tmp/ml" || fail "$ml has a line that is not a module name"
# The ones the kernel asks for by name, now never autoloaded: Bluetooth pairing's crypto, the default RNG's parts,
# RFCOMM, brcmfmac's CYW part (the 43455's) and nft's ct expression. mmcnr's host (R136) comes after brcmfmac's CYW
# part, so the chip never probes before its vendor code is in.
has "$tmp/ml" cmac drbg jitterentropy_rng sha512 sha3_generic ecdh_generic rfcomm hci_uart brcmfmac-cyw nft_ct bcm2835-mmc
# before A B: A comes first in the list. What a module's init asks for by name must be in already (no autoload):
# jitterentropy_rng's sha3-256, drbg's jitterentropy_rng and sha512, ECDH's RNG; and the CYW part before mmcnr's host.
before() { [ "$(grep -nx "$1" "$tmp/ml" | cut -d: -f1)" -lt "$(grep -nx "$2" "$tmp/ml" | cut -d: -f1)" ] || fail "$ml loads $2 before $1"; }
before sha3_generic jitterentropy_rng; before jitterentropy_rng drbg; before sha512 drbg; before drbg ecdh_generic
before brcmfmac-cyw bcm2835-mmc
# Built but never loaded: IPv6 (Kconfig needs it for the inet table, not the firewall) and the vendor parts the
# 43455 doesn't use.
has "$tmp/ml" '!ipv6' '!libsha1' '!brcmfmac-wcc' '!brcmfmac-bca'
grep -qF 'modules.order' "$br" || fail "br.sh check-kernel does not read the kernel's modules.order"
grep -qF 'etc/oneauto/modules' "$br" || fail "br.sh check-kernel does not compare the kernel's modules with $ml"
echo "ok $t"

t=kernel_hevc_is_module # R153: the HEVC block's driver is a late module (G1: the Image does not grow by it)
has "$frag" CONFIG_VIDEO_RPI_HEVC_DEC=m
! grep -qx 'CONFIG_VIDEO_RPI_HEVC_DEC=y' "$frag" || fail "$frag builds the HEVC decoder in"
# What it selects as a module is built in already, through bcm2835-codec: it brings no other module.
has "$frag" CONFIG_VIDEO_CODEC_BCM2835=y CONFIG_MEDIA_CONTROLLER=y CONFIG_VIDEO_DEV=y
# Built, and loaded by name by the late-module loader (R142), wireless or not: a "!" line of the kernel's list.
grep -qx '!rpi-hevc-dec' "$ml" || fail "$ml does not name rpi-hevc-dec as loaded by name"
echo "ok $t"

t=v4l2codecs_package_patches_present_and_named # R153: v4l2codecs built again without gudev, with the Pi's NC12
pk=buildroot/package/gst1-v4l2codecs
p1=$pk/0001-v4l2codecs-map-NC12-to-DRM-NV12-SAND128.patch p2=$pk/0002-v4l2codecs-find-devices-without-gudev.patch
for f in $pk/Config.in $pk/gst1-v4l2codecs.mk $pk/gst1-v4l2codecs.hash "$p1" "$p2"; do [ -f "$f" ] || fail "$f missing"; done
[ "$(find $pk -name '*.patch' | wc -l | tr -d ' ')" = 2 ] || fail "patches other than 0001 and 0002: $(find $pk -name '*.patch')"
grep -qxF 'source "$BR2_EXTERNAL_ONEAUTO_PATH/package/gst1-v4l2codecs/Config.in"' buildroot/Config.in || fail "buildroot/Config.in does not source it"
has "$car" BR2_PACKAGE_GST1_V4L2CODECS=y
! grep -q '^BR2_PACKAGE_GST1_PLUGINS_BAD_PLUGIN_V4L2CODECS=y' "$car" || fail "the stock v4l2codecs (udev's) is on"
grep -qx gst1-v4l2codecs $board/car-packages.txt || fail "car-packages.txt lacks gst1-v4l2codecs"
# Cameras (docs/design/cameras.md): libcamera for the Pi 4 only, the dashcam's muxer and sink, the sensors' modules loaded
# only on a device-tree sensor, and the camera overlays an owner option (off) in config.txt.
for s in BR2_PACKAGE_LIBCAMERA BR2_PACKAGE_LIBCAMERA_PIPELINE_RPI_VC4 BR2_PACKAGE_GST1_PLUGINS_GOOD_PLUGIN_MULTIFILE BR2_PACKAGE_GST1_PLUGINS_BAD_PLUGIN_MPEGTSMUX; do
  has buildroot/configs/oneauto_rpi4_defconfig "$s=y"
done
for o in imx219 imx477 imx708; do
  grep -qx "#dtoverlay=$o" $board/config.txt || fail "config.txt: the $o overlay is not an owner option"
  ! grep -qx "dtoverlay=$o" $board/config.txt || fail "config.txt turns the $o camera on in every image"
  grep -qx "!$o" $board/rootfs-overlay/etc/oneauto/modules || fail "modules lacks !$o"
  grep -qx "CONFIG_VIDEO_${o^^}=m" $board/linux.fragment || fail "linux.fragment lacks $o"
done
grep -qx 'camera_auto_detect=0' $board/config.txt || fail "camera_auto_detect is not off by default"
grep -q "find \"\$proc/device-tree\"" $board/rootfs-overlay/usr/sbin/oneauto-modules || fail "oneauto-modules loads the CSI modules without a sensor in the device tree"
# post-image.sh: ONEAUTO_CSI_OVERLAY turns one overlay on, anything else is refused.
pi=$(mktemp -d)
mkdir -p "$pi/rpi-firmware"
case_text=$(sed -n '/^case "\${ONEAUTO_CSI_OVERLAY/,/^esac/p' $board/post-image.sh)
for o in imx219 imx708; do
  cp $board/config.txt "$pi/rpi-firmware/config.txt"
  env ONEAUTO_CSI_OVERLAY=$o sh -ec "set -- '$pi'; $case_text"
  grep -qx "dtoverlay=$o" "$pi/rpi-firmware/config.txt" || fail "ONEAUTO_CSI_OVERLAY=$o did not turn it on"
  [ "$(grep -c '^dtoverlay=imx' "$pi/rpi-firmware/config.txt")" = 1 ] || fail "ONEAUTO_CSI_OVERLAY=$o turned another on"
done
env ONEAUTO_CSI_OVERLAY=evil sh -ec "set -- '$pi'; $case_text" 2>/dev/null && fail "a bad ONEAUTO_CSI_OVERLAY was accepted"
rm -rf "$pi"
# devices: rtl_433 on the rtl-sdr-blog fork (pinned, hashed), and no DVB driver to claim the stick first.
grep -qx 'override LIBRTLSDR_SITE = $(call github,rtlsdrblog,rtl-sdr-blog,$(LIBRTLSDR_VERSION))' $board/pins.mk || fail "librtlsdr is not the rtl-sdr-blog fork"
grep -q "librtlsdr-$(sed -n 's/^override LIBRTLSDR_VERSION = //p' $board/pins.mk).tar.gz" $board/patches/librtlsdr/librtlsdr.hash || fail "the fork's tarball has no hash"
grep -qx 'BR2_PACKAGE_RTL_433=y' buildroot/configs/oneauto_rpi4_defconfig || fail "no rtl_433 in the defconfig"
grep -qx rtl_433 $board/car-packages.txt || fail "no rtl_433 in car-packages.txt"
# 0.15.0: the aircraft and vessel decoders, pinned and hashed, RTL-SDR only (no network or web features), at the paths oneauto-radio runs.
for p in readsb ais-catcher; do
  d=buildroot/package/$p; P=$(tr a-z- A-Z_ <<<$p)
  for f in Config.in $p.mk $p.hash; do [ -f "$d/$f" ] || fail "$d/$f missing"; done
  grep -qxF "source \"\$BR2_EXTERNAL_ONEAUTO_PATH/package/$p/Config.in\"" buildroot/Config.in || fail "buildroot/Config.in does not source $p"
  has buildroot/configs/oneauto_rpi4_defconfig "BR2_PACKAGE_${P}=y"
  grep -qx $p $board/car-packages.txt || fail "car-packages.txt lacks $p"
  grep -qE "^${P}_VERSION = v[0-9.]+\$" $d/$p.mk || fail "$p is not pinned to a tag"
  grep -qE "^sha256  [0-9a-f]{64}  $p-v[0-9.]+\.tar\.gz\$" $d/$p.hash || fail "$p's tarball has no hash"
  grep -qx "${P}_LICENSE = GPL-3.0+" $d/$p.mk || fail "$p has no licence"
  grep -q "${P}_LICENSE_FILES" $d/$p.mk || fail "$p has no licence file for legal-info"
done
grep -qx zstd $board/car-packages.txt || fail "car-packages.txt lacks zstd (readsb)"
grep -q -- "-DAPI=OFF -DWEBVIEWER=OFF" buildroot/package/ais-catcher/ais-catcher.mk || fail "AIS-catcher builds its web server"
grep -q "DISABLE_INTERACTIVE=yes" buildroot/package/readsb/readsb.mk || fail "readsb is not built without its screen"
grep -qx 'pub const ADSB: &str = "/usr/bin/readsb";' crates/oneauto-radio/src/arbiter.rs || fail "the radio does not run /usr/bin/readsb"
grep -qx 'pub const AIS: &str = "/usr/bin/AIS-catcher";' crates/oneauto-radio/src/arbiter.rs || fail "the radio does not run /usr/bin/AIS-catcher"
# 0.19.0: the DRM decoder: Dream's console build (no Qt: its qmake is not used), pinned and hashed, its status screen on
# stdout, faad2 (whose DRM library it loads) and fftw as car packages, the program at the path oneauto-radio runs.
d=buildroot/package/dream
for f in Config.in dream.mk dream.hash dream-build.sh sources.txt; do [ -f "$d/$f" ] || fail "$d/$f missing"; done
grep -qxF 'source "$BR2_EXTERNAL_ONEAUTO_PATH/package/dream/Config.in"' buildroot/Config.in || fail "buildroot/Config.in does not source dream"
has buildroot/configs/oneauto_rpi4_defconfig "BR2_PACKAGE_DREAM=y"
for p in dream faad2 fftw-double; do grep -qx $p $board/car-packages.txt || fail "car-packages.txt lacks $p"; done
grep -qx 'DREAM_VERSION = 2.1.1' $d/dream.mk || fail "dream is not pinned"
grep -qE '^sha256  [0-9a-f]{64}  dream-2\.1\.1-svn808\.tar\.gz$' $d/dream.hash || fail "dream's tarball has no hash"
grep -qx 'DREAM_LICENSE = GPL-2.0+' $d/dream.mk || fail "dream has no licence"
grep -q 'TTY_DEVICE "/dev/stdout"' $d/dream.mk || fail "dream's screen does not go to stdout"
! grep -q 'GUI-QT/[A-Za-z]*\.cpp' <(grep -v 'GUI-QT/main.cpp' $d/sources.txt) || fail "dream's source list has GUI code"
grep -qx 'pub const DREAM: &str = "/usr/bin/dream";' crates/oneauto-radio/src/drm.rs || fail "the radio does not run /usr/bin/dream"
grep -q 'usr/bin/faad$' $board/post-build.sh || fail "post-build.sh keeps faad2's command-line decoder"
# 0.18.0: the speech engine, pinned to a release and hashed, built without the extras (audio output, sonic, mbrola,
# speech-player, async threads), the library alone on the target, with the legal files hashed for legal-info.
d=buildroot/package/espeak-ng
for f in Config.in espeak-ng.mk espeak-ng.hash; do [ -f "$d/$f" ] || fail "$d/$f missing"; done
grep -qxF 'source "$BR2_EXTERNAL_ONEAUTO_PATH/package/espeak-ng/Config.in"' buildroot/Config.in || fail "buildroot/Config.in does not source espeak-ng"
has buildroot/configs/oneauto_rpi4_defconfig "BR2_PACKAGE_ESPEAK_NG=y"
grep -qx espeak-ng $board/car-packages.txt || fail "car-packages.txt lacks espeak-ng"
grep -qE '^ESPEAK_NG_VERSION = [0-9]+\.[0-9]+\.[0-9]+$' $d/espeak-ng.mk || fail "espeak-ng is not pinned to a release"
grep -qE '^sha256  [0-9a-f]{64}  espeak-ng-[0-9.]+\.tar\.gz$' $d/espeak-ng.hash || fail "espeak-ng's tarball has no hash"
grep -qx 'ESPEAK_NG_LICENSE = GPL-3.0+, BSD-2-Clause, Apache-2.0, Unicode-DFS-2015' $d/espeak-ng.mk || fail "espeak-ng has no licence"
for l in COPYING COPYING.BSD2 COPYING.APACHE COPYING.UCD; do
  grep -qE "^sha256  [0-9a-f]{64}  $l\$" $d/espeak-ng.hash || fail "espeak-ng's $l has no hash"
  grep -qE "^ESPEAK_NG_LICENSE_FILES = .*\b$l\b" $d/espeak-ng.mk || fail "espeak-ng's $l is not a legal-info file"
done
for o in --without-async --without-pcaudiolib --without-sonic --without-speechplayer --without-klatt --without-mbrola; do
  grep -q -- "$o" $d/espeak-ng.mk || fail "espeak-ng is built with the extra $o"
done
grep -qx 'ESPEAK_NG_DEPENDENCIES = host-espeak-ng' $d/espeak-ng.mk || fail "the data is not compiled by the host build"
grep -qx 'HOST_ESPEAK_NG_DEPENDENCIES =' $d/espeak-ng.mk || fail "the host build depends on itself"
grep -q 'src/libespeak-ng.la' $d/espeak-ng.mk || fail "the target builds more than the library"
grep -qx 'pub const LANGS: &\[&str\] = &\["en", "en-US", "hi", "kn", "ta", "te"\];' crates/oneauto-speech/src/proto.rs || fail "the speech helper's languages changed: update the data list in espeak-ng.mk"
grep -q '^ESPEAK_NG_LANG_FILES = gmw/en gmw/en-US inc/hi dra/kn dra/ta dra/te$' $d/espeak-ng.mk || fail "espeak-ng's data is not the helper's languages"
grep -qF 'const LIBRARY: &str = "/usr/lib/libespeak-ng.so.1";' crates/oneauto-speech/src/bin/oneauto-speechd.rs || fail "the helper does not load the installed library"
# 0.12: USB capture is back for the reverse camera (MEDIA_USB_SUPPORT), so the DVB core is what stays off.
grep -qx '# CONFIG_DVB_CORE is not set' $board/linux.fragment || fail "a DVB driver could claim the RTL-SDR"
mk=$pk/gst1-v4l2codecs.mk
for l in 'GST1_V4L2CODECS_VERSION = $(GST1_PLUGINS_BAD_VERSION)' 'GST1_V4L2CODECS_SOURCE = gst-plugins-bad-$(GST1_V4L2CODECS_VERSION).tar.xz' \
  'GST1_V4L2CODECS_DL_SUBDIR = gst1-plugins-bad' '$(eval $(meson-package))'; do
  grep -qxF -- "$l" "$mk" || fail "$mk lacks '$l'"
done
for o in -Dauto_features=disabled -Dv4l2codecs=enabled; do grep -qE -- "^	$o " "$mk" || fail "$mk lacks $o"; done
if [ "$(grep -c '$(INSTALL)' "$mk")" != 1 ] || ! grep -qF 'sys/v4l2codecs/libgstv4l2codecs.so' "$mk"; then fail "$mk installs more than the plugin"; fi
# From Buildroot 2025.02's meson build directory (pkg-meson.mk), where the first image build found it.
grep -qF '$(@D)/buildroot-build/sys/v4l2codecs/libgstv4l2codecs.so' "$mk" || fail "$mk installs from outside meson's build directory"

grep -qx 'sha256  3cbe7d7cec5db958781f7ab66caa5afd67b133c223fde71f0403277731f0cc4d  gst-plugins-bad-1.24.13.tar.xz' $pk/gst1-v4l2codecs.hash ||
  fail "not Buildroot 2025.02.20's gst-plugins-bad 1.24.13 tarball"
# Each patch: a subject, an Upstream tag, and only the plugin's own files.
for p in "$p1" "$p2"; do
  if ! grep -q '^Subject: \[PATCH\] v4l2codecs: ' "$p" || ! grep -q '^Upstream: ' "$p"; then fail "$p has no subject or Upstream tag"; fi
  ! grep -E '^\+\+\+ ' "$p" | grep -vq '^+++ b/sys/v4l2codecs/' || fail "$p patches outside sys/v4l2codecs"
done
grep -qF '"v4l2codecs: format: Add V4L2_PIX_FMT_NC12"' "$p1" || fail "$p1 does not name the upstream commit"
grep -qxF "+libgudev_dep = dependency('gudev-1.0', required: false)" "$p2" || fail "$p2 does not make gudev optional"
grep -qxF '+if have_v4l2' "$p2" || fail "$p2 still builds only with gudev"
grep -qF '/sys/dev/char/%u:%u/uevent' "$p2" || fail "$p2 does not read the node from sysfs"
grep -qF '"/dev/media%d"' "$p2" || fail "$p2 does not try /dev/media*"
echo "ok $t"

t=nc12_layout_matches_1_26 # R153: what 0001 adds is 1.26.0's (the fixture beside this file), so the backport can't drift
fx=tools/test-br-config.nc12-1.26.0.c
sed -n 's/^+[[:space:]]*//p' "$p1" >"$tmp/added"
grep -qxF -- "$(grep '^#define V4L2_PIX_FMT_NC12' "$fx")" "$tmp/added" || fail "0001's NC12 define is not 1.26.0's"
# The layout branch: 1.26.0 writes out_drm_info->vinfo, 1.24.13's function out_info.
n=0
while IFS= read -r l; do
  n=$((n + 1))
  grep -qxF -- "$l" "$tmp/added" || fail "0001 lacks 1.26.0's layout line '$l'"
done < <(grep -E 'vinfo\.(offset|stride)\[' "$fx" | sed 's/^[[:space:]]*//; s/out_drm_info->vinfo\./out_info->/')
[ "$n" = 3 ] || fail "the fixture has $n layout lines, not 3"
# The table entry, quoted in the header; and its modifier, DRM's fourcc_mod_code(BROADCOM, 4).
entry=$(grep -o '{V4L2_PIX_FMT_NC12,.*}' "$fx" | tr -s ' ')
sed '/^---$/q' "$p1" | tr '\n' ' ' | tr -s ' ' | grep -qF -- "$entry" || fail "0001's header does not quote 1.26.0's entry: $entry"
grep -qxF '+#define GST_V4L2_DRM_MOD_BROADCOM_SAND128 ((((guint64) 0x07) << 56) | 4)' "$p1" || fail "0001's SAND128 is not 0x0700000000000004"
echo "ok $t"

t=post_build_keeps_v4l2codecs # R153: the HEVC plugin stays in the image
grep -qE "^keep='.* v4l2codecs .*'$" $board/post-build.sh || fail "post-build.sh drops v4l2codecs"
echo "ok $t"

t=no_user_namespaces # R135: OneAuto can't make a namespace of its own and reach nf_tables as its admin
has "$frag" '# CONFIG_USER_NS is not set'
echo "ok $t"

t=mmcnr_host_is_a_module # R136: nothing enumerates the Wi-Fi chip during boot; the SD card is on emmc2 (sdhci-iproc)
has "$frag" CONFIG_MMC_BCM2835_MMC=m
grep -qx 'dtoverlay=oneauto-mmcnr' $board/config.txt || fail "config.txt does not keep sdhci-iproc off mmcnr"
grep -qF '"$HOST_DIR/bin/dtc" -@ -q -I dts -O dtb -o "$t/usr/share/oneauto/oneauto-uart5.dtbo" "$board/oneauto-uart5.dtso"' $board/post-build.sh || fail "post-build.sh does not build the UART5 overlay"
grep -q 'compatible = "arm,pl011-axi"' $board/oneauto-uart5.dtso || fail "the UART5 overlay is not the PL011's platform match"
ov=$board/oneauto-mmcnr.dtso
grep -qF 'target-path = "/soc/mmcnr@7e300000";' "$ov" || fail "$ov does not target mmcnr"
grep -qF 'compatible = "brcm,bcm2835-mmc";' "$ov" || fail "$ov does not leave mmcnr bcm2835-mmc's only"
! grep -v '^//' "$ov" | grep -qF 'bcm2835-sdhci' || fail "$ov keeps sdhci-iproc's compatible"
echo "ok $t"

t=sco_over_hci # RB1 (M5b): call audio over HCI; hci_bcm applies the DT's PCM parameters when hci_uart loads
grep -qF 'target-path = "/soc/serial@7e201000/bluetooth";' "$ov" || fail "$ov does not target the Bluetooth node"
grep -qF 'brcm,bt-pcm-int-params = [01 02 00 01 01];' "$ov" || fail "$ov does not route SCO to the transport (HCI)"
has "$frag" CONFIG_BT_HCIUART=m
echo "ok $t"

t=car_defconfig_has_wireless_packages # R110, R113
has "$car" BR2_PACKAGE_BLUEZ5_UTILS=y BR2_PACKAGE_DBUS=y BR2_PACKAGE_HOSTAPD=y BR2_PACKAGE_HOSTAPD_DRIVER_NL80211=y \
  '# BR2_PACKAGE_HOSTAPD_WPS is not set' '# BR2_PACKAGE_HOSTAPD_EAP is not set' '# BR2_PACKAGE_HOSTAPD_VLAN is not set' \
  '# BR2_PACKAGE_HOSTAPD_ACS is not set' BR2_PACKAGE_NFTABLES=y BR2_PACKAGE_BRCMFMAC_SDIO_FIRMWARE_RPI=y \
  BR2_PACKAGE_BRCMFMAC_SDIO_FIRMWARE_RPI_BT=y BR2_PACKAGE_BRCMFMAC_SDIO_FIRMWARE_RPI_WIFI=y BR2_PACKAGE_WIRELESS_REGDB=y \
  BR2_PACKAGE_IW=y
grep -qx iw $board/car-packages.txt || fail "car-packages.txt lacks iw"
# N-1: Wi-Fi internet's client (WPA2 on its internal crypto: the maintainer left WPA3, and OpenSSL with it, for later) and
# the CA bundle; no USB adapters' firmware yet.
has "$car" BR2_PACKAGE_WPA_SUPPLICANT=y BR2_PACKAGE_WPA_SUPPLICANT_CTRL_IFACE=y BR2_PACKAGE_CA_CERTIFICATES=y \
  '# BR2_PACKAGE_WPA_SUPPLICANT_WEXT is not set' '# BR2_PACKAGE_WPA_SUPPLICANT_WPA3 is not set'
for p in wpa_supplicant ca-certificates; do grep -qx "$p" $board/car-packages.txt || fail "car-packages.txt lacks $p"; done
for p in libopenssl openssl linux-firmware; do ! grep -qx "$p" $board/car-packages.txt || fail "car-packages.txt has $p"; done
has $board/busybox.fragment CONFIG_UDHCPD=y '# CONFIG_FEATURE_UDHCPD_WRITE_LEASES_EARLY is not set' CONFIG_MODPROBE=y CONFIG_BB_SYSCTL=y \
  CONFIG_BASE32=y CONFIG_ASH_PRINTF=y CONFIG_MOUNTPOINT=y CONFIG_STAT=y CONFIG_FEATURE_STAT_FORMAT=y CONFIG_TIMEOUT=y
echo "ok $t"

t=car_still_denies_client_and_shell # R79 with M5's packages: the AP stack in, still no client, SSH, DNS server or login
chk() { sh $board/check-config.sh "$@" >"$tmp/out" 2>&1; }
for l in BR2_PACKAGE_BLUEZ5_UTILS=y BR2_PACKAGE_DBUS=y BR2_PACKAGE_HOSTAPD=y BR2_PACKAGE_HOSTAPD_DRIVER_NL80211=y \
  BR2_PACKAGE_IW=y BR2_PACKAGE_NFTABLES=y BR2_PACKAGE_BRCMFMAC_SDIO_FIRMWARE_RPI_BT=y BR2_PACKAGE_WIRELESS_REGDB=y; do
  echo "$l" >"$tmp/ok"
  chk /dev/null "$tmp/ok" car || fail "car check rejects $l: $(cat "$tmp/out")"
done
# N-1: wpa_supplicant for the network helper, nl80211 and its control socket only.
for l in BR2_PACKAGE_WPA_SUPPLICANT=y BR2_PACKAGE_WPA_SUPPLICANT_NL80211=y BR2_PACKAGE_WPA_SUPPLICANT_CTRL_IFACE=y; do
  echo "$l" >"$tmp/ok"
  chk /dev/null "$tmp/ok" car || fail "car check rejects $l: $(cat "$tmp/out")"
done
for l in BR2_PACKAGE_WPA_SUPPLICANT_CLI=y BR2_PACKAGE_WPA_SUPPLICANT_WPS=y BR2_PACKAGE_WPA_SUPPLICANT_DBUS=y BR2_PACKAGE_WPA_SUPPLICANT_WEXT=y \
  BR2_PACKAGE_WPA_SUPPLICANT_AP_SUPPORT=y BR2_PACKAGE_WPA_SUPPLICANT_EAP=y BR2_PACKAGE_DROPBEAR=y BR2_PACKAGE_DNSMASQ=y BR2_TARGET_GENERIC_GETTY=y \
  BR2_TARGET_ENABLE_ROOT_LOGIN=y; do
  echo "$l" >"$tmp/bad"
  ! chk /dev/null "$tmp/bad" car || fail "car check accepts $l"
done
echo "ok $t"

t=car_bluez_plugins_off # R113: bluetoothd only; dev may add the client and btmon
for l in BR2_PACKAGE_BLUEZ5_UTILS_CLIENT=y BR2_PACKAGE_BLUEZ5_UTILS_MONITOR=y BR2_PACKAGE_BLUEZ5_UTILS_TOOLS=y \
  BR2_PACKAGE_BLUEZ5_UTILS_DEPRECATED=y BR2_PACKAGE_BLUEZ5_UTILS_EXPERIMENTAL=y BR2_PACKAGE_BLUEZ5_UTILS_OBEX=y \
  BR2_PACKAGE_BLUEZ5_UTILS_TEST=y BR2_PACKAGE_BLUEZ5_UTILS_PLUGINS_NETWORK=y BR2_PACKAGE_BLUEZ5_UTILS_PLUGINS_HID=y \
  BR2_PACKAGE_HOSTAPD_WPS=y BR2_PACKAGE_BLUEZ_ALSA=y BR2_PACKAGE_BLUEZ_TOOLS=y BR2_PACKAGE_WIRELESS_TOOLS=y; do
  echo "$l" >"$tmp/bad"
  ! chk /dev/null "$tmp/bad" car || fail "car check accepts $l"
  chk /dev/null "$tmp/bad" dev || fail "dev check rejects $l: $(cat "$tmp/out")"
done
# The network plugin is on by default in Buildroot.
has "$car" '# BR2_PACKAGE_BLUEZ5_UTILS_PLUGINS_NETWORK is not set'
# O-3: the audio plugin (Media1, A2DP, AVRCP) is the one allowed in the car, and on.
has "$car" BR2_PACKAGE_BLUEZ5_UTILS_PLUGINS_AUDIO=y
echo BR2_PACKAGE_BLUEZ5_UTILS_PLUGINS_AUDIO=y >"$tmp/bad"
chk /dev/null "$tmp/bad" car || fail "car check rejects the audio plugin: $(cat "$tmp/out")"
echo "ok $t"

t=config_txt_radios_on # R111: the chips stay powered; no driver binds until the modules load after the first frame
! grep -qE '^dtoverlay=disable-(bt|wifi)' $board/config.txt || fail "config.txt still turns a radio off"
echo "ok $t"

t=defconfig_has_gstreamer_v4l2_probe
has "$car" BR2_PACKAGE_GSTREAMER1=y BR2_PACKAGE_GST1_PLUGINS_BASE=y BR2_PACKAGE_GST1_PLUGINS_BASE_PLUGIN_APP=y \
  BR2_PACKAGE_GST1_PLUGINS_GOOD=y BR2_PACKAGE_GST1_PLUGINS_GOOD_PLUGIN_V4L2=y BR2_PACKAGE_GST1_PLUGINS_GOOD_PLUGIN_V4L2_PROBE=y \
  BR2_PACKAGE_GST1_PLUGINS_BAD=y BR2_PACKAGE_GST1_PLUGINS_BAD_PLUGIN_VIDEOPARSERS=y BR2_PACKAGE_ALSA_LIB=y \
  BR2_PACKAGE_FONTCONFIG=y BR2_PACKAGE_DEJAVU=y BR2_PACKAGE_DEJAVU_SANS=y BR2_ROOTFS_DEVICE_CREATION_DYNAMIC_MDEV=y
has "$car" '# BR2_PACKAGE_GSTREAMER1_TRACE is not set'
echo "ok $t"

t=gst_audio_plugins_on # M6 Task 9 (R140): only the plugins OneAuto's pipelines use: AA's appsrc ! h264parse !
# v4l2h264dec ! appsink, and local audio's containers, parsers, tags, parsebin and decodebin, conversion and Vorbis;
# Task 16 (R152): local video's containers (Matroska and WebM, AVI, FLV, MPEG-TS and -PS) and videoconvert; no Theora (R115)
# 0.12 (f-install): the reverse camera's videotestsrc (its simulator) and videofilter's videoflip (mirror and turn);
# cameras: the dashcam's splitmuxsink (multifile), mpegtsmux, ALSA source and AAC encoder
got=$(grep -E '^BR2_PACKAGE_GST1_PLUGINS_[A-Z]+_PLUGIN_[A-Z0-9_]+=y' "$car" | LC_ALL=C sort | tr '\n' ' ')
want='BR2_PACKAGE_GST1_PLUGINS_BAD_PLUGIN_AIFF=y BR2_PACKAGE_GST1_PLUGINS_BAD_PLUGIN_MPEGDEMUX=y BR2_PACKAGE_GST1_PLUGINS_BAD_PLUGIN_MPEGTSDEMUX=y BR2_PACKAGE_GST1_PLUGINS_BAD_PLUGIN_MPEGTSMUX=y BR2_PACKAGE_GST1_PLUGINS_BAD_PLUGIN_VIDEOPARSERS=y BR2_PACKAGE_GST1_PLUGINS_BAD_PLUGIN_VOAACENC=y BR2_PACKAGE_GST1_PLUGINS_BASE_PLUGIN_ALSA=y BR2_PACKAGE_GST1_PLUGINS_BASE_PLUGIN_APP=y BR2_PACKAGE_GST1_PLUGINS_BASE_PLUGIN_AUDIOCONVERT=y BR2_PACKAGE_GST1_PLUGINS_BASE_PLUGIN_AUDIORESAMPLE=y BR2_PACKAGE_GST1_PLUGINS_BASE_PLUGIN_OGG=y BR2_PACKAGE_GST1_PLUGINS_BASE_PLUGIN_PLAYBACK=y BR2_PACKAGE_GST1_PLUGINS_BASE_PLUGIN_TYPEFIND=y BR2_PACKAGE_GST1_PLUGINS_BASE_PLUGIN_VIDEOCONVERTSCALE=y BR2_PACKAGE_GST1_PLUGINS_BASE_PLUGIN_VIDEOTESTSRC=y BR2_PACKAGE_GST1_PLUGINS_BASE_PLUGIN_VORBIS=y BR2_PACKAGE_GST1_PLUGINS_GOOD_PLUGIN_APETAG=y BR2_PACKAGE_GST1_PLUGINS_GOOD_PLUGIN_AUDIOPARSERS=y BR2_PACKAGE_GST1_PLUGINS_GOOD_PLUGIN_AVI=y BR2_PACKAGE_GST1_PLUGINS_GOOD_PLUGIN_FLV=y BR2_PACKAGE_GST1_PLUGINS_GOOD_PLUGIN_ID3DEMUX=y BR2_PACKAGE_GST1_PLUGINS_GOOD_PLUGIN_ISOMP4=y BR2_PACKAGE_GST1_PLUGINS_GOOD_PLUGIN_MATROSKA=y BR2_PACKAGE_GST1_PLUGINS_GOOD_PLUGIN_MULTIFILE=y BR2_PACKAGE_GST1_PLUGINS_GOOD_PLUGIN_V4L2=y BR2_PACKAGE_GST1_PLUGINS_GOOD_PLUGIN_V4L2_PROBE=y BR2_PACKAGE_GST1_PLUGINS_GOOD_PLUGIN_VIDEOFILTER=y BR2_PACKAGE_GST1_PLUGINS_GOOD_PLUGIN_WAVPARSE=y BR2_PACKAGE_GST1_PLUGINS_UGLY_PLUGIN_ASFDEMUX=y '
[ "$got" = "$want" ] || fail "GStreamer plugins: $got"
has "$car" BR2_PACKAGE_GST1_PLUGINS_UGLY=y BR2_PACKAGE_GST1_LIBAV=y
# No libopus: Opus is FFmpeg's avdec_opus.
has "$car" '# BR2_PACKAGE_GST1_PLUGINS_BASE_PLUGIN_VOLUME is not set'
! grep -q '^BR2_PACKAGE_GST1_PLUGINS_BASE_PLUGIN_OPUS=y' "$car" || fail "base opus on"
for p in ffmpeg gst1-libav gst1-plugins-ugly libogg libvorbis; do grep -qx "$p" $board/car-packages.txt || fail "car-packages.txt lacks $p"; done
! grep -qx libtheora $board/car-packages.txt || fail "car-packages.txt has libtheora (R115)"
echo "ok $t"

t=ffmpeg_lgpl_no_encoders_no_cli # R162: LGPL, decode only: no GPL or non-free code, CLI, devices, encoders, muxers,
# protocols, filters or network
has "$car" BR2_PACKAGE_FFMPEG=y '# BR2_PACKAGE_FFMPEG_GPL is not set' '# BR2_PACKAGE_FFMPEG_NONFREE is not set' \
  '# BR2_PACKAGE_FFMPEG_FFMPEG is not set' '# BR2_PACKAGE_FFMPEG_INDEVS is not set' '# BR2_PACKAGE_FFMPEG_OUTDEVS is not set' \
  'BR2_PACKAGE_FFMPEG_ENCODERS=""' 'BR2_PACKAGE_FFMPEG_MUXERS=""' 'BR2_PACKAGE_FFMPEG_PROTOCOLS=""' 'BR2_PACKAGE_FFMPEG_FILTERS=""' \
  'BR2_PACKAGE_FFMPEG_EXTRACONF="--disable-network"'
! grep -qE '^BR2_PACKAGE_FFMPEG_(GPL|NONFREE|FFMPEG|FFPLAY|FFPROBE|POSTPROC|XCBGRAB)=y' "$car" || fail "a GPL, non-free or CLI part is on"
echo "ok $t"

t=ffmpeg_decoder_allowlist_exact # R162, Tasks 9 and 16, R115: the audio formats' decoders, the common video ones (H.264,
# HEVC, MPEG-4 ASP, MPEG-1/2, VP8, VP9), and APE's demuxer, nothing else: no VC-1/WMV, Flash or MS-MPEG4 (R115, the
# system partition's 32 MiB); H.263 comes with MPEG-4 ASP (FFmpeg's mpeg4 decoder selects it); AV1 waits for dav1d
has "$car" 'BR2_PACKAGE_FFMPEG_DECODERS="aac aac_latm mp3float mp3 mp2float alac flac ape wmav1 wmav2 wmapro wmalossless ac3 eac3 dca opus h264 hevc mpeg4 mpeg1video mpeg2video vp8 vp9"' \
  'BR2_PACKAGE_FFMPEG_DEMUXERS="ape"'
[ "$(grep -c '^BR2_PACKAGE_FFMPEG_DE\(CODERS\|MUXERS\)=' "$car")" = 2 ] || fail "more than one decoder or demuxer list"
echo "ok $t"

t=check_config_allows_named_plugins_only # spec 7.10: a plugin the defconfig doesn't name fails check-config, M6's too
{ cat "$car"; echo BR2_PACKAGE_GST1_PLUGINS_UGLY_PLUGIN_REALMEDIA=y; } >"$tmp/extra"
! sh $board/check-config.sh "$car" "$tmp/extra" >"$tmp/out" 2>&1 || fail "an unnamed ugly plugin passes"
grep -q 'GStreamer plugins on by default: BR2_PACKAGE_GST1_PLUGINS_UGLY_PLUGIN_REALMEDIA=y' "$tmp/out" || fail "$(cat "$tmp/out")"
sh $board/check-config.sh "$car" "$car" >"$tmp/out" 2>&1 || fail "the defconfig's own plugins fail: $(cat "$tmp/out")"
echo "ok $t"

t=squashfs_root_no_remount_rw
has "$car" BR2_TARGET_ROOTFS_SQUASHFS=y BR2_TARGET_ROOTFS_SQUASHFS4_LZ4=y \
  '# BR2_TARGET_GENERIC_REMOUNT_ROOTFS_RW is not set' '# BR2_TARGET_ROOTFS_EXT2 is not set' BR2_INIT_BUSYBOX=y
echo "ok $t"

t=br_sh_uses_named_volume
grep -qF -- '-v "${ONEAUTO_BR_VOLUME:-oneauto-br}:/build"' "$br" || fail "br.sh does not use the oneauto-br volume (overridable)"
grep -qF -- 'rev-parse --path-format=absolute --git-common-dir); gitdir=(-v "$c:$c:ro")' "$br" || fail "br.sh does not mount a worktree's git dir"
grep -qF -- '/buildroot:/src/buildroot:ro' "$br" || fail "the external tree is not mounted read-only"
grep -qF 'BR2_EXTERNAL=/src/buildroot' "$br" || fail "no BR2_EXTERNAL"
grep -qF '/build/out-' "$br" || fail "no /build/out-car and /build/out-dev"
grep -q 'case-insensitive' "$br" || fail "build does not refuse a bind-mounted (case-insensitive) O="
echo "ok $t"

t=br_check_denies_network_in_car # R79(a)
chk() { sh $board/check-config.sh "$@" >"$tmp/out" 2>&1; }
echo BR2_PACKAGE_ALSA_LIB=y >"$tmp/clean"
chk /dev/null "$tmp/clean" car || fail "clean car .config rejected: $(cat "$tmp/out")"
for l in BR2_PACKAGE_WPA_SUPPLICANT_CLI=y \
  BR2_PACKAGE_DROPBEAR=y BR2_PACKAGE_OPENSSH=y BR2_PACKAGE_DHCPCD=y BR2_PACKAGE_IFUPDOWN=y BR2_PACKAGE_IFUPDOWN_SCRIPTS=y \
  BR2_PACKAGE_AVAHI=y BR2_TARGET_GENERIC_GETTY=y BR2_TARGET_ENABLE_ROOT_LOGIN=y 'BR2_SYSTEM_DHCP="eth0"'; do
  echo "$l" >"$tmp/bad"
  ! chk /dev/null "$tmp/bad" car || fail "car check accepts $l"
  chk /dev/null "$tmp/bad" dev || fail "dev check rejects $l: $(cat "$tmp/out")"
done
echo 'BR2_SYSTEM_DHCP=""' >"$tmp/nodhcp"
chk /dev/null "$tmp/nodhcp" car || fail "empty BR2_SYSTEM_DHCP rejected"
# Kconfig drops unknown symbols and unmet dependencies quietly: a wanted line missing from .config fails.
grep -vx BR2_TARGET_ROOTFS_SQUASHFS4_LZ4=y "$car" >"$tmp/dropped"
! chk "$car" "$tmp/dropped" || fail "a dropped symbol passes"
{ cat "$car"; echo BR2_TARGET_GENERIC_REMOUNT_ROOTFS_RW=y; } >"$tmp/unset"
! chk "$car" "$tmp/unset" || fail "a symbol that should be unset passes"
echo "ok $t"

t=car_packages_pinned # R79a: br.sh config compares Buildroot's PACKAGES (less host-*) with this list
pk=$board/car-packages.txt
[ -f $pk ] || fail "$pk missing"
grep -v '^#' $pk >"$tmp/pk"
LC_ALL=C sort -uc "$tmp/pk" || fail "$pk is not sorted and unique"
! grep -qE '^host-|[[:space:]]' "$tmp/pk" || fail "$pk has a host package or a space"
has "$tmp/pk" linux linux-headers rpi-firmware busybox glibc gstreamer1 gst1-plugins-base gst1-plugins-good gst1-plugins-bad \
  alsa-lib fontconfig dejavu
! grep -qE 'dropbear|openssh|ifupdown|dhcp|alsa-utils|evtest|libdrm' "$tmp/pk" || fail "$pk has a dev-image package"
# N-1: wpa_supplicant is the car's now (the network helper's), not only dev's.
grep -qF 'printvars VARS=PACKAGES' "$br" || fail "br.sh config does not list the car packages"
grep -qF '"$board/car-packages.txt" | diff -u - "$out/packages.txt"' "$br" || fail "br.sh config does not compare them with $pk"
echo "ok $t"

t=car_has_exfatprogs # R145, R146: mkfs.exfat for the card's p4, in both images
has "$car" BR2_PACKAGE_EXFATPROGS=y
grep -qx exfatprogs $board/car-packages.txt || fail "car-packages.txt lacks exfatprogs"
echo "ok $t"

t=car_has_fsck_fat_only # M16 (cameras review): fsck.fat before the dashcam's FAT drive is mounted read-write; nothing else of dosfstools
has "$car" BR2_PACKAGE_DOSFSTOOLS=y BR2_PACKAGE_DOSFSTOOLS_FSCK_FAT=y '# BR2_PACKAGE_DOSFSTOOLS_MKFS_FAT is not set' '# BR2_PACKAGE_DOSFSTOOLS_FATLABEL is not set'
grep -qx dosfstools $board/car-packages.txt || fail "car-packages.txt lacks dosfstools"
echo "ok $t"

t=dev_defconfig_merge # R79(b): the awk br.sh config dev runs, on the real files
before=$(cksum <"$car")
awk -f $board/merge-fragment.awk "$car" "$dev" >"$tmp/dev_defconfig"
[ "$(cksum <"$car")" = "$before" ] || fail "the merge changed $car"
has "$tmp/dev_defconfig" BR2_TARGET_GENERIC_GETTY=y BR2_TARGET_ENABLE_ROOT_LOGIN=y BR2_PACKAGE_DROPBEAR=y \
  BR2_PACKAGE_IFUPDOWN_SCRIPTS=y 'BR2_SYSTEM_DHCP="eth0"' BR2_PACKAGE_GSTREAMER1_INSTALL_TOOLS=y BR2_PACKAGE_ALSA_LIB=y
dups=$(sed -nE 's/^(# )?(BR2_[A-Za-z0-9_]+)(=.*| is not set)$/\2/p' "$tmp/dev_defconfig" | sort | uniq -d)
[ -z "$dups" ] || fail "symbols set twice: $dups"
# An =y fragment line replaces the car's "is not set" line, and the reverse.
! grep -qxF '# BR2_TARGET_GENERIC_GETTY is not set' "$tmp/dev_defconfig" || fail "car getty line kept"
echo '# BR2_PACKAGE_ALSA_LIB is not set' >"$tmp/frag"
awk -f $board/merge-fragment.awk "$car" "$tmp/frag" >"$tmp/merged"
has "$tmp/merged" '# BR2_PACKAGE_ALSA_LIB is not set'
! grep -qx BR2_PACKAGE_ALSA_LIB=y "$tmp/merged" || fail "car ALSA_LIB=y kept"
grep -q merge-fragment.awk "$br" || fail "br.sh config dev does not use merge-fragment.awk"
echo "ok $t"

t=kernel_pinned_to_pi_os_commit # R70
has "$car" BR2_LINUX_KERNEL=y BR2_LINUX_KERNEL_CUSTOM_TARBALL=y \
  "BR2_LINUX_KERNEL_CUSTOM_TARBALL_LOCATION=\"\$(call github,raspberrypi,linux,$kver)/linux-$kver.tar.gz\"" \
  'BR2_LINUX_KERNEL_DEFCONFIG="bcm2711"' \
  'BR2_LINUX_KERNEL_CONFIG_FRAGMENT_FILES="$(BR2_EXTERNAL_ONEAUTO_PATH)/board/oneauto/linux.fragment"' \
  BR2_LINUX_KERNEL_IMAGE=y 'BR2_LINUX_KERNEL_INTREE_DTS_NAME="broadcom/bcm2711-rpi-4-b"' \
  BR2_PACKAGE_HOST_LINUX_HEADERS_CUSTOM_6_12=y \
  'BR2_GLOBAL_PATCH_DIR="$(BR2_EXTERNAL_ONEAUTO_PATH)/board/oneauto/patches"' BR2_DOWNLOAD_FORCE_CHECK_HASHES=y \
  BR2_PACKAGE_RPI_FIRMWARE=y BR2_PACKAGE_RPI_FIRMWARE_VARIANT_PI4=y \
  'BR2_PACKAGE_RPI_FIRMWARE_CONFIG_FILE="$(BR2_EXTERNAL_ONEAUTO_PATH)/board/oneauto/config.txt"' \
  'BR2_PACKAGE_RPI_FIRMWARE_CMDLINE_FILE=""' \
  'BR2_PACKAGE_OVERRIDE_FILE="$(BR2_EXTERNAL_ONEAUTO_PATH)/board/oneauto/pins.mk"'
for h in linux/linux.hash linux-headers/linux-headers.hash; do
  grep -qxE "sha256  [0-9a-f]{64}  linux-$kver\.tar\.gz" $board/patches/$h || fail "no tarball sha256 in $h"
done
[ "$(grep ^sha256 $board/patches/linux/linux.hash)" = "$(grep ^sha256 $board/patches/linux-headers/linux-headers.hash)" ] || fail "kernel and headers hashes differ"
# legal-info (R75): the pinned tree's licence files, and only our hash files for the kernel (Buildroot's own hold its
# stock kernels' GPL-2.0 text).
for h in linux/linux.hash linux-headers/linux-headers.hash; do
  for l in COPYING LICENSES/preferred/GPL-2.0 LICENSES/exceptions/Linux-syscall-note; do
    grep -qxE "sha256  [0-9a-f]{64}  $l" $board/patches/$h || fail "no $l sha256 in $h"
  done
done
has buildroot/external.mk 'LINUX_HASH_FILES = $(BR2_EXTERNAL_ONEAUTO_PATH)/board/oneauto/patches/linux/linux.hash' \
  'LINUX_HEADERS_HASH_FILES = $(BR2_EXTERNAL_ONEAUTO_PATH)/board/oneauto/patches/linux-headers/linux-headers.hash'
grep -qx "override RPI_FIRMWARE_VERSION = $fwver" $board/pins.mk || fail "rpi-firmware not pinned to $fwver"
grep -qxE "sha256  [0-9a-f]{64}  rpi-firmware-$fwver\.tar\.gz" $board/patches/rpi-firmware/rpi-firmware.hash || fail "no firmware sha256"
grep -qxE "sha256  [0-9a-f]{64}  boot/LICENCE\.broadcom" $board/patches/rpi-firmware/rpi-firmware.hash || fail "no licence sha256"
# BusyBox modprobe loads the radio modules (R111), so no kmod or xz (research §5.3); Task 1's placeholders are gone.
! grep -qE '^BR2_PACKAGE_(HOST_)?(KMOD|XZ)' "$car" || fail "kmod or xz still in $car"
! grep -q 'TODO(T2)' "$car" || fail "TODO(T2) left in $car"
grep -qF 'PACKAGES_LINUX_CONFIG_FIXUPS += $(ONEAUTO_LINUX_ONLY_RADIO_MODULES)$(sep)' buildroot/external.mk || fail "no kernel fixup"
echo "ok $t"

t=kernel_fragment_builtin_drivers # research §2.2, §2.5
has "$frag" '# CONFIG_VT is not set' \
  CONFIG_DRM=y CONFIG_DRM_VC4=y CONFIG_I2C_BRCMSTB=y CONFIG_MEDIA_CEC_SUPPORT=y CONFIG_CEC_CORE=y CONFIG_DRM_VC4_HDMI_CEC=y '# CONFIG_DRM_V3D is not set' CONFIG_SENSORS_RASPBERRYPI_HWMON=y \
  CONFIG_MEDIA_SUPPORT=y CONFIG_MEDIA_CONTROLLER=y CONFIG_VIDEO_DEV=y CONFIG_VIDEO_CODEC_BCM2835=y \
  CONFIG_BCM2835_VCHIQ=y CONFIG_BCM2835_VCHIQ_MMAL=y CONFIG_BCM_VC_SM_CMA=y \
  '# CONFIG_VIDEO_BCM2835 is not set' \
  '# CONFIG_VIDEO_BCM2835_UNICAM_LEGACY is not set' \
  CONFIG_SND=y CONFIG_SND_SOC=y CONFIG_SND_BCM2835=y CONFIG_SND_USB_AUDIO=y \
  CONFIG_PCIE_BRCMSTB=y CONFIG_USB_XHCI_HCD=y CONFIG_USB_XHCI_PCI=y CONFIG_RESET_RASPBERRYPI=y \
  CONFIG_HID_GENERIC=y CONFIG_USB_HID=y CONFIG_HID_MULTITOUCH=y CONFIG_INPUT_EVDEV=y \
  CONFIG_DMABUF_HEAPS=y CONFIG_DMABUF_HEAPS_CMA=y \
  CONFIG_SQUASHFS=y CONFIG_SQUASHFS_LZ4=y CONFIG_EXT4_FS=y CONFIG_DEVTMPFS=y CONFIG_DEVTMPFS_MOUNT=y
has "$frag" CONFIG_SENSORS_GPIO_FAN=m # the optional fan (docs/user/fan-wiring.md): a late module, with config.txt's commented overlay
grep -q '^#dtoverlay=gpio-fan,gpiopin=24,temp=60000$' $board/config.txt || fail "config.txt lacks the gpio-fan overlay line (commented)"
grep -qxE 'CONFIG_LOCALVERSION="-[a-z0-9]+"' "$frag" || fail "no fixed CONFIG_LOCALVERSION"
grep -q 'check-kernel)' "$br" || fail "no br.sh check-kernel"
grep -q 'make -C "$src" O="$out" linux rpi-firmware' "$br" || fail "br.sh check-kernel does not build the kernel"
grep -qF 'tools/br-dt-audit.sh "$out" "$cfgtxt"' "$br" || fail "br.sh check-kernel does not run the DT audit"
grep -q 'printvars VARS=RPI_FIRMWARE_VERSION' "$br" || fail "br.sh config does not check the firmware pin took"
echo "ok $t"

t=kernel_fragment_drops_unused_builtins # m4c K1: bcm2711_defconfig's =y drivers OneAuto never uses
# USB storage and SCSI came back as M6's late modules (kernel_media_drivers_are_modules), USB capture as 0.12's (the
# reverse camera: CONFIG_MEDIA_USB_SUPPORT=y, its drivers late modules, no DVB core).
for c in VIRTUALIZATION NFS_FS NFSD IP_PNP F2FS_FS MD BLK_DEV_NVME USB_DWC3 USB_USBNET \
  USB_LAN78XX ANDROID_BINDER_IPC RC_CORE MEDIA_PCI_SUPPORT INPUT_JOYSTICK BCMGENET DVB_CORE; do
  has "$frag" "# CONFIG_$c is not set"
done
# Any touch panel stays. Ethernet is the dev image's only (its 0.19 s synchronous probe is off the car's boot).
! grep -qE '^# CONFIG_(INPUT_TOUCHSCREEN|USB_DWC2|USB_GADGET|HID_MULTITOUCH) is not set' "$frag" || fail "$frag drops a driver that stays"
has $board/linux-dev.fragment CONFIG_BCMGENET=y
echo "ok $t"

t=config_txt_fast_boot # R70, research §1.4
cfg=$board/config.txt
# sect FILE SECTION: the settings under [SECTION]; [all] includes those before any section.
sect() { awk -v want="$2" '/^\[/ { s = $0; next } NF && !/^#/ && (s == want || (want == "[all]" && s == ""))' "$1"; }
[ "$(sect $cfg '[pi4]')" = "$(sect legacy/image/config.txt.append '[pi4]')" ] || fail "[pi4] overclock differs from legacy/image/config.txt.append"
sect $cfg '[all]' >"$tmp/all"
# Phase 1's keys, except kernel=, which names Buildroot's uncompressed Image.
missing=$(sect legacy/image/config.txt.append '[all]' | sed 's/^kernel=kernel8\.img$/kernel=Image/' | grep -vxF -f "$tmp/all" || true)
[ -z "$missing" ] || fail "phase-1 keys missing from $cfg: $missing"
# vc4-kms-v3d-pi4 is what overlay_map.dtb maps vc4-kms-v3d to on a Pi 4; no cma- parameter keeps Pi OS's 508 MiB.
for l in dtoverlay=vc4-kms-v3d-pi4 kernel=Image arm_64bit=1 auto_initramfs=0 device_tree=bcm2711-rpi-4-b.dtb dtparam=audio=on \
  disable_fw_kms_setup=1 max_framebuffers=0 hdmi_ignore_hotplug=1; do
  grep -qxF "$l" "$tmp/all" || fail "$cfg lacks $l"
done
! grep -q 'cma' $cfg || fail "$cfg changes the CMA size"
# F1: the firmware drives no HDMI (one monitor lock, at vc4's modeset); the legacy hdmi_* keys do nothing under KMS.
# H-1: but one keeps the firmware off HDMI altogether: hdmi_ignore_hotplug=1, the only hdmi_ key allowed.
! grep -E '^(hdmi_|max_framebuffers=[^0])' $cfg | grep -vxF hdmi_ignore_hotplug=1 | grep -q . ||
  fail "$cfg has the firmware drive HDMI, or a legacy hdmi_ key"
echo "ok $t"

t=cmdline_car
# R116: root A is p6, the second logical partition in p2 (genimage.cfg).
# S-M6: the hardening sysctls, set by the kernel itself before init (sysctl.*: no process, nothing before the first
# frame; a dotted word is never passed on to init's environment).
[ "$(cat $board/cmdline.txt)" = "root=PARTUUID=$sig-06 rootfstype=squashfs ro rootwait panic=5 quiet loglevel=0 sysctl.kernel.kptr_restrict=2 sysctl.kernel.dmesg_restrict=1 sysctl.kernel.unprivileged_bpf_disabled=1 sysctl.kernel.perf_event_paranoid=2 sysctl.kernel.io_uring_disabled=2 sysctl.fs.protected_symlinks=1 sysctl.fs.protected_hardlinks=1 sysctl.fs.protected_fifos=2 sysctl.fs.protected_regular=2" ] || fail "car cmdline: $(cat $board/cmdline.txt)"
# post-image.sh writes cmdline.txt; the dev image (BR2_ROOTFS_POST_SCRIPT_ARGS="dev") adds the serial console.
has "$dev" 'BR2_ROOTFS_POST_SCRIPT_ARGS="dev"'
mkdir -p "$tmp/br/support/scripts" "$tmp/img/rpi-eeprom" "$tmp/img/rpi-firmware/overlays" "$tmp/host/bin"
head -c 65536 /dev/urandom >"$tmp/img/Image"
# N-2: what post-image.sh puts in slot A's directory: the DTB and every overlay config.txt names (stand-ins).
echo dtb >"$tmp/img/bcm2711-rpi-4-b.dtb"
sed -nE 's/^#?dtoverlay=([^,]+).*/\1/p' $board/config.txt $board/config-dev.txt | while read -r o; do echo "$o" >"$tmp/img/rpi-firmware/overlays/$o.dtbo"; done
printf '#!/bin/sh\necho "$@" >"$BINARIES_DIR/genimage.args"\n' >"$tmp/br/support/scripts/genimage.sh"
# rpi-eeprom (R83), stand-ins: an "image" is its config's text. rpi-eeprom-config IMG --out F writes it to F, and
# with --config C --timestamp T it writes C, recording T; the digest records its arguments and SOURCE_DATE_EPOCH.
e=$tmp/img/rpi-eeprom
printf '[all]\nBOOT_UART=0\nWAKE_ON_GPIO=1\nPOWER_OFF_ON_HALT=0\nNET_INSTALL_AT_POWER_ON=1\n' >"$e/pieeprom.bin"
printf '#!/bin/sh\nexec sh "$@"\n' >"$tmp/host/bin/python3"
# dtc ... -o OUT IN: records its arguments, copies IN.
printf '#!/bin/sh\necho "$*" >"$BINARIES_DIR/dtc.args"\nwhile [ "$1" != -o ]; do shift; done; cp "$3" "$2"\n' >"$tmp/host/bin/dtc"
chmod +x "$tmp/host/bin/dtc"
cat >"$e/rpi-eeprom-config" <<'EOF'
c= ts= o=
while [ $# -gt 1 ]; do case $1 in --config) c=$2 ;; --timestamp) ts=$2 ;; --out) o=$2 ;; esac; shift 2; done
if [ -n "$c" ]; then grep -v "^${DROP:-none}=" "$c" >"$o"; echo "$ts" >"$o.ts"; else cp "$1" "$o"; fi
EOF
printf 'echo "$* ts=$SOURCE_DATE_EPOCH" >"$(dirname "$0")/digest.args"\n' >"$e/rpi-eeprom-digest"
chmod +x "$tmp/br/support/scripts/genimage.sh" "$tmp/host/bin/python3"
for p in car dev; do
  args=("$tmp/img"); [ $p = car ] || args+=("$p")
  # An output's config.txt from an earlier build: post-image.sh puts the board's in its place.
  echo dtoverlay=disable-bt >"$tmp/img/rpi-firmware/config.txt"
  (cd "$tmp/br" && BINARIES_DIR="$tmp/img" HOST_DIR="$tmp/host" sh "$OLDPWD/$board/post-image.sh" "${args[@]}") ||
    fail "post-image.sh $p failed"
  [ "$(wc -l <"$tmp/img/cmdline.txt")" -eq 1 ] || fail "$p cmdline.txt is not one line"
  g=$tmp/img/genimage.cfg
  grep -qxF -- "-c $g" "$tmp/img/genimage.args" || fail "post-image.sh $p does not run genimage on $g: $(cat "$tmp/img/genimage.args")"
  cp "$g" "$tmp/genimage.$p" && cp "$tmp/img/boot-sector.txt" "$tmp/sector.$p" && (cd "$tmp/img/slot" && find . -type f | sort) >"$tmp/slot.$p"
  cp "$tmp/img/slot/config.txt" "$tmp/slot-config.$p"
  cmp -s "$tmp/img/slot/cmdline.txt" "$tmp/img/cmdline.txt" || fail "slot A's cmdline.txt is not p1's"
  cp "$tmp/img/cmdline.txt" "$tmp/cmdline.$p"
  cp "$tmp/img/rpi-firmware/config.txt" "$tmp/config.$p"
done
# m4c F2: Image.gz is the raw Image, gzipped; config.txt still boots the raw one.
gzip -dc "$tmp/img/Image.gz" | cmp -s - "$tmp/img/Image" || fail "Image.gz is not the Image gzipped"
[ "$(sed -n 's/^kernel=//p' $board/config.txt)" = Image ] || fail "config.txt does not boot the raw Image"
cmp -s "$tmp/config.car" $board/config.txt || fail "the car's config.txt is not the board's"
# R136: the board's own overlay, compiled into the firmware's overlays for p1 (genimage.cfg).
[ "$(cat "$tmp/img/dtc.args")" = "-@ -q -I dts -O dtb -o $tmp/img/rpi-firmware/overlays/oneauto-mmcnr.dtbo $PWD/$board/oneauto-mmcnr.dtso" ] ||
  fail "post-image.sh compiled: $(cat "$tmp/img/dtc.args")"
cmp -s "$tmp/img/rpi-firmware/overlays/oneauto-mmcnr.dtbo" $board/oneauto-mmcnr.dtso || fail "no oneauto-mmcnr.dtbo"
[ "$(cat "$tmp/cmdline.car")" = "$(cat $board/cmdline.txt)" ] || fail "car cmdline.txt: $(cat "$tmp/cmdline.car")"
echo "ok $t"

t=dev_console_on_ttyS0 # R127: Bluetooth has the PL011, so dev's serial console is the mini UART on GPIO 14/15
[ "$(diff $board/config.txt "$tmp/config.dev" | grep '^[<>]')" = "$(printf '> [all]\n> enable_uart=1\n> dtoverlay=dwc2,dr_mode=peripheral')" ] ||
  fail "dev config.txt: $(diff $board/config.txt "$tmp/config.dev")"
[ "$(cat "$tmp/cmdline.dev")" = "$(cat $board/cmdline.txt) console=ttyS0,115200" ] || fail "dev cmdline.txt: $(cat "$tmp/cmdline.dev")"
# br.sh build runs post-image.sh twice on one config.txt.
(cd "$tmp/br" && BINARIES_DIR="$tmp/img" HOST_DIR="$tmp/host" sh "$OLDPWD/$board/post-image.sh" "$tmp/img" dev) || fail "post-image.sh dev again"
cmp -s "$tmp/img/rpi-firmware/config.txt" "$tmp/config.dev" || fail "a second post-image.sh dev changed config.txt"
# B7: a command line past the firmware's 511 bytes fails the build (a copy of the board with a long cmdline.txt).
mkdir -p "$tmp/board2" && cp $board/{post-image.sh,config.txt,config-dev.txt,genimage.cfg,oneauto-mmcnr.dtso} "$tmp/board2/"
{ cat $board/cmdline.txt; printf ' x=%0500d\n' 0; } | tr -d '\n' >"$tmp/board2/cmdline.txt"
! (cd "$tmp/br" && BINARIES_DIR="$tmp/img" HOST_DIR="$tmp/host" sh "$tmp/board2/post-image.sh" "$tmp/img") >"$tmp/out" 2>&1 || fail "a 500+ byte cmdline.txt passes post-image.sh"
grep -q 'the firmware stops at 511' "$tmp/out" || fail "$(cat "$tmp/out")"
# The getty follows the kernel console: ttyS0 on the Pi, ttyAMA0 in QEMU (qemu-smoke.sh's console= comes last).
has $board/inittab.dev 'console::respawn:/sbin/getty -L console 115200 vt100'
! grep -qE '^[^#]*getty.*ttyAMA0' $board/inittab.dev || fail "inittab.dev still has a getty on ttyAMA0"
echo "ok $t"

t=eeprom_update_merge # R83: the release's config less R59's keys, then R59's, as legacy/image/m4-tune.sh does
[ "$(cat "$e/boot.conf")" = "$(printf '%s\n' '[all]' BOOT_UART=0 WAKE_ON_GPIO=1 POWER_OFF_ON_HALT=0 '[all]' BOOT_ORDER=0xf1 \
  NET_INSTALL_ENABLED=0 NET_INSTALL_AT_POWER_ON=0 ENABLE_SELF_UPDATE=0 FREEZE_VERSION=1 DISABLE_HDMI=1)" ] || fail "boot.conf: $(cat "$e/boot.conf")"
cmp -s "$e/boot.conf" "$e/pieeprom.upd" || fail "pieeprom.upd was not made from boot.conf"
# The image's timestamp and the .sig's are one, as rpi-eeprom-update writes them.
[ "$(cat "$e/digest.args")" = "-c 2711 -i $e/pieeprom.upd -o $e/pieeprom.sig ts=$(cat "$e/pieeprom.upd.ts")" ] ||
  fail "rpi-eeprom-digest: $(cat "$e/digest.args"), timestamp $(cat "$e/pieeprom.upd.ts")"
# The read-back fails the build when a setting did not reach the image.
! (cd "$tmp/br" && DROP=FREEZE_VERSION BINARIES_DIR="$tmp/img" HOST_DIR="$tmp/host" sh "$OLDPWD/$board/post-image.sh" "$tmp/img") \
  >"$tmp/out" 2>&1 || fail "an image without FREEZE_VERSION=1 passes"
grep -q 'pieeprom.upd lacks FREEZE_VERSION=1' "$tmp/out" || fail "$(cat "$tmp/out")"
echo "ok $t"

t=genimage_ab_layout # R72, R116
g=$board/genimage.cfg
grep -qE "^[[:space:]]*disk-signature = 0x$sig$" $g || fail "no disk-signature 0x$sig"
# N-2 (docs/design/ota-design.md §3): p1's top level holds the shared firmware pair, the two one-sector boot files and R83's
# bootloader update, and no kernel; post-image.sh adds slot A's directory: the kernel and DTB config.txt names,
# overlays/README, every overlay config.txt names (on, or commented out as an owner option), cmdline.txt and config.txt.
got=$(sed -nE 's/^[[:space:]]*file ([^ ]+) \{.*/\1/p' $g | sort | tr '\n' ' ')
[ "$got" = "config.txt fixup4.dat pieeprom.sig pieeprom.upd recovery.bin start4.elf tryboot.txt " ] || fail "p1 files: $got"
grep -qE '^[[:space:]]*file (config|tryboot)\.txt \{ image = "boot-sector.txt" \}$' $g || fail "config.txt and tryboot.txt are not the sector"
for p in car dev; do
  c=$board/config.txt; [ $p = car ] || c="$c $board/config-dev.txt"
  # shellcheck disable=SC2086  # one or two files
  want=$( { printf '%s\n' ./Image ./bcm2711-rpi-4-b.dtb ./cmdline.txt ./config.txt ./overlays/README
    sed -nE 's#^\#?dtoverlay=([^,]+).*#./overlays/\1.dtbo#p' $c; } | sort -u)
  [ "$(cat "$tmp/slot.$p")" = "$want" ] || fail "$p slot A: $(cat "$tmp/slot.$p")"
  got=$(sed -nE 's/^[[:space:]]*file (a\/[^ ]+) \{ image = "slot\/(.*)" \}$/\1 \2/p' "$tmp/genimage.$p" | awk '"a/" $2 != $1 { print "mismatch" } { print $1 }' | sort)
  [ "$got" = "$(sed 's|^\./|a/|' "$tmp/slot.$p" | sort)" ] || fail "$p genimage a/ files: $got"
  # The sector: [all], os_prefix=a/, then config.txt without comments or blank lines, newlines to 512 bytes; the same
  # bytes slots::boot_sector makes (crates/oneauto-update, tests/slots.rs).
  [ "$(wc -c <"$tmp/sector.$p")" = 512 ] || fail "$p's boot sector is $(wc -c <"$tmp/sector.$p") bytes"
  # shellcheck disable=SC2086
  [ "$(tr -s '\n' <"$tmp/sector.$p")" = "$(printf '[all]\nos_prefix=a/\n'; cat $c | sed 's/[[:space:]]*$//' | grep -v -e '^$' -e '^#')" ] ||
    fail "$p's boot sector: $(cat "$tmp/sector.$p")"
  # H-1 on the OTA layout: the sector is p1's config.txt and tryboot.txt both (genimage, above; the updater writes a
  # new slot's from its a/config.txt), so each keeps the firmware off HDMI, with no other hdmi_ key.
  for f in "$tmp/sector.$p" "$tmp/slot-config.$p"; do
    [ "$(grep -E '^hdmi_' "$f")" = hdmi_ignore_hotplug=1 ] || fail "$p ${f##*/}: hdmi_ lines '$(grep -E '^hdmi_' "$f" | tr '\n' ' ')'"
  done
done
! grep -qE '^[[:space:]]*files[[:space:]]*=' $g || fail "a files = {} list copies whatever is in the directory"
# R116: boot, then data and root A (logical, in the extended p2), then root B (a primary p3); media (p4) comes at
# first boot (oneauto-storage). The image ends after root A's squashfs: no fill and no size, so genimage's file is
# its last written byte, and the entries still describe the whole 2 GiB slots.
[ "$(sed -nE 's/^[[:space:]]*partition ([a-z_]+) \{.*/\1/p' $g | tr '\n' ' ')" = "boot data rootfs rootfs_b " ] || fail "partitions are not boot, data, rootfs, rootfs_b"
grep -qE '^[[:space:]]*extended-partition = 2$' $g || fail "p2 is not the extended partition"
# An image's own size (one tab in), not its partitions' (two).
size() { awk -v img="$1" '$1 == "image" && $2 == img { in_img = 1 } in_img && /^}/ { exit } in_img && /^\tsize = / { print $3 }' $g; }
psize() { awk -v p="$1" '$1 == "partition" && $2 == p { in_p = 1 } in_p && /^\t}/ { exit } in_p && $1 == "size" { print $3 }' $g; }
pkey() { awk -v p="$1" -v k="$2" '$1 == "partition" && $2 == p { in_p = 1 } in_p && /^\t}/ { exit } in_p && $1 == k { print $3 }' $g; }
[ "$(size boot.vfat)" = 64M ] || fail "p1 is not 64M (room for the debug log)"
[ "$(size data.ext4)" = 128M ] || fail "the data partition is not 128M"
[ "$(psize rootfs)" = 2048M ] || fail "root A is not 2048M: $(psize rootfs)"
[ "$(psize rootfs_b)" = 2048M ] || fail "root B is not 2048M: $(psize rootfs_b)"
[ "$(pkey rootfs_b forced-primary)" = '"true"' ] || fail "root B is not a primary partition"
[ -z "$(pkey rootfs_b image)" ] || fail "root B has an image: the image would not end after root A"
[ -z "$(size sdcard.img)" ] || fail "sdcard.img has a size: genimage would pad it past root A"
! grep -qE '^[[:space:]]*fill = ' $g || fail "sdcard.img is filled: it would write root B's 2 GiB"
grep -qE '^[[:space:]]*align = 4M$' $g || fail "partitions are not 4 MiB aligned"
[ "$(pkey rootfs image)" = '"rootfs.squashfs"' ] || fail "root A is not rootfs.squashfs"
[ "$(pkey data image)" = '"data.ext4"' ] || fail "data is not data.ext4"
grep -qE '^[[:space:]]*ext4 \{' $g || fail "the data partition is not ext4"
grep -qE '^[[:space:]]*label = "oneauto-data"$' $g || fail "the data partition is not labelled oneauto-data"
# genimage's own -E carries root_owner (Task 3's root-owner); an extraargs -E would override it.
! grep -qE '^[[:space:]]*extraargs.*-E' $g || fail "an extraargs -E overrides genimage's root_owner"
echo "ok $t"

t=patches_rebuild_their_package # S-M3: a patch added under an existing output must not be skipped (it applies at extract)
grep -qF 'make -s -C "$src" O="$out" "$p-dirclean"' "$br" || fail "br.sh does not clean a package whose patches changed"
[ "$(sed -n '/^config() {/,/^}/p' "$br" | grep -c '^  patches_fresh$')" = 1 ] || fail "config does not check the patches"
[ "$(sed -n '/^kernel() {/,/^}/p' "$br" | grep -c '^  patches_fresh$')" = 1 ] || fail "kernel does not check the patches"
p=buildroot/board/oneauto/patches/linux/0001-hwmon-raspberrypi-the-throttled-flags-in-sysfs.patch
grep -qF '+static DEVICE_ATTR_RO(throttled);' "$p" || fail "no throttled attribute patch for the kernel"
echo "ok $t"

t=fast_kernel_is_opt_in # docs/design/boot-6s.md: linux-fast.fragment and the fast boot files only when asked for
kf=$board/linux-fast.fragment
[ -f "$kf" ] || fail "no $kf"
! grep -q 'linux-fast' "$car" "$dev" || fail "a defconfig names linux-fast.fragment"
grep -qF '[ "${ONEAUTO_FAST_KERNEL:-0}" != 1 ] || extra_kernel+=(linux-fast.fragment)' "$br" || fail "br.sh adds the fast fragment unconditionally"
grep -qF '[ "${ONEAUTO_FAST_KERNEL:-0}" != 1 ] || sfx=$sfx-fastkernel' "$br" || fail "a fast-kernel build does not use its own output"
grep -qF '[ "${ONEAUTO_FAST_BOOT:-0}" != 1 ] || sfx=$sfx-fastboot' "$br" || fail "a fast-boot build shares the fast-kernel output"
grep -qF 'name=$name$sfx' "$br" || fail "an opt-in build's release would overwrite the default release files"
# Every line is a symbol line or a comment, and no comment names a symbol (merge_config greps comments too).
! grep -vE '^(CONFIG_[A-Z0-9_]+=[ym]|#.*|)$' "$kf" || fail "$kf has a line that is neither a symbol nor a comment"
! grep -E '^#.*CONFIG_' "$kf" | grep -vE '^# CONFIG_[A-Z0-9_]+ is not set$' || fail "a comment in $kf names a symbol"
# It trims; it does not turn off anything the image needs: no symbol it unsets is set by linux.fragment, and it sets none of the
# car's "is not set" lines.
# shellcheck disable=SC2013
for s in $(sed -n 's/^# \(CONFIG_[A-Z0-9_]*\) is not set$/\1/p' "$kf"); do ! grep -q "^$s=" "$frag" || fail "linux.fragment sets $s, which linux-fast.fragment unsets"; done
# shellcheck disable=SC2013
for s in $(sed -n 's/^\(CONFIG_[A-Z0-9_]*\)=.*/\1/p' "$kf"); do ! grep -q "^# $s is not set" "$frag" || fail "linux-fast.fragment sets $s, which linux.fragment unsets"; done
for s in CONFIG_MODULES CONFIG_DRM_VC4 CONFIG_SND_BCM2835 CONFIG_SQUASHFS CONFIG_EXT4_FS CONFIG_USB_XHCI_HCD CONFIG_BCM2835_WDT CONFIG_SECCOMP CONFIG_NET CONFIG_INET CONFIG_UNIX CONFIG_BT; do
  ! grep -q "^# $s is not set" "$kf" || fail "linux-fast.fragment turns off $s"
done
awk -f $board/merge-fragment.awk "$frag" "$kf" >"$tmp/kfast"
has "$tmp/kfast" CONFIG_CC_OPTIMIZE_FOR_SIZE=y '# CONFIG_COMPAT is not set' CONFIG_DRM_VC4=y CONFIG_MODULES=y
sh $board/check-config.sh "$tmp/kfast" "$tmp/kfast" >"$tmp/out" 2>&1 || fail "the merged fast fragment contradicts itself: $(cat "$tmp/out")"
# post-image.sh: the fast boot lines are inside the switch, and the default boot files carry none of them.
grep -qF 'if [ "${ONEAUTO_FAST_BOOT:-0}" = 1 ]; then' $board/post-image.sh || fail "post-image.sh has no ONEAUTO_FAST_BOOT switch"
! grep -q 'Image.gz\|rcupdate' $board/config.txt $board/cmdline.txt || fail "the default boot files carry the fast profile"
echo "ok $t"

t=gpu_is_opt_in # docs/design/boot-6s.md section 7: no Mesa, EGL or GPU kernel driver in the default or dev image
gf=buildroot/configs/oneauto_gpu.fragment
# shellcheck disable=SC2015
[ -f "$gf" ] && [ -f $board/linux-gpu.fragment ] || fail "no GPU fragments"
! grep -qE '^BR2_PACKAGE_(MESA3D|LIBGBM|LIBEGL|LIBGLES|LIBGL|LIBGLVND|LIBDRM_V3D|WAYLAND)[A-Z0-9_]*=' "$car" "$dev" || fail "the car or dev defconfig has a GPU package"
! grep -q 'oneauto_gpu\|linux-gpu' "$car" "$dev" || fail "a defconfig names the GPU fragments"
has "$gf" BR2_PACKAGE_MESA3D=y BR2_PACKAGE_MESA3D_GALLIUM_DRIVER_V3D=y BR2_PACKAGE_MESA3D_GALLIUM_DRIVER_VC4=y BR2_PACKAGE_MESA3D_OPENGL_EGL=y BR2_PACKAGE_MESA3D_OPENGL_ES=y
has $board/linux-gpu.fragment CONFIG_DRM_V3D=y
has "$frag" '# CONFIG_DRM_V3D is not set'
grep -qF '[ "${ONEAUTO_GPU:-0}" != 1 ] || extra_kernel+=(linux-gpu.fragment)' "$br" || fail "br.sh adds the GPU kernel fragment unconditionally"
grep -qF '[ "${ONEAUTO_GPU:-0}" != 1 ] || sfx=$sfx-gpu' "$br" || fail "a GPU build does not use its own output"
# The merged GPU defconfig is the car's plus Mesa, and still passes the car denylist.
awk -f $board/merge-fragment.awk "$car" "$gf" >"$tmp/gpudef"
sh $board/check-config.sh "$tmp/gpudef" "$tmp/gpudef" car >"$tmp/out" 2>&1 || fail "the GPU defconfig breaks the car rules: $(cat "$tmp/out")"
echo "ok $t"
