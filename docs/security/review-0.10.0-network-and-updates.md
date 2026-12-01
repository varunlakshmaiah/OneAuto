# OneAuto security review 0.10.0: Wi-Fi internet and over-the-air updates

**Status at 0.12.1.** M1: fixed with accepted residuals (wpa_supplicant keeps the network capabilities it needs;
BusyBox udhcpc keeps `CAP_NET_RAW` for DHCP on a packet socket). M2, M3 and L4–L7: fixed in 0.11.0. L1: fixed in
0.12.0 (the clock's trusted base, 0.12.0 review M4). L2: fixed. L3: fixed by the firewall. See the 0.12.0 review's
"Earlier findings" section. The text below is the review as written, at the commit it names.

Date: 30 November 2026. Read-only, at commit **`3d6c778`** (`int`, "ota: the release and recovery public keys"),
through a detached worktree removed afterwards. Nothing was built, run or committed, and no machine was contacted.
Nothing under `secrets/` and no `wifi.txt` was opened. Line numbers are at `3d6c778`.

**Scope.** New code that runs as root, holds capabilities, parses outside data or decides trust:
`crates/oneauto-update` (and its root helper `oneauto-update`, the release tool `oneauto-release`,
`tools/release-ota.sh`), `crates/oneauto-net` (the `net` helper, its HTTPS client, DHCP, SNTP, firewall, store),
OneAuto's sides of both (`crates/oneauto/src/update.rs`, `net.rs`, `clock.rs`), and the root scripts they touch
(`oneauto-power`'s `w`, `oneauto-modules`' `internet=` token, `oneauto-wireless`' move FIFO, `post-build.sh`'s
resolv.conf link, the dev image's DHCP clients).

## Summary

| ID | Severity | Finding |
|---|---|---|
| M1 | Medium | The programs that parse a hostile network (wpa_supplicant, udhcpc, and the helper's own DNS lookups) hold `CAP_NET_ADMIN` and `CAP_NET_RAW` in the init namespace: one memory bug reaches the kernel's nftables code, the hotspot's firewall and the phone's traffic |
| M2 | Medium | Root starts the network helper whenever OneAuto asks: a compromised OneAuto can turn Wi-Fi internet on and join any open network while the maintainer has it off |
| M3 | Medium (dev image only) | Root's DHCP clients on the dev image write `/etc/resolv.conf`, which now resolves into `net`'s own directory: `net` can aim a root write at any file, the boot partition included |
| L1 | Low | Any joined network sets the clock (unauthenticated SNTP), OneAuto saves it as verified, and every later boot restores it: up to 10 years off, which stops every HTTPS check until an honest network corrects it |
| L2 | Low | MAC randomisation: scans fall back to the Pi's own address when the random one can't be set; after a join, scans may keep that network's fixed address (Suspected) |
| L3 | Low | DHCP: a lease may take the dev Ethernet's subnet and its default route; DNS servers may be inside the hotspot's subnet; the dev image's SSH is open to every network it joins |
| L4 | Low (dev image only) | `install-older` is a line OneAuto can write to root's FIFO: design D6's "only from a root shell" is not enforced |
| L5 | Low | OneAuto's drive scan opens update candidates with a blocking open: a crafted ext4 drive hangs the update worker for the whole boot |
| L6 | Low | Nothing limits install requests: a compromised OneAuto can make root remount p1 read-write and rewrite the tryboot sector and the inactive slot in a loop |
| L7 | Low | `release-ota.sh` exposes the whole repository, `secrets/` with both signing seeds included, to a networked `cargo build` |

**Counts:** Critical 0, High 0, Medium 3, Low 7.

**No Critical, no High.** No finding lets a network, a drive or OneAuto install unsigned code, write outside the
inactive slot and p1's two boot sectors, downgrade the car, cross car/dev, or brick the car image. The update
chain holds end to end:
- the signature covers the magic, the length and the whole manifest, and is checked before any parsing (`format.rs:206-225`);
- every payload byte is bound by a per-part SHA-256 and the exact file length;
- root re-reads its own keys, release file and firmware hashes;
- root opens the file itself (`openat2` beneath its base, no symlinks, `O_NONBLOCK`, regular files only);
- the second pass re-hashes what it writes, and everything is read back from the card before the slot is armed.

A hostile network can delay or block updates but can't change what is installed: TLS is transport only. A
compromised `net` helper doesn't reach root except through the kernel (M1).

---

## Medium

### M1. Hostile-network parsers hold the network-administration capabilities

**Where:**
- `crates/oneauto-net/src/bin/oneauto-net.rs:63`: ambient `CAP_NET_BIND_SERVICE`, `CAP_NET_ADMIN`, `CAP_NET_RAW`,
  raised at `:124-131`, so every child inherits them;
- `:669`: wpa_supplicant gets them;
- `:550-554`: udhcpc gets them too. It needs `NET_ADMIN` only because its script (`oneauto-net <event>`,
  `:182-192`) runs `ip` itself;
- `:746`: the helper process itself resolves `pool.ntp.org` with glibc's resolver over the lease's DNS
  servers, while it holds `CAP_SYS_TIME` and `CAP_NET_ADMIN`;
- the system-call filter (`oneauto-data/src/sandbox.rs:12-48`) doesn't restrict netlink, and a failure to install
  it is only logged (`oneauto-net.rs:82-84`).

**Trigger, by whom:**
- a hostile network: any access point in radio range while Wi-Fi internet is on (wpa_supplicant parses every
  beacon and probe response during scans, before any join);
- the joined network's DHCP server (BusyBox's option parser: CVE-2018-20679 and CVE-2019-5747 were in it);
- its DNS server (glibc's resolver, in the helper).

**Impact:** a memory bug in any of these gives code as uid `net` with `CAP_NET_ADMIN` and `CAP_NET_RAW` in the init
network namespace:
- **The kernel.** nf_tables is loaded and reachable. Its run of local root exploits needs nothing more than
  `CAP_NET_ADMIN` (CVE-2022-1015, CVE-2023-32233 and CVE-2024-1086 are background knowledge, not checked against
  the pinned kernel). That is root, and persistence in both slots and p1.
- **The hotspot.** It can rewrite or delete `inet oneauto` and turn forwarding on (net sysctls are writable with
  `CAP_NET_ADMIN`). It can NAT the hotspot and sniff or inject on `wlan0`: the phone, and OneAuto's 5277
  listener, become reachable from the network side.
- **Moving the hotspot.** It can restart the hotspot at will through the move FIFO while no phone is on it
  (`oneauto-wireless:320-345` has no rate limit), so wireless Android Auto can't connect.
- **Updates.** It can block or delay them through DNS, the clock and the firewall. It can't change what is
  installed.

**Status:** Confirmed (the privileges). Exploiting it needs a memory bug in one of those programs.

**Smallest fix:**
1. udhcpc needs only `NET_RAW` and `NET_BIND_SERVICE`. Make the script only write the checked lease (it already
   writes `/run/oneauto-net/lease`), and let the helper run `dhcp::apply`'s three `ip` calls when `look()` sees a
   new lease. Lower `CAP_NET_ADMIN` from the ambient set in udhcpc's `pre_exec`.
2. Run `time_check` (the DNS lookup, the UDP exchange, `clock_settime`) in a child that keeps only `CAP_SYS_TIME`.
3. In `oneauto-wireless`, take at most one move a minute.

### M2. Root doesn't enforce the maintainer's Wi-Fi internet switch

**Where:**
- `buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-power:140`: `w) net ;;` starts the helper on any `w`;
- `:113-129` checks nothing about the maintainer's setting;
- `oneauto-modules:50-55` parses `internet=` from ui-up but writes only `radio` for root (`:118`).

The design promises "with Wi-Fi internet off nothing new starts" (N11) and "no connection unless the maintainer switches
Wi-Fi internet on" (N18). Only OneAuto keeps that promise.

**Trigger, by whom:** a compromised OneAuto (for example through a phone's Android Auto stream):
1. it writes `w` to `/run/oneauto-power/request`;
2. it sends `join <hex> open 0 -` on `/run/oneauto-net/sock`.

With wireless Android Auto on (brcmfmac and the nft modules loaded, the usual case), the helper adds `wlcli0` beside
the hotspot and joins. Nothing is shown outside OneAuto's own screen.

**Impact:** an internet path for exfiltration, in a car whose owner has Wi-Fi internet off: the cabin microphone,
location and contacts. This is the one capability a compromised OneAuto otherwise lacks. It can join any open network
in range.

**Status:** Confirmed.

**Smallest fix:**
1. `oneauto-modules` writes the boot's `internet` token next to `radio` in root's `/run/oneauto-late/`.
2. `net()` returns unless that token is `on`.

The token is read at ui-up, before any phone or network has reached OneAuto that boot. Limits: OneAuto writes ui-up,
so a compromise that persists on the data partition (0.9.0-rc1 M5) still gets through. Within a boot where the
owner turned Wi-Fi internet on, joining any network is by design.

### M3. Dev image: root writes `/etc/resolv.conf` through `net`'s directory

**Where:**
- `buildroot/board/oneauto/post-build.sh:123`: `/etc/resolv.conf` → `/run/oneauto-net/resolv.conf`;
- `oneauto-power:118`: that directory belongs to `net` (`net:oneauto 0750`);
- on the dev image, root runs Buildroot's `/usr/share/udhcpc/default.script` for eth0 (`inittab.dev:15`,
  `ifup -a`) and for wifi.txt (`inittab.dev:17`, `oneauto-wifi:29-32`);
- that script rewrites `/etc/resolv.conf` at every deconfig, bound and renew (`grep -v … > tmp; cat tmp > …;
  echo nameserver … >> …`; Buildroot's `package/busybox/udhcpc.script`, which is not in this repository).

**Trigger, by whom:** code running as `net` on the dev image (M1's chain: there the helper uses `wlan0` when there is
no wifi.txt). It owns the directory, so it can replace `resolv.conf` with a symlink to:
- `/dev/mmcblk0p1`;
- `/run/oneauto-update/tryboot` (it doesn't exist; the write creates it, owned by root);
- a root file on the data partition.

At eth0's next lease or renew, root writes through the link. `fs.protected_symlinks` doesn't apply: the directory
isn't sticky.

**Impact:**
- **The boot partition.** Root writes a copy of the target's lines plus `nameserver` lines at offset 0 of p1. The
  FAT boot sector is overwritten, and the card doesn't boot until it is re-flashed.
- **The shutdown flag.** A root-owned regular file at `/run/oneauto-update/tryboot` makes the next reboot a
  tryboot.
- **The convention.** This breaks the project's rule that no root command goes through a path a less trusted uid
  can replace.
- **Functional, dev.** The helper empties the file at start and at every DHCP change (`oneauto-net.rs:316`,
  `:547`), so starting it drops eth0's DNS.

The car has no root DHCP client (`test-rootfs.sh:120`), so it isn't affected.

**Status:** Confirmed (the path, and that root's script writes `/etc/resolv.conf`). The exact writes are from
Buildroot's script: confirm them in the build's output.

**Smallest fix:**
1. `net()` makes a root-owned `/run/oneauto-dns` (0755) holding `resolv.conf` owned by `net`, mode 0644.
2. `/etc/resolv.conf` links there.
3. The helper writes the file in place (truncate and write, not tmp and rename).

`net` can then change the file's text, never where it points.

---

## Low

### L1. The clock follows any joined network, persistently

**Where:**
- `oneauto-net.rs:745-773`: the first SNTP answer, from wherever the network's DNS says `pool.ntp.org` is, sets
  `CLOCK_REALTIME` and writes `network`;
- `sntp.rs:43-49`: the only bounds are the build time to 10 years after it;
- `crates/oneauto/src/clock.rs:113`: a verified source may move the saved time either way;
- `oneauto-power:39-53`: the saved time is restored, forward only, at every boot.

The origin-timestamp check stops off-path spoofing only.

**Trigger, by whom:** the joined network (its operator, or anyone on its path).

**Impact:**
- **Forward.** A clock up to 10 years ahead is saved and restored at every boot (no RTC). Every certificate then
  looks expired: update checks, and later maps, fail as "couldn't reach" until an honest network's SNTP answers.
- **Back.** Set back to the build time, certificates issued since look not yet valid.
- **The status bar** shows the wrong time as verified.

What it can't reach: what is installed (signatures carry no time), wireless Android Auto (`aa-session/src/tls.rs`
accepts any certificate), the update trial (`CLOCK_BOOTTIME`) and the 12-hour scheduling (`Instant`).

**Status:** Confirmed.

**Smallest fix:**
1. Save network time forward only, like any other guess.
2. Refuse an SNTP step of more than a year past the saved time. A real step that large (a car unused for a year)
   then shows as unverified once.

### L2. MAC randomisation has gaps

**Where:**
- `oneauto-net.rs:663-667`: if `ip link set … address` fails, the failure is logged and wpa_supplicant starts anyway.
  Scans then use the chip's own address (on `wlcli0`, the one `iw` derived from it);
- `wpa.rs:138-141`: `mac_addr 3` and `mac_value` per network;
- `etc/oneauto/wpa-net.conf`: no `preassoc_mac_addr`.

**Trigger:**
- brcmfmac refusing the change on that interface (hardware check H4b, not run yet);
- Suspected: after a join the interface keeps that network's HMAC address. The helper then keeps scanning for the
  network wherever the car goes for the rest of the boot (the rescan backoff in `machine.rs`).

**Impact:** probe requests with a fixed identifier, so the car can be tracked from place to place (N19's aim).
Joins should fail closed: wpa_supplicant aborts an association whose address it can't set. That is Suspected, and
the same hardware check covers it.

**Status:** Confirmed (the fallback); Suspected (the address that stays).

**Smallest fix:**
1. Report `Fail::Iface` instead of starting wpa_supplicant when the random address can't be set.
2. Add `preassoc_mac_addr=1` if brcmfmac advertises scan randomisation. Otherwise set a fresh random address after
   each disconnect while not joined.

### L3. DHCP values that still reach too far

**Where:**
- `dhcp.rs:74-77` checks overlap with the hotspot's 10.77.0.0/24 only;
- `:122` `ip route replace default` replaces any default route;
- `:83-87` accepts any unicast DNS server, 10.77.0.x included;
- `firewall.rs:14` opens SSH on the client interface on the dev image (dropbear `-s`, so keys only).

**Trigger, by whom:** the joined network's DHCP server.
- **Dev image with eth0 up.** A lease in the Ethernet's subnet adds a second connected route, so replies to the Mac
  may leave over Wi-Fi, and the default route moves to Wi-Fi.
- **Car and dev.** A DNS server of 10.77.0.2 sends the unit's lookups to the phone on the hotspot (10.77.0.1 goes
  nowhere).
- **Dev image.** Its SSH answers on every network it joins.

**Impact:** dev traffic visible to or broken by a hostile network; DNS names (not contents) leak to the hotspot's
phone.

**Status:** Confirmed.

**Smallest fix:**
1. Refuse a lease that overlaps an address already on another interface.
2. Add the default route with `metric 600`, so eth0's wins.
3. Refuse DNS servers inside `HOTSPOT_NET`.

### L4. Dev image: OneAuto can downgrade it without a tap

**Where:**
- `crates/oneauto-update/src/helper.rs:51` accepts `install-older` from any FIFO writer;
- the root shell's `oneauto-update install … --older` writes the same FIFO (`bin/oneauto-update.rs:79`), which is
  group-writable by `oneauto` (`:485-488`);
- `install.rs:58` allows it on the dev image.

Design D6 says "only from a root shell, never from the screen".

**Trigger, by whom:** a compromised OneAuto on the dev image:
1. it fetches an older signed dev bundle (releases are public) into `/var/lib/oneauto/download/`;
2. it writes `install-older …`;
3. it writes `restart`.

**Impact:** the dev unit runs an older version with known holes. The car refuses older versions in root
(`admit`), so it isn't affected. The same holds for D8's "installing always needs a tap", which root can't see;
on the car that is harmless, because only newer signed bundles pass.

**Status:** Confirmed.

**Smallest fix:** take `install-older` only on a second FIFO in a root-only directory (for example
`/run/oneauto-update/root/request`, root 0700). The CLI writes there.

### L5. A drive can hang the update check

**Where:**
- `crates/oneauto-update/src/source.rs:27-30` trusts the directory entry's type;
- `:43` opens with `File::open`: blocking, as OneAuto;
- it is called from the update worker (`crates/oneauto/src/update.rs:306`) on every check, "Check when online"
  included.

**Trigger:** a hostile USB drive. On an ext4 drive, a directory entry can say "regular file" for an inode that is a
FIFO; the kernel doesn't cross-check them.

**Impact:** the update worker blocks for good: Check, Install and Restart do nothing for the boot. With the drive
left in and "Check when online" set, that happens every boot. Root's side isn't affected (`O_NONBLOCK`, `fstat`).

**Status:** Confirmed (the blocking open); Suspected (the crafted image needs a test).

**Smallest fix:** open with `oneauto_data::open` (`O_NONBLOCK|O_NOFOLLOW`, then `fstat` regular), as
`FileFetch` already does.

### L6. Install requests aren't limited

**Where:**
- `bin/oneauto-update.rs:707-776`: every `install` clears `armed` and runs the whole sequence again;
- `install.rs:82` and `:127`: two writes to tryboot.txt's sector each time;
- `:83`: p1 is mounted read-write each time, and the slot's directory removed and written again.

**Trigger, by whom:** a compromised OneAuto with any newer signed bundle in `/var/lib/oneauto` writes `install …`
in a loop.

**Impact:**
- **Wear.** Writes concentrate on a few sectors of p1: its boot sector's dirty bit at every mount and unmount, the
  FAT, and tryboot.txt's sector. That matters on cards with weak wear levelling.
- **Exposure.** p1 stays mounted read-write most of the time. The design (§4, "What the model can't cover") counts
  that as the exposure to a card that corrupts unwritten sectors on power loss.
- **Worst case:** p1 unreadable, and a re-flash.

OneAuto can already wear the data partition, but not p1.

**Status:** Confirmed.

**Smallest fix:**
1. When the bundle's version and root hash equal what this run already armed, answer Ready without writing.
2. Take at most three installs a boot.

### L7. The signing seeds are visible to the build

**Where:**
- `tools/release-ota.sh:80-83` (keygen) and `:93-96` (pack and sign) mount the repository at `/src` read-only.
  That includes `/src/secrets/`, with both seeds (the recovery one until the maintainer moves it offline);
- the same container runs `cargo build`, so every dependency's build script and proc-macro runs, with network
  access.

**Trigger:** a malicious or hijacked crate version in `Cargo.lock` (supply chain).

**Impact:** such a crate already reaches the car through the image. Here it would also take the recovery key, whose
job is to recover from exactly that.

**Status:** Confirmed (the mount).

**Smallest fix:**
1. Build `oneauto-release` with `secrets/` masked (`--mount type=tmpfs,dst=/src/secrets`).
2. Run it with `--network none` and only the one seed mounted.

Separately: confirm `secrets/ota-recovery.seed` has been moved offline. Not checked here, since `secrets/` was not
opened.

---

## Checked, no finding

- **The manifest.**
  - Every field sits inside the signed bytes, and at most 16 KiB is read before the check.
  - Part names can't leave the slot directory: no `/` outside `overlays/`, no leading dot, so no `..`
    (`format.rs:229-232`).
  - The sizes can't overflow: the boot total is capped at 20 MiB, the root at 2 GiB, and the file at its exact
    length.
  - Nothing is decompressed.
- **Boot sectors.**
  - The byte offsets come from FIBMAP and are proven by a raw compare at start (`bin/oneauto-update.rs:340-374`).
  - Each write needs the old sector to start `[all]\nos_prefix=`, and is read back.
  - The partitions come from constants and the card that holds the data partition, never from a request or a
    bundle.
  - The root partition is opened `O_EXCL`, and its size is checked.
- **Swapping the bundle file.** Covered by the second hashing pass and the read-back. A FIFO is refused by
  `O_NONBLOCK` and `fstat`, and a device by `nodev`. A symlink is refused by `RESOLVE_NO_SYMLINKS`, and a drive's
  links by `nosymfollow`.
  - One small gap: the Data base takes any path under `/var/lib/oneauto`, root's 0700 directories included. That
    lets OneAuto learn whether a root-only path exists there, and nothing more.
- **Downgrade, kind, `from`, firmware pair.** All enforced by root from its own read-only root (0.9.0-rc1 L9 is
  closed). An empty or garbled `update-keys` makes the helper "Unavailable".
- **Health.**
  - The old system can't confirm a slot.
  - A compromised OneAuto can veto updates (crash in the trial, or never send the request), but it can do that
    anyway: it owns the only install path on the car. Re-flash is the remedy.
  - An unhealthy or crashed helper leaves the old slot as the default.
- **Requests.** The FIFO is `root:oneauto 0620` in root's 0755 directory. A reader is held up at most 2 s. The
  restart flag is root's file in root's directory, so OneAuto can't plant it.
- **The net helper's privilege drop.** The bounding set is dropped first, then groups cleared, gid and uid set, the
  capabilities set, ambient raised, and no-new-privs set. Only stdin, stdout (`/dev/null`) and stderr
  (`/dev/kmsg`) stay open. `CAP_SYS_TIME` isn't ambient, so no child gets it.
- **OneAuto → helper.** A closed command set, with the SSID in hex and the passphrase validated (printable, no
  newline; quoted values are taken to the last quote). No command returns a passphrase. The store is 0600 in a
  0700 directory. The control socket can't be reached by `oneauto` (no shared group). No `SAVE_CONFIG`, and
  `update_config=0`.
- **Scan names** are exposed only to group `oneauto` (`/run/oneauto-net` is 0750) and never logged.
- **Firewall.**
  - Loaded before wpa_supplicant starts; a failed load stops the join.
  - Inbound on the client interface is replies only; forwarding is dropped in both tables.
  - `ipv6` is a module that is never loaded (and module loading is locked).
  - A packet arriving on the client interface addressed to 10.77.0.1 is dropped by both tables.
- **DHCP otherwise.** Only `ip`, `subnet`/`mask`, `router`, `dns` and `lease` are read, all strictly parsed. A
  route into the hotspot's subnet can't be made, and MTU, hostname, domain and static routes are ignored.
- **HTTPS.** rustls with webpki and the CA bundle; redirects must be HTTPS; head, body and deadline are bounded; a
  cut body is an error; a mixed resume is caught by the final SHA-256.
- **The move FIFO.** Five bytes, matched against nine frequencies, and root checks for associated stations itself.

## Worth keeping

- The bundle's signature is checked before any parse, and every byte after it is bound by its hash and the length.
- Root's two-pass write with read-back past the page cache: it defeats a drive or a file that changes between
  reads.
- Sector offsets proven against the filesystem, and a guard on every raw write.
- The `net` helper is closed: hex on the wire, no passphrase readback, no free text in the status file.
- TLS treated as transport only, so the clock and DNS never decide what is installed.
- The firewall goes in before association and fails closed.

**Not reviewed:**
- `policy.rs`'s channel rules and the rest of `machine.rs` beyond action ordering;
- the Network and Software update pages' UI code;
- the test suites;
- Buildroot's `default.script` itself (M3);
- everything only hardware can show (brcmfmac's address change, tryboot, power loss).
