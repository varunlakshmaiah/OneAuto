# OneAuto security audit, 0.9.0-rc1

**Status at 0.12.1.** H1: accepted risk; NTFS and ext4 from USB are kept, and `/etc/oneauto/usb-filesystems` can
limit the car to exFAT and FAT (`docs/dev/buildroot.md`). H2: fixed; the OBD adapter is held by the restricted
`oneauto-obd`, which sends read requests only. M1: fixed; the hotspot passphrase is per unit and replaced when a phone
is forgotten (`docs/protocol/wireless.md`). L9: fixed by the root update helper (0.10.0 review). The other findings
were not tracked individually after this audit and have not been re-verified; treat them as open until a later
review says otherwise. The text below is the audit as written, at the commit it names.

Date: 30 November 2026. Read-only: nothing was built, run, changed or committed, and no machine was contacted. Nothing
under `secrets/` and no `wifi.txt` was opened.

**What was audited.** The integration branch `int`, at **`a45bcc3`** ("chore: 0.9.0-rc1, its changelog and the maintainer's
notes for the flash"). During the audit all four wave branches were merged into it, so `int` already contains each
branch's work:

| Branch | Merge into `int` | Branch tip |
|---|---|---|
| w1-sys (2 GiB A/B layout, storage MBR code, `dev-push --image`) | `8f6e524` | `992b7d7` |
| w1-dsp (audio DSP) | `98854bb` | `a4dc0cd` |
| w1-lib (library, album art, search, keyboard, saved playlists) | `03adf7b` | `3f96cc9` |
| w1-calls (HFP calls, SCO, `aa-wireless` changes) | `6d14497` | `f81c946` |

Each branch's own changes were read as the diff of its merge commit. Two later commits on `int` (`3d32978`, a call
bypassing the DSP, and `747cd06`, renaming "p3" to "the data partition" and the crate `oneauto-p3` to `oneauto-data`)
change no security behaviour; the second was checked line by line for non-comment changes.

**The tag.** No tag `v0.9.0-rc1` existed when this report was finished (checked in `OneAuto-int` with `git tag`).
Every finding below was confirmed against `a45bcc3`, the commit that sets the version to 0.9.0-rc1. If the tag is
made on a later commit, re-check the files named in the findings. Line numbers are at `a45bcc3`.

**Earlier reviews.** Their findings were re-checked; the status table is under Coverage.

## Summary

| ID | Severity | Finding | Where |
|---|---|---|---|
| H1 | High | Any USB device, including a phone, gets its NTFS or ext4 filesystem parsed by the kernel as root, automatically, with no pairing | `mdev.conf:46`, `oneauto-modules:58`, `oneauto-storage/src/policy.rs:15-20` |
| H2 | High (only with an OBD adapter fitted) | A compromised OneAuto can send any diagnostic request or CAN frame to the car's ECUs (earlier finding O-I1, still open) | `mdev.conf:32-33`, `vehicle/bluez.rs` |
| M1 | Medium | The hotspot passphrase never changes, and Forget doesn't revoke it: a once-paired phone can later open a full Android Auto session, cabin microphone included | `oneauto-wireless:108-127`, `phones.rs` `find`, `m1.rs:325` |
| M2 | Medium | OneAuto gets the raw USB node of every non-hub device: it can rewrite USB drives and reflash USB peripherals | `mdev.conf:40`, `oneauto-dev-perms:11-16` |
| M3 | Medium | `/dev/vcio` gives OneAuto the whole firmware mailbox, including irreversible OTP writes (raised before, still open) | `mdev.conf:27`, `oneauto-dev-perms:7` |
| M4 | Medium | With the debug flag, a planted FIFO hangs the shutdown for good, so the Pi never powers off (raised before, still open) | `oneauto-logcopy:52`, `inittab:45` |
| M5 | Medium | The GStreamer registry on the data partition lets one compromise survive every reboot, through a C parser | `oneauto-run:10`, `video/decode.rs:191-200` |
| M6 | Medium | Almost nothing narrows the kernel behind the uid boundary: no seccomp, no hardening sysctls, `/run` and `/tmp` executable | `linux.fragment`, `fstab:4-5`, `oneauto-run:30` |
| L1 | Low | The HFP link has no paired-and-trusted gate, and the kernel accepts Just Works pairings without asking the agent | `aa-wireless/src/run.rs:1269`, `bluez.rs:202` |
| L2 | Low | Bluetooth link security isn't pinned to Secure Connections | `etc/bluetooth/main.conf` |
| L3 | Low | No 802.11w (PMF) on the AP: deauthentication drops wireless AA (carried over) | `hostapd.conf.in` |
| L4 | Low | The pairing prompt shows only the code, and the first request in the window wins | `ui/mod.rs:1674-1690` |
| L5 | Low | The album-art cache (w1-lib) opens its files with a blocking open | `media/art.rs:93-95`, `:205` |
| L6 | Low | `udhcpd` runs as root on DHCP from the hotspot | `oneauto-wireless:237` |
| L7 | Low | Dev network install: trust on first use, and the image carries the head-unit key | `tools/dev-push.sh:94`, `:121` |
| L8 | Low | Gaps in the random-input tests and the image checks | `tests/fuzz.rs:698`, `src/art.rs:14`, `tools/qemu-smoke.sh:328` |
| L9 | Low | Planned updates: the downgrade check sits only in the unprivileged scan | `oneauto-update/src/source.rs:24`, `install.rs:37` |
| L10 | Low | A phone can make OneAuto log without limit (SD card wear) | `m1.rs:298`, `logging.rs` |
| L11 | Low | A hostile USB drive can stall mdev, and with it the phone's USB node | `mdev.conf:46`, `oneauto-storage/src/run.rs:220-228` |
| L12 | Low | Nothing in the car can clear the data partition or the ten `wireless.bad.N` names | `oneauto-dirs:22-26` |

**Counts:** Critical 0, High 2, Medium 6, Low 12. Six informational notes follow the Low findings.

