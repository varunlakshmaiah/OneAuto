# Installing OneAuto on a Raspberry Pi 4

This guide is for flashing a OneAuto image from a Mac with Raspberry Pi Imager. If you've already got a card, the
whole install is: **flash it, put it in the Pi, and plug in the phone.** The head-unit certificate that Android Auto
needs is already in the image (ruling R89).

## 0.9.0-rc1: read this before you flash

**What this flash does to the card.** 0.9.0-rc1 lays the card out anew, once and for good (R116): two 2 GiB system
slots, so updates never need a re-flash for room. So:
- **The music drive moves.** On 0.9.0-pre1 and earlier it started at 256 MiB, where the new system slot now lies. Copy
  anything you want to keep off the `ONEAUTO` drive on the Mac first. After the first boot, copy your media onto the
  new `ONEAUTO` drive again; the audio and video test sets are in `dist/test-media` and `dist/test-media-video`.
- **Pair the phone again.** Like every flash, this one resets the data partition: settings and paired phones. Pairing
  data is never restored from a backup (an old bond would only make the phone refuse the car), so remove OneAuto from
  the phone's Bluetooth devices, then pair again from Settings › Phone and wireless.
- **The smallest card is 8 GB.** On a smaller card the Pi boots and runs Android Auto but makes no music drive (Media
  says so). Flash with Raspberry Pi Imager on the Mac (or `dd`): Imager on Linux may wipe the whole card.

**What is new since 0.9.0-pre1:**
- the 2 GiB A/B-ready card layout, and new dev builds over Wi-Fi with `tools/dev-push.sh --image` (section 7);
- Bluetooth hands-free calls: the incoming-call panel over every screen (Android Auto and videos too), the call card,
  a keypad, the Phone page's tabs (phones, keypad, recents), and clearer pairing (a broken bond is said, not retried);
- the audio DSP (Settings › Sound: an equaliser with presets, speakers' level, distance and crossovers, loudness), off
  by default and bit-perfect when off; calls never go through it;
- the media library (artists, albums, songs, videos, saved playlists, search with an on-screen keyboard) and local
  album art on Home and beside Android Auto;
- local H.264 video shows its picture again (it played sound only); the boot partition carries the new kernel, so
  HEVC should use the hardware decoder;
- Settings › Display › Backlight (software dim or PWM on GPIO 18); Android Auto layout moved to Settings › Media; the
  status bar's time has a small "?" until the phone, the network or an RTC has set the clock.

**Check these first, in this order** (dev image; the full list is the hardware test plan):
1. **It boots with the new partition table:** Home appears as before; `cat /proc/partitions` lists `mmcblk0p5`
   (128 MiB data), `p6` and `p3` (2 GiB each) and, after the first boot's setup, `p4`.
2. **The media drive is made at the new start:** `dmesg | grep oneauto-storage` says `created p4 … type da`, then
   `mounted mmcblk0p4`; the Mac shows `ONEAUTO` (about 10.6 GiB on a 16 GB card). Copy the test media onto it.
3. **Wireless reconnect:** pair the phone, use wireless Android Auto, power the Pi off and on: it reconnects by itself.
4. **A call:** ring the phone: the panel shows over Android Auto; answer, talk both ways, hang up; then dial from the
   keypad.
5. **DSP off is bit-perfect:** with Sound processing off, a 96 kHz FLAC shows `Bit-perfect` in the status bar and
   the DAC runs at 96 kHz; turn it on: `DSP`.
6. **The library:** Media › Library builds its lists from the drive; search with the keyboard; save the queue as a
   playlist and play it back.
7. **Video, HEVC included:** the test clips in `dist/test-media-video`; H.264 and HEVC should say
   `video: decoder v4l2h264dec` and `v4l2slh265dec` in the log.

## 1. Download and verify

Each release has two images in `dist/`, and each image has a `.sha256` file beside it:

| file | what it is | when to use it |
|---|---|---|
| `oneauto-0.9.0-rc1-rpi4.img.xz` | **car**: OneAuto only. No network, no SSH and no login prompt. | In the car. |
| `oneauto-0.9.0-rc1-rpi4-dev.img.xz` | **dev**: the car image plus Ethernet (DHCP) or Wi-Fi (`wifi.txt`, section 7), SSH as `dev` and a root shell on the serial console, with triage tools (`modetest`, `evtest`, `aplay`, `gst-inspect-1.0`). | On the bench, to see logs or chase a problem. Never in the car. |

Both boot the same way and run the same OneAuto. Check the download before you flash it, in the folder that holds
both files:

```sh
shasum -a 256 -c oneauto-0.9.0-rc1-rpi4.img.xz.sha256
```

Expected: `oneauto-0.9.0-rc1-rpi4.img.xz: OK`.

**What an image may carry when published.** The images contain the head-unit certificate pair for Android Auto. That
pair is the Desktop Head Unit's, already public (github.com/iscle/android-auto-certificates), and the maintainer has allowed
it in public material, images included. **Nothing else from `secrets/` may be published**: the update signing key and
its recovery seed, the dev SSH key, any `wifi.txt`, and anything else kept there stay private, and never go into an
image or a public repository (`docs/dev/releasing.md`).

## 2. Flash

1. Open Raspberry Pi Imager. For the device, choose Raspberry Pi 4.
2. For the OS, choose **Use custom** at the bottom of the list, then pick the `.img.xz` file. Imager decompresses it
   itself.
3. Choose the SD card. When Imager asks about OS customisation, choose **No**. The image ignores any customisation
   (user name, Wi-Fi, SSH), so it would do nothing.
4. Write the card. When Imager is done, it ejects it.

The image is about 236 MiB, and Imager writes only that. **The card must be 8 GB or larger.** The card is laid out
for two 2 GiB system slots (one used today, the other for updates; R116) and a 128 MiB data partition, and the rest
of the card becomes the `ONEAUTO` music drive at the first boot: about 10.6 GiB on a 16 GB card. On a smaller card
the Pi still boots and runs Android Auto, but makes no music drive: Media says
`This card is too small for OneAuto`, and nothing on the card is changed.

**Flashing again keeps the music drive**, if you flash with Raspberry Pi Imager on the Mac (or `dd`). Imager on Linux
may wipe (discard) the whole card first, music included.

**Upgrading from 0.9.0-pre1 or earlier: copy your music off the card first.** Those cards had the music drive at
256 MiB, where the new system slot now lies. The first boot of 0.9.0-pre2 or later makes a new, empty `ONEAUTO`
drive further along the card, and the old one's files are gone (as are the settings and paired phones, which every
flash resets). From then on, flashing again keeps the music.

