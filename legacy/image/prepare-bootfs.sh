#!/usr/bin/env bash
# Seeds a freshly flashed Raspberry Pi OS Lite boot partition with OneAuto's first-boot setup.
# Usage: legacy/image/prepare-bootfs.sh [--profile dev] /Volumes/bootfs
#   --profile: dev, the only seed profile (R56a). A car card (no SSH, no network) is a deployed dev card converted
#   with m4-tune.sh --to-car: OneAuto arrives only by legacy/tools/deploy.sh over SSH. m4-tune.sh reads /etc/oneauto/profile.
# Env: ONEAUTO_HOSTNAME (oneauto), SSH_PUBKEY_FILE (~/.ssh/id_ed25519.pub), TIMEZONE (Asia/Kolkata),
#      WIFI_SSID / WIFI_PSK (optional), WIFI_COUNTRY (IN)
set -euo pipefail
shopt -u patsub_replacement 2>/dev/null || true   # bash 5.2+: keep '&' in replacements literal

here="$(cd "$(dirname "$0")" && pwd)"
profile=dev
if [ "${1:-}" = --profile ]; then
  profile="${2:-}"
  case "$profile" in
    dev) ;;
    car)
      echo "error: a car card is a converted dev card (R56a): OneAuto arrives by legacy/tools/deploy.sh over SSH, which a car card has not." >&2
      echo "Seed with --profile dev, run legacy/tools/deploy.sh, then: ssh dev@oneauto.local 'sudo bash OneAuto/legacy/image/m4-tune.sh --to-car'" >&2
      echo "(the hardware test plan, item 26)" >&2
      exit 1 ;;
    *) echo "error: --profile must be dev" >&2; exit 1 ;;
  esac
  shift 2
fi
bootfs="${1:?usage: prepare-bootfs.sh [--profile dev] <bootfs-dir>}"
host="${ONEAUTO_HOSTNAME:-oneauto}"
keyfile="${SSH_PUBKEY_FILE:-$HOME/.ssh/id_ed25519.pub}"
tz="${TIMEZONE:-Asia/Kolkata}"

for f in config.txt cmdline.txt; do
  [ -f "$bootfs/$f" ] || { echo "error: $bootfs/$f not found; is this a Raspberry Pi boot partition?" >&2; exit 1; }
done
[ -f "$keyfile" ] || { echo "error: SSH key not found: $keyfile (create one with: ssh-keygen -t ed25519)" >&2; exit 1; }
key="$(head -n1 "$keyfile")"

# YAML double-quoted string with backslashes and quotes escaped.
yaml_quote() { local s="${1//\\/\\\\}"; printf '"%s"' "${s//\"/\\\"}"; }

user_data="$(<"$here/user-data.template.yaml")"
user_data="${user_data//@HOSTNAME@/$host}"
user_data="${user_data//@TIMEZONE@/$tz}"
user_data="${user_data//@SSH_PUBKEY@/$key}"
user_data="${user_data//@PROFILE@/$profile}"
printf '%s\n' "$user_data" > "$bootfs/user-data"

wifi=""
if [ -n "${WIFI_SSID:-}" ]; then
  wifi="  wifis:
    wlan0:
      dhcp4: true
      optional: true
      regulatory-domain: $(yaml_quote "${WIFI_COUNTRY:-IN}")
      access-points:
        $(yaml_quote "$WIFI_SSID"):
          password: $(yaml_quote "${WIFI_PSK:?WIFI_PSK is required with WIFI_SSID}")"
fi
network="$(<"$here/network-config.template.yaml")"
printf '%s\n' "${network//@WIFI@/$wifi}" > "$bootfs/network-config"

printf 'instance-id: oneauto-%s\n' "$(date +%s)" > "$bootfs/meta-data"

# The first-boot finaliser (read-only root, fast boot); cloud-init runs it from here.
mkdir -p "$bootfs/oneauto"
cp "$here/m4-tune.sh" "$bootfs/oneauto/m4-tune.sh"

# R58: ' resize' makes the image's initramfs grow p2 to the whole card, leaving no room for the data partition.
# Without it, m4-tune.sh --early (cloud-init bootcmd) puts p3 at the end of the card and grows p2 up to it.
cmdline="$(<"$bootfs/cmdline.txt")"
trimmed=" $cmdline "; trimmed="${trimmed// resize / }"; trimmed="${trimmed# }"; trimmed="${trimmed% }"
# Fast boot: quiet console, no serial console; 'rw' and cloud-init stay for the first boot (m4-tune.sh finalises).
out=""
for w in $trimmed; do case "$w" in console=serial0,*) ;; *) out="${out:+$out }$w" ;; esac; done
for w in rw quiet loglevel=3 logo.nologo vt.global_cursor_default=0; do
  case " $out " in *" $w "*) ;; *) out="$out $w" ;; esac
done
trimmed="$out"
[ "$trimmed" = "$cmdline" ] || printf '%s\n' "$trimmed" > "$bootfs/cmdline.txt"

if ! grep -q '^# --- OneAuto ---$' "$bootfs/config.txt"; then
  [ -z "$(tail -c1 "$bootfs/config.txt")" ] || printf '\n' >> "$bootfs/config.txt"
  cat "$here/config.txt.append" >> "$bootfs/config.txt"
fi

echo "seeded $bootfs: profile $profile, host $host, user dev (key $(cut -d' ' -f3 <<<"$key")), service user oneauto${WIFI_SSID:+, Wi-Fi $WIFI_SSID}"
