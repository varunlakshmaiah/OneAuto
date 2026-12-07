# Cameras: CSI camera and dashcam

Status: software complete as far as listed in the README; simulated, nothing has run on a Pi, a camera or a drive.

## 1. CSI camera: libcamera through GStreamer

A Raspberry Pi Camera Module 2 (imx219), 3 (imx708) or HQ (imx477) on the Pi 4's ribbon connector is raw Bayer on the Unicam
node. A picture needs the VideoCore ISP and 3A (exposure, white balance, autofocus on Module 3), which on the Pi 4 is
libcamera's `rpi/vc4` pipeline handler. Options weighed:

- V4L2 only (Unicam plus `bcm2835-isp` by hand): we would write the ISP configuration, tuning and autofocus ourselves. Not
  correct without hardware to look at.
- A small restricted libcamera helper process: more code, a second process, and the frames still have to cross to the display.
- **libcamera's own GStreamer element, `libcamerasrc`** (chosen): the camera crate already runs GStreamer in OneAuto's
  process for USB cameras; the CSI camera is one more source description (`oneauto_camera::source_desc`), so reverse view,
  dash view and recording share one path and one fake (`videotestsrc`). Buildroot builds the element when GStreamer is present.
  A camera is the owner's own device, not hostile input, so the rule for decoders of untrusted files does not apply (the USB
  camera path already makes the same choice).

Setting `device` (reverse) and `camera` (dashcam) accept `auto` (CSI if the Unicam node `unicam-image` is in sysfs, else the first
USB capture device), `csi`, `/dev/videoN` and `test`. The Unicam raw node is kept out of the USB list.

Boot cost: nothing about a camera is on by default. `config.txt` has `camera_auto_detect=0` and the three sensor overlays as
commented owner options (copied into the slot's overlays by post-image.sh like the other owner options); a build with
`ONEAUTO_CSI_OVERLAY=imx219|imx477|imx708` turns one on. `oneauto-modules` loads the CSI modules (i2c-mux, unicam, isp, sensors,
focus motor) only if the device tree has an `imx*` node, found with a bounded search, after the first frame. The kernel gets
modules only. `camera_auto_detect=1` (firmware probing at boot) was not made the default because it costs boot time on cars with
no camera.

Reverse trigger: unchanged (the GPIO `body.reverse` input read by the sensor link; `Shown` debounce and the 15 km/h gate).
When the reverse view and the dashcam use the same camera (libcamera allows one user) the reverse view takes the recording's
frames: the dash pipeline has a `tee` whose second branch feeds the same `appsink name=cam`.

## 2. Dashcam

Pipeline (`oneauto_dashcam::pipeline`): source, `v4l2h264enc` (bcm2835-codec, /dev/video11; 6 Mbit/s at 720p30, 12 at 1080p,
a keyframe every second), `h264parse`, `splitmuxsink muxer-factory=mpegtsmux` cutting every `segment_s` (default 60 s), and
optionally `alsasrc ... voaacenc` (setting `audio`, default off). GStreamer is already in the image (v4l2 plugin; multifile,
mpegtsmux, ALSA and the AAC encoder added); no mux crate.

Container: **MPEG-TS**. It has no index written at the end, so a power cut loses the packets not yet on the drive and the file
plays up to there. Plain MP4 would lose the whole segment. The app also `fdatasync`s the current segment and its sidecar once a
second, because the page cache otherwise holds up to 30 s; a power cut costs about the last second.

Sidecar: `<stem>.srt`, one block a second (`48 km/h  12.97160N 77.59460E  2026-12-03 10:05:01 UTC`), appended and synced. Any
player shows it as subtitles; no burn-in (it would cost CPU in the encoder path). Clip names are `YYYYMMDD-HHMMSS` in UTC.

### Storage

The media card's p4 is exFAT, read-only on the device, and stays so. **Decision: no read-write remount of p4.** exFAT has no
journal; a power cut while writing leaves the allocation bitmap and FAT inconsistent, the kernel driver does not repair it, and
`fsck.exfat` would have to run at the next mount on a card that also holds the maps and music read by restricted helpers that
assume a read-only volume. A power cut is the dashcam's normal ending, not an accident. So recording goes to a **USB drive or SSD**
labelled `OneAutoCam`, formatted ext4 (best: journal) or FAT32. `oneauto-storage` (root, mdev hotplug) mounts exactly that one
drive read-write at `/run/media/dashcam` (nosuid, nodev, noexec, nosymfollow; ext4 `commit=1` with the journal replayed; FAT
`flush`) and makes the `OneAutoCam` folder owned by oneauto. Every other USB drive stays read-only. exFAT and NTFS drives are not
offered (an exFAT label is a directory entry far from the head; no journal). Risk accepted: the kernel already parses a hostile
drive's filesystem as root for read-only mounts; read-write adds its write paths, only for a drive whose label the owner chose.
fsck policy: ext4 journal replay at mount; nothing else is run in the car.

Retention: keep the newest `cap_gb` of clips (the budget includes the next segment) and 256 MiB free; delete the oldest
unprotected clip first, never the one being written. A clip is protected by an empty `<stem>.keep`. If only protected clips are
left, the recorder stops with "full of protected clips" rather than overwrite an incident.

Incidents: `oneauto_dashcam::incident` takes the IMU's raw samples (not the low-passed ones), follows gravity slowly, and fires
when the rest exceeds `incident_tenths`/10 G for two samples (default 2.5 G), then holds off 20 s. It protects the current and the
previous segment, and the next one too if the hit is in the last 10 s of a segment; the status carries a flag for 15 s.

Power: recording is wanted only while enabled, the shell is up (after the first frame, so never on the boot path) and the power
machine has not dimmed (ignition on). When the ignition goes off, `Recorder::stop` sends EOS and waits at most 2 s for the muxer
to finish its file, on the display thread, at the start of the grace period, long before power is cut. An unplugged drive aborts
the pipeline off the display thread and retries every 10 s.

UI (`ui/dashcam.rs`, `ui/dashcam.slint`): the page, the settings rows (Vehicle > Cameras, Dashcam recording), the status-bar dot and
the incident strip. Clips are played as files of the media source `dashcam` (the mount's name). Not done: a status-bar tap
opening the page (the bar has no targets); clip lengths are estimated from size, not read from the sidecar; the stop's EOS wait
runs on a worker thread (a quick ignition on again waits for it, at most 3 s).