## 3. The certificate

There's nothing to do here: the image already holds the certificate, at `/etc/oneauto/headunit.crt` and `.key`.

**Optional: use a different certificate.** To use another pair instead of the built-in one, replace the files on the
boot partition:
1. After flashing, take the card out and put it back in. The boot partition mounts on the Mac (it's a small FAT
   volume with `config.txt`, `Image` and `start4.elf`).
2. Copy your `headunit.crt` and `headunit.key` onto it, with these exact names.
3. Eject it.

On the next boot, the Pi moves both files into its private data partition (p5, readable only by OneAuto) and deletes
them from the boot partition. OneAuto then uses that pair rather than the built-in one. Both files must be there: with
only one, nothing is moved. The Mac also leaves `._headunit.crt` and `._headunit.key` beside them. These hold Finder
metadata, not the key, and the Pi leaves them alone.

The certificate files are never in the git repository. The maintainer's builds take the built-in pair from the
git-ignored `secrets/` folder.

## 4. The first boot

Put the card in the Pi, connect the screen to the **HDMI port next to the USB-C power port** (`HDMI0`), and power on.
On the first boot:
1. The screen stays black for a few seconds, and the Pi **reboots once by itself**. This is the one-time bootloader
   update (R83). The card carries Raspberry Pi's bootloader with OneAuto's fast-boot settings, and the Pi installs it
   from the card. After that, the card's `recovery.bin` is renamed `RECOVERY.000`, so it doesn't run again.
2. Then "OneAuto" appears (the splash). After it comes Home, which says **"Connect your phone"**, with Settings and
   Diagnostics buttons.

