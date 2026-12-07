#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests oneauto-storage-mode (USB drive mode, as root; docs/design/storage.md) with a fake configfs/sysfs/proc tree and stubs
# for umount, pidof, kill (of helpers), sync, ionice, fsck.exfat and oneauto-storage. The script's paths line is rewritten.
# shellcheck disable=SC2016,SC2015  # the stubs' $... expand when they run; A && B || fail
set -euo pipefail
cd "$(dirname "$0")/../../.."
script=buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-storage-mode
tmp=$(mktemp -d)
pid=''
stop() { [ -z "$pid" ] || kill -- "-$pid" 2>/dev/null || true; pid=''; }
trap 'stop; /bin/sleep 0.2; rm -rf "$tmp" || true' EXIT
t=setup
fail() { echo "FAIL $t: $*" >&2; [ ! -f "$tmp/log" ] || sed 's/^/  log: /' "$tmp/log" >&2; [ ! -f "$tmp/kmsg" ] || sed 's/^/  kmsg: /' "$tmp/kmsg" >&2; exit 1; }
paths='kmsg=/dev/kmsg run=/run dev=/dev sys=/sys proc=/proc mounts=/proc/mounts media=/run/media/internal sbin=/usr/sbin poll=1 wait_max=600'
[ "$(grep -cxF "$paths" "$script")" = 1 ] || fail "the script's paths line is not '$paths'"
sed -e "s|^$paths\$|kmsg=$tmp/kmsg run=$tmp/run dev=$tmp/dev sys=$tmp/sys proc=$tmp/proc mounts=$tmp/proc/mounts media=$tmp/media sbin=$tmp/sbin poll=0 wait_max=\${WAIT_MAX:-600}|" "$script" >"$tmp/script"
mkdir "$tmp/bin" "$tmp/sbin"
# umount takes the media line out of the mounts; with BUSY=1 it fails. pidof knows only HELPERS (a pid that is not there).
cat >"$tmp/bin/umount" <<STUB
#!/bin/sh
echo "umount \$*" >>$tmp/log
[ -z "\${BUSY:-}" ] || exit 1
grep -v " $tmp/media " $tmp/proc/mounts >$tmp/proc/mounts.n; mv $tmp/proc/mounts.n $tmp/proc/mounts
STUB
cat >"$tmp/bin/pidof" <<STUB
#!/bin/sh
case " \${HELPERS:-} " in *" \$1 "*) echo "helper-found \$1" >>$tmp/log; echo 999999 ;; *) exit 1 ;; esac
STUB
cat >"$tmp/bin/sleep" <<STUB
#!/bin/sh
/bin/sleep \${SLEEP:-0.02}
STUB
printf '#!/bin/sh\necho "sync" >>%s/log\n' "$tmp" >"$tmp/bin/sync"
cat >"$tmp/bin/ionice" <<STUB
#!/bin/sh
shift; exec "\$@"
STUB
cat >"$tmp/bin/fsck.exfat" <<STUB
#!/bin/sh
echo "fsck.exfat \$*" >>$tmp/log
[ -z "\${DIRTY:-}" ]
STUB
# oneauto-storage internal: the card's p4 mounted again (a line in the mounts), unless MOUNT_FAILS.
cat >"$tmp/sbin/oneauto-storage" <<STUB
#!/bin/sh
echo "oneauto-storage \$*" >>$tmp/log
[ -z "\${MOUNT_FAILS:-}" ] || exit 1
echo "$tmp/dev/mmcblk0p4 $tmp/media exfat ro 0 0" >>$tmp/proc/mounts
STUB
chmod +x "$tmp/bin/"* "$tmp/sbin/"*

# card [nodwc2]: a fresh system: the data partition on mmcblk0p5, p4 there and mounted as internal media, the OTG node on, a UDC.
card() {
  stop
  rm -rf "${tmp:?}/run" "${tmp:?}/dev" "${tmp:?}/sys" "${tmp:?}/proc" "${tmp:?}/media" "$tmp/log" "$tmp/kmsg"
  mkdir -p "$tmp/run" "$tmp/dev" "$tmp/proc/device-tree/soc/usb@7e980000" "$tmp/sys/class/udc/fe980000.usb" "$tmp/sys/kernel/config/usb_gadget" "$tmp/media"
  : >"$tmp/log" && : >"$tmp/kmsg" && : >"$tmp/dev/mmcblk0p4" && : >"$tmp/dev/mmcblk0p5"
  printf '%s /var/lib/oneauto ext4 rw 0 0\n%s %s exfat ro 0 0\n' "$tmp/dev/mmcblk0p5" "$tmp/dev/mmcblk0p4" "$tmp/media" >"$tmp/proc/mounts"
  if [ "${1:-}" = nodwc2 ]; then printf 'disabled\0'; else printf 'okay\0'; fi >"$tmp/proc/device-tree/soc/usb@7e980000/status"
  echo 'not attached' >"$tmp/sys/class/udc/fe980000.usb/state"
}
start() { PATH="$tmp/bin:$PATH" setsid sh "$tmp/script" >"$tmp/out" 2>&1 & pid=$!; }
st() { cat "$tmp/run/oneauto-late/storage-mode" 2>/dev/null || true; }
# await WORD: up to 5 s for the state's first word.
await() { local i=0; until [ "$(st | cut -d' ' -f1)" = "$1" ]; do [ $i -lt 250 ] || fail "state '$(st)', not '$1'"; /bin/sleep 0.02; i=$((i + 1)); done; }
# The fake's files are plain files, which rmdir won't take (configfs's are the kernel's): the gadget is down when it is unbound and unlinked.
down() { [ -z "$(cat "$g/UDC")" ] && [ ! -e "$g/configs/c.1/mass_storage.0" ] || fail "the gadget was not taken down"; }
g=$tmp/sys/kernel/config/usb_gadget/oneauto-drive
udc=$tmp/sys/class/udc/fe980000.usb/state
lunf=$g/functions/mass_storage.0/lun.0