**No Critical finding.** Nothing found lets an unpaired radio attacker run code, lets OneAuto make root write or read
through a path it controls (except M4's blocking read), or stops the first frame. The earlier rounds' fixes held:
every root step that touches the data partition now does so with `lstat`/`stat`, one rename, or as `oneauto` under
`timeout -s KILL`, with globbing off.

---

## High

### H1. USB filesystems are parsed by the kernel as root, from any USB device, with no pairing

**Where:**
- `buildroot/board/oneauto/rootfs-overlay/etc/mdev.conf:46`: every `sd*` add runs `oneauto-storage hotplug` as root.
- `rootfs-overlay/usr/sbin/oneauto-modules:58`: `load exfat ntfs3 sd_mod uas usb-storage`, in the car image too.
- `crates/oneauto-storage/src/policy.rs:15-20`: exFAT, NTFS (`ntfs3`), FAT and ext4 (`noload`) are mounted.
- `crates/oneauto-storage/src/run.rs:220-238` (`add`): whatever `sniff` names is mounted, at once.

**Scenario:**
1. An attacker makes an NTFS (or ext4) image aimed at a bug in the kernel's driver. `ntfs3` has had a long run of
   memory-safety bugs found by syzbot since it was merged in 5.15 (background knowledge, not checked here).
2. They plug a USB stick into the car, or a rooted Android phone whose USB gadget offers a mass-storage function with
   that image. No pairing, no tap on the screen.
3. The kernel binds `usb-storage`; mdev runs the helper as root; `sniff` sees `NTFS    ` at offset 3; `mount(2)` runs
   with `ntfs3`. `ntfs3` parses the MFT and its attributes during the mount itself, and again as OneAuto's library
   scan walks the drive.
4. A bug there is kernel code execution: full root, the boot partition and both system slots writable, persistent.

**Why the mount options don't help.** `MS_RDONLY`, `nodev`, `nosuid` and `noexec` stop files on the drive from
being used as devices or programs. They don't stop the kernel from parsing hostile metadata. The kernel's own position
is that mounting an untrusted filesystem image is not a security boundary.

**It gets worse with M2.** A compromised OneAuto can rewrite any stick already plugged in and make the kernel
re-enumerate it, so it can feed root's mount a crafted filesystem with no attacker in the car.

**Smallest fix:**
- In the car image, don't mount NTFS or ext4 from USB. Drop `ntfs3` from `oneauto-modules:58` and set
  `# CONFIG_NTFS3_FS is not set`. Make `mount_options` return `None` for `Fs::Ntfs` and `Fs::Ext4`, with the same kind
  of note HFS+ gets ("Format it as exFAT on your Mac").
- If the maintainer needs NTFS (R164), make it an opt-in that root reads from the boot partition (like `oneauto-debug`),
  never from `settings.toml`, which OneAuto can write.
- Longer term: parse removable filesystems in user space (FUSE exFAT and NTFS) under a uid of their own.

**Verified by reading:** the automatic mount path and the filesystems. **Assumed:** the history of `ntfs3` bugs.

### H2. A compromised OneAuto can talk to the car's ECUs through an OBD adapter (O-I1, still open)

**Where:**
- `mdev.conf:32-33`: `ttyUSB*` and `ttyACM*` are `root:oneauto 660`.
- `crates/oneauto/src/vehicle/bluez.rs`: the Bluetooth ELM327 socket is OneAuto's own.
- The request allow-list (modes 01, 03, 07, and 04 on request) is enforced inside the process the threat model treats
  as compromised.

**Scenario:**
1. OneAuto is compromised, for example through a media file (H1's step 2, or a GStreamer demuxer bug).
2. It opens `/dev/ttyUSB0`, or asks BlueZ for the adapter's SPP socket as it already does.
3. It sends `ATSH 7E0` and UDS requests: ECU reset (`11 01`), communication control (`28`), routine control (`31`),
   clear codes (`04`). Or it sends raw frames to non-diagnostic CAN IDs.
4. On cars whose OBD port sits on the powertrain CAN with no gateway, that can reach the engine or chassis ECUs while
   the car is moving.

**Impact:** a safety risk to the car itself, which counts as hardware under "must not damage the hardware". It
applies only while an adapter is plugged in.

**Smallest fix:**
- Run the ELM327 dialogue as its own uid. A group `obd` owns `ttyUSB`/`ttyACM` in mdev.conf, and that process makes
  the BlueZ SPP connection. It enforces the allow-list and hands OneAuto only decoded values and a "clear codes"
  request.
- Or record it as an accepted risk in the docs, and tell the maintainer to unplug the adapter while driving.

---

## Medium

### M1. The hotspot passphrase never changes, and Forget doesn't revoke it

**Where:**
- `rootfs-overlay/usr/sbin/oneauto-wireless:108-127`: `ap.conf` is "made once per unit" and reused for good.
- `crates/aa-wireless/src/run.rs` `phone_commands` (Forget): it removes the bond only.
- `crates/oneauto/src/phones.rs:139-176` (`find`): any TCP peer on 10.77.0.1:5277 starts a session whenever no
  cable phone is in.
- `crates/aa-session/src/tls.rs:36-62`: the phone's certificate isn't checked. That is inherent to Android Auto (R90).
- `crates/oneauto/src/m1.rs:325-328`: the peer's `MicOpen` opens the car's microphone.

**Scenario:**
1. A phone is paired once: a friend's, a rental, one later sold, a valet's. Over WPP it gets the SSID and passphrase,
   and Android keeps them as a saved network. Its owner can show it as a QR code.
2. The maintainer taps Forget. The bond goes; the passphrase stays valid.
3. Later, in Wi-Fi range, while the maintainer's phone isn't on the AP (`max_num_sta=1`), that device joins the AP.
4. It connects to 5277, completes the version exchange and TLS with any certificate, and opens the mic channel.

**Impact:** a device the maintainer removed can listen to the cabin and take the screen. No Bluetooth is involved, so
Forget does nothing against it.

**Smallest fix.** Rotate the passphrase. Phones receive it over WPP on every connection, so a new one costs nothing
on a fresh connection; check on hardware that phones don't rely on the saved network.
- Simplest: make a new `psk=` at every boot. In `oneauto-wireless`, keep the SSID and replace only line 2.
- Or rotate on Forget. OneAuto can't touch root's `ap.conf`, so give `oneauto-power`'s FIFO a third byte, such as
  `k`, on which root deletes `state/ap.conf`.

### M2. OneAuto gets the raw node of every non-hub USB device

**Where:**
- `mdev.conf:40`: `SUBSYSTEM=^usb$;bus/usb/[0-9]+/[0-9]+ root:oneauto 660`.
- `rootfs-overlay/usr/sbin/oneauto-dev-perms:11-16`: the same for devices present at boot.

**What this allows.** An unprivileged process that can open a usbfs node may detach the kernel driver from any of its
interfaces (`USBDEVFS_DISCONNECT`), claim it and send any transfer. OneAuto relies on this itself:
`aa-transport/src/usb.rs:272` calls `detach_and_claim_interface`.

**Scenario:**
1. A compromised OneAuto opens the maintainer's USB stick at `/dev/bus/usb/001/00N`.
2. It detaches `usb-storage`; the drive's mount goes away.
3. It sends SCSI writes over bulk: it erases the drive, or writes a crafted filesystem for H1.
4. It resets the device. The kernel re-enumerates it, and root's helper mounts the result.
5. The same access reaches vendor and DFU commands on a USB DAC, a card reader, or the OBD adapter's FTDI/CH340
   EEPROM. Such commands can change a VID/PID or brick the device.

**Impact:**
- The maintainer's data on drives can be destroyed, against the design's claim that "OneAuto never opens a raw block
  device" (`mdev.conf:42-43`).
- USB peripherals can be permanently damaged.
- Any plugged stick becomes an H1 trigger.

**Smallest fix.**
- Give OneAuto only Android accessory-mode devices: an mdev line matching `PRODUCT=^18d1/2d0[0-5]/` for
  `root:oneauto`, and everything else `root:root 600`.
- Move the AOAP probe and switch (three control transfers) into a small helper with its own uid and group.
- Interim: in `oneauto-storage hotplug`, which already runs as root for each `sd*`, chmod the parent USB device's node
  to `root:root 0600`. It's racy against a descriptor already open, but it blocks later opens.

### M3. `/dev/vcio` is the whole firmware mailbox (raised in the w2 review, still open)

**Where:**
- `mdev.conf:27`: `vcio root:oneauto 660`.
- `oneauto-dev-perms:7`: the same at sysinit.
- OneAuto uses it only for `GET_THROTTLED` (`power/mod.rs:265`).

**What it allows.** The vcio driver passes any property-tag buffer to the firmware (assumed from `vcio.c`). That
includes:
- `SET_GPIO_STATE` on the firmware's expander: SD card power, SD I/O voltage, global reset.
- `SET_POWER_STATE` for USB and SD.
- `SET_CLOCK_RATE` and `SET_VOLTAGE`.
- The OTP tags: customer OTP and the device private key. These writes are irreversible.

**Impact:**
- Permanent changes to the SoC's OTP.
- Power cuts to the SD card in the middle of writes, which can corrupt the data partition or the card.
- Resets at will.
- Possibly over-voltage, depending on limits the firmware may or may not enforce (unverified).

**Smallest fix.** Delete the vcio line from mdev.conf and `"$r"/dev/vcio` from `oneauto-dev-perms`. Read
under-voltage from the hwmon alarm the code already falls back to (`rpi_volt`, `in0_lcrit_alarm`,
`diagnostics.rs:354-358`). Or have `oneauto-power`, as root, write `get_throttled` to a file in `/run` once a second.

### M4. The debug-log copier can hang the shutdown for good (raised in the w2 review, still open)

**Where:**
- `rootfs-overlay/usr/sbin/oneauto-logcopy:52`: `unpriv sh -c 'cat "$1.1" "$1"'`, with no file-type check, no
  `timeout` and no `</dev/null`.
- Run from `rootfs-overlay/etc/inittab:45`, a `::shutdown:` line that init waits for.

**Scenario:**
1. The maintainer has `oneauto-debug` on p1. That is supported in the car image ("car and dev").
2. In any earlier boot, a compromised OneAuto runs `mkfifo /var/lib/oneauto/oneauto.log.1`. The honest OneAuto
   replaces `.1` only at its next log rotation, after 1 MiB of log (`logging.rs:171-178`).
3. At ignition off, the shutdown lines run. Line 43 has already magic-closed the watchdog.
4. `copy` starts `cat` on the FIFO. Nothing will ever write it, so `cat` blocks for good.
5. `umount -a -r` never runs and the Pi never halts, so `gpio-poweroff` never tells the power board. The battery
   drains.

A link at `.1` pointing to `/dev/watchdog` does something else: it re-arms the watchdog (opened, then closed without
`V`), so the power-off becomes a reset.

**Smallest fix.** Use the pattern the other data-partition reads already use:

```sh
for f in "$data/oneauto.log.1" "$data/oneauto.log"; do
  { [ -f "$f" ] && [ ! -L "$f" ]; } && timeout -s KILL 5 setpriv --nnp chpst -u oneauto:oneauto cat "$f" </dev/null
done >"$stage/oneauto.log" 2>/dev/null
```

### M5. The GStreamer registry on the data partition makes a compromise permanent

**Where:**
- `rootfs-overlay/usr/bin/oneauto-run:10`: `GST_REGISTRY=/var/lib/oneauto/gst-registry.bin`.
- `crates/oneauto/src/video/decode.rs:191-200`: anything but a regular file is removed. A regular file is left for
  "GStreamer checks itself".

**Scenario:**
1. OneAuto is compromised once, for example by a crafted video.
2. It writes a crafted registry, as a regular file.
3. At every later boot, the first video or media pipeline runs `gst_init`, and the honest OneAuto parses that file in
   C (`gstregistrybinary.c`, `gstregistrychunks.c`). That cache format was never meant to face hostile input.
4. If that parser has a memory-safety bug, the attacker's code runs again at every boot, long after the stick has
   gone.
5. From there it can deny every boot: ask for a power-off, starve the watchdog. The car has no way to clear the
   data partition (L12).

This is the only file on the data partition parsed by C code now that fontconfig's cache is on tmpfs. Every other
file there goes through Rust parsers that have random-input tests.

**Smallest fix.**
- `GST_REGISTRY=/run/oneauto/gst-registry.bin` (tmpfs). It costs one plugin scan per boot at the first pipeline;
  measure it.
- Or build the registry into the squashfs at image time and set `GST_REGISTRY_UPDATE=no`.

**Assumed:** that the registry loader isn't robust to hostile input. That is not verified.

### M6. Almost nothing narrows the kernel behind the uid boundary

**Where:**
- `linux.fragment`: only `# CONFIG_USER_NS is not set` and the module lock narrow the kernel.
- No hardening sysctl is set anywhere in the tree.
- No seccomp filter (`oneauto-run:30`).
- `fstab:4-5`: `/run` and `/tmp` have no `noexec`.

**Why it matters.** Requirement 5 says a compromised OneAuto "must not become root". The kernel is the only thing in
the way. What OneAuto can still reach:
- io_uring.
- eBPF, if unprivileged BPF isn't off by default (unverified).
- `perf_event_open`.
- userfaultfd, if built.
- keyctl.
- `AF_ALG` and `AF_BLUETOOTH` sockets.
- ptrace of its own uid (there is no Yama).
- The DRM, V4L2, VCHIQ and dma-heap ioctls.

Busybox init sets none of the `fs.protected_*` sysctls that systemd distributions turn on.

**Smallest fix.**
- Before OneAuto starts (`oneauto-dirs` runs at the right moment), write:
  - `kernel.io_uring_disabled=2`, `kernel.unprivileged_bpf_disabled=1`, `kernel.perf_event_paranoid=2`;
  - `kernel.kptr_restrict=2`, `kernel.dmesg_restrict=1`, `vm.unprivileged_userfaultfd=0`;
  - `fs.protected_hardlinks=1`, `fs.protected_symlinks=1`, `fs.protected_fifos=2`, `fs.protected_regular=2`.
- Or set the Kconfig equivalents: `# CONFIG_IO_URING is not set`, `CONFIG_BPF_UNPRIV_DEFAULT_OFF=y`,
  `CONFIG_SECURITY_YAMA=y`.
- Add `noexec` to `/run` and `/tmp`.
- Later, a seccomp allow-list for OneAuto.

---

## Low

### L1. The HFP link has no paired-and-trusted gate, and the kernel accepts Just Works by itself

**Where:**
- `crates/aa-wireless/src/run.rs:1269`: `Kind::Hfp => slc_link(...)`, with no `aa_allowed` check. The WPP link
  (`:1259-1265`) and SCO (`sco_pick`) both have one.
- `crates/aa-wireless/src/bluez.rs:202-207`: says Just Works is "always rejected".
- Connect (`phone_commands`) pages any **paired** device, not only trusted ones.

**What the kernel does.** As I read `net/bluetooth/hci_event.c` (`hci_user_confirm_request_evt`; from memory, not in
this repo), the kernel answers a Just Works pairing itself when neither side asks for MITM protection. A
NoInputNoOutput device that sets no MITM bit is accepted without BlueZ's agent ever being asked.

**Scenario:**
1. During an open pairing window, a nearby device pairs as NoInputNoOutput.
2. The kernel accepts it, and BlueZ stores a bond: Paired, not Trusted. The device has a name like the maintainer's phone.
3. It shows in Paired phones. The maintainer taps Connect on it.
4. OneAuto pages its HFP, and `slc_link` runs with no gate. The attacker drives the Phone screen: fake incoming calls
   with any name and number, over every screen, and fake recents.

WPP (the passphrase) and SCO (audio) stay closed to it.

**Smallest fix:**
- In `serve`, apply the same `aa_allowed` check to `Kind::Hfp`.
- When the window closes, `RemoveDevice` every device that is Paired, not Trusted, and not the confirmed one.
- Correct the comment and `docs/protocol/wireless.md` §2.2.

### L2. Bluetooth link security isn't pinned to Secure Connections

**Where:** `rootfs-overlay/etc/bluetooth/main.conf`.

**The gap:**
- WPP gives the passphrase to whatever authenticates as a trusted address.
- `RequireAuthentication` only asks for BlueZ's medium level: encryption, with any link key.
- `SecureConnections` is left at its default.
- So downgrade and impersonation attacks of the BIAS or KNOB class aren't shut out by configuration. Whether they
  work depends on the CYW43455 firmware and the kernel (unverified).

**Smallest fix.** Set `SecureConnections = only` under `[General]`, and check that the maintainer's phones still pair.
Also raise the minimum encryption key size to 16 if BlueZ 5.79 exposes it.

### L3. No PMF on the AP (task 9 review M2, still open)

**Where:** `rootfs-overlay/etc/oneauto/hostapd.conf.in` has no `ieee80211w`.

**Impact.** A radio-range attacker can deauthenticate the phone and drop wireless Android Auto mid-drive.

**Smallest fix.** Try `ieee80211w=1` on hardware.

### L4. The pairing prompt shows only the code

**Where:** `crates/oneauto/src/ui/mod.rs:1674-1690` shows the six digits only. `run.rs:355-367` lets the first
request in the window win and rejects the rest.

**Scenario.** An attacker who requests pairing right after the maintainer opens the window gets their code on screen, and
the maintainer's own request is rejected. An owner who taps Yes without comparing codes pairs the attacker, who is then
trusted.

**Smallest fix.** Show the requesting device's name and the last four hex digits of its address beside the code.
When a second request arrives, say so, instead of rejecting it silently.

### L5. The album-art cache opens its files with a blocking open (w1-lib)

**Where:** `crates/oneauto/src/media/art.rs:93-95`. `read_capped` is a plain `File::open`, and the cache's `get`
(`:205`) uses it on `media/art/<hash>.png` on the data partition.

**Impact.** A FIFO an earlier boot planted there blocks the art thread whenever that key is asked for. Album art then
stops on every boot. It is a tier-3 thread, so it does no other harm.

**Smallest fix.** Use `crate::data::read(&path, PICTURE_BYTES as u64)` for the cache. Folder and embedded art on
drives are already filtered by file type.

### L6. `udhcpd` runs as root

**Where:** `oneauto-wireless:237`.

**Impact.** BusyBox `udhcpd` parses DHCP from any station on the hotspot as root. BusyBox's DHCP code has had
option-parsing CVEs. Only a station that knows the passphrase can reach it (see M1).

**Smallest fix.** Run it with only the capabilities it needs (`setpriv --inh-caps`/`--bounding-set` to
`+net_bind_service,+net_raw`, as a uid of its own).

### L7. The dev network install trusts on first use, and the image carries the head-unit key

**Where:**
- `tools/dev-push.sh:94`: `StrictHostKeyChecking=accept-new`.
- `tools/dev-push.sh:121`: `mkdir -p -m 0755`. The mode applies only to the last directory; this is the w2 review's
  D-M1, still open.

**Scenario.**
1. After a re-flash, or after a dev-image OneAuto renames `dropbear/` aside on the data partition, the Pi has a new
   host key.
2. The maintainer runs `ssh-keygen -R` as told, and the next connection trusts whatever answers at that address.
3. An attacker who answers on the dev LAN or the dev AP at that moment receives `rootfs.squashfs`, which has the
   baked head-unit certificate and key (`post-build.sh:92-93`).

They don't get root on the real Pi: a public-key login can't be relayed.

**Smallest fix:**
- Print the Pi's host-key fingerprint on its serial console and diagnostics page, and compare it before
  `ssh-keygen -R`.
- Never publish `dist/*.img` or `rootfs.squashfs`: they hold the maintainer's key.
- Use `mkdir -m 0755 /run/oneauto-dev` before `mkdir -p`.

### L8. Gaps in the random-input tests and the image checks

- **Settings fuzz.** `tests/fuzz.rs:698` fuzzes only 11 keys. It misses `[dsp]`, `time_zone`, `backlight`,
  `grace_s`, `shutdown` and `after_unplug` (w1-dsp, w1-sys). Their loaders do clamp: `oneauto-dsp/src/settings.rs:303`
  `sanitize`, `settings.rs:173-179`.
- **The phone's album art.** `src/art.rs:14` is decoded without `catch_unwind`, unlike local art.
- **The image checks.** `tools/qemu-smoke.sh:328` checks `Uid`, `Gid` and `NoNewPrivs`, but not `Groups`, `CapEff`,
  `CapBnd` or a `find / -xdev -perm /6000`.

### L9. Planned updates: the downgrade check is only in the unprivileged scan

**Where:**
- `crates/oneauto-update/src/source.rs:24-38`: the scan refuses versions not newer than the running one.
- `install.rs:37-43`: `install` takes an already-parsed `Header`, with no version check.

**Why it matters.** The root helper isn't built yet. When it is, a compromised OneAuto must not be able to hand it an
older, validly signed update (a rollback to a version with a known hole), or a header it parsed itself.

**Smallest fix.** The root helper calls `read_header` itself on the file it streams. It compares the version with
the running version read from root's own `/etc/os-release`, never from OneAuto.

### L10. A phone can make OneAuto log without limit

**Where:** `m1.rs:298` logs every `Event::Info`. Some come once per phone message: audio focus, battery, voice
session (`aa-session/src/session.rs:307-326`).

**Impact.** The file is capped at 1 MiB and rotated, so its size stays small, but its writes don't. A phone that
spams those messages keeps the SD card writing at its full rate while it is connected. That is wear, not a quick kill.

**Smallest fix.** Count info lines per second in the logger, and drop past about 50 with one "N lines dropped" line.

### L11. A hostile USB drive can stall mdev

**Where:**
- `mdev.conf:46`: mdev runs the helper and waits for it (assumed from BusyBox `mdev.c`).
- `oneauto-storage/src/run.rs:220-228`: the helper reads 64 KiB of the device with blocking I/O.

**Impact.** A device that answers SCSI slowly holds mdev for minutes of command timeouts. Meanwhile the phone's USB
node keeps `root:root 600`, so wired Android Auto doesn't start while the drive is plugged in.

**Smallest fix.** mdev's `&` form runs the helper in the background, or the helper can double-fork its read. The
helper already takes an flock, so it serializes itself.

### L12. Nothing in the car can clear the data partition

**Where:** there is no factory reset in the UI. `oneauto-dirs:22-26` never reclaims its ten aside names (the task 9
rereview-2 Minor, still open).

**Impact.** Junk a compromised OneAuto leaves on the data partition stays there. Examples:
- all ten `wireless.bad.N` names taken, so wireless is off for good;
- a million empty files exhausting the inodes, so root can't make `clean-shutdown` or BlueZ's files, and safe mode
  follows;
- M5's registry.

The car has no shell, so only a computer can fix it.

**Smallest fix:**
- A root-side reset of the data partition, asked for from the boot partition (a file such as `oneauto-reset-data` on
  p1, which root reads at sysinit, before OneAuto runs), that runs `mkfs.ext4` on p5.
- In `oneauto-dirs`, move a bad entry into `wireless.bad.9` once all ten names are taken.

### Informational

- **The VideoCore firmware decodes phone H.264 and local H.264.** `v4l2h264dec` uses the firmware's decoder, and
  that firmware has full access to RAM. A firmware parser bug would bypass every Linux boundary. This is inherent to
  hardware decoding on the Pi. The code already keeps JPEG away from it (`media/art.rs:10`).
- **Built-in USB drivers parse descriptors from any device.** `hid-generic`, `hid-multitouch` and `snd-usb-audio` are
  built in; `uas`, the USB serial drivers and `cdc-acm` load late. Malicious USB devices exploited `snd-usb-audio`
  bugs in the wild in 2024–25 (background). Keep the pinned kernel current. A USB HID device can also drive the UI,
  open the pairing window for example.
- **GStreamer 1.24.13 is the end of the 1.24 series.** `gst1-v4l2codecs` 0001's header names that version. Check that
  Buildroot 2025.02.20 carries the later GStreamer (qtdemux, matroskademux, h265parse) and FFmpeg security fixes.
  Every demuxer and decoder runs inside OneAuto (see Coverage).
- **A compromised OneAuto can open its own Bluetooth sockets.** It can open RFCOMM, L2CAP (PSM ≥ 0x1001) and SCO
  sockets with no privilege. That gives it a radio channel to an attacker's device, even with no Internet.
- **`oneauto-import-cert:37` waits for a child running as oneauto, with no timeout.** Only a OneAuto compromised in
  the same seconds at boot could win that race, and init doesn't wait for this `once` line.
- **`gst1-v4l2codecs` 0002** computes `lines[i] + strlen("DEVNAME=")` before the prefix test: pointer arithmetic past
  a short string, never dereferenced. It is harmless, but undefined behaviour in C.

---

## Coverage: what was examined and found sound

### Earlier findings, re-checked at `a45bcc3`

| Earlier finding | Status |
|---|---|
| P-I1 gpiochip0 grant | Fixed: no gpiochip or i2c line in mdev.conf |
| P-I2 DDC buses | Fixed: no `i2c-dev` |
| P-I3 `clock.tmp` FIFO | Fixed: `oneauto-data::write_atomic` unlinks, then `create_new` |
| P-M1 saved-time read | Fixed: `oneauto-power:38-39`, `[ -f ] && [ ! -L ]`, `timeout -s KILL 2`, `head -c 16` twice |
| P-M2 forward-only clock | Fixed: cap at build + 10 years |
| R-I1 `clean-shutdown` hang | Fixed: `inittab:43`, `touch` under `timeout -s KILL` with redirects |
| R-I2 `health.toml` FIFO | Fixed: `oneauto-data` read |
| R-M1 / F-M3 planted counts | Fixed: `MAX_LOADED = 2^39` (`health/store.rs:28`) |
| R-M2 `ONEAUTO_WATCHDOG` from cmdline | Fixed: `oneauto-run:7` |
| O-I1 OBD to the car's bus | **Open**: H2 |
| D-M1 `mkdir -p -m` | **Open**: L7 |
| vcio (noticed in w2) | **Open**: M3 |
| `oneauto-logcopy copy` hang (noticed in w2) | **Open**: M4 |
| N-1 fontconfig cache on the data partition | Fixed: `XDG_CACHE_HOME=/run/oneauto/cache` |
| N-1 GStreamer registry FIFO | Fixed for non-regular files; a crafted regular file is M5 |
| N-2 aa-wireless phone list | Fixed: `oneauto-data` |
| Task 9 C1, `pin()` race / bind after a failed `rm` | Fixed: `oneauto-dirs`, rename aside, `stat` check, bind only on success |
| Task 9 I1, module lock on early exits | Fixed: lock in `oneauto-modules:118`, and the car's backstop at `:42`, now the shell's own `echo` |
| Task 9 I2, half-open AP | Fixed: `ap_down` |
| Task 9 M2, PMF | **Open**: L3 |
| Glob in `oneauto-dirs` and `inittab.dev` | Fixed: `set -f`, `stat`, no `ls` parse |
| Ten aside names never reclaimed | **Open**: L12 |
| setuid `dbus-daemon-launch-helper` and setuid BusyBox | Fixed: `post-fakeroot.sh:10,14` |

### Root scripts and helpers (sound except as noted)

- **The inittabs.**
  - Every sysinit step before OneAuto (mount, `oneauto-dirs`, `oneauto-dev-perms`, `oneauto-logcopy check`, and in
    dev the dropbear bind and devpts) uses only lstat, stat, one rename, mkdir and mount on the data partition.
  - No root process opens, reads or walks a file OneAuto planted before the first frame.
  - The shutdown order is killall, sleep, magic close plus a bounded `touch`, `logcopy copy` (M4), then
    `umount -a -r`.
- **`oneauto-dirs`.** It runs under `set -f`. Anything but a root 0700 directory is renamed aside, a fresh directory
  is made and checked, and only then bound; every failure means nothing is bound.
- **`oneauto-modules`.**
  - The ui-up read is bounded (`-f`, `! -L`, run as oneauto, `timeout -s KILL 2`, 64 bytes, split under `set -f`).
  - Its state lives in `/run/oneauto-late`, root 0755.
  - The car's 90 s backstop is a builtin write; the lock is read back.
  - The unquoted module list comes from the squashfs.
- **`oneauto-wireless`.**
  - The firewall goes up before any radio. `ap.conf` is validated strictly, which also makes the `sed` substitutions
    safe.
  - The passphrase is written only by builtin `printf` (`ASH_PRINTF` pinned) and filtered out of every relayed line.
  - It fails closed. Its files are root's, in `/run/oneauto-wireless`; `bluetooth/` is created inside the bind only.
- **`oneauto-power`.**
  - The request FIFO is 0620 in root's 0755 directory, one byte, two constants.
  - The saved time is read as oneauto, bounded, and capped.
  - The PWM files are in sysfs.
- **`oneauto-import-cert`.** p1 is mounted read-only with `umask=077`. The files are copied from root's descriptors by
  a oneauto process, with a 64 KiB cap, and p1 goes read-write only to delete.
- **`oneauto-logcopy`.** Its mount points and stage are root's in `/run`. GStreamer's log is read as oneauto. The
  boot numbers it parses are digits from p1. The shutdown `copy` is M4.
- **`oneauto-run`.**
  - `setpriv --nnp chpst -u oneauto:oneauto -d`.
  - The exit count is root's file, parsed as digits.
  - A crash at start is held to one respawn a second.
  - The car unsets `ONEAUTO_WATCHDOG`.
- **`oneauto-dev-perms`.** It only touches character devices on devtmpfs, before OneAuto runs.
- **`post-build.sh` and `post-fakeroot.sh`.**
  - Every dev-only step is under `$2 = dev`, and car and dev build in separate outputs.
  - The certificate guard fails the build without both files unless `ONEAUTO_NO_CERT=1`, and checks that the key
    matches the certificate.
  - The key ends up `root:oneauto 0640`.
  - The setuid launch helper and setuid BusyBox are removed.
- **The `--script` hook** exists in dev scripts only.
- **`oneauto-usb`, `oneauto-wifi`, `oneauto-ap-test`** (dev only).
  - Their state is root's, and the interface name is validated.
  - Wi-Fi credentials go to `/run/wpa_supplicant.conf` with umask 077 and builtin `printf`.
  - The AP test fails closed if its passphrase filter is missing, and reads OneAuto's log under `timeout 5`.
- **`mdev.conf`.**
  - Rules match the whole name and run no `$MDEV` command; block devices are `root:root 600`.
  - Hubs stay root's (`TYPE=^9/` anchored).
  - The grants are M2, M3 and H2 above, plus the watchdog, which is accepted: a compromised OneAuto can reset or
    disable it.

### `oneauto-storage` (the MBR code is w1-sys)

- **The card it works on** comes from the data partition's mount in `/proc/mounts`, which only root's fstab sets.
- **The table check.** It must have the fixed disk signature and entries 1–3 byte for byte, or the card is left
  alone. Only entry 4 is ever written.
- **The write itself.**
  - Sector 0 is read again just before the write and compared with what the plan expects.
  - The write must differ only in bytes 446–509 (entry 4).
  - It is O_DSYNC, read back past the page cache, and on failure the original sector goes back.
- **The arithmetic.**
  - `p4_sectors` saturates, rounds down to 4 MiB, ends a MiB before the card's end and inside MBR's 2^32 sectors, and
    starts exactly where root B ends (`TABLE[2]`).
  - BLKPG gets byte values checked against `i64`; the kernel refuses overlaps.
- **Formatting.**
  - Only an entry this helper wrote (type 0xDA, the exact bytes it computes for this card size) is ever formatted.
  - The kernel's `p4` start and size are checked in sysfs, and it must not be mounted.
  - `mkfs.exfat` gets a node verified to be the right device number.
- **Adoption.** An exFAT boot region with a valid checksum and `VolumeLength` ≤ p4 is adopted, never formatted.
  Everything else in it is the kernel's to validate at mount (H1).
- **A crafted card** (physical access) can make the helper leave the card alone, write entry 4, format beyond
  4300 MiB, or mount a filesystem. Nothing more.
- **Hotplug.**
  - `MDEV` is validated as `sd[a-z]{1,2}[0-9]{0,2}`; `PARTNAME` is only compared with a constant.
  - The mount point is built from hex digits and `-` only.
  - `/run/media` is root's, and directories made earlier must be root's.
  - The flags `RDONLY|NODEV|NOSUID|NOEXEC|NOATIME` can't be undone by the data string.

### The boot path and the watchdog

- **Before the first frame**, OneAuto reads `settings.toml` (non-blocking, capped, every value validated or clamped)
  and opens its log (`open_or_aside`).
- The fontconfig cache is on tmpfs, and GStreamer starts only at the first pipeline.
- The watchdog arms after the first frame, or after 3 s without one.
- A loop of resets or crashes reaches safe mode (wireless and resume off) after 3 in 10 minutes of running time,
  through the clean-shutdown marker and PM_RSTS.
- No planted file that blocks the display loop was found. Persistence through M5 or the inode exhaustion in L12 is the
  remaining way to deny every boot.

### Network exposure

- **hostapd.** WPA2-PSK, CCMP only, no WPS, no EAP, no control socket, `ap_isolate=1`, one station in the car. The
  passphrase has 100 bits from `/dev/urandom`.
- **The car's nftables.** Input is dropped except UDP 67 and TCP 5277 on `wlan0`; there is no forwarding and IPv6
  stays unloaded.
- **The listener.** 5277 is bound to 10.77.0.1 only. A second TCP peer is closed while a session runs.
- **DHCP.** `udhcpd` has no router or DNS option, and its state is root's.
- **The dev image** adds SSH on `wlan0` and `usb0`, plus everything else that isn't `wlan0`. In dev client mode the
  launcher stops before loading any ruleset, so only key-only SSH is exposed. That is expected for the bench.
- **The dev USB-C link**: NCM only, a /30, one lease.
- **Dev SSH**: `dropbear -s` (no passwords). The host key is in root's 0700 directory on the data partition, bound
  before OneAuto.

### Bluetooth

- **The agent** is DisplayYesNo. A confirmation is accepted only inside the window, one at a time, only for the device
  and code on screen. PIN, passkey and `AuthorizeService` are rejected. `JustWorksRepairing = never` protects existing
  bonds.
- **D-Bus.** OneAuto owns no name, may call only `org.bluez` and the bus driver (`UpdateActivationEnvironment`
  denied), and `NewConnection` is honoured only from BlueZ's unique name.
- **Profiles.** AA RFCOMM 8 (`RequireAuthentication`) is a server; HFP HF is a client. Assumed: a client role opens no
  listener (see the assumptions).
- **Gates.** WPP needs a device that is paired and trusted, or the one just confirmed; so does SCO, which must also be
  the device whose SLC is up.
- **Connect and Forget** (w1-calls) take only paired devices. Forget removes the bond and the paging entry, but not
  Wi-Fi access (M1).
- **AT and phonebook parsing.** Lines are capped at 512 bytes, fields at 16, numbers at 32 dial characters, names at
  64 with no control characters; there are 20 indicators and 20 recents, and the command queue holds 16. `ATD` takes
  only `[+]0-9*#`; DTMF is validated.
- **mSBC.** H2 framing is bounded, and `libsbc` is opened by its fixed name only with the opt-in file.
- **The paging and retry loops** back off, and stop for a bond that refused.

### Rust parsers of outside data (random-input tests exist for all but those noted)

| Input | Random-input test |
|---|---|
| AA framing (`MAX_MESSAGE` 8 MiB across channels) and reassembly | `fuzz_frames_*`, `fuzz_reassembly` |
| AA control, AV, input, sensor, mic, Bluetooth, navigation (12), media status (13) and battery (23) | `fuzz_channel_protobufs*` |
| TLS records, the certificate loader | yes |
| WPP (4096-byte cap) | `fuzz_wpp_state_machine` |
| HFP SLC, SCO codecs | `fuzz_hfp_slc`, `tests/sco.rs` |
| ELM327 (4096-byte replies) | `oneauto-obd/tests/elm.rs` |
| `settings.toml` | yes, but the keys are stale (L8) |
| DSP settings | sanitized and clamped, tested; not random |
| Playlists, subtitles, tags (lofty, 64 MiB budget, `catch_unwind`), local art (4 MiB, 4096 px, 32 scans, `catch_unwind`), library index, resume, mountinfo, the update file format | yes |
| The phone's album art (`image`, 1 MiB, 4096 px, 64 MiB allocation cap) | yes, but no `catch_unwind` (L8) |

Playlists refuse absolute paths, drive letters, URLs, `..` above the root and any link along the way. The library
walk doesn't follow links, takes regular files only, and is capped at 16 levels deep and 5,000 entries a directory.

### GStreamer

- **In the image:** coreelements, app, playback (parsebin/decodebin), typefind, ogg, vorbis, isomp4, wavparse,
  audioparsers, id3demux, apetag, aiff, asf, matroska, avi, flv, mpegtsdemux, mpegpsdemux, videoparsersbad,
  video4linux2 (`v4l2h264dec`: the firmware), v4l2codecs (`v4l2slh265dec`: the kernel and the HEVC block),
  videoconvertscale, audioconvert, audioresample, and libav.
- **FFmpeg** is LGPL, decode-only, with no protocols or network. Its decoders are an allow-list: aac, mp3, mp2, alac,
  flac, ape, wma×4, ac3, eac3, dca, opus, h264, hevc, mpeg4, mpeg1/2, vp8, vp9. Its only demuxer is ape.
- **No `subparse`.** Subtitles are Rust.
- **Every demuxer and decoder runs in the OneAuto process.** A crafted file that beats one of them has OneAuto's full
  rights: the head-unit key, the passphrase copy, D-Bus to BlueZ, its devices (M2, M3, H2). Sandboxing local media in
  a process of its own would contain that. It is a design choice, not listed as a finding.
- **The two HEVC patches.**
  - 0001 maps NC12 to DRM NV12 + SAND128, with upstream 1.26.0's layout; the plane offset uses the kernel's
    `height`, not stream data.
  - 0002 probes only `/dev/media0..15` and takes the node name from the kernel's `uevent`, refusing `..`.
  - No memory-safety problem found beyond the informational note.

### Privilege and sandbox

- **The process.** uid and gid 1001. One group: BusyBox `chpst -u` calls `setgroups(1, gid)` (assumed). No
  capabilities after the uid change, NoNewPrivs, and `RLIMIT_DATA` of 2 GiB.
- **What OneAuto can write:**
  - the data partition, except root's `wireless/` (and dev's `dropbear/`);
  - `/run/oneauto` and `/tmp`;
  - its device nodes;
  - three PWM sysfs files;
  - GStreamer's debug log, with the debug flag only.
- **No setuid or setgid file is expected** after `post-fakeroot.sh`. Not checked on an image (L8).
- **The car image** has no getty, no SSH, no `/etc/oneauto-dev`, no `oneauto-usb`/`-wifi`/`-ap-test`, no gadget
  modules, no `dbus-send`, and no `--script` hook.

### Secrets

- **The head-unit key** is `root:oneauto 0640` in the squashfs, and its data-partition copy is the oneauto user's 0600.
  Neither is logged; the build log shows only the subject and the end date. The repo's fixtures are throwaway
  "fake-headunit-v1-test-only" pairs.
- **The passphrase** is never logged (WPP's `Ap` has no `Debug`; the launcher filters it), and copied to p1 only
  through the filtered AP-test report.
- **Link keys** live in root's 0700 directory.
- **Dev Wi-Fi credentials** are in `/run`, mode 0600.
- `secrets/`, `*.key` and `*.pem` are git-ignored, and `deploy.sh` excludes `secrets/`.
- Images in `dist/` contain the key (L7).

### Updates (designed, not built)

- **The signature** is Ed25519 over the header and the manifest, checked before the manifest is parsed. No more than
  16 KiB is allocated before that check.
- **The manifest's SHA-256s** bind every payload byte.
- **Boot file names** can't leave the slot directory or reach `recovery.bin`.
- **Writes** go only to the inactive slot, and a slot is armed only after its read-back matches. The downgrade check
  is L9.

---

## Assumptions to verify on hardware

Each needs the dev image and root over SSH. The ones that need two machines are marked.

1. **The kernel's NTFS and ext4 surface (H1).** Plug in a deliberately corrupted NTFS image and watch `dmesg`. To test
   automatic mounting from a phone: a rooted Android with configfs `mass_storage`, then
   `grep /run/media /proc/mounts`.
2. **usbfs detach without privilege (M2).** As oneauto, open a USB stick's `/dev/bus/usb/...` node and call
   `USBDEVFS_DISCONNECT`, for example with a small `libusb_detach_kernel_driver` program run under
   `setpriv --nnp chpst -u oneauto:oneauto`. Then check that the stick's mount disappears.
3. **The vcio mailbox is unfiltered (M3).** As oneauto, send a harmless tag other than `GET_THROTTLED` through
   `/dev/vcio`, such as `GET_BOARD_SERIAL` (0x00010004). If it answers, the write tags pass too. Don't test the OTP or
   voltage tags.
4. **The shutdown hang (M4).** With `oneauto-debug` on p1, as oneauto, `mkfifo /var/lib/oneauto/oneauto.log.1`, then
   `poweroff`. A Pi still up after 30 s confirms it.
5. **BusyBox `mdev -d` waits for its `*` command (L11).** Use a slow `sd*` device (or a stand-in helper that sleeps),
   then plug in a phone and time when its node becomes `root:oneauto`.
6. **Just Works is auto-accepted (L1)** (needs a second machine). During the pairing window, pair from a Linux laptop
   with `bluetoothctl` → `agent NoInputNoOutput` → `pair <car>` without touching the car. Then on the Pi:
   `dbus-send --system --print-reply --dest=org.bluez /org/bluez/hci0/dev_XX... org.freedesktop.DBus.Properties.Get string:org.bluez.Device1 string:Paired`.
7. **The HFP client role opens no listener (L1)** (needs a second machine). Run `sdptool browse <car address>` from a
   laptop: there should be no Hands-Free record with an RFCOMM channel. Also try an RFCOMM connect to each channel
   from an unbonded laptop and check that only channel 8 answers, and is then closed.
8. **Secure Connections (L2)** (needs a second machine). Run `btmon` during a phone's pairing and reconnect, and look
   for "Secure Connections" and AES-CCM encryption. Then set `SecureConnections = only` and check that the maintainer's
   phones still pair.
9. **Phones and a rotated passphrase (M1).** Change `ap.conf`'s `psk=` between two boots and check that the phone
   still starts wireless AA, given a new passphrase over WPP.
10. **The process's identity.** Run `grep -E '^(Uid|Gid|Groups|CapEff|CapBnd|NoNewPrivs)' /proc/$(pidof oneauto)/status`
    and `tr '\0' '\n' </proc/$(pidof oneauto)/environ | grep -E '^(HOME|XDG_|GST_)'`. Expect `Groups: 1001`,
    `CapEff: 0`, `HOME=/`. With HOME on the data partition, M5 would widen.
11. **No setuid files.** Run `find / -xdev -perm /6000` on both images.
12. **Kernel defaults (M6).** Read `kernel.unprivileged_bpf_disabled`, `kernel.io_uring_disabled`,
    `kernel.perf_event_paranoid`, `kernel.dmesg_restrict`, `kernel.kptr_restrict` and `fs.protected_*`. Run
    `grep -E 'CONFIG_(IO_URING|USERFAULTFD|BPF_SYSCALL|BPF_UNPRIV_DEFAULT_OFF|SECURITY_YAMA)=' /build/out-car/build/linux-*/.config`
    on the build server.
13. **GStreamer's registry (M5).** Time the first pipeline with `GST_REGISTRY` on `/run`, to price the fix.
14. **PMF on brcmfmac (L3).** Add `ieee80211w=1` and check that every rung of hostapd's ladder still starts.
15. **Package patch levels.** Check that Buildroot 2025.02.20's GStreamer 1.24.13, gst-libav and FFmpeg carry the
    2025 security patches: `ls /build/buildroot-2025.02.20/package/gstreamer1/ package/gst1-plugins-good/ package/ffmpeg/`
    for `*.patch`. Check the CYW43455 Wi-Fi and Bluetooth firmware versions against Infineon's advisories.
