#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests tools/dev-push.sh (R103) with a stub ssh and br.sh: the arguments, the refusals, the SSH options, and the
# commands it sends, which the stub runs locally on a stand-in Pi (its /run, /etc, p1 and the data partition moved under $tmp/pi, and
# mount, umount, killall, dmesg, sleep, reboot, df and mountpoint stubs). No Docker or Pi (tools/ci-shell.sh).
# The boot-partition tests lock the stand-in p1 so that only the file being written can change, and no entry can be
# made, renamed or removed. Permissions don't bind root (ci-shell.sh's container), so there this runs as nobody.
# shellcheck disable=SC2016,SC2012  # the stubs are written literally; ls of a known name
set -euo pipefail
if [ "$(id -u)" = 0 ]; then exec setpriv --reuid=65534 --regid=65534 --clear-groups bash "$0" "$@"; fi
cd "$(dirname "$0")/.."
tmp=$(mktemp -d); trap 'chmod -R u+w "$tmp"; rm -rf "$tmp"' EXIT
t=setup
fail() { echo "FAIL $t: $*" >&2; exit 1; }
# A repo with the script and a br.sh that "builds" into dist/dev-push.
mkdir -p "$tmp/repo/tools" "$tmp/repo/buildroot/board/oneauto" "$tmp/bin" "$tmp/pibin" "$tmp/home/.ssh"
cp tools/dev-push.sh "$tmp/repo/tools/"
for f in dev-scripts oneauto-wifi oneauto-usb; do cp "buildroot/board/oneauto/$f" "$tmp/repo/buildroot/board/oneauto/"; done
cat >"$tmp/repo/tools/br.sh" <<'EOF'
#!/bin/sh
echo "br.sh $*" >>"$LOG"; d=$(dirname "$0")/../dist/dev-push; mkdir -p "$d"
case $1 in app) echo new-oneauto >"$d/oneauto" ;; kernel) echo new-Image >"$d/Image"; echo new-Image.gz >"$d/Image.gz" ;; esac
EOF
# ssh logs its arguments, then runs the last one (the remote command) with the Pi's paths moved under $PI. SSH_RC
# fails the connection; SHORT cuts stdin short; RUN=0 only logs. $PI/down: the Pi is off. After a reboot, the next
# $PI/lag connections still reach the old boot. FLAKY=N: every Nth connection fails before it runs anything, as
# the bench Pi's Wi-Fi did. KILL=1: a reboot also stops dev-push.sh with SIGTERM, as Ctrl-C would. DOWN_AT=N: from
# the Nth connection on, the Pi is gone (a network change mid-upload). CORRUPT=1: stdin arrives with its x's as y's.
# A "b" left in the stand-in /proc/sysrq-trigger is a sysrq reboot, seen at the next connection. Each command's
# background jobs finish before it returns, so --image's detached write is done by the next look.
cat >"$tmp/bin/ssh" <<'EOF'
#!/bin/sh
echo "ssh $*" >>"$LOG"
[ "${SSH_RC:-0}" = 0 ] || exit "$SSH_RC"
[ ! -e "$PI/down" ] || exit 255
if [ -n "${FLAKY:-}${DOWN_AT:-}" ]; then n=$(($(cat "$PI/conns" 2>/dev/null || echo 0) + 1)); echo $n >"$PI/conns"; fi
[ -z "${FLAKY:-}" ] || [ $((n % FLAKY)) != 0 ] || exit 255
[ -z "${DOWN_AT:-}" ] || [ "$n" -lt "$DOWN_AT" ] || { : >"$PI/down"; exit 255; }
if [ "$(cat "$PI/proc/sysrq-trigger" 2>/dev/null)" = b ]; then rm "$PI/proc/sysrq-trigger"; "$PIBIN/reboot" sysrq; fi
if [ -e "$PI/boot_id.next" ]; then
  l=$(cat "$PI/lag"); if [ "$l" -gt 0 ]; then echo $((l - 1)) >"$PI/lag"; else mv "$PI/boot_id.next" "$PI/boot_id"; fi
