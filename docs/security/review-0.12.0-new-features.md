# OneAuto security review 0.12.0: the six new features

**Status at 0.12.1: every finding below is fixed** (released in 0.12.0; see `CHANGELOG.md`). C1, H1, M1–M4 and
L1–L8 are fixed. M5 is fixed for Bluetooth music (RTP, SBC and AAC decode in the restricted `oneauto-btaudio`);
local files' AAC and opt-in mSBC calls still decode inside OneAuto. The fixes have not been re-reviewed independently.
The text below is the review as written, at the commit it names.

Date: 1 December 2026. Read-only, at commit **`719e4b6`** (`int`, 0.12.0-pre1), in a detached worktree removed
afterwards. Nothing was built, run or committed, and no machine was contacted. Nothing under `secrets/` and no
`wifi.txt` was opened. Line numbers are at `719e4b6`.

**Scope.** What is new since 0.10.0 (`3d6c778`) and is privileged, faces a device or parses outside input:
- root's `oneauto-power` (all 15 request bytes), `oneauto-canup`, `oneauto-ttyperm`, mdev rules, `oneauto-wireless`' `stop`/`back`;
- `oneauto-can` (car CAN, sensor bus, canbox, DBC, sniffer);
- `oneauto-radio` and its worker programs;
- Bluetooth music (A2DP/SBC/AAC/AVRCP, in-process);
- `oneauto-maps` (PMTiles, in-process);
- `oneauto-mesh`;
- f-install's camera, power latch, display, support bundle and security fixes;
- the clock across its five sources.

## Summary

