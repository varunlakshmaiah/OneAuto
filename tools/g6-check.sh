#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# G6 check: run over SSH after each power pull. One line per check; exits 1 if any failed.
# Usage: tools/g6-check.sh   (on the Pi; G6_* variables are test overrides)
# Run it right after boot: p3 can read "not clean" after later writes, which is not a power-pull fault.
# shellcheck disable=SC2317  # has/nomatch/count run through chk
set -uo pipefail
# tune2fs and dumpe2fs read block devices and g6-count belongs to oneauto, so this needs root; ssh gives user dev.
if [ "$(id -u)" != 0 ]; then
  sudo -n true 2>/dev/null || { echo "FAIL root: not root and sudo -n is not allowed; run: sudo $0"; exit 1; }
  exec sudo -n "$0" "$@"
fi
dir="${G6_DIR:-/var/lib/oneauto}"
rootdev="${G6_ROOT_DEV:-$(findmnt -no SOURCE / 2>/dev/null)}"
oa="${G6_ONEAUTO:-/usr/local/bin/oneauto}"   # where deploy.sh installs it
bootid="${G6_BOOT_ID_FILE:-/proc/sys/kernel/random/boot_id}"
if [ -z "${G6_DATA_DEV:-}" ]; then
  disk="$(lsblk -no PKNAME "$rootdev" 2>/dev/null | head -n1)"
  case "$disk" in *[0-9]) p3dev="/dev/${disk}p3" ;; *) p3dev="/dev/${disk}3" ;; esac
else p3dev="$G6_DATA_DEV"; fi
bad=0
chk() { # name, detail, command...: PASS if the command succeeds
  local name="$1" detail="$2"; shift 2
  if "$@"; then echo "PASS $name"; else echo "FAIL $name: $detail"; bad=1; fi
}
nomatch() { ! grep -qE "EXT4-fs error|I/O error" <<<"$1"; }
has() { case ",$1," in *",$2,"*) return 0 ;; esac; return 1; }

o="$(findmnt -no OPTIONS /)"
chk "root mounted ro" "options: $o" has "$o" ro
t="$(tune2fs -l "$rootdev" 2>&1 | grep -E '^Filesystem state:' || true)"
chk "p2 state clean" "${t:-no state}" grep -qE 'state: +clean$' <<<"$t"
o="$(findmnt -no OPTIONS "$dir")"
chk "p3 mounted rw" "options: $o" has "$o" rw
t="$(dumpe2fs -h "$p3dev" 2>&1 | grep -E '^Filesystem state:' || true)"
chk "p3 state clean (mounted)" "${t:-no state}" grep -qE 'state: +clean$' <<<"$t"
k="$(journalctl -k -b --no-pager 2>/dev/null; dmesg 2>/dev/null)"
chk "no EXT4-fs error / I/O error this boot" "$(grep -m1 -E 'EXT4-fs error|I/O error' <<<"$k")" nomatch "$k"
note=""
if [ ! -x "$oa" ]; then msg="$oa missing"
elif [ ! -e "$dir/settings.toml" ] && [ ! -L "$dir/settings.toml" ]; then
  msg="" note="note: no settings.toml yet: no setting has been changed, so OneAuto runs on its defaults"
else
  # As oneauto, not root: the file is oneauto's; the timeout stops a FIFO or a hung parse stalling the check.
  msg="$(runuser -u oneauto -- timeout 5 "$oa" --check-settings "$dir/settings.toml" 2>&1)" || msg="${msg:-rejected (exit $?; 124 is the 5 s timeout)}"
fi
chk "settings check" "$msg" test -z "$msg"
[ -z "$note" ] || echo "$note"
if [ -e "$dir/settings.toml.tmp" ]; then echo "WARN leftover $dir/settings.toml.tmp (a save was cut mid-write)"; fi
s="$(systemctl is-active oneauto 2>&1)"
chk "oneauto active" "$s" test "$s" = active
# One count per boot: a re-run in the same boot does not count again.
# $dir belongs to oneauto and this runs as root, so its files are untrusted: their content is validated, never
# evaluated (arithmetic on "a[$(cmd)]" runs cmd), and a link or a non-regular file is neither read nor written.
odd() { [ -L "$1" ] || { [ -e "$1" ] && [ ! -f "$1" ]; }; }
n="" last=""
odd "$dir/g6-count" || n="$(head -c 16 "$dir/g6-count" 2>/dev/null)"
[[ $n =~ ^[0-9]{1,9}$ ]] || n=0
odd "$dir/g6-bootid" || last="$(head -c 64 "$dir/g6-bootid" 2>/dev/null)"
[[ $last =~ ^[0-9a-f-]{36}$ ]] || last=""
now="$(cat "$bootid" 2>/dev/null)"
n=$((10#$n))
if [ "$last" != "$now" ]; then n=$((n + 1)); fi
# dd conv=excl opens with O_CREAT|O_EXCL, so a link oneauto puts back after the rm makes the write fail, not follow;
# the mode comes from root's umask, as a chmod by name (install's) would follow a link renamed in after the create.
count() {
  ! odd "$dir/g6-count" && ! odd "$dir/g6-bootid" && rm -f "$dir/g6-count" "$dir/g6-bootid" &&
    printf '%s\n' "$n" | dd of="$dir/g6-count" conv=excl status=none &&
    printf '%s\n' "$now" | dd of="$dir/g6-bootid" conv=excl status=none && sync
}
chk "boot count" "cannot write $dir/g6-count and g6-bootid (one is a link or not a regular file, or the write failed)" count
echo "boot count: $n"
echo "note: run this right after boot (p3 can read not clean after later writes)"
echo "manual, with p3 unmounted: e2fsck -n $p3dev"
exit "$bad"