fi
[ "${RUN:-1}" = 1 ] || exit 0
for a; do cmd=$a; done
[ -z "${KILL:-}" ] || [ "$cmd" != reboot ] || kill -TERM "$PPID"
cmd=$(printf '%s' "$cmd" | sed "s#/run/#$PI/run/#g; s#/etc/oneauto-dev#$PI/etc/oneauto-dev#g; s#/dev/mmcblk#$PI/dev/mmcblk#g; s#/var/lib/oneauto#$PI/var/lib/oneauto#g; s#/proc/sys/kernel/random/boot_id#$PI/boot_id#g; s#/usr/sbin/#$PI/usr/sbin/#g; s#/proc/self/mountinfo#$PI/proc/mountinfo#g; s#/sys/dev/block/#$PI/sys/dev/block/#g; s#/proc/sys/vm/drop_caches#$PI/proc/drop_caches#g; s#/proc/sysrq-trigger#$PI/proc/sysrq-trigger#g; s#/bin/busybox#$PI/bin/busybox#g; s#/lib/ld-linux#$PI/lib/ld-linux#g; s# /lib/lib# $PI/lib/lib#g")
cmd="$cmd
r=\$?; wait; exit \$r"
if [ -n "${SHORT:-}" ]; then head -c 3 | PATH=$PIBIN:$PATH sh -c "$cmd"; elif [ -n "${CORRUPT:-}" ]; then tr x y | PATH=$PIBIN:$PATH sh -c "$cmd"; else PATH=$PIBIN:$PATH sh -c "$cmd"; fi
EOF
for c in umount killall; do printf '#!/bin/sh\necho "%s $*" >>"$LOG"\n' $c >"$tmp/pibin/$c"; done
# mount: TAMPER=TEXT is written to p1's config.txt as p1 is mounted read-write (it changed since dev-push read it).
cat >"$tmp/pibin/mount" <<'EOF'
#!/bin/sh
echo "mount $*" >>"$LOG"
case "$*:${TAMPER:-}" in *" rw,"*:?*) echo "$TAMPER" >"$PI/run/oneauto-dev/p1/config.txt" ;; esac
EOF
# sync: HUP=1 hangs up the shell running it, as a dropped SSH session does.
printf '#!/bin/sh\necho "sync $*" >>"$LOG"\n[ -z "${HUP:-}" ] || kill -HUP "$PPID"\n' >"$tmp/pibin/sync"
# df: $P1_FREE KiB free on p1 (60000 if unset); mountpoint: STALE=1, an interrupted run left p1 mounted.
printf '#!/bin/sh\necho "Filesystem 1024-blocks Used Available Capacity Mounted on"\necho "/dev/mmcblk0p1 65536 1 ${P1_FREE:-60000} 1%% $3"\n' >"$tmp/pibin/df"
printf '#!/bin/sh\n[ -n "${STALE:-}" ]\n' >"$tmp/pibin/mountpoint"
printf '#!/bin/sh\n' >"$tmp/pibin/sleep"; cp "$tmp/pibin/sleep" "$tmp/bin/sleep"
printf '#!/bin/sh\necho "[   9.000000] oneauto-run: running /run/oneauto-dev/oneauto, pushed: oneauto 0.6.0 (test)"\ncat "$PI/dmesg"\n' >"$tmp/pibin/dmesg"
# reboot starts boot N+1: a new boot_id, and a kernel log whose marker puts the time before the kernel at line N+1 of
# $PI/pre (8.00 s if none), with the uptime at 1.50 s. NOREBOOT=1: the Pi never comes back.
cat >"$tmp/pibin/reboot" <<'EOF'
#!/bin/sh
echo "reboot $*" >>"$LOG"
[ -z "${NOREBOOT:-}" ] || { : >"$PI/down"; exit 0; }
n=$(($(cat "$PI/boots") + 1)); echo $n >"$PI/boots"; echo "boot-$n" >"$PI/boot_id.next"; echo "${LAG:-0}" >"$PI/lag"
pre=$(sed -n "${n}p" "$PI/pre"); st=$(awk -v p="${pre:-8.00}" 'BEGIN { printf "%X", int((p + 1.5) * 1000000 + 0.5) }')
printf '[    0.950000] Run /sbin/init as init process\n[    1.520000] boot-trace: st_clo 0x%s uptime 1.50 0.40\n' "$st" >"$PI/dmesg"
EOF
chmod +x "$tmp/repo/tools/"*.sh "$tmp/bin/"* "$tmp/pibin/"*
pi=$tmp/pi p1=$tmp/pi/run/oneauto-dev/p1 img=$tmp/pi/run/oneauto-dev/image
bak=$tmp/repo/dist/dev-push/p1-backup
# pi_reset [car]: a dev image (car: no marker) with OneAuto's log, and p1's files as the mount stub leaves them, in
# place (the stub mounts nothing): the boot files, an overlay, the maintainer's wifi.txt, and a file of the maintainer's whose
# name looks like a backup. The Mac has no backups yet.
secret='psk=made-up-pw-77'
pi_reset() {
  [ ! -e "$pi" ] || chmod -R u+w "$pi"
  rm -rf "$pi" "$bak" && mkdir -p "$pi/etc" "$pi/dev" "$pi/var/lib/oneauto" "$pi/usr/sbin" "$p1/overlays"
  [ "${1:-}" = car ] || echo marker >"$pi/etc/oneauto-dev"
  : >"$pi/dev/mmcblk0p1"
  printf '%s\n' '[0.1 INFO oneauto] oneauto started 2.00s after boot' 'old run' \
    '[9.1 INFO oneauto] oneauto started 9.10s after boot' 'new run' \
    '[9.9 INFO oneauto::display] first frame on screen 9.90s after boot' >"$pi/var/lib/oneauto/oneauto.log"
  echo 0 >"$pi/boots"; echo boot-0 >"$pi/boot_id"; : >"$pi/pre"; : >"$pi/dmesg"
  for f in config.txt cmdline.txt Image Image.gz; do echo "old-$f" >"$p1/$f"; done
  echo dtbo >"$p1/overlays/vc4-kms-v3d-pi4.dtbo"; printf 'ssid=Made Up\n%s\n' "$secret" >"$p1/wifi.txt"; echo mine >"$p1/notes.bak"
  root_on "${ROOT:-mmcblk0p6}" "${ROOT_SECTORS:-64}"
}
# root_on DEV SECTORS: / is the squashfs on DEV (SECTORS long, holding "old-root"), as mountinfo and sysfs show it;
# the Pi's busybox and loader, stand-ins that run the host's tools (the loader drops --library-path DIR).
root_on() {
  mkdir -p "$pi/proc" "$pi/sys/dev/block" "$pi/sys/block/mmcblk0/$1" "$pi/bin" "$pi/lib"
  printf '22 1 179:%s / / ro,relatime shared:1 - squashfs /dev/root ro\n30 22 179:5 / /var/lib/oneauto rw - ext4 /dev/mmcblk0p5 rw\n' "${1#mmcblk0p}" >"$pi/proc/mountinfo"
  echo "$2" >"$pi/sys/block/mmcblk0/$1/size"
  ln -s "../../block/mmcblk0/$1" "$pi/sys/dev/block/179:${1#mmcblk0p}"
  echo old-root >"$pi/dev/$1"
  # The busybox logs each applet; BADDISK=1: its dd to a card partition lands with byte 5 wrong.
  cat >"$pi/bin/busybox" <<'B'
#!/bin/sh
echo "busybox $1" >>"$LOG"
if [ "$1" = dd ] && [ -n "${BADDISK:-}" ]; then
  "$@" || exit; for a; do case $a in of=*mmcblk*) printf Z | dd of="${a#of=}" bs=1 seek=5 conv=notrunc 2>/dev/null ;; esac; done; exit 0