| ID | Severity | Feature | Finding |
|---|---|---|---|
| C1 | Critical | CAN | Which interface may transmit is decided by OneAuto alone: a compromised OneAuto brings the car's interface up not listen-only, and then OneAuto itself or the CAN process sends on the car's bus |
| H1 | High | CAN / root | `oneauto-canup` writes, chowns and chmods as root inside `/run/oneauto-can`, a directory the `can` user owns: a compromised CAN process aims root's write at the SD card's raw node (the unit bricked) or takes root |
| M1 | Medium | Power | The keep-power latch has one off switch, OneAuto's ignition reading. An unknown reading counts as "on" and turns the battery cut-off off: a dead or crash-looping sensor process, or a spoofed `BattV`, keeps the unit on until the car's battery is flat |
| M2 | Medium | Camera / sensor bus / canbox | `body.reverse` from any CAN-process source (a sensor-bus node's own suggestion, the canbox's guessed tables, a DBC) takes the whole screen while driving: no speed gate, no way to dismiss it, no owner opt-in. The same holds for the full-screen coolant alert |
| M3 | Medium | Radio (TPMS) | Anyone transmitting on 433 MHz with a tyre's (broadcast) ID raises the full-screen "Puncture" alert, and can raise it again every few seconds by alternating the readings |
| M4 | Medium | Clock | Unverified sources (RDS, SNTP) move the clock forward by up to a year and OneAuto saves it. The honest network is then refused for good (more than 2 days behind). SNTP also overrides RTC and GNSS. L1 is not closed |
| M5 | Medium | Bluetooth / camera | FFmpeg's AAC decoder runs inside OneAuto on bytes from any paired phone (music is on by default for every phone), as does `decodebin` on any USB "camera". A memory bug there is a compromised OneAuto, the first step of C1 |
| L1 | Low | Maps | A crafted PMTiles file on a USB drive makes OneAuto hold about 64 MiB per directory (16 files, 8 cached leaves each), opened on the display thread: the unit runs out of memory or stalls, the reverse camera with it |
| L2 | Low | Support bundle | GPS positions leak through the pretty-printed Devices info (`{:#?}`). Saved network names, mesh names and messages, and place names are not in the redaction list |
| L3 | Low | Root `b` | No limit on support copies: a compromised OneAuto keeps p1 (the FAT boot partition) mounted read-write and fills it in a loop (the class of 0.10.0's L6) |
| L4 | Low | Root `d` | The hw file can make a wired car input (ignition, reverse) an output driven high: a pin is refused only if it is an input on the same line |
| L5 | Low | Wireless | Since pre2 a hotspot move no longer waits for the phone. A compromised `net` helper drops wireless Android Auto once a minute, and root's comment still says a phone is never moved |
| L6 | Low | Cross-cutting | `/run` is one tmpfs with no size cap, and every helper user (`radio`'s C decoders included) owns a directory in it. Filling it takes RAM and root's own `/run` |
| L7 | Low | Mesh | The message history outgrows its own read cap (256 KiB) and is lost at the next start. Every stranger's broadcast rewrites the whole file with two fsyncs |
| L8 | Low | Bluetooth | A paired phone moves the volume to the ceiling in one step (100 % without the External DSP profile) |

**Counts:** Critical 1, High 1, Medium 5, Low 8.

**What holds:**
- The SBC decoder and the RTP depacketiser can't panic or allocate on hostile frames: bitpool, subbands, indices and shifts all checked, and the PCM buffer is fixed.
- The PMTiles header, varints, offsets, gzip size and image dimensions are all bounded.
- The mesh protobuf parser is bounded.
- The DBC parser, the `.map` parser and the candump player are bounded (start bit at most 63, length 1 to 64, `checked_add`, frames at most 8 bytes).
- The radio's JSON and NMEA parsers are bounded.
- RDS text is printable ASCII.
- The radio's decoders inherit uid `radio`, no new privileges, and an AF_UNIX/AF_NETLINK-only filter, so they have no network.
- The mesh region is locked to India (`wire.rs:198-204`).
- Position sharing starts at "on request" and is not saved.
- Tyre IDs are never auto-assigned.
- The Emergency page's "licensed" flag only shows a notice: the RTL-SDR can't transmit.
- The updater's "not while driving" gate uses the OBD broker's speed only, so no sensor-bus node or canbox can open it.
- Nothing new starts before the first frame.

---

## Critical

### C1. Whether the car's bus can be transmitted on is OneAuto's decision

**Where:**
- `oneauto-canup:20-46`: each interface's role comes from OneAuto's file `/var/lib/oneauto/can`.
  - `car` brings the interface up `listen-only on`; `bus` brings it up `listen-only off` (`:30`, `:42`).
  - The only check is the role's word. Root has no notion of which HAT channel is wired to the car.
- `oneauto-can.rs:466` (`Cmd::Use`) and `sock.rs:164-169`: the CAN process opens a `Talker` for whatever OneAuto calls `bus`. The `Listener` type and its `compile_fail` doctest guard against coding mistakes, not against the role being lied about.
- `oneauto-data/src/sandbox.rs:89-92`, `oneauto/src/main.rs:163`: OneAuto's filter is the deny-list with only `AF_ALG` refused, so OneAuto can open its own `AF_CAN` raw socket. So can `net` (`oneauto-net.rs:85`).
- The third layer is weak. `bus.rs:174` `may_send` = "no foreign frame yet and a node heard", and the engine drains its outbox right after each frame (`oneauto-can.rs:595-602`). On a car bus whose first frame is an 8-byte one with an ID from 0x101 to 0x13E, the registry takes it for a heartbeat (`bus.rs:211-225`) and sends an announce request at IDs 0x041-0x07E, top priority, before a second frame arrives.
- "Confirmed twice on the Devices page" is a gate inside the process this finding assumes is compromised. **Suspected:** a compromised CAN process can probably drive that page through injected keys too. Its `key ok 1` lines reach the shared input router (`vehicle/can.rs:344`, `:464-467`), and a device's keys act on the default map with no owner opt-in (`input/keys.rs:287`).

**Trigger, by whom:**
- A compromised OneAuto: from Android Auto, A2DP/AAC (M5), a PMTiles file or a USB camera.
- It writes `can0 bus 125000` (or `500000`), then sends `c`.

**Impact:**
- The car's HS-CAN controller acknowledges frames and sends error frames. At a wrong bit rate it corrupts every frame on the bus while the car is driven (ABS, ESP, engine).
- OneAuto, or the CAN process told `use can0=bus:...`, can then write arbitrary frames.
- The maintainer's rule "nothing ever transmits on the car's buses" rests on OneAuto alone.

**Smallest fix:**
1. Root decides which interface may ever be `bus`, from something OneAuto can't write: a fixed name in the image (e.g. only `can1`, if HAT channel 1 is never wired to the car) or a line in a root-read file on p1 that the maintainer edits on a computer.
2. `oneauto-canup` brings every other interface up `listen-only on`, whatever the file says, and writes the allowed name into root's own `/run/oneauto-canbus`.
3. `oneauto-can` opens a `Talker` only for that name.
4. Add `AF_CAN` to the families the deny-list refuses (OneAuto never needs it), so `net` loses it too.
5. Optionally, `may_send` waits for 3 heartbeats from one uid with no foreign frame over 3 s.

---

## High

### H1. Root writes and chowns inside the `can` user's directory

**Where:**
- `oneauto-canup:17-18`: `/run/oneauto-can` is created `can:oneauto 0750`, so the CAN process owns it and can rename or replace anything in it, `dbc` included.
- `:50`: `[ -d "$o/dbc" ] ... && chown can:can "$o/dbc"`. `-d` and `chown` both follow a symlink.
- `:58-59`, for each of the maintainer's DBC/map files:
  - `head ... >"$o/dbc/$b.tmp"` is root's shell redirect: `O_CREAT|O_TRUNC`, following a symlink;
  - then `chown can:can` and `chmod 0640` on the same path, which follow it too;
  - then `mv`.
- The CAN process knows every `$b`: it reads the copies at `$o/dbc/$b`.
- `fs.protected_symlinks` doesn't help: the directory is not sticky or world-writable.

**Trigger, by whom:** a compromised CAN process. Its inputs are hostile CAN frames, canbox bytes, DBC files and `replay.log`, all parsed in safe Rust, so this is the second step of a chain. It plants either of:
- `dbc -> /dev`, `/run/oneauto-power`, `/var/lib/oneauto` or any directory;
- `dbc/<name>.tmp -> /dev/mmcblk0`.

The next `c` fires it: at every boot (`Vehicle::ui_up` → `sync_can`) and at each CAN settings change.

**Impact:**
- Through `/dev/mmcblk0`, root writes up to 1 MiB of DBC text over the card's MBR. The unit doesn't boot again until the card is reflashed on a computer.
- Through `chown`, the `can` user gets any file or directory:
  - the raw card node: it can rewrite the root slots, so unsigned code runs as root at the next boot;
  - root's power directory: it can replace the request FIFO and the GPIO lists;
  - `/dev`: it can swap `/dev/kmsg`, which root writes with `>>`.
- This is the 0.10.0 M3 class, on the car image this time.

**Smallest fix:**
1. Copy the DBC files into a directory root owns: `/run/oneauto-candbc`, `root:can 0750`, each file `root:can 0640`, written by root through a temporary file in that directory, then `mv`.
2. `oneauto-can` reads them from there.
3. Never `chown` or write a path below a directory that a helper user owns.

---

## Medium

### M1. The latch stays on whenever the ignition reading is missing

**Where:**
- `power/mod.rs:193`: `let on = i.ignition != Some(false)`. Unknown counts as on.
- `power/ignition.rs:35-42`: no wired reading (0) falls back to the simulated file, which on the car means "on".
- `vehicle/mod.rs:482`: the reading becomes 0 whenever the sensor process exits.
- `power/mod.rs:213`: the battery cut-off acts only with `!on`.
- `display/run.rs:1371-1374`: the cut-off's voltage is any non-simulated `BattV`, a sensor-bus node's suggestion included (M2's path).
- The latch board (`docs/user/power-wiring.md:41`) has no timer of its own. Root releases the output only after `p` (`oneauto-power:182-190`).

**Trigger, by whom:**
- The sensor process down, or crashing every few seconds (each unknown sample resets the off timer and ends the grace period at `power/mod.rs:194-199`). A bad GNSS or USB "u-blox" device (vendor 1546, `oneauto-ttyperm`) is one way to make it crash.
- A sensor-bus node publishing a healthy `vehicle.batt_v`.
- A compromised OneAuto.

**Impact:** with the ignition off the unit stays powered (about 3-5 W) until the car's battery is flat: a car that won't start, in a remote place.

**Verify (asked):**
- OneAuto's machine lets the updater win: `writing` holds against everything but a shutdown already begun (`power/mod.rs:184-190`, `:216-224`).
- Root's `p` and `r` (`oneauto-power:385-386`) don't ask the updater, so a compromised OneAuto can still cut a write. A/B limits the damage to the inactive slot, except during the two single-sector writes to p1.

**Smallest fix:**
1. A root backstop in `oneauto-power`'s background part. Root already exported the ignition pin; if it reads off for longer than the grace period plus the longest hold (about 45 minutes), root runs `: >$d/off; poweroff`.
2. In OneAuto, an unknown reading after a known "off" keeps "off", and the battery cut-off also acts when the ignition is unknown.

### M2. Untrusted channels hold the reverse camera and the takeovers

**Where:**
- `vehicle/can.rs:157-164`: a sensor-bus node's value goes to "the maintainer's choice, else the node's suggestion". A node announcing `body.reverse`, `vehicle.batt_v` or `engine.coolant_c` is published with no owner action.
- `vehicle/can.rs:550-552`: any `Chan::Reverse` from the CAN process sets `Vehicle::reverse`. The sources are a sensor-bus node, the canbox and a DBC mapping.
  - There is no `s.has("body")` check, unlike the wired input (`vehicle/mod.rs:476`).
  - The canbox's reverse bit is from unconfirmed type tables (`canbox.rs:50`, `:190`; the notes say to confirm them with a day's log).
- `oneauto-camera/src/lib.rs:123-144`, `display/run.rs:1486`: reverse pre-empts every screen and tells the phone to go native.
  - There is no Back while it is on and no speed check.
  - The only gate is "a camera added" (`camera.rs:57-58`).
- The coolant "Engine too hot" alert is a tier-3 takeover (`vehicle/drive.rs:229`) that the same suggested channel drives.

**Trigger, by whom:** a hostile or faulty node on the sensor bus, a canbox whose frame types are mis-decoded, a compromised CAN process, or a compromised `sensors` process (for the wired input).

**Impact:** the projection (navigation) is replaced by the camera picture while driving, for as long as the source says reverse, with nothing the driver can do.

**Smallest fix:**
1. A node's suggestion stays a suggestion: publish a channel only once the maintainer picks it. At least never take `body.*`, `vehicle.batt_v` or `vehicle.speed_kph` from a suggestion.
2. Take `body.reverse` from the CAN process only when the maintainer added "Reverse from the canbox/CAN".
3. The reverse view yields (a Back that holds until reverse is next released) when a fresh OBD speed is above about 15 km/h.

### M3. A transmitter on 433 MHz raises the "Puncture" takeover at will

**Where:**
- `vehicle/drive.rs:244-247`: a pressure under 70 % of the low limit is a tier-3 full-screen takeover.
- `:281`: the acknowledgement is forgotten as soon as the condition clears (`acked.retain(|a| self.active.contains(a))`). One normal reading followed by a low one raises the takeover again.
- `:513-528`: only assigned IDs count, but those IDs are sent in the clear about every minute while driving.
- With four corners there are four independent alerts.

**Trigger, by whom:** anyone nearby with a 433 MHz transmitter (an RTL-SDR shows the IDs; a cheap SDR or a TPMS tool sends them).

**Impact:** a full-screen alert telling the driver to slow down and stop, repeatable every few seconds while driving, covering navigation.

**Smallest fix:**
1. Keep an acknowledged TPMS alert acknowledged for that tyre for this drive, or at least 10 minutes after it clears.
2. Require two low readings 30 s or more apart before a TPMS-sourced takeover.

### M4. The clock: forward moves stick, and the honest network can't undo them (L1 not closed)

**Where:**
- RDS: `oneauto-power:355-379`. Up to a year ahead of or 2 days behind the kernel's clock, once a boot, when the clock came only from the saved time or nothing. There is no RTC write.
- Saving: `clock.rs:124-126`, `power/mod.rs:637`. An unverified source's time is saved whenever it is later than the saved one, and root restores the saved time at the next boot (`oneauto-power:202-217`). Each boot an FM transmitter can add another year, up to the image's 10 years.
- SNTP: `sntp.rs:62-73`. A network's time more than 2 days before the kernel's clock is refused. Once the clock is pushed forward, every honest network is refused for good.
- SNTP vs RTC and GNSS: `oneauto-net.rs:858-862`. The network helper sets the clock without looking at root's source word, so a joined network moves an RTC- or GNSS-set clock by up to a year. The stated order (RTC over SNTP) is not enforced.
- GNSS: `oneauto-power:326-349`.
  - Only "after the build, within 10 years" is checked, not the distance from the kernel's clock.
  - It is written to the RTC (`:348`).
  - With an RTC fitted, the RTC wins every later boot and GNSS is never asked again (`:328`).
  - A GNSS spoofer, or a USB device claiming vendor 1546 (made `sensors`' by `oneauto-ttyperm`), sets that once when the RTC is new or flat.
- RTC (Suspected): `i2c-1` is `root:sensors` (`mdev.conf:38`) and the RTC is at 0x68 on that bus (`oneauto-power:73`). `I2C_SLAVE_FORCE` needs no capability, so a compromised `sensors` process can write the RTC's registers directly.
- The SNTP child still resolves `pool.ntp.org` over the network's DNS while it holds `CAP_SYS_TIME` (`oneauto-net.rs:103-108`, `:841`). A resolver bug would set any time, past `sane()`.

**Trigger, by whom:**
- An FM transmitter (or a station with a wrong CT) on a unit without an RTC or GNSS fix.
- A Wi-Fi network the maintainer joins.
- A GPS spoofer.
- A compromised `sensors` process.

**Impact:**
- The clock months or years ahead, for good: every HTTPS check fails, so over-the-air updates and the network's time stop.
- USB updates and an honest GNSS fix (no RTC) still recover it.
- 0.10.0's L1 is only half closed. The backward case is fixed; the forward case is now harder to undo than before.

**Smallest fix:**
1. Save only verified times. For RDS and SNTP, never save beyond the last saved time plus the uptime.
2. `sane()` measures against the last *verified* time (root's `rtc`, `gnss` or `network` word), not the kernel's clock, so the honest network can correct a guess.
3. The network helper doesn't set the clock when root's word is `rtc` or `gnss`.
4. GNSS gets the same distance bounds as the others when the clock already came from the RTC or the saved time, and writes the RTC only when the RTC had no valid time.

### M5. Large C decoders inside OneAuto, fed by a paired phone and by any USB "camera"

**Where:**
- AAC: `audio/aac.rs:1-8`, `:32-35` (`avdec_aac_latm`, FFmpeg) on a paired phone's LATM frames, in OneAuto's process.
- Music is opt-out per phone: `aa-wireless/src/a2dp.rs:162-165` and `:207-210` refuse only when "Use for music" is off. Every paired device streams by default; pairing itself needs a numeric comparison inside a 120 s window (`bluez.rs:180`).
- Camera: `oneauto-camera/src/lib.rs:263` uses `v4l2src ! decodebin`. Whatever a UVC device claims to send (H.264 included) is decoded in-process by whatever plugin GStreamer finds, FFmpeg's among them.
- mSBC (opt-in) goes through `libsbc` in-process too.
- `INTEGRATION.md` §3.1 records this as a known deviation.

**Trigger, by whom:** a paired device's crafted A2DP stream (a compromised phone, or a passenger's laptop or phone once paired); a USB device presenting a video interface (`video[0-9]+` is `root:oneauto 660`).

**Impact:**
- A decoder crash takes down the whole head unit, the reverse camera included.
- A memory-safety bug is code execution as `oneauto`: the first step of C1 (the car's bus), M2 and every OneAuto-mediated root request.

**Smallest fix:**
1. Make AAC opt-in ("Use for music" off by default for a newly paired phone, or SBC only until the maintainer chooses AAC).
2. Pin the camera branch to `jpegdec` or raw caps (`v4l2src ! image/jpeg ! jpegdec`, or `video/x-raw`) instead of `decodebin`.
3. Later, move both into the planned `btmusic` process with its own uid.

---

## Low

### L1. PMTiles: memory and display-thread stalls from a crafted file

**Where:**
- `pmtiles.rs:13`, `:15`: `DIR_MAX` 1 MiB compressed, `PLAIN_MAX` 8 MiB decompressed.
- `pmtiles.rs:148-155`: a directory allocates `n ≤ len/4` entries of 32 bytes, so up to 2 M entries, about 64 MiB per directory.
- `:21`: `LEAVES` caches 8 of them per file.
- `tiles.rs:22`: 16 files.
- `ui/map.rs:335-340`: `Archive::open`, each root directory and 8 MiB of metadata JSON, runs on the display thread when the Map page opens.

**Trigger, by whom:** a USB drive with crafted `maps/*.pmtiles` (vfat/exFAT, so no FIFOs or links).

**Impact:**
- About 1 GiB for 16 root directories at opening, up to 8 GiB with cached leaves while panning: out of memory.
- Seconds of display-thread stall, with the reverse camera on that thread.
- It doesn't persist (the Map page must be opened).

**Smallest fix:**
1. `PLAIN_MAX` of 1 MiB for directories, so `n` is at most 262 k.
2. A byte budget for cached leaves.
3. Open the archives on the tile thread.

### L2. The support bundle leaks positions and misses names

**Where:**
- `display/run.rs:963`: `devices: format!("{:#?}", ...)`. Pretty debug puts `Lat,` and `12.9716,` on separate lines.
  - `support.rs:107` only removes a key and a number on the same line, or two coordinates on one line.
  - So `Info.values`' `(Lat, x)` and `(Lon, y)` pass.
  - Mesh positions as `e7` integers would pass as well.
- `display/run.rs:954-958`: the known-names list is the phone's name, the paired phones and the tyre IDs. It leaves out saved Wi-Fi networks (although `support.rs:4` promises them), mesh node and owner names, and place names.

**Trigger, by whom:** the maintainer's own "Save a support bundle", copied to p1 for someone else to read.

**Impact:** where the car is (or was, while the Drive model ran) and personal names in a file meant to be shared.

**Smallest fix:**
1. Format `devices` with `{:?}` (one line), or drop `Lat`, `Lon` and `Alt` from `Info.values` before formatting.
2. Add the saved networks, the mesh names and the place names to `known`.

### L3. `b` has no limit

**Where:** `oneauto-power:126-145`. Each `b` mounts p1 read-write, copies up to 4 MiB under a name OneAuto chooses, `sync`s and unmounts. p1 is 64 MiB (`genimage.cfg:26`).

**Trigger, by whom:** a compromised OneAuto, in a loop with new names.

**Impact:**
- p1 fills, so the debug-log copy fails.
- p1's FAT is read-write and being written most of the time, so a power dip (cranking, a pulled fuse) mid-update can damage the partition the firmware boots from.
- This is the class of 0.10.0's L6.

**Smallest fix:** one copy every 10 minutes at most (a timestamp in root's `$d`). Keep only the newest 3 in `ONEAUTO-SUPPORT/`.

### L4. `d` can drive a wired input as an output

**Where:** `oneauto-power:116-121`. `gpio_out` refuses only the pins that *this* hw line names as inputs. An input exported by an earlier `d` stays exported, and `echo high > direction` turns it into an output.

**Trigger, by whom:** a compromised OneAuto. It writes a hw file with `ign=0` and `latch=<the ignition's pin>`, then sends `d`.

**Impact:** the Pi drives against the input's opto or transistor stage: a damaged GPIO. Also the keep-power on a pin it was never wired to.

**Smallest fix:** in `gpio_out`, refuse a pin already listed in `$d/gpio` or whose sysfs `direction` is `in`.

### L5. A compromised `net` drops wireless Android Auto once a minute

**Where:**
- `oneauto-wireless:376-384`: pre2 removed the "a phone is on the hotspot" refusal for moves and kept a one-a-minute limit.
- `:324` still says "a phone in a session is never moved, whatever anyone says".
- The move FIFO is group `net`.

**Trigger, by whom:** a compromised network helper (it parses a hostile Wi-Fi network: 0.10.0's M1 class).

**Impact:** the phone's session ends and is called back every minute while driving.

**Smallest fix:** at most one move per hotspot start (or per hour) while a station is associated, and fix the comment.

### L6. `/run` has no size cap

**Where:** `fstab:5` (`tmpfs /run`, no `size=`). `/run/oneauto-{can,radio,mesh,sensors,obd,net}` are each their helper's.

**Trigger, by whom:** any compromised helper. The likeliest is `rtl_433`, `readsb` or `AIS-catcher`, C programs parsing the air as uid `radio`. The rest of their reach is the RDS clock file (M4) and the radio's lines to OneAuto.

**Impact:**
- Half the RAM is gone, OneAuto is the out-of-memory killer's first pick, and root's own `/run` writes (clock word, FIFO directory) fail.
- It returns at each boot while the attacker transmits.

**Smallest fix:** `size=32m` on `/run` (and `/tmp`).

### L7. Mesh history: flood, wear, and a file that can't be read back

**Where:**
- `oneauto-mesh/src/app.rs:19`: `FILE_MAX` 256 KiB.
- `:14`: 500 messages, each stored as hex.
- Incoming text up to 512 bytes is accepted (`proto.rs:330`; OneAuto's `unhx(.., 600)`). 500 long messages make about 600 KB, so `read_text` refuses the file (`:209`) and the history starts empty, then is overwritten.
- `:227-230`, `:329`: every received message rewrites the whole file with two fsyncs.
- New messages also take the alert strip.

**Trigger, by whom:** anyone on the public mesh channel.

**Impact:**
- The maintainer's message history is lost.
- Continuous SD writes (about 0.5 MB a message).
- A busy strip while driving.

**Smallest fix:**
1. Cap the stored text at 228 bytes (Meshtastic's own) and `MAX_HISTORY` so that 500 × the line fits `FILE_MAX`, or read with a larger cap.
2. Append rather than rewrite.
3. Strip alerts only for direct messages.

**Suspected:** one `POS` may make the board's own firmware keep broadcasting that position on its schedule (Meshtastic's position module keeps a position received from its host). Check on the board that "on request" sends once.

### L8. A paired phone sets the volume to the ceiling in one step

**Where:** `display/run.rs:1507-1512`. The phone's AVRCP absolute volume becomes one `VolumeStep(pct - now)`. The hub clamps at `volume_max` only while a card has the External DSP profile (`settings.rs:854`), otherwise 100 %.

**Trigger, by whom:** a paired phone, or an app on it, while streaming.

**Impact:** a sudden full-volume blast through the amplifier.

**Smallest fix:** limit a phone-initiated change to +10 points a second; never let it rise above the start-up level without a local key.

---

## Earlier findings (security review 0.10.0)

- **M1: closed for what it named, with residuals.**
  - udhcpc's ambient `CAP_NET_ADMIN` is lowered before exec (`oneauto-net.rs:628`).
  - The DNS lookup and SNTP run in a child holding `CAP_SYS_TIME` alone (`:103-108`).
  - Still there:
    - wpa_supplicant keeps the network capabilities (needed);
    - udhcpc keeps `CAP_NET_RAW`: packet sockets on every interface, the hotspot's included;
    - the SNTP child's DNS parsing happens under `CAP_SYS_TIME` (M4).
- **L1: not closed:** see M4.
- **L2: closed:** a random address that can't be set stops wpa_supplicant (`Fail::Mac`, `oneauto-net.rs:761`, `machine.rs:462`).
- **L3: closed by the firewall:** an overlapping lease and DNS servers in the hotspot's subnet are refused; Wi-Fi's route goes in at metric 600; `firewall::ruleset` no longer opens 22 on the client interface (test `no_ssh_on_the_client_interface`). dropbear still listens on every address, so on the dev image SSH answers on the hotspot (WPA2). The `MAX_UNAUTH_PER_IP 20` / `AUTH_TIMEOUT 60` hook is unverified until the build.

## Fix order

1. **C1:** root decides which interface may ever be `bus`; refuse `AF_CAN` in OneAuto's and `net`'s filters.
2. **H1:** the DBC copies into a root-owned directory; nothing below a helper-owned directory touched by root.
3. **M1:** root's ignition-off backstop in `oneauto-power`; an unknown ignition keeps "off" in OneAuto.
4. **M2:** no channel from a node's suggestion without the maintainer; `body.reverse` from CAN only when added; the reverse view yields above walking speed.
5. **M3:** TPMS takeovers stay acknowledged, and need two readings.
6. **M4:** save only verified times; `sane()` against the last verified time; SNTP doesn't override RTC or GNSS.
7. **M5:** AAC opt-in per phone; the camera pinned to `jpegdec` or raw caps.
8. **L2, L3, L4, L6:** a few lines each. Then L1, L5, L7, L8.

Done well: every parser of outside bytes is bounded safe Rust, fuzzed with random-bytes tests. Root reads OneAuto's and the helpers' files as their own uid, bounded in size and time, never through a link. Each new helper has its own uid, no new privileges, and an allow-list of socket families.
