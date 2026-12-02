#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests tools/br-dt-audit.sh (R81) on a stand-in Buildroot output: a small kernel tree, a .config, and dtc/fdtoverlay
# stubs that pass the DTS through. No Buildroot needed (tools/ci-shell.sh); br.sh check-kernel runs the real one.
# shellcheck disable=SC2016  # the Makefile lines hold Make's $(...) literally
set -euo pipefail
cd "$(dirname "$0")/.."
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
t=setup
fail() { echo "FAIL $t: $*" >&2; exit 1; }
out=$tmp/out k=$tmp/out/build/linux-custom
mkdir -p "$k/scripts/dtc" "$k/drivers/foo" "$k/drivers/bar/core" "$out/images/rpi-firmware/overlays"
# fdtoverlay -i IN -o OUT OVERLAY...: records the overlays, copies IN. dtc ... -o OUT IN: copies IN.
cat >"$k/scripts/dtc/fdtoverlay" <<EOF
#!/bin/sh
shift; in=\$1; shift 2; o=\$1; shift; echo "\$@" >$tmp/overlays; cp "\$in" "\$o"
EOF
printf '#!/bin/sh\nwhile [ "$1" != -o ]; do shift; done; cp "$3" "$2"\n' >"$k/scripts/dtc/dtc"
chmod +x "$k/scripts/dtc/"*
touch "$out/images/rpi-firmware/overlays/"{one,two}.dtbo
printf 'dtoverlay=one\ndtparam=audio=on\ndtoverlay=two,param=1\n[pi4]\narm_freq=2000\n' >"$tmp/config.txt"
# foo is a plain object; bar is a composite, in a subdirectory its parent's Makefile lists.
echo 'obj-$(CONFIG_FOO) += foo.o' >"$k/drivers/foo/Makefile"
echo '{ .compatible = "acme,foo" },' >"$k/drivers/foo/foo.c"
printf 'obj-$(CONFIG_BAR) += bar.o\nbar-objs := core/bar_core.o\n' >"$k/drivers/bar/Makefile"
echo '	.compatible = "acme,bar",' >"$k/drivers/bar/core/bar_core.c"
echo 'quirk("acme,baz");' >"$k/drivers/foo/quirks.c"
printf 'obj-$(CONFIG_FOO) += foo.o\nobj-$(CONFIG_MOD) += mod.o\n' >"$k/drivers/foo/Makefile"
echo '{ .compatible = "acme,mod" },' >"$k/drivers/foo/mod.c"
printf 'CONFIG_FOO=y\nCONFIG_BAR=y\nCONFIG_MOD=y\n' >"$k/.config"
dts() {
  cat <<EOF
/dts-v1/;

/ {
	compatible = "raspberrypi,4-model-b", "brcm,bcm2711";

	soc {
		foo@1 {
			compatible = "acme,foo";
		};

		baz@2 {
			compatible = "acme,baz";
			status = "$1";
		};

		gpiomem {
			compatible = "brcm,bcm2835-gpiomem";
		};

		mmcnr@7e300000 {
			compatible = "acme,mod";
		};
	};

	off {
		status = "disabled";

		baz@3 {
			compatible = "acme,baz";
		};
	};

	bar@4 {
		compatible = "acme,other", "acme,bar";
	};
};
EOF
}
audit() { bash tools/br-dt-audit.sh "$out" "$tmp/config.txt" >"$tmp/log" 2>&1; }

t=builtin_or_allowed_passes
dts disabled >"$out/images/bcm2711-rpi-4-b.dtb"
audit || fail "$(cat "$tmp/log")"
grep -qx 'br-dt-audit: 4 enabled nodes: 3 built in, 0 as modules, 1 allowed, 0 missing a driver' "$tmp/log" || fail "$(cat "$tmp/log")"
grep -q '^allowed | /soc/gpiomem | .*OneAuto uses none' "$tmp/log" || fail "gpiomem not allowed with its reason"
[ "$(cat "$tmp/overlays")" = "$out/images/rpi-firmware/overlays/one.dtbo $out/images/rpi-firmware/overlays/two.dtbo" ] ||
  fail "overlays applied: $(cat "$tmp/overlays")"
echo "ok $t"