fi
exec "$@"
B
  printf '#!/bin/sh\n[ "$1" != --library-path ] || shift 2\nexec "$@"\n' >"$pi/lib/ld-linux-aarch64.so.1"
  echo libc >"$pi/lib/libc.so.6"
  chmod +x "$pi/bin/busybox" "$pi/lib/ld-linux-aarch64.so.1"
}
# snap: p1's entries, each file with its crc.
snap() { (cd "$p1" && find . | LC_ALL=C sort | while IFS= read -r f; do if [ -f "$f" ]; then echo "$f $(cksum <"$f")"; else echo "$f"; fi; done); }
# lock_p1 NAME...: from now only p1's NAME can be written, and no entry made, renamed or removed (dev-push.sh is not
# root here).
lock_p1() {
  find "$p1" -type d -exec chmod 0555 {} + && find "$p1" -type f -exec chmod 0444 {} +
  local f; for f; do chmod 0644 "$p1/$f"; done
  snap >"$tmp/p1.before"
}
# only_written NAME...: since lock_p1, p1 has the same entries, and no file but NAME has changed. wifi.txt's content
# is in no output, log or backup on the Mac.
only_written() {
  snap >"$tmp/p1.after"
  local f keep=(-e '/nothing/'); for f; do keep+=(-e "./$f "); done
  [ "$(cut -d' ' -f1 "$tmp/p1.before")" = "$(cut -d' ' -f1 "$tmp/p1.after")" ] || fail "p1's entries changed: $(diff "$tmp/p1.before" "$tmp/p1.after")"
  diff <(grep -vF "${keep[@]}" "$tmp/p1.before") <(grep -vF "${keep[@]}" "$tmp/p1.after") >"$tmp/p1.diff" || fail "p1 changed beyond $*: $(cat "$tmp/p1.diff")"
  ! grep -rqF -- "$secret" "$tmp/out" "$tmp/log" "$tmp/repo/dist" || fail "wifi.txt's content was copied"
}
# backups: the names the Mac kept from p1 in this run's directory.
backups() { (cd "$bak"/*/ && LC_ALL=C ls -A | tr '\n' ' '); }
# push ARGS...: runs dev-push.sh; sets rc, and leaves its output in $tmp/out and the calls in $tmp/log.
push() {
  : >"$tmp/log"; rc=0
  HOME=$tmp/home LOG=$tmp/log PI=$pi PIBIN=$tmp/pibin PATH="$tmp/bin:$PATH" bash "$tmp/repo/tools/dev-push.sh" "$@" \
    >"$tmp/out" 2>&1 || rc=$?
}
has() { grep -qF -- "$1" "$tmp/${2:-out}" || fail "no '$1' in ${2:-out}: $(cat "$tmp/${2:-out}")"; }
calls() { grep -c "^$1 " "$tmp/log" || true; }

# mkimg: a dev build's images directory as --image reads it: rootfs.squashfs (SQ bytes of x after the magic, 20000
# if unset), the boot files, and genimage-dev.cfg naming them, the firmware and the EEPROM files.
mkimg() {
  local d=$tmp/images
  rm -rf "$d" && mkdir -p "$d/rpi-firmware/overlays" "$d/rpi-eeprom"
  { printf hsqs; head -c "${SQ:-20000}" /dev/zero | tr '\0' x; } >"$d/rootfs.squashfs"
  for f in Image Image.gz bcm2711-rpi-4-b.dtb; do echo "new-$f" >"$d/$f"; done
  echo 'root=PARTUUID=0ea0be4b-06 rootfstype=squashfs ro rootwait quiet loglevel=0 console=ttyS0,115200' >"$d/cmdline.txt"
  for f in config.txt start4.elf fixup4.dat overlays/vc4-kms-v3d-pi4.dtbo overlays/dwc2.dtbo; do echo "new-${f##*/}" >"$d/rpi-firmware/$f"; done
  for f in recovery.bin pieeprom.upd pieeprom.sig; do echo "new-$f" >"$d/rpi-eeprom/$f"; done
  {
    printf 'image boot.vfat {\n\tvfat {\n'
    for f in start4.elf fixup4.dat config.txt; do printf '\t\tfile %s { image = "rpi-firmware/%s" }\n' $f $f; done
    for f in cmdline.txt Image Image.gz bcm2711-rpi-4-b.dtb; do printf '\t\tfile %s { image = "%s" }\n' $f $f; done
    for f in vc4-kms-v3d-pi4 dwc2; do printf '\t\tfile overlays/%s.dtbo { image = "rpi-firmware/overlays/%s.dtbo" }\n' $f $f; done
    for f in recovery.bin pieeprom.upd pieeprom.sig; do printf '\t\tfile %s { image = "rpi-eeprom/%s" }\n' $f $f; done
    printf '\t}\n\tsize = 64M\n}\n'
  } >"$d/genimage-dev.cfg"
}
sq=$tmp/images/rootfs.squashfs

t=usage # no Pi, a Pi that looks like an option, unknown or doubled modes, --reboot with nothing to apply
pi_reset
for a in "" "-x" "pi.lan --frob" "pi.lan --revert --logs" "pi.lan --reboot" "pi.lan --revert --reboot" \
  "pi.lan --config-txt" "root@pi.lan" "pi.lan --boots 3" "pi.lan --ab-config" "pi.lan --ab-config $0 --boots 0" \
  "pi.lan --ab-config $0 --boots x" "pi.lan --boot-times --boots 2" "pi.lan --boot-times --reboot" "a/b --revert" \
  "pi.lan --script" "pi.lan --script oneauto-wifi --reboot" "pi.lan --clean-p1 --reboot" "pi.lan --clean-p1 --boots 2" \
  "pi.lan --image" "pi.lan --boot" "pi.lan --kernel --boot" "pi.lan --image $tmp --reboot" "pi.lan --image $tmp --boots 2" \
  "pi.lan --image $tmp --kernel"; do
  # shellcheck disable=SC2086  # each case is its words
  push $a
  [ "$rc" = 2 ] || fail "'$a' exited $rc: $(cat "$tmp/out")"
  has usage:
  [ ! -s "$tmp/log" ] || fail "'$a' ran: $(cat "$tmp/log")"
done
echo "ok $t"

t=bad_boot_files # checked on the Mac, before any SSH
printf 'one\ntwo root=x\n' >"$tmp/two"; : >"$tmp/empty"; echo 'quiet' >"$tmp/noroot"
for a in "--config-txt $tmp/missing" "--config-txt $tmp/empty" "--cmdline $tmp/two" "--cmdline $tmp/noroot"; do
  # shellcheck disable=SC2086
  push pi.lan $a
  [ "$rc" = 1 ] || fail "'$a' exited $rc"
  [ ! -s "$tmp/log" ] || fail "'$a' ran: $(cat "$tmp/log")"
done
has 'has no root='
echo "ok $t"

t=refuses_a_car_image # no /etc/oneauto-dev: one look, no build, nothing written
pi_reset car
push pi.lan
[ "$rc" = 1 ] || fail "pushed to a car image"
has 'not a OneAuto dev image'
[ "$(calls ssh) $(calls br.sh)" = "1 0" ] || fail "$(cat "$tmp/log")"
[ ! -e "$pi/run/oneauto-dev/oneauto" ] || fail "a binary was pushed"
echo "ok $t"

t=ssh_options # root with the dev key, accept-new into a known_hosts of its own
pi_reset
SSH_RC=255 push pi.lan
[ "$rc" = 1 ] || fail "ran on with no SSH"
has "ssh-keygen -f $tmp/home/.ssh/oneauto_known_hosts -R pi.lan"
[ "$(calls br.sh)" = 0 ] || fail "built with no SSH"
want="-i $tmp/home/.ssh/oneauto_dev -o IdentitiesOnly=yes -o BatchMode=yes -o ConnectTimeout=10"
want="$want -o StrictHostKeyChecking=accept-new -o UserKnownHostsFile=$tmp/home/.ssh/oneauto_known_hosts root@pi.lan "
has "ssh $want" log
: >"$tmp/log"
ONEAUTO_SSH_KEY=/k HOME=$tmp/home LOG=$tmp/log PI=$pi PIBIN=$tmp/pibin PATH="$tmp/bin:$PATH" \
  bash "$tmp/repo/tools/dev-push.sh" pi.lan --restart-only >"$tmp/out" 2>&1 || fail "$(cat "$tmp/out")"
