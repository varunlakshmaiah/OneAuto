# Dashcam and CSI camera

Software complete, simulated, untested on hardware.

## On screen

- **Apps › Dashcam:** the state in words (Recording, The dashcam is off, Storage needed, The drive is full, Not recording with
  the reason), free space and about how many hours the drive keeps, and the clips, newest first, in your time zone. Tap a clip,
  then **Play** (the player; Back returns here), **Protect** or **Unprotect**, or **Delete** (it asks first). **Save incident
  now** (while recording) protects this clip and the one before it, as an impact does. Clip lengths are estimates.
- A red dot and REC in the status bar while recording; a strip "Incident saved" for a few seconds after one.
- **Settings › Vehicle › Cameras** and **Dashcam recording:** record with the ignition, camera (Automatic, CSI, a USB camera),
  clip length (30 s to 5 min), storage cap, incident sensitivity (1.0 to 8.0 G), sound. **Devices › Dashcam** shows whether a
  camera and the drive are found. The microphone is the card chosen under Settings › Sound › Microphone.
- Screenshots: `images/800x480/<core>/` of the screens export (Dashcam: off, storage needed, recording, a clip chosen, delete
  question, incident strip, drive full).

## What to buy and plug in

- A camera: a Raspberry Pi Camera Module 2, 3 or HQ on the Pi 4's CSI ribbon connector (not the display's), or a USB (UVC)
  camera. A Module 3 gives autofocus.
- A USB drive or SSD formatted **ext4** (best against power cuts) or FAT32, with the label **OneAutoCam**. Not exFAT or NTFS. An
  SSD in a USB-SATA case copes with a hot car better than a thumb drive. About 45 MB a minute at 720p, 90 MB at 1080p.
- **Pairing.** A drive labelled OneAutoCam is only *read* until you choose it: open Apps › Dashcam and tap **Use this drive**
  (the page shows its size and filesystem first). The unit then remembers that drive's volume id (FAT serial or ext4 UUID) in
  root's storage and mounts only that drive read-write. A stranger's stick with the same label is never recorded to.
  **Forget drive** (shown while the paired drive is plugged in) undoes it. Two sticks cloned from one image share an id.
- **Prefer ext4.** A FAT drive is checked with `fsck.fat -a` (40 s at most) before it is mounted for writing, but a power cut
  in a car leaves FAT dirty far more often than ext4's journal does; a FAT drive the check cannot repair is only read.
- The unit's own SD card is not used: it is read-only, and a power cut on it would lose the clips and the media.

## Camera setup

By default a camera costs nothing at boot. For a CSI camera, on the card's first partition (any computer) edit `config.txt` and
remove the `#` from the line for your sensor: `dtoverlay=imx219` (Module 2), `dtoverlay=imx477` (HQ), `dtoverlay=imx708`
(Module 3). Connect the ribbon with the unit off. The camera setting "auto" picks the CSI camera, else a USB one.

## Settings (`[dashcam]` in the settings file)

`enabled` (default false), `camera`, `segment_s` (30 to 300, default 60), `cap_gb` (4 to 512, default 32), `incident_tenths`
(10 to 80, default 25 = 2.5 G), `audio` (default false), `hd` (1080p).

## What you get

Clips `YYYYMMDD-HHMMSS.ts` (UTC) and `.srt` subtitle files with speed (km/h) and position once a second, in the `OneAutoCam`
folder. A `.keep` file beside a clip means protected: an impact over the threshold protects that clip and the previous one (and the
next if it was at the end of a segment). Only the oldest unprotected clips are deleted; if the drive is full of protected clips,
recording stops. Play the clips on a computer with VLC, the subtitle file beside the video.

## Troubleshooting

Not recording: the drive is not labelled OneAutoCam (case does not matter), is exFAT or NTFS, or is not plugged in. Reverse view
empty while recording: if the reverse camera is the same CSI camera, it shows the recording's picture.

## Legal note

Rules on recording video, and above all sound and people, vary by country and state, as do rules on where a camera may be mounted
and on sharing footage. Audio is off by default for that reason. You are responsible for following them where you drive.

## Notes from the cameras review

- The reverse view while the dashcam records is a 640x360 picture from the recording's camera (one open serves both), mirrored
  and flipped as the Reverse camera settings say; the clips themselves are as the camera gives them.
- The sidecar's speed is always km/h, whatever unit the screen uses: it is a text file for an external player.
- No microphone, or a card chosen under Sound that is unplugged: the clips have no sound and the page says why.
- Cost to the default image (not measured on a Pi): the new GStreamer plugins (libcamera, mpegtsmux, alsa, voaacenc) enter the
  build-time registry, which is read as one file at the first `gst_init`. Debian aarch64 in Docker, 1,159 registry entries
  (1.3 MB): ten `gst-inspect-1.0 --version` runs took 76 ms in all, so under 1 ms per run per few plugins; nothing of the
  dashcam starts before the first frame. The plugins' size on the image is for the unified build to report.
