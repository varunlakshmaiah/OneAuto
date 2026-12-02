# Power behaviour and clock

Written 2026-11-29 on branch `w2-power-clock`. The car isn't wired yet, so everything here runs on simulated inputs, with clean seams for the ignition wire and CAN. Nothing is hardware-verified; the checks are in the hardware test plan, items PC-1 to PC-10.

**Load tier.** Tier 2 throughout:
- OneAuto's `power` thread waits for the first frame (`FirstCommit`, or `SPLASH_WAIT` without a display). A test shows it reads, writes and shows nothing before then.
- Root's `oneauto-power` is started by the one late-module loader, `oneauto-modules`, after `/run/oneauto/ui-up` and the late modules: nothing of it runs before the first frame.
- The kernel drivers (I2C host, RTC, PWM) are modules. They load after ui-up from `/etc/oneauto/modules`.

## Parts

| Part | Where | Runs as |
|---|---|---|
| State machine, ignition sources, backlight outputs, power thread | `crates/oneauto/src/power/` | oneauto |
| Saved time, clock sources, time zone | `crates/oneauto/src/clock.rs` | oneauto |
| Settings | `settings.rs` (see "Settings" below) | oneauto |
| Dim overlay and power banner | `ui/app.slint` (`dim`, `banner`), set by the display thread from `DiagSources::power` | oneauto |
| Clock restore, RTC, ntpd (dev), PWM hand-over, power requests | `buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-power` | root |
| Device nodes | None new. oneauto gets no GPIO chip and no I2C bus (security review, R108). Root hands it only PWM channel 0's three sysfs files. | |
| Kernel | `linux.fragment`: `I2C_BCM2835`, `RTC_DRV_DS1307` and `PWM_BCM2835` as modules | |
| Owner options | `config.txt`: commented-out `i2c-rtc`, `i2c6`, `pwm` and `gpio-poweroff` overlays (their `.dtbo` files are on p1) | |

## Hardware used

- **I²C.** I2C1, or I2C6, for an RTC module.
- **PWM.** The PWM block on GPIO 18, for a backlight input.
- **HVS.** The hardware video scaler's per-pixel alpha blend of the UI plane over the video plane: the software dim costs the CPU one redraw of the UI plane per change, and the HVS does the rest.
- **Firmware mailbox.** The under-voltage flag (R80).
- **Power-off GPIO.** The kernel's `gpio-poweroff` driver, to tell an external power board the Pi is off.

## Clock

The Pi 4 has no RTC. The kernel starts at 1970 unless something sets it.

**Root owns the kernel clock.** After ui-up, `oneauto-power`:
1. **Restores the saved time.** It reads the data partition's `/var/lib/oneauto/clock` by R143's rule:
   - it must be a regular file, not a link;
   - it is read as user oneauto (through `setpriv`/`chpst`), within 2 s (`timeout -s KILL 2`), and at most 16 bytes;
   - only 1 to 10 digits count, and at most 10 years past the image's build time (the mtime of `/etc/os-release`).

   Why 10 years: a car head unit runs a newer image long before it has lived 10 years past this one's build, so a later time was planted. The cap keeps a planted future time within 10 years instead of 2100. If a unit really does run one image that long, its clock starts at the build time, unverified, until the RTC or network sets it.

   It applies the later of the saved time and the build time, and only forward: the clock is never set back. It names the source in root's `/run/oneauto-clock`: `saved`, or `none`. After `none`, OneAuto's next save replaces the file.
2. **Reads the RTC.** The loader started it after the RTC driver loaded; if the kernel has an RTC (`/sys/class/rtc/rtc0`), it waits up to 5 s for `/dev/rtc0`. Then it runs `hwclock -s -u`. The RTC wins over the saved time, even when it is behind it:
   - The driver refuses a time its chip lost (DS3231's oscillator-stop flag, DS1307's clock-halt bit).
   - A time before the build is undone and logged.
3. **On the dev image only, starts BusyBox `ntpd -p pool.ntp.org -S oneauto-power`.** Each sync event marks the source `network` and writes the RTC (`hwclock -w`). This is how a new RTC module gets set the first time.