has 'ssh -i /k -o IdentitiesOnly=yes' log
echo "ok $t"

t=push_builds_sends_restarts # the marker first, then the build, the copy (renamed whole), the restart, the log
pi_reset
push pi.lan
[ "$rc" = 0 ] || fail "exited $rc: $(cat "$tmp/out")"
[ "$(sed -n 1p "$tmp/log")" = "ssh ${want}test -e /etc/oneauto-dev" ] || fail "the first call: $(sed -n 1p "$tmp/log")"
[ "$(sed -n 2p "$tmp/log")" = "br.sh app dev" ] || fail "the build: $(sed -n 2p "$tmp/log")"
b=$pi/run/oneauto-dev/oneauto
[ "$(cat "$b" 2>/dev/null)" = new-oneauto ] || fail "the pushed binary: $(cat "$b" 2>&1)"
[ "$(ls -l "$b" | cut -c1-10)" = -rwxr-xr-x ] || fail "not 0755: $(ls -l "$b")"
[ ! -e "$b.new" ] || fail "oneauto.new left"
has 'killall -q oneauto' log
has 'oneauto-run: running /run/oneauto-dev/oneauto, pushed: oneauto 0.6.0 (test)'
has 'new run'
! grep -q 'old run' "$tmp/out" || fail "printed the log from before the restart"
echo "ok $t"

t=push_short_copy # a cut-off copy is not renamed into place, and nothing restarts
pi_reset
SHORT=1 push pi.lan
[ "$rc" != 0 ] || fail "a short copy passed"
has 'oneauto arrived short'
for f in oneauto oneauto.new; do [ ! -e "$pi/run/oneauto-dev/$f" ] || fail "a short copy was kept as $f"; done
[ "$(calls killall)" = 0 ] || fail "restarted after a short copy"
echo "ok $t"

t=restart_only_and_revert # no build; --revert drops the pushed binary and scripts
pi_reset; mkdir -p "$pi/run/oneauto-dev/scripts"; echo pushed >"$pi/run/oneauto-dev/oneauto"
echo pushed >"$pi/run/oneauto-dev/scripts/oneauto-wifi"
push pi.lan --restart-only
[ "$rc" = 0 ] || fail "--restart-only: $(cat "$tmp/out")"
[ "$(calls br.sh) $(calls killall)" = "0 1" ] || fail "--restart-only: $(cat "$tmp/log")"
[ -e "$pi/run/oneauto-dev/oneauto" ] || fail "--restart-only dropped the pushed binary"
push pi.lan --revert
[ "$rc" = 0 ] || fail "--revert: $(cat "$tmp/out")"
[ "$(calls br.sh) $(calls killall)" = "0 1" ] || fail "--revert: $(cat "$tmp/log")"
[ ! -e "$pi/run/oneauto-dev/oneauto" ] || fail "--revert left the pushed binary"
[ ! -e "$pi/run/oneauto-dev/scripts" ] || fail "--revert left the pushed scripts"
echo "ok $t"

t=logs # follows the log on a terminal, builds nothing
pi_reset
RUN=0 push pi.lan --logs
[ "$rc" = 0 ] || fail "$(cat "$tmp/out")"
[ "$(calls br.sh)" = 0 ] || fail "built for --logs"
grep -E '^ssh -t .*root@pi\.lan dmesg .*tail -n 40 -f /var/lib/oneauto/oneauto\.log$' "$tmp/log" >/dev/null || fail "$(cat "$tmp/log")"
echo "ok $t"

t=config_txt_and_cmdline # the old one to the Mac first, then only that file written on p1, in place; a reboot only if asked
pi_reset; lock_p1 config.txt
printf 'arm_64bit=1\nkernel=Image\n' >"$tmp/config.txt"
push pi.lan --config-txt "$tmp/config.txt"
[ "$rc" = 0 ] || fail "$(cat "$tmp/out")"
cmp -s "$tmp/config.txt" "$p1/config.txt" || fail "config.txt: $(cat "$p1/config.txt")"
only_written config.txt
[ "$(backups)" = 'config.txt ' ] || fail "the Mac kept: $(backups)"
[ "$(cat "$bak"/*/config.txt)" = old-config.txt ] || fail "the Mac's copy: $(cat "$bak"/*/config.txt)"
has "dev-push: the old ones are on the Mac, in $bak/pi.lan-"
# Read read-only, then written read-write, each mount undone, synced, and the staged copy gone.
[ "$(grep '^mount ' "$tmp/log" | cut -d' ' -f2-5 | tr '\n' '|')" = '-t vfat -o ro,nodev,nosuid,noexec,umask=077|-t vfat -o rw,nodev,nosuid,noexec,umask=077|' ] ||
  fail "mounts: $(grep '^mount ' "$tmp/log")"
has "mount -t vfat -o rw,nodev,nosuid,noexec,umask=077 $pi/dev/mmcblk0p1 $p1" log
[ "$(calls umount)" = 2 ] || fail "p1 unmounted $(calls umount) times: $(cat "$tmp/log")"
has 'sync' log
[ ! -e "$pi/run/oneauto-dev/p1.new" ] || fail "the staged copy is left: $(ls "$pi/run/oneauto-dev/p1.new")"
[ "$(calls reboot)" = 0 ] || fail "rebooted without --reboot"
has 'reboot to apply'
# The same file again: nothing to write.
push pi.lan --config-txt "$tmp/config.txt"
[ "$rc" = 0 ] || fail "again: $(cat "$tmp/out")"
has "config.txt on $pi/dev/mmcblk0p1 already is that file"
only_written config.txt
pi_reset; lock_p1 cmdline.txt
echo 'console=tty1 root=PARTUUID=0ea0be4b-02 rootfstype=squashfs ro' >"$tmp/cmdline.txt"
push pi.lan --cmdline "$tmp/cmdline.txt" --reboot
[ "$rc" = 0 ] || fail "--cmdline: $(cat "$tmp/out")"
cmp -s "$tmp/cmdline.txt" "$p1/cmdline.txt" || fail "cmdline.txt: $(cat "$p1/cmdline.txt")"
only_written cmdline.txt
[ "$(cat "$bak"/*/cmdline.txt)" = old-cmdline.txt ] || fail "no copy of cmdline.txt on the Mac"
[ "$(calls reboot)" = 1 ] || fail "--reboot did not reboot: $(cat "$tmp/log")"
echo "ok $t"

t=kernel # built, then Image and Image.gz written on p1 in place, the old ones on the Mac
pi_reset; lock_p1 Image Image.gz
push pi.lan --kernel
[ "$rc" = 0 ] || fail "$(cat "$tmp/out")"
[ "$(calls br.sh)" = 1 ] || fail "built $(calls br.sh) times"
has 'br.sh kernel dev' log
for f in Image Image.gz; do
  [ "$(cat "$p1/$f") $(cat "$bak"/*/"$f")" = "new-$f old-$f" ] || fail "$f: $(cat "$p1/$f" "$bak"/*/"$f")"