Don't cut the power during that first black screen if you can avoid it. If you do, the next boot simply runs the
update again (this is Raspberry Pi's standard recovery). Every later boot goes straight to the splash.

If Home says **"No Android Auto certificate. Copy headunit.crt and headunit.key to the card's boot partition."**
after you plug in the phone, OneAuto found no certificate it could load. See [Troubleshooting](#8-troubleshooting).

## 5. Daily use

- Plug the phone into one of the Pi's USB ports. The phone may ask to allow Android Auto, or to allow the USB
  accessory; accept both. Android Auto then fills the screen. The first time, it may take a few seconds longer.
- **F2** or a keyboard's **Menu** key switches between Android Auto and Home. Home has an **Android Auto** button while
  a phone is connected.
- **Settings** has the display mode, the video size, DPI, the volume, day or night, and bench mode. They're kept
  across reboots, except bench mode, which is off at every boot.
- **Diagnostics** shows the boot times (the `boot:` line), the display mode, the temperature, throttling, the phone's
  navigation and music, and the end of the log. **Settings › System › About** shows the version, the build, the
  board and the storage, and has Check for update (not available yet in this version).
- **The volume is the car's, not the phone's.** With Android Auto the phone sends its sound at a fixed level and the
  head unit sets the volume, so the phone's own volume keys don't change it: use the car's keys, the knob or the bottom
  bar (over Android Auto a small volume indicator shows for a moment after each change). Bluetooth music, planned next,
  will keep the two in step through AVRCP absolute volume, so either side's volume moves the other.
- **The sound follows the USB DAC.** Unplug it while something plays and the sound moves to the next output (HDMI)
  within a moment; plug it back in and the sound returns to it about a second later, without a bang. A short note
  at the top of the screen says where the sound went.
- To switch off, just cut the power. The car image is built for that.

### Music on the card and on USB drives (0.8.0)

- **The card.** On its first boot OneAuto makes an `ONEAUTO` partition from all the card's free space (about 14.6 GiB
  on a 16 GB card), after Home is up. Boot the card in the Pi once, power off, put it in the Mac: `ONEAUTO` appears in
  Finder. Copy your music into it (folders are fine), eject it, and put it back in the Pi. Reflashing OneAuto keeps
  that partition and its music. The Pi only reads it.
- **When the music partition can't be read (0.9.0).** OneAuto formats the card's free space only when it is empty. If
  a re-flash finds an `ONEAUTO` partition it can't read, or a card that held other data there, Media says so ("The
  music partition couldn't be read. It was not changed.") and nothing on the card is touched or mounted. To erase it
  and start afresh, make an empty file named `oneauto-format-media` on the boot partition (`touch /Volumes/NO\ NAME/oneauto-format-media`
  in Terminal, as for `oneauto-debug` below) and boot the Pi: it formats that space as a new, empty `ONEAUTO`. A
  partition it can read is never formatted, with or without the file, which you can then delete.
- **USB drives:** sticks, card readers and disks formatted exFAT, FAT32, ext4 or NTFS show up in Media as you plug
  them in, read-only. Mac formats (Mac OS Extended, APFS) aren't read: Media says to format the drive as exFAT.
- **Playing:** Home → Media → a drive → a folder; tap a song to play the folder from it, or Play all. Now Playing has
  seek, previous, play/pause, next, shuffle, repeat and the queue. MP3, AAC, FLAC, ALAC, WAV, AIFF, Ogg Vorbis, Opus,
  WMA, APE, AC-3, E-AC-3 and DTS play. With no phone connected a USB DAC plays each file at its own rate, bit-perfect at
  100 % volume; with a phone connected everything plays at 48 kHz.
- **One source at a time:** starting music here pauses the phone's; pressing play in Android Auto pauses it here.
  Navigation prompts still duck it. A keyboard's media keys control whichever is playing.
- Music that was playing when the power went off resumes at the next boot, where it was.

## 6. The dev image

The dev image is for the bench. It needs a network: plug the Pi into your router, or give it Wi-Fi with `wifi.txt`
([section 7](#wi-fi-and-ssh-dev-image-only)).

**SSH.** The dev user's key is set when the image is built, from `ONEAUTO_DEV_PUBKEY`:

```sh
ONEAUTO_DEV_PUBKEY="$(cat ~/.ssh/oneauto_dev.pub)" tools/br.sh build dev
```

The release dev image is built from the maintainer's `~/.ssh/oneauto_dev.pub`. A dev image built without the variable has
no SSH login, only the serial console. To log in:
1. On Wi-Fi, Diagnostics shows the address (`ip:`). On Ethernet, find the Pi's IP address in the router's list of clients (its admin page). The Pi has no host name, so look for a
   new device with no name, or one whose MAC address starts with `dc:a6:32` or `e4:5f:01` (Raspberry Pi 4).
2. Then:

   ```sh
   ssh -i ~/.ssh/oneauto_dev dev@<pi-ip>
   ```

   The Pi keeps its SSH host key on the data partition, so it stays the same until you flash the card again. After a
   flash, SSH warns that the host key changed: remove the old one with `ssh-keygen -R <pi-ip>`, then connect again.

`dev` is in the `oneauto` group, so it can read the log and use the screen, input and sound devices. It can't become
root, but the same key also logs in as `root` (`ssh -i ~/.ssh/oneauto_dev root@<pi-ip>`), for the
[live development loop](#the-live-development-loop-dev-image-only). Useful commands:
- `tail -f /var/lib/oneauto/oneauto.log` shows OneAuto's log. (There is no syslog, so there's no `logread`.)
- `dmesg | grep oneauto-import-cert` shows what the certificate import did at boot.
- `cat /proc/$(pidof oneauto)/status` shows OneAuto's memory.

**The serial console.** For when there's no network. Connect a 3.3 V USB-serial adapter to GPIO 14 (TX, pin 8),
GPIO 15 (RX, pin 10) and ground (pin 6), then on the Mac:

```sh
screen /dev/tty.usbserial-* 115200
```

Log in as `root`, with no password. This works only on the dev image, and only with the cable in the Pi.

## 7. Debugging without a cable

Two things work with nothing but the SD card and a Mac: a debug log that the Pi writes onto the card itself (car and
dev images), and Wi-Fi with SSH (dev image only).

### The debug log on the card (car and dev)

1. Put the card in the Mac. In Terminal, make an empty file named `oneauto-debug` on the boot partition (the small
   FAT volume with `config.txt`, which the Mac names `NO NAME`):

   ```sh
   touch /Volumes/NO\ NAME/oneauto-debug
   ```

   The name must be exactly `oneauto-debug`, with no extension (TextEdit would add `.txt`, so use Terminal).
2. Eject the card, put it in the Pi and use it as usual until the problem shows.
3. Power off, put the card back in the Mac, and open the `ONEAUTO-LOG` folder on the boot partition. Each boot with the
   flag gets a numbered folder (`1`, `2`, …; the highest is the latest boot), holding:
   - `oneauto.log`: OneAuto's log, its own crates at debug level (`RUST_LOG=info,oneauto=debug,aa_session=debug,aa_channels=debug,aa_wireless=debug`), including earlier boots' lines;
   - `gst.log`: GStreamer's debug log (`GST_DEBUG=2,v4l2*:3`), its last 2 MiB. When it grows past that,
     the full 2 MiB moves to `gst.1.log` and `gst.log` starts again. `gst.prev.log` is the log of OneAuto's previous
     run in that boot, if it restarted;
   - `dmesg.txt`: the kernel log;
   - `uptime.txt`: `/proc/uptime` at the last copy;
   - `boot.txt`: the boot-stage lines (`Run /sbin/init`, the data partition mounted, `oneauto started`, `first frame`, and what the
     certificate import and the Wi-Fi did).

The Pi copies these files every 10 s and when it shuts down. So after a power cut the folder is at most 10 s behind.
`ONEAUTO-LOG` is kept under about 20 MB; when it's over that, the oldest boot's folder is deleted.

To turn it off, delete `oneauto-debug` (you can leave `ONEAUTO-LOG`, or delete it too). Without the flag the image
does exactly what it did before: it looks at the boot partition once at boot (read-only, a few milliseconds) and
never mounts it again.

**Don't drive with the flag on.** The boot partition holds the Pi's firmware and kernel, and the Pi writes to it every
10 s while the flag is there. A power cut during one of those writes can damage the partition, and then the card won't
boot until you flash it again. In the car, without the flag, the boot partition is never written.

### Wi-Fi and SSH (dev image only)

The car image has no Wi-Fi: its radio is switched off, and it has no Wi-Fi driver.

1. On the Mac, make a file named `wifi.txt` on the boot partition, with your network's name and password:

   ```sh
   printf 'ssid=%s\npsk=%s\ncountry=%s\n' 'My Network' 'my password' GB >/Volumes/NO\ NAME/wifi.txt
   ```

   Or write it in TextEdit with **Format → Make Plain Text**, and save it as `wifi.txt` (not `wifi.txt.rtf`). It
   looks like this:

   ```
   ssid=My Network
   psk=my password
   country=GB
   ```

   - Each value is everything after the first `=` up to the end of the line, without spaces at either end. Don't add
     quotes; if a whole value is in quotes, they're removed, so `ssid="My Network"` works too, and so do TextEdit's
     curly quotes (the Wi-Fi status then says `smart quotes removed`). A quote inside a value is kept. Lines starting
     with `#` are ignored.
   - `psk` is the Wi-Fi password: 8 to 63 characters, or the 64-hex-digit key. Leave the line out for an open network.
   - `country` is optional: your two-letter country code (`GB`, `IN`, `US`, …), so the Pi uses your country's
     channels.
   - Windows and Mac line ends both work.
2. Boot the dev image. The Pi joins the network about 30 s after power-on. Both 2.4 GHz and 5 GHz work (5 GHz needs
   the right `country=`).
3. Open **Diagnostics**. Its `wifi:` line says what the Wi-Fi is doing ([the table below](#the-wi-fi-status)); once
   the Pi has an address, it reads `wifi: connected 192.168.1.23`, beside a line like `ip: wlan0 192.168.1.23`.
4. Then, on a Mac on the same network:

   ```sh
   ssh -i ~/.ssh/oneauto_dev dev@192.168.1.23
   ```

   The rest is as in [the dev image](#6-the-dev-image): `tail -f /var/lib/oneauto/oneauto.log`, `dmesg`, and so on.
   `dmesg | grep oneauto-wifi` says what the Wi-Fi did, step by step: each status, `regulatory.db loaded`, a problem
   with `wifi.txt` and its line, disconnects with their reason, `power save off`, and the address it got. The
   network's name and password are never logged or shown; the FAT debug log's `dmesg.txt` has the same lines.

#### The Wi-Fi status

| `wifi:` says | what to do |
|---|---|
| `starting` | wait: the Pi reads `wifi.txt` once OneAuto has started |
| `no wifi.txt` | put `wifi.txt` on the boot partition (step 1); the name must be exactly that, not `wifi.txt.rtf` |
| `wifi.txt unreadable (line N)` | fix line N: each line is `ssid=`, `psk=` or `country=`, and the file is plain text (`dmesg \| grep oneauto-wifi` says what's wrong with the line) |
| `wifi.txt unreadable (no ssid= line)` | add the `ssid=` line |
| `scanning` | wait: the Pi is looking for the network |
| `network not found` | check the name in `ssid=` (capitals and spaces count), that the router is on and near, and `country=` for 5 GHz |
| `network is WPA3-only (this image does WPA2)` | set the router to WPA2/WPA3 mixed mode (or WPA2), or use another network |
| `network needs a password: add psk= to wifi.txt` | add the `psk=` line |
| `network is open: leave psk= out of wifi.txt` | delete the `psk=` line |
| `network needs an 802.1X login (not supported)` | use a network with a password (WPA2 personal) |
| `associating` | wait: the Pi is joining |
| `wrong password` | fix `psk=` (it's case-sensitive) |
| `can't join (status N)` or `(reason N)` | the router refused the Pi: check its MAC filter and client limit, then restart it |
| `connected (getting an address)` | wait; if it stays, the router's DHCP isn't answering |
| `connected 192.168.1.23` | joined: SSH to that address |
| `no Wi-Fi chip` | the Wi-Fi didn't start: power off for 10 s and try again |
| `wpa_supplicant stopped` | the Wi-Fi program stopped: reboot; `dmesg \| grep oneauto-wifi` has its exit status |

A `(smart quotes removed)` after a status means `wifi.txt` had curly quotes around a value, which the Pi removed.

**`wifi.txt` stays on the card in plain text.** Anyone who can read the card can read your Wi-Fi password. That's
fine for your own bench card; delete `wifi.txt` before you lend the card to anyone. The Pi itself keeps its copy of
the settings only in RAM (`/run/wpa_supplicant.conf`, readable by root only), and never writes the password to a log.

The dev image is for the bench only, never in the car and never on a network you don't trust: anyone who can log in
as `dev` can become root (R78a).

### The live development loop (dev image only)

Flash the dev image once; after that, new OneAuto builds reach the Pi over Wi-Fi in a few minutes, with no re-flash.

1. Flash the dev image, built with your key (`ONEAUTO_DEV_PUBKEY`, [section 6](#6-the-dev-image)), and put `wifi.txt`
   on the boot partition (above). This needs one full build of the dev image, which the loop then reuses.
2. Boot it and read the address in **Diagnostics** (`ip: wlan0 192.168.1.23`).
3. On the Mac, after changing the code:

   ```sh
   tools/dev-push.sh 192.168.1.23
   ```

   It builds OneAuto in the Buildroot container (`tools/br.sh app dev`: OneAuto only, no image), copies it to the Pi
   as root, restarts OneAuto with it, and prints the first lines of its log. The kernel log says which binary runs:
   `oneauto-run: running /run/oneauto-dev/oneauto, pushed: oneauto 0.6.0 (v0.6.0-3-gabc1234)`.

The pushed OneAuto is kept in RAM (`/run/oneauto-dev`), so **a reboot goes back to the one in the image**. It runs as
the unprivileged `oneauto` user, exactly as the built-in one does. The other commands:

| command | what it does |
|---|---|
| `tools/dev-push.sh <ip> --restart-only` | restarts OneAuto, nothing built |
| `tools/dev-push.sh <ip> --revert` | drops the pushed OneAuto and any pushed scripts, and restarts the image's own |
| `tools/dev-push.sh <ip> --logs` | the end of `dmesg`, then follows OneAuto's log (Ctrl-C stops it) |
| `tools/dev-push.sh <ip> --config-txt <file>` | writes `config.txt` on the boot partition; the old one is saved on the Mac first |
| `tools/dev-push.sh <ip> --cmdline <file>` | the same for `cmdline.txt` (one line, with `root=`) |
| `tools/dev-push.sh <ip> --kernel` | builds the kernel alone (`tools/br.sh kernel dev`) and writes `Image` and `Image.gz`, the old ones saved on the Mac |
| `tools/dev-push.sh <ip> --boot-times` | this boot's times: before the kernel, then `/sbin/init`, `oneauto started` and the first frame |
| `tools/dev-push.sh <ip> --ab-config <file> [--boots N]` | boots N times (5) with `<file>` as `config.txt`, prints each boot's times and their medians, then puts the old `config.txt` back |
| `tools/dev-push.sh <ip> --script <name>` | runs your copy of one of the image's scripts (`oneauto-wifi`, `oneauto-usb`) in place of the image's, until a reboot |
| `tools/dev-push.sh <ip> --clean-p1` | removes what older versions of this tool left on the boot partition (below) |
| `tools/dev-push.sh <ip> --image <dir>` | a whole new system: writes a dev build's `rootfs.squashfs` over the running one, reads it back, and reboots into it (below) |
| `tools/dev-push.sh <ip> --image <dir> --boot` | the same, after writing the build's boot files: the kernel, device tree, overlays and `config.txt` |

The boot-partition commands print `reboot to apply` and don't reboot; add `--reboot` to reboot at once.

**The boot partition is only ever written one file at a time.** Before `--config-txt`, `--cmdline`, `--kernel` or
`--ab-config` writes a file, it reads the old one into `dist/dev-push/p1-backup/<ip>-<date>-<time>-<tag>/` on the
Mac. Nothing is kept on the card, and no other file there is read, copied or changed: never `wifi.txt`. It checks the
file fits first, and if it doesn't, nothing is written. If a new file doesn't boot, put the card in the Mac and copy
the saved one onto the boot partition under its own name (`config.txt`, `cmdline.txt`, `Image`). The Mac's copies
are never deleted for you: remove old directories when you no longer need them (a kernel's are 24 MB).

**`--clean-p1`.** Earlier versions of `dev-push.sh` kept `config.txt.bak`, `cmdline.txt.bak`, `Image.bak` and
`Image.gz.bak` on the card, and could leave `*.new` copies after a failed write. `--clean-p1` deletes exactly those
names (the `.bak` ones are saved on the Mac first), nothing that only looks like them. It also deletes the hidden
`.off` folder a bug in the 2026-11-28 hardware session left there, which holds copies of the boot partition's own
files (probably `wifi.txt` too) and filled the card: only if every file in it is a copy of one still on the boot
partition, so nothing of yours is lost. It prints the free space left. You can also delete `.off` on the Mac.

**Boot times.** "Before the kernel" is the firmware's time from power-on, from the dev image's `boot-trace:` marker in
the kernel log (the SoC's 1 MHz counter less the uptime then); the other three are seconds after the kernel started,
so power-on to the first frame is the first plus the last. `--ab-config` is for trying a `config.txt` change: each
boot is a full reboot, and it waits for SSH to come back (about 30 s on Wi-Fi). When it's done the old `config.txt`
is back on the card, and the Pi uses it from the next boot. Stopping it (Ctrl-C) or losing the Pi puts the old one
back too, if the Pi answers; if it can't, it prints where the Mac's copy is. If the candidate doesn't boot, put the
card in the Mac and copy that file onto the boot partition as `config.txt`.

**A whole system over the network (`--image`).** For anything in the root filesystem (a new package, a library, the
launcher, `inittab`), without a card swap. `<dir>` is a dev build's `images/` folder, or a copy of it with
`rootfs.squashfs` in it (and, for `--boot`, `Image`, `Image.gz`, `bcm2711-rpi-4-b.dtb`, `cmdline.txt`,
`genimage-dev.cfg` and `rpi-firmware/` with `config.txt` and `overlays/`). From the build server, for example:

```sh
mkdir -p dist/images && rsync -a 'user@build-server:/var/lib/docker/volumes/<volume>/_data/out-dev/images/' --exclude '*.img' \
  --exclude '*.vfat' --exclude '*.ext4' dist/images/
tools/dev-push.sh 192.168.1.23 --image dist/images --boot
```

What it does, in order, and what it says when something goes wrong:
1. **It finds the running system's root partition and its size** on the Pi itself: `mmcblk0p6` (2 GiB) on a card
   flashed with 0.9.0-pre2 or later, `mmcblk0p2` on an older one. If the new system is bigger than the partition, it
   stops and says by how much. An older card's root partition is only as big as its own system, so a bigger build
   needs a 0.9.0-pre2 card (flash it once).
2. **With `--boot`, it checks the boot partition has room** for the new boot files (counting the ones they replace),
   and stops if not (`--clean-p1` may help).
3. **It uploads the system** into the Pi's memory (not the card), then checks the copy's SHA-256 against the Mac's.
   If the connection drops (a Wi-Fi change, the Pi's address changing), it says **`connection lost; nothing was
   written`**: the Pi is still running its old system, untouched. Check the network and run it again.
4. **With `--boot`, it writes the boot files** one by one, each old one saved on the Mac first, as `--kernel` does.
   `cmdline.txt` keeps the card's own `root=`. Only those names are written: `wifi.txt`, `oneauto-debug`, `oneauto-ap`,
   `ONEAUTO-LOG` and anything else of yours are never touched. The firmware (`start4.elf`, `fixup4.dat`) and the
   bootloader-update files are not written either: those change only with a re-flash.
5. **It writes the root partition**, reads it back from the card, and only if it reads back the same does the Pi
   reboot. If it doesn't, it writes it once more; if that fails too, the Pi stays up and the tool says the root
   partition is not a whole system now: run `--image` again at once, before the Pi reboots, or re-flash the card.
6. **After the reboot it checks again** that the root partition reads back as the new system, and prints the new
   `oneauto --version`.

**The risk:** a power cut during step 5 (a few seconds) leaves the card unbootable until you flash it again. Keep the
Pi on the bench power supply while it runs. (Once the A/B update slots are switched on, this writes the other slot
and can't break the running one; see `docs/design/updates-design.md`.)

**Pushing a script (`--script`).** For a fix to `oneauto-wifi` or `oneauto-usb`, without a new image. It sends the
repo's file to `/run/oneauto-dev/scripts/`, and the image's copy runs it instead from its next start (udhcpc's calls
to `oneauto-wifi` included), until a reboot. Both run once at boot, so to try a pushed one at once, log in as root and
run it again by hand (for Wi-Fi: `killall udhcpc wpa_supplicant; /usr/sbin/oneauto-wifi &`). Only those names are
accepted. A dev image built before this command has no hook for it: `--script` says so and sends nothing.

Notes:
- **What still needs a re-flash:** the card's layout, the firmware and the bootloader update. Everything else in the
  root filesystem (a new Buildroot package, a library OneAuto newly links, a change to the launcher, `inittab` or other
  system files) goes over with `--image` after `tools/br.sh build dev`. A pushed OneAuto that needs a library the
  image lacks won't start: `--revert`, then `--image` a new build.
- **Host keys.** `dev-push.sh` logs in with `~/.ssh/oneauto_dev` and keeps the Pi's host key in
  `~/.ssh/oneauto_known_hosts` (`StrictHostKeyChecking=accept-new`): the first connection records it, and later ones
  check it. The Pi keeps that key on its data partition, so it lasts until you flash again. After a flash,
  `dev-push.sh` stops with the command that forgets the old key: `ssh-keygen -f ~/.ssh/oneauto_known_hosts -R <ip>`.
- **Safety.** `dev-push.sh` stops unless the Pi has `/etc/oneauto-dev`, which only the dev image has. The car image
  has no SSH, no root key and no pushed-binary path at all.

### One USB-C cable from the Mac (dev image only)

The Pi 4's USB-C port can be a USB device as well as its power input, so one cable from the Mac powers the Pi and
gives SSH, with no Wi-Fi or Ethernet. The dev image turns the port into a USB network adapter (CDC NCM) a few seconds
after OneAuto's first frame. macOS drives NCM itself: there is nothing to install.

1. Connect a USB-C cable from a USB-C port on the Mac to the Pi's USB-C port (the power input). Use a plain USB 2.0
   C-to-C cable: some Pi 4s (board revision 1.1) don't power up on an "e-marked" cable, such as a Thunderbolt or
   5 A cable. On an Apple silicon laptop, macOS may ask whether to allow the accessory to connect: allow it.
2. The Mac shows a new network interface (probably named `OneAuto dev`) in **System Settings > Network**, and gets the address
   `10.55.0.2` from the Pi. The Pi is `10.55.0.1`, and Diagnostics shows `usb0 10.55.0.1` in its `ip:` line.
3. Then, as on Wi-Fi:

   ```sh
   ssh -i ~/.ssh/oneauto_dev root@10.55.0.1
   tools/dev-push.sh 10.55.0.1
   ```

The link gives the Mac no route or DNS server, so the Mac's internet keeps using its own network. To turn the link
off, remove the `dtoverlay=dwc2,dr_mode=peripheral` line from `config.txt` (`--config-txt`); the image then loads
nothing for it.

**Power.** The Pi 4 is meant to have a 5.1 V, 3 A supply. A Mac's USB-C port gives 5 V at up to 3 A (15 W) on most
current Macs, and less on some older ones and on hubs and docks: check yours. OneAuto's image runs the CPU at 2 GHz,
and a USB DAC on the Pi draws up to 0.5 A more from the Pi's own supply. That can work on a Mac port, but a phone
plugged in for Android Auto also charges from the Pi (up to 1.2 A shared by the USB-A ports), which a Mac port can't
also supply. So use the cable for bench work on the UI, scripts and logs; for Android Auto with a phone and a DAC,
use the proper supply and Wi-Fi. Watch Diagnostics' `throttled:` line: `under-voltage now` means the supply is too
weak, and the Pi may slow down or reset.

**Not tried on hardware yet.** To check it, with a dev image built after this change:
1. Boot with the official supply and Wi-Fi. `ssh root@<wifi-ip> 'dmesg | grep oneauto-usb; cat /run/oneauto-ip'`
   shows `usb0 has 10.55.0.1` and both addresses; `--boot-times` shows the same times as before (the overlay costs
   the firmware about 20 ms, estimated; the driver loads after the first frame).
2. Plug a USB keyboard or the phone into a USB-A port: it still works (the USB-A ports are a separate controller).
3. Power off, then power the Pi from the Mac's USB-C port alone. Within about 15 s of power-on (estimated) the Mac shows the
   interface with `10.55.0.2`; `ssh -i ~/.ssh/oneauto_dev root@10.55.0.1 uptime` works, and so does
   `tools/dev-push.sh 10.55.0.1 --restart-only`.
4. With the DAC attached, run `speaker-test -c 2 -t sine -l 3 -D hw:CARD=<the DAC's name>` over SSH (`aplay -l` lists
   it) and watch Diagnostics' `throttled:` line.
5. If the Mac shows no interface: `ssh` in over Wi-Fi and send `dmesg | grep -iE "dwc2|oneauto-usb|usb0"`.

### The UI on the Mac

To look at a UI change without the Pi, render every screen to PNGs:

```sh
tools/ui-preview.sh
```

It builds and runs only the render test (`crates/oneauto/tests/render.rs`) in the build container, with the same
software renderer and fonts as the Pi and sample data (a route, a track, a pairing code, the log), and opens the
PNGs in Preview: each screen at 800x480 and 1920x1080, in `target-renders/`. The first run builds the dependencies
(about 2 minutes); after that a change to `ui/app.slint` re-renders in about 15 s (13 s for a colour change, measured). Nothing is installed on the Mac. (OneAuto itself doesn't
build on the Mac, as it needs GStreamer.)

## 8. Troubleshooting

- **No picture.** Use the HDMI port **next to the USB-C power port** (`HDMI0`). OneAuto's sound goes there too.
  Check that the screen is on that input. If the screen stays black for more than a minute, power off, wait 10 s, and
  try again.
- **The phone doesn't connect.**
  - Use a data cable: many charging cables have no data wires. On the phone, try "File transfer" in the USB
    notification.
  - Try another USB port. Unplug the phone and plug it in again.
  - If Home shows **"No Android Auto certificate…"**, no certificate could be loaded. On a release image this
    shouldn't happen, because the certificate is built in. If you copied your own pair (step 3), check that both
    files are PEM, belong together, and are named `headunit.crt` and `headunit.key`. Then copy them onto the boot
    partition again.
  - On the dev image, `dmesg | grep oneauto-import-cert` says what the import did: `imported …`, `no headunit.crt or
    headunit.key on …`, `only headunit.key on …` (nothing moved), or `failed: …` with the reason. The log says which
    certificate each connection used: `grep 'head-unit certificate' /var/lib/oneauto/oneauto.log`.
- **The log loses its last 30–40 s at a power cut.** This is by design. The log is written to the card every 30 s or
  so and never forced, to spare the card. The settings are always saved safely.
- **Going back to the standard bootloader.** OneAuto's bootloader settings don't stop Pi OS from booting, but to
  restore Raspberry Pi's defaults: in Raspberry Pi Imager choose **Misc utility images → Bootloader (Pi 4 family) →
  SD Card Boot**, write it to a spare card, and boot the Pi from it. When the green LED blinks rapidly, it's done.
  Power off and remove that card. Flashing a OneAuto card again re-applies OneAuto's settings on its first boot.

## 9. Building it yourself

The images are built with Buildroot in Docker on the Mac: `tools/br.sh build`, then `tools/br.sh release`. The details
(the build host, the steps, the sizes and the QEMU smoke test) are in `docs/dev/buildroot.md`. To bake in the certificate,
put `headunit.crt` and `headunit.key` in the repository's git-ignored `secrets/` folder before building.