**OneAuto (unprivileged) saves the time.** It writes `/var/lib/oneauto/clock` as `<unix seconds>\n`:
- every 10 minutes;
- at once when a verified source first appears;
- at the clean shutdown.

The write goes through `settings::write_atomic`:
1. unlink the temporary path, then open it with `O_EXCL` (`create_new`), so a FIFO, link or directory left there is never opened or followed;
2. write, fsync, rename;
3. fsync the directory.
 A power cut leaves the old time or the new one. The saved time is replaced only by a later time or by a verified source's, so it never runs backwards. Parsing is fuzz-safe:
- the read is `oneauto::data::read`: it opens with `O_NONBLOCK | O_NOFOLLOW` and refuses anything but a regular file;
- the read is bounded;
- only digits within 2025 to 2100 count;
- a random-bytes test covers it.

**State for the status bar.** `PowerView` (in `DiagSources::power`) carries:
- `clock`: "14:05" in the zone, or "--:--" before any plausible time;
- `clock_verified`: true for `rtc`, `network` or `phone`, false for `saved` or `none`.

The power thread updates them once a second. The Diagnostics page shows both, for example `clock: 14:05 Asia/Kolkata, unverified (saved)`.

**Cost to the first frame.** None. The restore happens after ui-up, so log lines written before it (about 1.5 s of boot) carry the stale time. A `::sysinit:` restore would have fixed that, but at the cost of a shell, a `date` and a data partition read in front of OneAuto. Log timestamps aren't worth that.

### Sources, in priority order

1. **An I²C RTC (DS3231 or DS1307).**
   - Driver: `rtc-ds1307`, a late module.
   - Overlay: `dtoverlay=i2c-rtc,ds3231` in `config.txt`, commented out until the module is fitted.
   - Read: by `oneauto-power` at tier 2.
2. **The phone. Nothing documented carries its time.**
   - Android Auto (`docs/protocol/transport-and-session.md` to `m3`, `m5`):
     - No message carries the wall-clock time.
     - `PingRequest.timestamp` is "the sender's clock in nanoseconds, opaque to the receiver" (m1 §5.10). LIVI sends wall-clock nanoseconds, but what the phone puts there is unknown.
     - Navigation's `CurrentPosition` has a preformatted ETA ("21:58") and the seconds to arrival (m3 §3.2). That gives local hours and minutes only while navigating, with no date and no zone, so it isn't usable as a source.
     - The wireless projection protocol (m5) has nothing either.
   - Bluetooth (m5 §2):
     - OneAuto registers only HFP hands-free and Android Auto's RFCOMM profile.
     - HFP has no time from the phone to the car.
     - Android phones don't host the BLE Current Time Service (iPhones do).
     - A2DP, AVRCP, MAP and PBAP are off at build time.

   So the phone is a seam: `PowerShared::offer_phone(unix_s)` (`seam(aa-session)`). It is taken when plausible, unless root has an RTC or network time, and kept as an offset over the kernel clock. OneAuto can't set the kernel clock. The next saved time then carries it to the kernel at the next boot.

   The candidate is the phone's `PingRequest` timestamp, if a hardware log shows it is Unix nanoseconds. Item PC-9 is that check.
3. **Network time.** BusyBox `ntpd` on the dev image. The car image has no upstream network.

### Time zone: a POSIX rule, no tz database

The `time_zone` setting is one of:
- a name from `clock::ZONES`: 21 zones, Asia/Kolkata first and the default;
- any POSIX TZ string, for example `<+0545>-5:45`.

Each name maps to the POSIX TZ rule that tzdata puts at the end of that zone's TZif file (copied from tzdata 2025's files). For example, `IST-5:30` or `EST5EDT,M3.2.0,M11.1.0`. `jiff-core`, already in `Cargo.lock` through env_logger's jiff, evaluates it, with no tz database features.