done
only_written Image Image.gz
[ "$(backups)" = 'Image Image.gz ' ] || fail "the Mac kept: $(backups)"
[ "$(calls killall)" = 0 ] || fail "restarted OneAuto for a kernel"
echo "ok $t"

t=kernel_built_elsewhere # ONEAUTO_KERNEL_DIR: that directory's Image and Image.gz (the build server's), no build here
pi_reset; lock_p1 Image Image.gz
mkdir -p "$tmp/kdir"; echo diag-Image >"$tmp/kdir/Image"; echo diag-Image.gz >"$tmp/kdir/Image.gz"
ONEAUTO_KERNEL_DIR=$tmp/kdir push pi.lan --kernel
[ "$rc" = 0 ] || fail "$(cat "$tmp/out")"
[ "$(calls br.sh)" = 0 ] || fail "built a kernel anyway"
for f in Image Image.gz; do [ "$(cat "$p1/$f")" = "diag-$f" ] || fail "$f: $(cat "$p1/$f")"; done
only_written Image Image.gz
pi_reset; lock_p1 Image Image.gz; rm "$tmp/kdir/Image.gz"
ONEAUTO_KERNEL_DIR=$tmp/kdir push pi.lan --kernel
[ "$rc" = 1 ] || fail "pushed half a kernel: $(cat "$tmp/out")"; has "no $tmp/kdir/Image.gz"
[ "$(calls ssh)" = 0 ] || fail "went to the Pi before checking the files"
echo "ok $t"

t=p1_full # a file that doesn't fit is not written: p1 as it was and unmounted, the old one on the Mac
pi_reset; lock_p1 config.txt
P1_FREE=10 push pi.lan --config-txt "$tmp/config.txt"
[ "$rc" = 1 ] || fail "a full p1 passed: $(cat "$tmp/out")"
has 'config.txt (25 bytes) does not fit on'
has 'nothing written. Try --clean-p1'
only_written
[ "$(calls umount)" = 2 ] || fail "p1 left mounted: $(cat "$tmp/log")"
# Over a file of about its size, a cluster's slack each way is enough.
P1_FREE=65 push pi.lan --config-txt "$tmp/config.txt"
[ "$rc" = 0 ] || fail "65 KiB free: $(cat "$tmp/out")"
only_written config.txt
echo "ok $t"

t=p1_changed_meanwhile # p1's file is no longer the one the Mac saved: nothing is written over it
pi_reset
TAMPER=someone-elses push pi.lan --config-txt "$tmp/config.txt"
[ "$rc" = 1 ] || fail "wrote over a file it had not saved: $(cat "$tmp/out")"
has "config.txt on $pi/dev/mmcblk0p1 changed since the Mac saved it; nothing written"
[ "$(cat "$p1/config.txt")" = someone-elses ] || fail "config.txt: $(cat "$p1/config.txt")"
echo "ok $t"

t=p1_interrupted # a mount an earlier run left goes first; a hang-up mid-write still unmounts p1 and drops the staged copy
pi_reset
STALE=1 HUP=1 push pi.lan --config-txt "$tmp/config.txt"
[ "$rc" = 1 ] || fail "exited $rc: $(cat "$tmp/out")"
[ "$(grep -n -m1 "^umount $p1\$" "$tmp/log" | cut -d: -f1)" -lt "$(grep -n -m1 '^mount ' "$tmp/log" | cut -d: -f1)" ] ||
  fail "the stale mount was not undone first: $(cat "$tmp/log")"
[ "$(calls umount)" -ge "$(($(calls mount) + 2))" ] || fail "p1 left mounted: $(cat "$tmp/log")"
[ ! -e "$pi/run/oneauto-dev/p1.new" ] || fail "the staged copy is left after a hang-up"
has 'config.txt was not put on p1 whole'
echo "ok $t"

t=boot_times # this boot's marker: the seconds before the kernel, then init, OneAuto's start and first frame
pi_reset
printf '%s\n' '[    0.930000] Run /sbin/init as init process' '[    3.120000] boot-trace: st_clo 0x00B71B00 uptime 3.10 9.20' >"$pi/dmesg"
push pi.lan --boot-times
[ "$rc" = 0 ] || fail "$(cat "$tmp/out")"
# 0xB71B00 us is 12.00 s, less 3.10 s of uptime.
has 'pre-kernel 8.90 s, then /sbin/init 0.93 s, oneauto started 9.10 s, first frame 9.90 s (power-on to first frame 18.80 s)'
[ "$(calls br.sh) $(calls reboot)" = "0 0" ] || fail "$(cat "$tmp/log")"
: >"$pi/dmesg"
push pi.lan --boot-times
has 'pre-kernel - s, then /sbin/init - s, oneauto started 9.10 s, first frame 9.90 s'
echo "ok $t"

t=ab_config # the candidate in, N reboots each waited for and timed, the old config.txt back, the medians
pi_reset; lock_p1 config.txt
printf '%s\n' 8.40 8.00 8.20 >"$pi/pre"
printf 'kernel=Image.gz\n' >"$tmp/candidate.txt"
push pi.lan --ab-config "$tmp/candidate.txt" --boots 3
[ "$rc" = 0 ] || fail "$(cat "$tmp/out")"
[ "$(calls reboot)" = 3 ] || fail "rebooted $(calls reboot) times"
for n in 1 2 3; do has "dev-push: boot $n of 3: pre-kernel $(sed -n "${n}p" "$pi/pre") s"; done
has "dev-push: median of 3 boots with $tmp/candidate.txt: pre-kernel 8.20 s, then /sbin/init 0.95 s, oneauto started 9.10 s, first frame 9.90 s"
# config.txt was the candidate for the boots (the old one on the Mac), and is the old one again now.
[ "$(cat "$p1/config.txt")" = old-config.txt ] || fail "config.txt not restored: $(cat "$p1/config.txt")"
only_written config.txt
[ "$(backups)" = 'config.txt ' ] || fail "the Mac kept: $(backups)"
[ "$(grep -c '^mount ' "$tmp/log")" = 3 ] || fail "p1 mounted $(grep -c '^mount ' "$tmp/log") times, not to read, write and restore"
first_reboot=$(grep -n '^reboot' "$tmp/log" | head -n 1 | cut -d: -f1)
[ "$(grep -n '^mount .* rw,' "$tmp/log" | head -n 1 | cut -d: -f1)" -lt "$first_reboot" ] || fail "rebooted before writing the candidate"
has 'config.txt is the old one again'
has 'reboot to boot the old config.txt again'
# A Pi still up from the old boot just after the reboot is waited for: the third look finds the new one.
pi_reset
LAG=2 push pi.lan --ab-config "$tmp/candidate.txt" --boots 1
[ "$rc" = 0 ] || fail "$(cat "$tmp/out")"
[ "$(sed -n '/^reboot/,$p' "$tmp/log" | grep -c 'boot_id$')" = 3 ] || fail "did not wait for the new boot: $(cat "$tmp/log")"
# Two boots: the median is the middle of the two.
pi_reset; printf '%s\n' 8.00 8.50 >"$pi/pre"
push pi.lan --ab-config "$tmp/candidate.txt" --boots 2
has 'median of 2 boots with'
has 'pre-kernel 8.25 s'
echo "ok $t"