t=enabled_node_without_driver_fails
dts okay >"$out/images/bcm2711-rpi-4-b.dtb"
! audit || fail "an enabled node with no driver passes"
grep -qx 'MISSING | /soc/baz@2 | acme,baz | no driver in tree' "$tmp/log" || fail "$(cat "$tmp/log")"
echo "ok $t"

t=module_driver_listed # R111, R136: the radios' nodes may have a module driver, loaded after ui-up; no other node
dts disabled >"$out/images/bcm2711-rpi-4-b.dtb"
printf 'CONFIG_FOO=y\nCONFIG_BAR=y\nCONFIG_MOD=m\n' >"$k/.config"
audit || fail "mmcnr with a module driver fails: $(cat "$tmp/log")"
grep -qE '^module \| /soc/mmcnr@7e300000 \| acme,mod \| drivers/foo/mod.c \| CONFIG_MOD=m \| .*after ui-up' "$tmp/log" || fail "$(cat "$tmp/log")"
grep -qx 'br-dt-audit: 4 enabled nodes: 2 built in, 1 as modules, 1 allowed, 0 missing a driver' "$tmp/log" || fail "$(cat "$tmp/log")"
printf 'CONFIG_FOO=y\nCONFIG_BAR=m\nCONFIG_MOD=y\n' >"$k/.config"
! audit || fail "a boot node whose driver is a module passes"
grep -qx 'MISSING | /bar@4 | acme,bar | drivers/bar/core/bar_core.c | CONFIG_BAR=m (a module)' "$tmp/log" || fail "$(cat "$tmp/log")"
echo "ok $t"

t=board_overlay_compiled # R136: an overlay with a source beside config.txt is the board's, compiled with the kernel's dtc
printf 'CONFIG_FOO=y\nCONFIG_BAR=y\nCONFIG_MOD=y\n' >"$k/.config"
echo '/dts-v1/; /plugin/;' >"$tmp/three.dtso"
printf 'dtoverlay=one\ndtoverlay=three\n' >"$tmp/config3.txt"
bash tools/br-dt-audit.sh "$out" "$tmp/config3.txt" >"$tmp/log" 2>&1 || fail "$(cat "$tmp/log")"
read -r o1 o3 <"$tmp/overlays"
if [ "$o1" != "$out/images/rpi-firmware/overlays/one.dtbo" ] || [ "${o3##*/}" != three.dtbo ] ||
  [ "${o3%/*}" = "$out/images/rpi-firmware/overlays" ]; then fail "overlays applied: $(cat "$tmp/overlays")"; fi
echo "ok $t"

t=driver_not_built_in_fails
dts disabled >"$out/images/bcm2711-rpi-4-b.dtb"
echo 'CONFIG_FOO=y' >"$k/.config"
! audit || fail "a composite driver that is off passes"
grep -qx 'MISSING | /bar@4 | acme,bar | drivers/bar/core/bar_core.c | CONFIG_BAR=n' "$tmp/log" || fail "$(cat "$tmp/log")"
echo "ok $t"

t=dt_audit_hevc_node_has_module_driver # R153: the HEVC decoder's node is a late module's (rpi-hevc-dec), no longer allowed driverless
cat >"$out/images/bcm2711-rpi-4-b.dtb" <<'DTS'
/dts-v1/;

/ {
	compatible = "raspberrypi,4-model-b", "brcm,bcm2711";

	scb {
		codec@7eb10000 {
			compatible = "acme,mod";
		};
	};
};
DTS
printf 'CONFIG_FOO=y\nCONFIG_BAR=y\nCONFIG_MOD=m\n' >"$k/.config"
audit || fail "the HEVC node with a module driver fails: $(cat "$tmp/log")"
grep -qE '^module \| /scb/codec@7eb10000 \| acme,mod \| drivers/foo/mod.c \| CONFIG_MOD=m \| .*rpi-hevc-dec after ui-up' "$tmp/log" ||
  fail "$(cat "$tmp/log")"
printf 'CONFIG_FOO=y\nCONFIG_BAR=y\n' >"$k/.config"
! audit || fail "the HEVC node with no driver passes: it is no longer on the allowed list"
grep -q '^MISSING | /scb/codec@7eb10000 ' "$tmp/log" || fail "$(cat "$tmp/log")"
echo "ok $t"