Why this choice:
- **Size.** tzdata's zoneinfo is about 450 KB to 2 MB on disk. A rule is a dozen bytes, and the table is under 1 KB.
- **No state or I/O.** There is no `TZ` environment variable (setting it in a multithreaded process isn't safe), no libc `localtime` and no file reads.
- **Limits.** A POSIX rule describes the zone's current rules only, not its history. That is all a clock on a status bar needs. If a country changes its rules, the setting takes the new POSIX string without a new image.
- **Tested.** The tests check New York's and Sydney's 2026 transitions against macOS's tzdata.

## Power state machine

`power::Machine` is pure: no clock and no I/O. It takes one sample a second with `(now, ignition: Option<bool>, under_voltage)`.

- **Running.** If the ignition goes off: **Grace**, from now. The screen dims to a quarter of its level, the banner counts down ("Ignition off: power off in 4:32"), and Android Auto stays connected.
- **Grace.** If the ignition comes back on: **Running**. Once the grace period is up: **ShuttingDown(Ignition)**.
- **ShuttingDown** is final. A shutdown is never called off: the audio has stopped and root has been asked.
- **Unknown ignition.** A source that can't be read (`None`) counts as on, so a broken input never powers the car's screen off.
- **Low voltage.** The firmware's "under-voltage now" flag (bit 0, R80) feeds a leaky count: up one for each sample with it, down one for each without. At 3 the banner warns, "Low voltage: check the power supply". At 60, the clean shutdown starts (**ShuttingDown(LowVoltage)**). A cranking dip of a second or two only warns, and a flickering flag still adds up.
- **`shutdown = "stay"`.** It dims and warns, but never powers off by itself: neither at the end of the grace period nor for low voltage. Use it on the bench, or with a supply that cuts power on its own.

**The clean shutdown.** This is OneAuto's part:
1. it ends the audio session (the audio thread closes the card);
2. it saves the clock;
3. it waits 300 ms;
4. it calls `sync()`;
5. it asks root to power off, and asks again every 10 s if that fails.

Then:
1. root runs BusyBox `poweroff`, which sends SIGUSR2 to init;
2. init's `::shutdown` lines run: `killall` OneAuto and the log copier, `sleep 1`, the debug log's last copy, then `umount -a -r` last;
3. init syncs and powers off.

An external power board learns that the Pi is off from the kernel's `gpio-poweroff` driver: `dtoverlay=gpio-poweroff,gpiopin=26`, an owner option.

### Ignition inputs (`power::ignition::Ignition`)

Today the only source is the simulated one: `/run/oneauto/ignition`. "0" or "off" is off; anything else, or no file, is on.
- On the dev image, `pi 'echo 0 >/run/oneauto/ignition'` turns the ignition off: user dev is in group oneauto.
- On the car, nothing writes it, so the ignition is always on.

The real input is `seam(car-integration)`, a second `Ignition` implementation. There are two designs, neither built:
- **A `gpio-key` overlay** (preferred for a wire). `dtoverlay=gpio-key,gpio=17,active_low=1,gpio_pull=up,keycode=<a code no keyboard sends>` turns exactly one pin into an input event device. That gives read-only events for that pin, no output and no other pin. OneAuto already opens `/dev/input/event*`; it reads the key's state with `EVIOCGKEY`, and the input router must ignore the key. This needs the `gpio_keys` driver (a late module) and a pinned `.dtbo` on p1.
- **The car's CAN bus:** the body controller's ignition frame.

oneauto never gets `/dev/gpiochip0`. bcm2835's pin controller isn't strict: a line request there takes a pin away from I2C1, the UARTs, Wi-Fi's SDIO or the bootloader EEPROM's SPI pins (review P-I1).

### Wiring assumptions (owner)

- **Never put 12 V on a pin.** The ACC wire is nominally 12 to 14.4 V, dips to about 8 V while cranking, and carries load-dump spikes of 40 V or more. GPIO pins are 3.3 V only, and nothing on them is protected.
- **Use a protected 12 V to 3.3 V interface.** For example, an optocoupler (PC817 or similar):
  - LED side: ACC through about 2.2 to 4.7 kΩ (0.5 W), with a reverse diode across the LED and a TVS (SMBJ24A) or zener clamp ahead of it.
  - Transistor side: collector to the GPIO, emitter to the Pi's GND.
  - The pull-up (`gpio_pull=up`) holds the pin high when ACC is off, and ACC on pulls it low: `active_low=1`.
  - A ready-made board that drives the pin high with ACC on leaves out `active_low`. Check its polarity.
- **The suggested pin is GPIO 17 (header pin 11).** OneAuto doesn't use it, and no overlay above claims it. Keep clear of:
  - GPIO 2 and 3 (I2C1, the RTC);
  - GPIO 14 and 15 (the dev image's serial console);
  - GPIO 18 (PWM backlight);
  - GPIO 26 (the suggested power-off pin);
  - GPIO 22 and 23 if the RTC goes on I2C6.
- **The Pi must stay powered after ACC goes off,** for the grace period plus about 10 s of shutdown. Feed its 5 V converter from permanent 12 V (B+), switched by a delay relay or a power board that holds power until the Pi is off. The power board would use `gpio-poweroff`, or simply wait.
- **Edge case, from the parts list (§3.5).** If ACC comes back after the Pi halted but before its power was cut, the Pi stays off. Fix it with one of:
  - a board that cycles power;
  - the opto's output also wired to GPIO 3 (wake on GPIO, see the EEPROM decision);
  - `GLOBAL_EN`.

### Maintainer decisions (not applied)

1. **EEPROM `WAKE_ON_GPIO` and `POWER_OFF_ON_HALT`.** The image's bootloader update (R83) keeps `WAKE_ON_GPIO=1`, `POWER_OFF_ON_HALT=0`. This branch makes no EEPROM change.
   - **(a) Keep them.** After the power-off the Pi still draws some current from the 5 V rail. GPIO 3 pulled low wakes it, which handles the edge case above. GPIO 3 is then not free for I2C1, so put the RTC on I2C6.
   - **(b) `POWER_OFF_ON_HALT=1` with `WAKE_ON_GPIO=0`.** The PMIC turns its outputs off at halt, for the lowest drain on the car battery. Only a power cycle starts the Pi again, so the power board or delay relay must cut and restore 5 V. This is the parts list's recommendation (§3.5) for a delay-relay design.
2. **The ignition pin and interface** (above), and building the `gpio-key` source (`seam(car-integration)`).
3. **An RTC module and its bus.** Uncomment `dtoverlay=i2c-rtc,ds3231` (I2C1, GPIO 2 and 3), or the I2C6 pair if GPIO 3 is kept for wake. Set the module's time once by booting the dev image on Wi-Fi: ntpd writes it.
4. **A power board's off signal.** Uncomment `dtoverlay=gpio-poweroff,gpiopin=26` (add `active_low` if the board wants it), on a pin the board reads.
5. **The grace period** (default 300 s) and **`shutdown`** (`poweroff`, or `stay` on the bench).
6. **DDC/CI (opt-in, not built).** See Backlight. oneauto gets no DDC bus (R108).

## Backlight

The model is `backlight::level`: the `brightness_day` or `brightness_night` setting (by the `night` setting), 5 to 100 %. In the grace period it falls to a quarter of that, never below 5 %. The power thread writes it to one output, chosen by the `backlight` setting:

| Output | How | Status |
|---|---|---|
| `software` (default) | A black rectangle at `100 − level` % alpha over every screen, as the top layer of the UI plane, with no touch area, so taps go through. The HVS blends it over the video plane, so Android Auto's picture dims too. It always works. | Tested: pixel values in `tests/ui.rs`; Home in the grace period is rendered by the render test. |
| `pwm` | sysfs PWM `pwmchip0/pwm0` from `dtoverlay=pwm,pin=18,func=2`: period 50 000 ns (20 kHz) once, then the duty cycle and enable. `oneauto-power` exports the line and hands its three files to oneauto. Polarity is normal (high is bright). | Needs a panel with a PWM backlight input and the wiring. |

A PWM output that fails (no PWM line) logs once and falls back to the software dim. The PWM grant is one channel's sysfs attributes only (`pwm0/period`, `duty_cycle`, `enable`): not `export`, the chip or a pin controller. The PWM pin's function is set by the overlay, at boot.

**DDC/CI: not an output (R108), an owner opt-in design.** On a Pi 4 with vc4 KMS, HDMI's DDC lines are I²C adapters driven by `i2c-brcmstb` (built in for EDID). With `i2c-dev` loaded they appear as `/dev/i2c-20` and `/dev/i2c-21`. That's what `ddcutil` uses on Pi OS. Bus numbering by the DT's `i2c20`/`i2c21` aliases is unverified on this board.

MCCS brightness is a 7-byte write: `51 84 03 10 hi lo checksum`, where the checksum is the XOR of 0x6E and the other six bytes. Desktop monitors generally answer it.

Small HDMI touch panels' scaler boards (Realtek RTD2660/2556 and similar) often don't implement DDC/CI, or ignore VCP 0x10. Waveshare-style panels usually dim with buttons or a PWM pad instead. So: feasible in software, panel-dependent, and the software dim stays the default.

*Update (0.14): built as the opt-in `oneauto-hdmi` helper (crates/oneauto-screen/src/hdmi.rs, `src/bin/oneauto-hdmi.rs`): root opens the connector's DDC bus (through the DRM connector's `ddc` link) and `/dev/cec0`, then drops to uid `hdmi` with a system-call filter that refuses `I2C_SLAVE_FORCE` and `I2C_RDWR`, so only the monitor's 0x37 is reachable, and only fixed frames are sent (VCP 0x10 and 0xD6). OneAuto still has no I2C bus.*

R108 gives oneauto no DDC bus. Raw i2c-dev reaches every address on it, including a panel scaler's in-system programming, which could leave a dead panel that survives a reflash (review P-I2). If the maintainer opts in, the design is:
- root loads `i2c-dev` and keeps the bus to itself;
- OneAuto asks through the power FIFO, with a byte range for a brightness level;
- root sends only the fixed 7-byte MCCS frame to 0x37.

## Settings

All of these live in `settings.toml`. Each is checked at load, and an invalid one falls back to its default with a log line. `SettingChange` has variants for the UI.

| Key | Default | Values | Change |
|---|---|---|---|
| `grace_s` | 300 | 0 to 3600 | `GraceStep(by)` |
| `shutdown` | `"poweroff"` | `poweroff`, `stay` | `Shutdown(v)` |
| `time_zone` | `"Asia/Kolkata"` | a `clock::ZONES` name or a POSIX TZ string (at most 64 bytes) | `TimeZone(v)` |
| `brightness_day` | 100 | 5 to 100 | `BrightnessStep { night: false, by }` |
| `brightness_night` | 50 | 5 to 100 | `BrightnessStep { night: true, by }` |
| `backlight` | `"software"` | `software`, `pwm` | Settings › Display (w1-sys) |

The settings page (R114, by category) has rows for all of them: **Vehicle** has the grace period (30 s steps) and what its end does; **System** the time zone (stepping through `clock::ZONES`); **Display** brightness by day and by night (5 % steps) and the backlight output (software dim or PWM on GPIO 18; the power thread opens the new one at its next tick). The status bar's clock shows the time in `time_zone` (the UI works it out from the setting with `clock::zone`/`offset`, not from `/etc/localtime`). While `PowerView::clock_verified` is false (the saved time, or none yet), the time has a small "?" after it, in the dim colour (w1-sys): it reads at a glance in either theme, and the digits keep their contrast, since a saved time is often right.

## Security review

1. **The power request.** OneAuto can only ask; it can't say how.
   - The FIFO is `/run/oneauto-power/request`, `root:oneauto 0620`, in `/run/oneauto-power`, which is `root 0755`. `/run` itself is root's, so oneauto can't create, rename or remove anything there, and can't swap the FIFO for a link or a file.
   - Root reads one byte a time and compares it with two constants: `p` runs `poweroff`, `r` runs `reboot`, `k` removes root's hotspot `ap.conf` from its wireless state (a phone was forgotten: a new passphrase at the next start, security audit M1), and anything else is ignored. No argument, path or environment from oneauto reaches root.
   - A longer write is read a byte at a time, each byte a request of its own. That still means only power off or reboot.
   - OneAuto opens the FIFO with `O_NONBLOCK`, so with no helper reading it gets ENXIO at once and never hangs.
   - **What a compromised OneAuto gains:** it can power the head unit off or reboot it, over and over. That is the same denial of service as crashing, and it was granted on purpose.
   - **Who else can write:** the dev image's `dev` user is in group oneauto, so it can too. Dev logs in as root on the serial console anyway.
2. **The clock restore.** Root reads oneauto's file by R143's rule:
   - only a regular file, not a link;
   - read as oneauto;
   - killed after 2 s;
   - 16 bytes at most;
   - only 1 to 10 digits at most 10 years past the build pass.

   The value reaches `date -s @N` only as that number. The read runs in a background subshell, beside the power requests.
   - **What a compromised OneAuto gains:** it can push the clock forward, at most 10 years past the build. The RTC or network time corrects it. Without either, it stays wrong (forward only) until a newer image is built.
   - **Why that's tolerable:** the TLS session ignores the time (aa-session's verifier takes `_: UnixTime`), so the harm is wrong log timestamps and a wrong clock on screen.
