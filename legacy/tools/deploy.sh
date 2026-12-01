#!/usr/bin/env bash
# Copies the source to the Pi, builds it there and (re)installs the oneauto service.
# Usage: legacy/tools/deploy.sh [host]   (default: oneauto.local; logs in as user dev)
set -euo pipefail
host="${1:-oneauto.local}"
root="$(cd "$(dirname "$0")/../.." && pwd)"

# Runs on the Pi (concurrent deploys are not supported). The root is read-only on a fast-boot image, and the build (cargo's target dir) is too big
# for the small data partition, so the whole deploy runs with root remounted rw; the EXIT trap restores ro
# even when the build fails (the local EXIT trap below). Skipped when the root is already rw (a first-boot system).
remote_script() {
  cat <<'REMOTE'
set -euo pipefail
  . "$HOME/.cargo/env"
  cd ~/OneAuto
  # A Pi seeded before M2 lacks these (the first-boot seed has them now); apt runs only when one is missing.
  dpkg -s libasound2-dev alsa-utils >/dev/null 2>&1 || sudo apt-get install -y -qq libasound2-dev alsa-utils >/dev/null ||
    { sudo apt-get update -qq && sudo apt-get install -y -qq libasound2-dev alsa-utils >/dev/null; }
  cargo build --release -p oneauto
  sudo install -m 0755 target/release/oneauto /usr/local/bin/oneauto
  sudo install -m 0644 legacy/system/oneauto.service /etc/systemd/system/oneauto.service
  sudo install -m 0644 legacy/system/70-oneauto-usb.rules /etc/udev/rules.d/70-oneauto-usb.rules
  sudo udevadm control --reload
  sudo udevadm trigger --subsystem-match=usb
  sudo systemctl daemon-reload
  sudo systemctl reenable oneauto
  sudo systemctl restart oneauto
  systemctl is-active oneauto
REMOTE
}
# rsync writes to the root too, so remount rw first; the local trap restores ro if anything below fails.
case ",$(ssh "dev@$host" findmnt -no OPTIONS /)," in
  *,ro,*)
    ssh "dev@$host" sudo mount -o remount,rw /
    trap 'ssh "dev@$host" "sync; sudo mount -o remount,ro /" ||
      echo "deploy: root left read-write; it returns to read-only at the next boot" >&2' EXIT ;;
esac
rsync -a --delete --exclude target/ --exclude .git/ \
  --exclude secrets/ --exclude captures/ --exclude target-renders/ "$root/" "dev@$host:OneAuto/"
git -C "$root" rev-parse --short HEAD | ssh "dev@$host" 'cat > OneAuto/REVISION'
# shellcheck disable=SC2029
ssh "dev@$host" "$(remote_script)"