t=ab_config_no_boot # a candidate that doesn't boot: it says how to get the old one back from the Mac
pi_reset
NOREBOOT=1 push pi.lan --ab-config "$tmp/candidate.txt" --boots 1
[ "$rc" = 1 ] || fail "exited $rc"
has 'no SSH from a new boot after 300 s'
has "The old one is $bak/pi.lan-"
has "/config.txt, or copy it onto the card's boot partition on the Mac"
[ "$(cat "$p1/config.txt")" = 'kernel=Image.gz' ] || fail "config.txt: $(cat "$p1/config.txt")"
[ "$(cat "$bak"/*/config.txt)" = old-config.txt ] || fail "the Mac has no copy of the old one"
echo "ok $t"

t=ab_config_interrupted # stopped mid-run (Ctrl-C, SIGTERM): the old config.txt goes back before it exits
pi_reset; lock_p1 config.txt
KILL=1 push pi.lan --ab-config "$tmp/candidate.txt" --boots 3
[ "$rc" = 130 ] || fail "exited $rc: $(cat "$tmp/out")"
[ "$(calls reboot)" = 1 ] || fail "booted on: $(cat "$tmp/log")"
[ "$(cat "$p1/config.txt")" = old-config.txt ] || fail "config.txt not restored: $(cat "$p1/config.txt")"
only_written config.txt
has 'config.txt is the old one again'
[ "$(calls umount)" = "$(calls mount)" ] || fail "p1 left mounted: $(cat "$tmp/log")"
echo "ok $t"

t=ab_config_flaky_ssh # every 4th connection drops (a reboot among them): still N boots, their times, the old config.txt back
pi_reset; printf '%s\n' 8.40 8.00 8.20 >"$pi/pre"
FLAKY=4 push pi.lan --ab-config "$tmp/candidate.txt" --boots 3
[ "$rc" = 0 ] || fail "$(cat "$tmp/out")"
[ "$(cat "$pi/boots")" = 3 ] || fail "booted $(cat "$pi/boots") times"
has "median of 3 boots with $tmp/candidate.txt: pre-kernel 8.20 s"
[ "$(cat "$p1/config.txt")" = old-config.txt ] || fail "config.txt not restored: $(cat "$p1/config.txt")"
echo "ok $t"

t=clean_p1 # only what dev-push itself left, by name: the .bak copies to the Mac first; wifi.txt and the maintainer's files stay
pi_reset
for f in config.txt.bak Image.bak Image.gz.new; do echo "left-$f" >"$p1/$f"; done
# The m5 stray: a copy of p1's own files (wifi.txt's among them) in .off.
mkdir -p "$p1/.off/overlays"
for f in config.txt wifi.txt Image overlays/vc4-kms-v3d-pi4.dtbo; do cp "$p1/$f" "$p1/.off/$f"; done
snap | grep -vE '^\./(\.off|config\.txt\.bak|Image\.bak|Image\.gz\.new)( |/|$)' >"$tmp/p1.keep"
push pi.lan --clean-p1
[ "$rc" = 0 ] || fail "$(cat "$tmp/out")"
[ "$(snap)" = "$(cat "$tmp/p1.keep")" ] || fail "p1 is not just the maintainer's files now: $(diff "$tmp/p1.keep" <(snap))"
[ "$(backups)" = 'Image.bak config.txt.bak ' ] || fail "the Mac kept: $(backups)"
[ "$(cat "$bak"/*/config.txt.bak)" = left-config.txt.bak ] || fail "the Mac's config.txt.bak: $(cat "$bak"/*/config.txt.bak)"
for f in config.txt.bak Image.bak Image.gz.new; do has "dev-push: removed $f"; done
has 'dev-push: removed .off, a copy of files that are on p1'
has 'dev-push: 60000 KiB free on'
! grep -rqF -- "$secret" "$tmp/out" "$tmp/log" "$tmp/repo/dist" || fail "wifi.txt's content was copied"
# A .off holding anything p1 lacks stays, and says so; nothing to do the second time.
pi_reset
mkdir -p "$p1/.off"; cp "$p1/config.txt" "$p1/.off/"; echo theirs >"$p1/.off/only-here.txt"
push pi.lan --clean-p1
[ "$rc" = 1 ] || fail "exited $rc: $(cat "$tmp/out")"
has 'dev-push: left .off: it holds files p1 does not have: only-here.txt'
[ "$(cat "$p1/.off/only-here.txt")" = theirs ] || fail ".off was emptied"
rm -rf "$p1/.off"; lock_p1
push pi.lan --clean-p1
[ "$rc" = 0 ] || fail "a clean p1: $(cat "$tmp/out")"
only_written
[ ! -e "$bak" ] || [ -z "$(ls -A "$bak")" ] || fail "an empty backup directory is left: $(ls -R "$bak")"
echo "ok $t"

t=script # one of the image's scripts, the repo's copy, into /run/oneauto-dev/scripts; only names in dev-scripts
pi_reset
printf '#!/bin/sh\no=%s/run/oneauto-dev/scripts/oneauto-wifi; hook\n' "$pi" >"$pi/usr/sbin/oneauto-wifi"
push pi.lan --script oneauto-wifi
[ "$rc" = 0 ] || fail "$(cat "$tmp/out")"
s=$pi/run/oneauto-dev/scripts/oneauto-wifi
cmp -s "$s" buildroot/board/oneauto/oneauto-wifi || fail "pushed: $(head -n 3 "$s")"
[ "$(ls -l "$s" | cut -c1-10)" = -rwxr-xr-x ] || fail "not 0755: $(ls -l "$s")"
has 'dev-push: /usr/sbin/oneauto-wifi runs the pushed oneauto-wifi from its next start, until a reboot'
[ "$(calls br.sh) $(calls killall)" = "0 0" ] || fail "$(cat "$tmp/log")"
# A name that isn't one of them is refused on the Mac; an image without the hook, on the Pi, before anything is sent.
for n in oneauto-run ../oneauto-wifi oneauto; do
  push pi.lan --script "$n"
  [ "$rc" = 1 ] || fail "--script $n exited $rc"
  has 'is not one of the image'"'"'s scripts'
  [ ! -s "$tmp/log" ] || fail "--script $n ran: $(cat "$tmp/log")"