3. **Root's other writes.** `/run/oneauto-clock` (a word, `0644`) is in root's `/run`, not in `/run/oneauto`. The PWM files are `chown`ed in sysfs, which is root's. Nothing on the data partition is ever written, `chown`ed or `chmod`ed by root.
4. **ntpd (dev only)** runs `oneauto-power` with its own event as the argument. Only the four event words act.
   - **What an attacker on the dev image's network gains:** they can set its clock. Dev only.
5. **Devices.** OneAuto gets no new device node.
   - **No GPIO chip.** Only lines held through gpiolib (gpio-poweroff, leds-gpio) are busy. Lines the pin controller muxes (I2C1, the UARTs, PWM, Wi-Fi's SDIO, the bootloader EEPROM's SPI on 40 to 43) aren't, and a line request there takes the pin (review P-I1).
   - **No I2C bus,** HDMI's DDC included (R108).
   - **PWM:** root hands over channel 0's three sysfs attributes, and test-power.sh pins that.
6. **the data partition files.** the data partition's directory is oneauto's, so a run of OneAuto that was compromised once can plant anything there.
   - OneAuto's reads (`oneauto::data::read`: `O_NONBLOCK | O_NOFOLLOW`, then fstat) refuse links, FIFOs, devices and directories without blocking.
   - Its atomic write (`oneauto::data::write_atomic`: unlink, then `O_EXCL`) never opens what was planted at the temporary path, and moves a planted directory aside.
   - Before that fix, a FIFO at `clock.tmp` blocked the shutdown's save, so the unit never powered off (review P-I3).
   - Tests plant a FIFO, a link and a directory at both paths, and each read and write returns within 2 s.