t=refused_without_the_port_in_device_mode
card nodwc2; start; await refused
st | grep -q 'not in device mode' || fail "$(st)"
grep -q " $tmp/media " "$tmp/proc/mounts" || fail "media was unmounted"
! grep -q umount "$tmp/log" || fail "unmounted without the port"
echo "ok $t"

t=refused_while_an_update_is_written_or_tried
for w in installing trial; do
  card; mkdir -p "$tmp/run/oneauto-update"; printf 'running 0.19.0\nstate %s 0.20.0 1 2\n' "$w" >"$tmp/run/oneauto-update/status"
  start; await refused; st | grep -q 'update' || fail "$(st)"
  ! grep -q umount "$tmp/log" || fail "unmounted during an update ($w)"
done
echo "ok $t"

t=busy_media_is_refused_and_left_mounted
card; BUSY=1 start; await refused; st | grep -q 'still in use' || fail "$(st)"
grep -q " $tmp/media " "$tmp/proc/mounts" || fail "media gone"
[ ! -e "$g" ] || fail "a gadget was made while busy"
echo "ok $t"

t=the_drive_is_shared_and_given_back_on_eject
card; HELPERS='oneauto-maps oneauto-navd' start; await waiting
[ "$(cat "$lunf/file")" = "$tmp/dev/mmcblk0p4" ] || fail "LUN file: $(cat "$lunf/file")"
[ "$(cat "$lunf/ro")" = 0 ] && [ "$(cat "$lunf/removable")" = 1 ] || fail "the LUN is not removable read-write"
[ "$(cat "$g/UDC")" = fe980000.usb ] || fail "not bound: $(cat "$g/UDC")"
[ -L "$g/configs/c.1/mass_storage.0" ] || fail "function not linked"
! grep -q " $tmp/media " "$tmp/proc/mounts" || fail "p4 still mounted while shared"
[ "$(grep -c '^helper-found' "$tmp/log")" = 2 ] || fail "the map helpers were not stopped: $(grep -c '^helper-found' "$tmp/log")"
echo configured >"$udc"; await connected
: >"$lunf/file" # Eject on the computer
await finished
st | grep -q 'back, read-only (checked: no problems)' || fail "$(st)"
down
grep -q '^fsck.exfat -n ' "$tmp/log" && grep -q '^oneauto-storage internal' "$tmp/log" || fail "no check or remount"
grep -q " $tmp/media " "$tmp/proc/mounts" || fail "not mounted again"
[ ! -e "$tmp/run/oneauto-late/storage-mode.pid" ] || fail "pid file left"
echo "ok $t"

t=unplug_ends_it_and_a_dirty_check_is_said
card; DIRTY=1 start; await waiting; echo configured >"$udc"; await connected; echo 'not attached' >"$udc"; await finished
st | grep -q 'reports problems' || fail "$(st)"
grep -q " $tmp/media " "$tmp/proc/mounts" || fail "not mounted again after a dirty check"
echo "ok $t"

t=stop_request_ends_it_before_anyone_connects
card; start; await waiting; kill -TERM "$pid"; await finished
down
echo "ok $t"

t=nobody_connects_in_time
card; WAIT_MAX=5 start; await finished
echo "ok $t"

t=a_failed_remount_is_an_error_not_silence
card; MOUNT_FAILS=1 start; await waiting; kill -TERM "$pid"; await error
st | grep -q 'did not mount again' || fail "$(st)"
echo "ok $t"

t=second_start_is_ignored_while_one_runs
card; start; await waiting
PATH="$tmp/bin:$PATH" sh "$tmp/script"; [ "$(st | cut -d' ' -f1)" = waiting ] || fail "a second run changed the state: $(st)"
echo "ok $t"

t=a_stop_request_while_starting_gives_the_media_back
card; SLEEP=0.3 BUSY=1 start; await starting; kill -TERM "$pid"; await finished; wait "$pid" 2>/dev/null || true # the EXIT trap removes the pid file after the state word
grep -q "oneauto-storage internal" "$tmp/log" || fail "p4 was not given back"
[ ! -e "$tmp/run/oneauto-late/storage-mode.pid" ] || fail "the pid file stayed"
echo "ok $t"

t=a_refusal_leaves_no_pid_file_and_a_stale_pid_is_replaced
card nodwc2; start; await refused; wait "$pid" 2>/dev/null || true
[ ! -e "$tmp/run/oneauto-late/storage-mode.pid" ] || fail "the pid file stayed after a refusal"
# A pid file naming a live process that is not this script (a reused pid): not a running one, and never signalled.
card; mkdir -p "$tmp/run/oneauto-late" "$tmp/proc/$$"; echo "$$" >"$tmp/run/oneauto-late/storage-mode.pid"; echo "some other program" >"$tmp/proc/$$/cmdline"
start; await waiting
echo "ok $t"

t=two_starts_at_once_run_one_gadget
card; PATH="$tmp/bin:$PATH" setsid sh "$tmp/script" >"$tmp/out1" 2>&1 & p1=$!
PATH="$tmp/bin:$PATH" setsid sh "$tmp/script" >"$tmp/out2" 2>&1 & p2=$!
await waiting; /bin/sleep 0.3; pid=$p1
[ "$(grep -c 'waiting' "$tmp/kmsg")" = 1 ] || fail "two gadget scripts ran: $(cat "$tmp/kmsg")"
kill -TERM -- "-$p2" 2>/dev/null || true
echo "ok $t"
stop