done
pi_reset; echo '#!/bin/sh' >"$pi/usr/sbin/oneauto-wifi"
push pi.lan --script oneauto-wifi
[ "$rc" = 1 ] || fail "pushed to an image without the hook"
has 'has no --script hook'
[ ! -e "$pi/run/oneauto-dev/scripts" ] || fail "sent to an image without the hook"
echo "ok $t"

t=image_refused_on_the_mac # no directory, no squashfs, a file that isn't one, --boot without the boot files: before any SSH
pi_reset; mkimg
printf 'not a squashfs' >"$tmp/notsq"; mkdir -p "$tmp/bad"; cp "$tmp/notsq" "$tmp/bad/rootfs.squashfs"
for a in "--image $tmp/nodir" "--image $tmp/home" "--image $tmp/bad"; do
  # shellcheck disable=SC2086
  push pi.lan $a
  [ "$rc" = 1 ] || fail "'$a' exited $rc: $(cat "$tmp/out")"
  [ ! -s "$tmp/log" ] || fail "'$a' ran: $(cat "$tmp/log")"
done
has 'is not a squashfs'
rm "$tmp/images/Image.gz"
push pi.lan --image "$tmp/images" --boot
if [ "$rc" != 1 ] || [ -s "$tmp/log" ]; then fail "--boot without Image.gz: $rc $(cat "$tmp/out")"; fi
has "no $tmp/images/Image.gz (genimage's Image.gz)"
echo "ok $t"

t=image_root_only # staged in a tmpfs of its own with the Pi's own busybox, written, read back, a sysrq reboot, checked again
pi_reset; mkimg; lock_p1
push pi.lan --image "$tmp/images"
[ "$rc" = 0 ] || fail "exited $rc: $(cat "$tmp/out")"
cmp -s "$sq" "$pi/dev/mmcblk0p6" || fail "the root partition is not the squashfs: $(head -c 20 "$pi/dev/mmcblk0p6")"
only_written
has 'dev-push: / is mmcblk0p6 (32768 B); rootfs.squashfs is 20004 B'
has "mount -t tmpfs -o exec,nosuid,nodev,mode=0700,size=16m tmpfs $img" log
for f in busybox ld libc.so.6 root.sqfs; do [ -e "$img/$f" ] || fail "$f not staged: $(ls "$img")"; done
has 'busybox setsid' log; has 'busybox dd' log; has 'busybox sha256sum' log
[ "$(cat "$img/status")" = VERIFIED ] || fail "the write's status: $(cat "$img/status")"
# init never runs its shutdown lines from a root being overwritten: the reboot is sysrq's.
[ "$(grep '^reboot' "$tmp/log")" = 'reboot sysrq' ] || fail "reboots: $(grep '^reboot' "$tmp/log")"
has 'dev-push: the new boot runs rootfs.squashfs: its root partition reads back the same'
[ "$(calls killall)" = 0 ] || fail "killed something: $(cat "$tmp/log")"
echo "ok $t"

t=image_too_big # refused, by how much, before anything is staged; the root's device and size come from the running system
pi_reset; SQ=40000 mkimg
push pi.lan --image "$tmp/images"
[ "$rc" = 1 ] || fail "a squashfs bigger than the partition passed: $(cat "$tmp/out")"
has "rootfs.squashfs is 40004 B, 7236 B more than mmcblk0p6's 32768 B: nothing written"
[ "$(cat "$pi/dev/mmcblk0p6")" = old-root ] || fail "the root partition changed"
! grep -q tmpfs "$tmp/log" || fail "staged anyway: $(cat "$tmp/log")"
# A card from before R116: / on p2, as big as its own squashfs.
ROOT=mmcblk0p2 ROOT_SECTORS=8 pi_reset; mkimg
push pi.lan --image "$tmp/images"
[ "$rc" = 1 ] || fail "wrote past p2: $(cat "$tmp/out")"
has "rootfs.squashfs is 20004 B, 15908 B more than mmcblk0p2's 4096 B: nothing written"
has 'flash a 0.9.0-pre2 image once'
# The same image fits a bigger p2: the partition is the running one, whichever it is.
ROOT=mmcblk0p2 ROOT_SECTORS=100 pi_reset; mkimg
push pi.lan --image "$tmp/images"
if [ "$rc" != 0 ] || ! cmp -s "$sq" "$pi/dev/mmcblk0p2"; then fail "p2 of 51200 B: $rc $(cat "$tmp/out")"; fi
echo "ok $t"

t=image_connection_lost # the network goes during or just after the upload: said plainly, and nothing written
for at in 4 5; do
  pi_reset; mkimg
  DOWN_AT=$at push pi.lan --image "$tmp/images"
  [ "$rc" = 1 ] || fail "DOWN_AT=$at exited $rc: $(cat "$tmp/out")"
  has 'connection lost; nothing was written'
  [ "$(cat "$pi/dev/mmcblk0p6")" = old-root ] || fail "DOWN_AT=$at: the root partition changed"
  [ ! -e "$img/go.sh" ] || fail "DOWN_AT=$at: the write was started"
done
echo "ok $t"

t=image_damaged_upload # the copy on the Pi isn't the Mac's: nothing written
pi_reset; mkimg
CORRUPT=1 push pi.lan --image "$tmp/images"
[ "$rc" = 1 ] || fail "a damaged upload passed: $(cat "$tmp/out")"
has 'the upload arrived damaged'
has 'nothing was written'
[ "$(cat "$pi/dev/mmcblk0p6")" = old-root ] || fail "the root partition changed"
echo "ok $t"