7. **Parsing:**
   - **Saved time:** digits only; random-bytes test.
   - **Root's source word:** a fixed set, anything else `none`.
   - **Sim ignition file:** bounded, any content.
   - **Settings:** checked at load; the time zone gets a random-strings test.

## Seams

- The module loader (was `seam(module-loader)`): `/etc/oneauto/modules` lists `!i2c-bcm2835 !rtc-ds1307 !pwm-bcm2835` (`regmap-i2c`, which `RTC_DRV_DS1307` selects, came out built in on the build: `check-kernel`), and `oneauto-modules` loads them by name after the storage set, whatever the wireless setting, before it locks module loading (and the car's 90 s backstop, M5's R143, starts after its wait for ui-up). It then starts `oneauto-power`, so the helper runs nothing before the first frame. `regmap-i2c` is listed because `RTC_DRV_DS1307` selects `REGMAP_I2C`, which should become a module once bcm2711_defconfig's other `=m` lines go. `tools/br.sh check-kernel` confirms it.
- `seam(ui-shell)`: the rows and the zone's clock are in (stage B1, R114); an unverified time gets a "?" (w1-sys).
- `seam(aa-session)`: `PowerShared::offer_phone`, if the phone's ping timestamp turns out to be Unix time (PC-9).
- `seam(car-integration)`: the real `Ignition` source, either a `gpio-key` input device or CAN (see Ignition inputs).
