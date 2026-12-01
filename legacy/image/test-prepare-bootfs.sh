#!/usr/bin/env bash
# Tests legacy/image/prepare-bootfs.sh against a fake boot partition.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
script="$here/prepare-bootfs.sh"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }

printf 'dtoverlay=vc4-kms-v3d\n[all]\n' > "$tmp/config.txt"
printf 'console=tty1 root=PARTUUID=1234-02 rootwait quiet resize console=serial0,115200 fsck.repair=yes rw\n' > "$tmp/cmdline.txt"
key="ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFakeKeyForTests/with+slashes= test@mac"
printf '%s\n' "$key" > "$tmp/key.pub"

for _ in 1 2; do
  SSH_PUBKEY_FILE="$tmp/key.pub" ONEAUTO_HOSTNAME=oneauto "$script" "$tmp" > /dev/null
done

[ "$(grep -c '^# --- OneAuto ---$' "$tmp/config.txt")" = 1 ] || fail "config.txt block not added exactly once"
# R58: without ' resize' the initramfs never grows p2 to the whole card; nothing else on the line changes.
[ "$(cat "$tmp/cmdline.txt")" = 'console=tty1 root=PARTUUID=1234-02 rootwait quiet fsck.repair=yes rw loglevel=3 logo.nologo vt.global_cursor_default=0' ] || fail "cmdline.txt: $(cat "$tmp/cmdline.txt")"
grep -qF 'mountpoint -q /boot/firmware || mount /boot/firmware || true' "$tmp/user-data" || fail "boot mount in bootcmd lacks || true"
cmp -s "$tmp/oneauto/m4-tune.sh" "$here/m4-tune.sh" || fail "m4-tune.sh not copied to the boot partition"
python3 -c '
import sys, yaml
y = yaml.safe_load(open(sys.argv[1]))
tune = ["bash", "/boot/firmware/oneauto/m4-tune.sh"]
assert y["runcmd"][-1] == tune, "m4-tune.sh is not the last runcmd: %r" % (y["runcmd"][-1],)
assert y["bootcmd"][:2] == [["sh", "-c", "mountpoint -q /boot/firmware || mount /boot/firmware || true"], tune + ["--early"]], "bootcmd does not mount the boot partition, then reserve p3: %r" % (y["bootcmd"],)
prof = [f for f in y["write_files"] if f["path"] == "/etc/oneauto/profile"]
assert prof and prof[0]["content"] == sys.argv[2] + "\n", "profile file: %r" % (prof,)' "$tmp/user-data" dev || fail "user-data does not run m4-tune.sh (dev profile)"
grep -qF "$key" "$tmp/user-data" || fail "SSH key missing from user-data"
grep -q '^hostname: oneauto$' "$tmp/user-data" || fail "hostname missing"
grep -q 'name: dev$' "$tmp/user-data" || fail "user dev missing"
grep -q 'name: oneauto$' "$tmp/user-data" || fail "user oneauto missing"
for pkg in libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-tools libfontconfig1-dev fonts-dejavu-core libasound2-dev alsa-utils; do
  grep -qxF -- "  - $pkg" "$tmp/user-data" || fail "package $pkg missing from user-data packages"
done
grep -qF '[systemctl, enable, --now, ssh]' "$tmp/user-data" || fail "SSH is not enabled"
# A Pi seeded before M2 lacks the ALSA packages: legacy/tools/deploy.sh installs them before it builds.
deploy="$here/../tools/deploy.sh"
grep -qF 'sudo apt-get install -y -qq libasound2-dev alsa-utils' "$deploy" || fail "deploy.sh does not install libasound2-dev and alsa-utils"
[ "$(grep -n 'apt-get install' "$deploy" | head -1 | cut -d: -f1)" -lt "$(grep -n 'cargo build' "$deploy" | cut -d: -f1)" ] || fail "deploy.sh builds before it installs the packages"
for f in user-data network-config meta-data; do
  python3 -c 'import sys,yaml; yaml.safe_load(open(sys.argv[1]))' "$tmp/$f" || fail "$f is not valid YAML"
done
grep -q '^instance-id: oneauto-[0-9]\+$' "$tmp/meta-data" || fail "meta-data instance-id missing"
! grep -q 'wifis:' "$tmp/network-config" || fail "wifis present without WIFI_SSID"

SSH_PUBKEY_FILE="$tmp/key.pub" WIFI_SSID=Test WIFI_PSK=secret123 "$script" "$tmp" > /dev/null
grep -q '"Test":' "$tmp/network-config" || fail "Wi-Fi network missing with WIFI_SSID set"
python3 -c '
import sys, yaml
y = yaml.safe_load(open(sys.argv[1]))
scrub = any(isinstance(c, list) and "/boot/firmware/network-config" in " ".join(map(str, c)) and "removed after first boot" in " ".join(map(str, c)) for c in y["runcmd"])
off = any(f["path"] == "/etc/cloud/cloud.cfg.d/99-oneauto-network.cfg" and "config: disabled" in f["content"] for f in y["write_files"])
sys.exit(0 if scrub and off else 1)' "$tmp/user-data" || fail "Wi-Fi password is not scrubbed from the boot partition after first boot"
python3 -c 'import sys,yaml; yaml.safe_load(open(sys.argv[1]))' "$tmp/network-config" || fail "network-config with Wi-Fi is not valid YAML"

# seed_refuses_car_profile (R56a): OneAuto arrives by legacy/tools/deploy.sh over SSH, which a car card never has, so
# car is a conversion of a deployed dev card (m4-tune.sh --to-car). The refusal leaves the partition untouched.
mkdir "$tmp/car"; cp "$tmp/config.txt" "$tmp/cmdline.txt" "$tmp/car/"
before="$(cat "$tmp/car/"*)"
if out="$(SSH_PUBKEY_FILE="$tmp/key.pub" "$script" --profile car "$tmp/car" 2>&1)"; then fail "seed_refuses_car_profile: --profile car accepted"; fi
grep -qF "ssh dev@oneauto.local 'sudo bash OneAuto/legacy/image/m4-tune.sh --to-car'" <<<"$out" || fail "seed_refuses_car_profile: no pointer to the conversion: $out"
{ [ "$(ls "$tmp/car")" = "$(printf 'cmdline.txt\nconfig.txt')" ] && [ "$(cat "$tmp/car/"*)" = "$before" ]; } || fail "seed_refuses_car_profile: the boot partition was changed"
if SSH_PUBKEY_FILE="$tmp/key.pub" "$script" --profile phone "$tmp" > /dev/null 2>&1; then fail "--profile phone accepted"; fi

if out="$(SSH_PUBKEY_FILE="$tmp/missing.pub" "$script" "$tmp" 2>&1)"; then
  fail "ran without an SSH key"
fi
grep -q 'SSH key not found' <<<"$out" || fail "missing-key message not shown: $out"

echo "all checks passed"

# config.txt: fast-boot keys, overclock lines kept as they were.
ca="$here/config.txt.append"
for k in disable_splash=1 boot_delay=0 camera_auto_detect=0 display_auto_detect=0 force_eeprom_read=0 disable_poe_fan=1 kernel=kernel8.img device_tree=bcm2711-rpi-4-b.dtb; do
  grep -qxF "$k" "$ca" || fail "config.txt.append lacks $k"
done
! grep -q 'auto_initramfs\|fastboot' "$ca" || fail "config.txt.append sets auto_initramfs or fastboot"
[ "$(head -6 "$ca")" = "$(printf '# --- OneAuto ---\n[pi4]\nover_voltage=6\narm_freq=2000\ngpu_freq=750\n[all]')" ] || fail "overclock lines changed"