t=image_with_boot # the old boot files to the Mac, the new ones staged on the Pi; the root written and read back, then
# the boot files (cmdline.txt with the card's root=), then the reboot: the old kernel stays until the new set is whole
# p1_boot: card a's p1 for --boot, with the maintainer's files and the old boot files.
p1_boot() {
  echo 'console=serial0 root=PARTUUID=0ea0be4b-02 rootwait' >"$p1/cmdline.txt"
  for f in bcm2711-rpi-4-b.dtb overlays/dwc2.dtbo start4.elf fixup4.dat RECOVERY.000 oneauto-debug oneauto-ap; do echo "old-$f" >"$p1/$f"; done
  mkdir -p "$p1/ONEAUTO-LOG/1"; echo log >"$p1/ONEAUTO-LOG/1/oneauto.log"
}
boot=(config.txt cmdline.txt Image Image.gz bcm2711-rpi-4-b.dtb overlays/vc4-kms-v3d-pi4.dtbo overlays/dwc2.dtbo)
pi_reset; mkimg; p1_boot
lock_p1 "${boot[@]}"
push pi.lan --image "$tmp/images" --boot
[ "$rc" = 0 ] || fail "exited $rc: $(cat "$tmp/out")"
only_written "${boot[@]}"
for f in Image Image.gz bcm2711-rpi-4-b.dtb; do [ "$(cat "$p1/$f")" = "new-$f" ] || fail "$f: $(cat "$p1/$f")"; done
for f in config.txt overlays/vc4-kms-v3d-pi4.dtbo overlays/dwc2.dtbo; do [ "$(cat "$p1/$f")" = "new-${f##*/}" ] || fail "$f: $(cat "$p1/$f")"; done
[ "$(cat "$p1/cmdline.txt")" = 'root=PARTUUID=0ea0be4b-02 rootfstype=squashfs ro rootwait quiet loglevel=0 console=ttyS0,115200' ] ||
  fail "cmdline.txt: $(cat "$p1/cmdline.txt")"
[ "$(backups)" = 'Image Image.gz bcm2711-rpi-4-b.dtb cmdline.txt config.txt overlays ' ] || fail "the Mac kept: $(backups)"
cmp -s "$sq" "$pi/dev/mmcblk0p6" || fail "the root partition is not the squashfs"
# B-M4: nothing is written on p1 before the root reads back; then the boot files, then the reboot.
[ "$(grep -n '^busybox cat' "$tmp/log" | head -n 1 | cut -d: -f1)" -gt "$(grep -n '^busybox sha256sum' "$tmp/log" | head -n 1 | cut -d: -f1)" ] ||
  fail "p1 was written before the root read back: $(cat "$tmp/log")"
{ grep -qx VERIFIED "$img/status" && grep -qx 'p1: wrote Image' "$img/status"; } || fail "the write's status: $(cat "$img/status")"
has 'the root partition and the boot files are written'
echo "ok $t"

t=image_boot_messages_true_at_every_cut # B-M4: the connection cut at each step. "nothing was written" only when
# nothing was, and p1 never holds new boot files over the old root (or the old ones over the new root).
for at in $(seq 2 40); do
  pi_reset; mkimg; p1_boot
  DOWN_AT=$at push pi.lan --image "$tmp/images" --boot
  new=0; old=0
  for f in Image Image.gz bcm2711-rpi-4-b.dtb; do if [ "$(cat "$p1/$f")" = "new-$f" ]; then new=$((new + 1)); else old=$((old + 1)); fi; done
  root=old; cmp -s "$sq" "$pi/dev/mmcblk0p6" && root=new
  [ "$new $old $root" = "0 3 old" ] || [ "$new $old $root" = "3 0 new" ] || fail "DOWN_AT=$at: $new new and $old old boot files over the $root root: $(cat "$tmp/out")"
  if grep -q 'nothing was written' "$tmp/out"; then [ "$root" = old ] || fail "DOWN_AT=$at says nothing was written: $(cat "$tmp/out")"; fi
  [ "$rc" = 0 ] || [ "$root" = old ] || grep -qE 'no SSH from a new boot|the new boot answers' "$tmp/out" || fail "DOWN_AT=$at: written, and it says: $(cat "$tmp/out")"
done
echo "ok $t"

t=image_boot_p1_changed # p1's boot file is no longer the one the Mac saved: nothing is written anywhere
pi_reset; mkimg; p1_boot
TAMPER=someone-elses push pi.lan --image "$tmp/images" --boot
[ "$rc" = 1 ] || fail "wrote over a file it had not saved: $(cat "$tmp/out")"
has 'nothing was written'
[ "$(cat "$pi/dev/mmcblk0p6")" = old-root ] || fail "the root partition changed"
{ [ "$(cat "$p1/config.txt")" = someone-elses ] && [ "$(cat "$p1/Image")" = old-Image ]; } || fail "p1 changed: $(cat "$p1/Image")"
echo "ok $t"

t=image_boot_p1_write_fails # the root is new, a boot file won't write: said as it is, no reboot, the old ones on the Mac
pi_reset; mkimg; p1_boot
lock_p1 config.txt cmdline.txt Image Image.gz overlays/vc4-kms-v3d-pi4.dtbo overlays/dwc2.dtbo
push pi.lan --image "$tmp/images" --boot
[ "$rc" = 1 ] || fail "a boot file that can't be written passed: $(cat "$tmp/out")"
grep -qx 'P1 WRITE FAILED: bcm2711-rpi-4-b.dtb' "$img/status" || fail "the status: $(cat "$img/status")"
has 'the root partition is written and reads back, but bcm2711-rpi-4-b.dtb was not written on p1'
has "Don't reboot"
[ "$(calls reboot)" = 0 ] || fail "rebooted: $(cat "$tmp/log")"
echo "ok $t"

t=image_boot_p1_full # the boot files don't fit p1 with what they replace: nothing written, anywhere
pi_reset; mkimg; lock_p1
P1_FREE=0 push pi.lan --image "$tmp/images" --boot
[ "$rc" = 1 ] || fail "a full p1 passed: $(cat "$tmp/out")"
has 'nothing written. Try --clean-p1'
only_written
[ "$(cat "$pi/dev/mmcblk0p6")" = old-root ] || fail "the root partition changed"
echo "ok $t"

t=image_write_does_not_read_back # twice: the Pi stays up, and says what that means
pi_reset; mkimg
BADDISK=1 push pi.lan --image "$tmp/images"
[ "$rc" = 1 ] || fail "a bad write passed: $(cat "$tmp/out")"
[ "$(calls reboot)" = 0 ] || fail "rebooted after a bad write: $(cat "$tmp/log")"
[ "$(grep -c '^busybox dd' "$tmp/log")" = 2 ] || fail "not written twice: $(grep -c '^busybox dd' "$tmp/log")"
has 'the root partition did not read back as written'
has 'not a whole system'
# Run again, as it says: the tmpfs's busybox, copied before the root was touched, is kept, not copied again from it.
rm "$pi/bin/busybox"
STALE=1 push pi.lan --image "$tmp/images"
[ "$rc" = 0 ] || fail "the second run: $(cat "$tmp/out")"
has "mount -o remount,exec,nosuid,nodev,mode=0700,size=16m $img" log
cmp -s "$sq" "$pi/dev/mmcblk0p6" || fail "the second run did not write the squashfs"
echo "ok $t"

t=image_no_new_boot # the sysrq reboot, then nothing: it says so, and what to do
pi_reset; mkimg
NOREBOOT=1 push pi.lan --image "$tmp/images"
[ "$rc" = 1 ] || fail "exited $rc: $(cat "$tmp/out")"
has 'no SSH from a new boot'
has 're-flash'
echo "ok $t"
