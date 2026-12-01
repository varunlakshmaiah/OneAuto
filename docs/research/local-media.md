# M6 research: local media playback

Date: 28 November 2026. For the plan the m6-media plan (rulings R140 on).

Everything here was read from sources on this date, or from the pinned trees: kernel `raspberrypi/linux` `cff533ae`
(6.18.50), Buildroot `2025.02.x`, GStreamer tags `1.24.13` and `1.26.0`. Nothing was run on a Pi. Where a number
comes from someone else's measurement, it's cited and its conditions are given. "Unverified" marks claims the plan
must check on hardware.

## 0. Findings at a glance

| Question | Finding | Consequence for the plan |
|---|---|---|
| HEVC decoder on 6.18 | The pinned kernel has `rpi-hevc-dec` (`CONFIG_VIDEO_RPI_HEVC_DEC`, tristate, `=m` in `bcm2711_defconfig`), a V4L2 **stateless** decoder. It isn't in mainline yet: v6 of the upstream series was posted in March 2026. | Load it as a module after `ui-up` (R142). |
| HEVC in GStreamer 1.24.13 | `v4l2slh265dec` exists but **can't use the Pi's output format**: 1.24.13's format table has no column (SAND) format. 1.26.0 maps the Pi's `NC12` to DRM `NV12` + `DRM_FORMAT_MOD_BROADCOM_SAND128`, and only through `DMA_DRM` caps. There's no 10-bit mapping in either version. Buildroot 2025.02 builds `v4l2codecs` only with udev /dev management, because of libgudev, and OneAuto uses mdev. | 8-bit HEVC in hardware needs our own small package: 1.24.13's v4l2codecs with two patches (R153). Everything else HEVC falls back to software. |
| H.264 hardware | `bcm2835-codec` (stateful, `v4l2h264dec`), already used for AA: 1080p60, level clamped to 4.2 (`gop.rs`). | Reuse the AA decode path for local H.264 within those limits. |
| FFmpeg and gst-libav | Buildroot 2025.02 ships FFmpeg **6.1.5** and gst-libav **1.24.13**. FFmpeg is LGPL-2.1+ unless `BR2_PACKAGE_FFMPEG_GPL=y`. The codec, demuxer, parser and other lists are configurable. | LGPL build with a decoder allow-list (R162). |
| AV1 | FFmpeg's native AV1 decoder is hwaccel-only. gst-libav has no `avdec_av1`. Buildroot has `dav1d` 1.5.0. | AV1 is decoded by dav1d through gst-plugins-rs' `dav1ddec`, statically registered in OneAuto (Phase 3). |
| Software decode on a Cortex-A72 | The only published Pi 4 table used synthetic `testsrc2` clips at 2.0 GHz: VP9 1080p30 113–117 fps, AV1 (dav1d) 1080p60 76–133 fps, MPEG-2 1080i 178 fps, MPEG-4 1080p 200 fps. Real footage is several times harder. YouTube 1080p60 in a browser drops about 60 % of frames on a Pi 4. | 1080p is the software ceiling (larger is refused). Below it, play and count drops. Hardware items measure the real limits (M6-20). |
| exFAT, FAT, ext4, NTFS | exFAT has been in mainline since 5.7 (`=m` in the defconfig). FAT and ext4 are built in already. ntfs3 is `=m` in the defconfig, but its hardening against crafted volumes only arrived in Linux 7.4. | exFAT as a module, FAT and ext4 as they are, all read-only. NTFS, HFS+ and APFS are left out (R143). |
| Partition auto-grow without initramfs | BusyBox can't add a partition the kernel will see without a reboot. util-linux's `sfdisk` comes only with the "basic set", and `partx` with libblkid, libsmartcols and libuuid. One BLKPG ioctl does it. | A small Rust root helper writes p4's MBR entry, calls `BLKPG_ADD_PARTITION`, then runs `mkfs.exfat`. It runs after `ui-up` on the first boot, so the first frame never waits (R145, R146). |
| DAC rate switching | ALSA's `hw:` does no conversion: the device runs at the rate set in hw_params. A new rate means a new hw_params: drain, then reopen. | The device runs at the file's rate only while no AA session is up; otherwise 48 kHz. Switches happen at track boundaries and at a session's start (R150). |
| Tags | `lofty` (pure Rust, MIT/Apache) reads 13 formats' tags and properties without decoding. It doesn't read ASF (WMA) or Matroska. | lofty for the library; GStreamer's tags at play time fill the gaps (R156). |

## 1. HEVC on the Pi 4 with kernel 6.18

### 1.1 The kernel driver

- **In the pinned tree.** `drivers/media/platform/raspberrypi/hevc_dec/Kconfig` at `cff533ae` defines
  `VIDEO_RPI_HEVC_DEC`, tristate, "Raspberry Pi HEVC / H265 H/W decoder as a stateless V4L2 decoder device". The
  module is `rpi-hevc-dec`. It depends on `VIDEO_DEV` and `OF`, and selects `MEDIA_CONTROLLER`,
  `MEDIA_CONTROLLER_REQUEST_API`, `VIDEOBUF2_DMA_CONTIG` and `V4L2_MEM2MEM_DEV`. `bcm2711_defconfig` has
  `CONFIG_VIDEO_RPI_HEVC_DEC=m`, and `external.mk` drops it today, like every other `=m`. That is why
  `tools/br-dt-audit.sh` lists the HEVC node as "allowed" without a driver (`docs/dev/buildroot.md`).
- **The capture formats it offers** (`hevc_d_video.c`, `pixelformat_from_sps`). For an 8-bit stream, index 0 is
  `V4L2_PIX_FMT_NV12MT_COL128` ('Nc12', multi-planar) and index 1 is the older `V4L2_PIX_FMT_NV12_COL128` ('NC12',
  single plane). For 10-bit, they're `NV12MT_10_COL128` and `NV12_10_COL128` ('NC30'). Both are NV12 laid out in
  128-byte columns, which DRM calls `DRM_FORMAT_MOD_BROADCOM_SAND128`, with the column height as the modifier's
  parameter. The spec (5) already names it "NV12 with the Broadcom SAND128 tiled modifier".
- **Limits.** The upstream cover letter reports 142 of 147 JCT-VC-HEVC_V1 conformance streams passing. The 5 failures
  are pictures over 4096×4096, and one stream with different luma and chroma bit depths, which the hardware doesn't
  support ([v6 cover letter, March 2026](https://lkml.iu.edu/hypermail/linux/kernel/2603.0/06622.html)). Raspberry
  Pi's product brief gives "H.265 (4Kp60 decode)"
  ([Pi 4 product brief](https://pip-assets.raspberrypi.com/categories/545-raspberry-pi-4-model-b/documents/RP-008344-DS-2-raspberry-pi-4-product-brief.pdf)).
- **Mainline status.** The driver isn't in mainline. Dave Stevenson's series went from v1 (December 2024) to v6
  (4 March 2026). v6 is based on a 6.19 tree, and its review was still open on the 10-bit format's
  `v4l2_format_info` ([v6](https://patchew.org/linux/20260304-media-rpi-hevc-dec-v6-0-93868ae6dff8@raspberrypi.com),
  [v5](https://lkml.indiana.edu/2602.3/07802.html), [v1](https://lkml.iu.edu/hypermail/linux/kernel/2412.2/07435.html)).
  This doesn't matter to OneAuto: its kernel is Raspberry Pi's downstream tree, which carries the driver. The older
  staging driver `rpivid` (`dtoverlay=rpivid-v4l2`) is what older forum posts describe
  ([Raspberry Pi forums sticky](https://forums.raspberrypi.com/viewtopic.php?t=317511)).
- **FFmpeg** has no stateless (V4L2 request) decoding upstream. Raspberry Pi tests with a downstream FFmpeg
  (`jc-kynesim/rpi-ffmpeg`) (cover letter, above). So gst-libav can't reach the HEVC block.

### 1.2 GStreamer 1.24.13 and `v4l2slh265dec`

- **The element exists** in gst-plugins-bad's `v4l2codecs` plugin
  ([docs](https://gstreamer.freedesktop.org/documentation/v4l2codecs/v4l2slh265dec.html)). Its listed output formats
  are NV12, NV12_4L4, NV12_32L32 and 10-bit tiled variants, but no 128-byte-column format.
- **1.24.13's format table** (`sys/v4l2codecs/gstv4l2format.c`) maps NV12, YUYV, SUNXI_TILED_NV12, NV12_4L4, MM21,
  YUV420M, P010, NV15_4L4, MT2110T and MT2110R. It has no NC12 or Nc12 entry. On a Pi 4 that ends in "Unsupported pixel
  format … No support for 3840x2160 format UNKNOWN". That's the error in
  [raspberrypi/linux#7137](https://github.com/raspberrypi/linux/issues/7137) (Pi 4, Trixie, November 2025), where a
  Raspberry Pi engineer says "GStreamer's v4l2slh265dec doesn't have support for the pixel format used by the Pi
  HEVC decoder" and points at GStreamer MR 9247.
- **1.26.0's table** has `{V4L2_PIX_FMT_NC12, GST_VIDEO_FORMAT_UNKNOWN, DRM_FORMAT_NV12, DRM_FORMAT_MOD_BROADCOM_SAND128, 2}`,
  plus a branch that sets plane 1's offset to `height × 128` and both strides to `bytesperline`, the column height.
  Because the GStreamer format is UNKNOWN, the frames can only leave as `video/x-raw(memory:DMABuf),format=DMA_DRM`. In
  January 2025 Nicolas Dufresne wrote that support "is there in main now" but "only works through GL or Wayland",
  since there's no software converter ([linux-media reply](https://lkml.iu.edu/hypermail/linux/kernel/2501.1/01256.html)).
  OneAuto imports DMA_DRM straight into a KMS plane, so it needs no converter. In #7137, `v4l2slh265dec ! kmssink`
  played 8-bit HEVC on a Pi 4; 10-bit failed.
- **MR 9247** adds the upstream driver's new `Nc12` and `Nc30` formats and runs Fluster (cover letter, above). Whether
  it has merged, and in which release, couldn't be read: gitlab.freedesktop.org refused the fetch. Unverified.
- **Buildroot 2025.02 ties `v4l2codecs` to udev.** `package/gstreamer1/gst1-plugins-bad/Config.in` has
  `BR2_PACKAGE_GST1_PLUGINS_BAD_PLUGIN_V4L2CODECS` with `depends on BR2_PACKAGE_HAS_UDEV # libgudev`, and 1.24's
  `sys/v4l2codecs/meson.build` has `libgudev_dep = dependency('gudev-1.0', required: get_option('v4l2codecs'))`. The
  plugin uses gudev only to find `/dev/media*` devices (`gstv4l2codecdevice.c`). OneAuto's image uses mdev (R73), so
  `BR2_PACKAGE_HAS_UDEV` is never set.
- **Buildroot 2025.02's GStreamer is 1.24.13** (`gstreamer1.mk`: `GSTREAMER1_VERSION = 1.24.13`).

**So, for the plan:** hardware HEVC needs (a) the module, (b) a `v4l2codecs` built without gudev, and (c) 1.26's NC12
mapping in 1.24.13. 10-bit HEVC is not mapped in any released GStreamer we could read, so it goes to software. The
plan's route is a BR2_EXTERNAL package that builds only `sys/v4l2codecs` from the 1.24.13 tarball, with two patches
(R153). The maintainer's alternative is to move to a Buildroot release with GStreamer 1.26. That changes the whole image,
and still needs the gudev patch.

### 1.3 H.264 hardware, for comparison

- `bcm2835-codec` is a stateful V4L2 m2m decoder (`/dev/video10`, `v4l2h264dec`), already used for AA (spec 5, 7.3).
  The product brief gives 1080p60 decode. `gop.rs` clamps the SPS level to 4.2 (`MAX_LEVEL`) for it. Hi10P, 4:2:2 and
  pictures over 1920×1088 are outside it (unverified against the firmware's own list; the plan's decoder choice
  doesn't offer them to it).
- A third-party measurement on a Pi 4 with kernel 6.18.50 found the firmware keeps the H.264 block's clock low when
  the ARM is idle. `h264_freq_min=500` in `config.txt` raised 1080p decode from 54 to 90 fps
  ([DrEVILish/raspberry-pi-video-codec-performance](https://github.com/DrEVILish/raspberry-pi-video-codec-performance)).
  This also bears on AA's 1080p60. It's left as hardware item M6-19, not a change in M6.

## 2. GStreamer 1.24 elements and Buildroot options

OneAuto builds its own pipeline: `filesrc ! parsebin`, then a decoder it chooses for each stream, then appsinks
(R140). That needs typefinding, the demuxers, the parsers and the decoders below. Buildroot symbols are from
`2025.02.x` (`gst1-plugins-base`, `-good`, `-bad` and `-ugly` `Config.in`). gst-libav's element names are from its
[1.24 plugin page](https://gstreamer.freedesktop.org/documentation/libav/index.html).

### 2.1 Containers

| Container | Element | Plugin | Buildroot symbol |
|---|---|---|---|
| any (type detection) | `typefind` + type functions | base `typefindfunctions` | `BR2_PACKAGE_GST1_PLUGINS_BASE_PLUGIN_TYPEFIND` (selected by PLAYBACK) |
| demux and parse graph | `parsebin`, `decodebin` | base `playback` | `BR2_PACKAGE_GST1_PLUGINS_BASE_PLUGIN_PLAYBACK` |
| MP4, MOV, M4A | `qtdemux` | good `isomp4` | `BR2_PACKAGE_GST1_PLUGINS_GOOD_PLUGIN_ISOMP4` |
| MKV, WebM | `matroskademux` | good `matroska` | `BR2_PACKAGE_GST1_PLUGINS_GOOD_PLUGIN_MATROSKA` |
| AVI | `avidemux` | good `avi` | `BR2_PACKAGE_GST1_PLUGINS_GOOD_PLUGIN_AVI` |
| FLV | `flvdemux` | good `flv` | `BR2_PACKAGE_GST1_PLUGINS_GOOD_PLUGIN_FLV` |
| MPEG-TS | `tsdemux` | bad `mpegtsdemux` | `BR2_PACKAGE_GST1_PLUGINS_BAD_PLUGIN_MPEGTSDEMUX` |
| MPEG-PS (`.mpg`, `.vob`) | `mpegpsdemux` | bad `mpegpsdemux` | `BR2_PACKAGE_GST1_PLUGINS_BAD_PLUGIN_MPEGPSDEMUX` (name to check) |
| OGG | `oggdemux` | base `ogg` (libogg) | `BR2_PACKAGE_GST1_PLUGINS_BASE_PLUGIN_OGG` |
| WAV | `wavparse` | good `wavparse` | `BR2_PACKAGE_GST1_PLUGINS_GOOD_PLUGIN_WAVPARSE` |
| AIFF | `aiffparse` | bad `aiff` | `BR2_PACKAGE_GST1_PLUGINS_BAD_PLUGIN_AIFF` |
| ASF (WMA) | `asfdemux` | ugly `asf` | `BR2_PACKAGE_GST1_PLUGINS_UGLY_PLUGIN_ASFDEMUX` |
| APE | `avdemux_ape` | gst-libav | `BR2_PACKAGE_GST1_LIBAV`, FFmpeg demuxer `ape` |
| MP3 and APE tags | `id3demux`, `apedemux` | good `id3demux`, `apetag` | `…_GOOD_PLUGIN_ID3DEMUX`, `…_GOOD_PLUGIN_APETAG` |

gst-libav has no `avdemux_asf`, only the muxers, so ASF needs `-ugly`.

### 2.2 Codecs

| Codec | Parser (plugin) | Decoder | Notes |
|---|---|---|---|
| H.264 | `h264parse` (bad `videoparsersbad`, in the image) | `v4l2h264dec` (hardware), else `avdec_h264` | R152's choice |
| HEVC | `h265parse` (same) | `v4l2slh265dec` (8-bit, R153), else `avdec_h265` | |
| MPEG-4 Part 2 | `mpeg4videoparse` (same) | `avdec_mpeg4`, `avdec_msmpeg4` (DivX 3) | |
| MPEG-1/2 video | `mpegvideoparse` (same) | `avdec_mpeg2video` | |
| VP8 | none needed | `avdec_vp8` | |
| VP9 | `vp9parse` (same) | `avdec_vp9` | FFmpeg's own, NEON |
| AV1 | `av1parse` (same) | `dav1ddec` (gst-plugins-rs, Phase 3) | §2.4 |
| VC-1, WMV3 | `vc1parse` (same) | `avdec_vc1`, `avdec_wmv3` | best effort |
| Theora (in OGG) | none | `avdec_theora` | FFmpeg `theora` decoder |
| MP3 | `mpegaudioparse` (good `audioparsers`) | `avdec_mp3float` | gapless from the LAME header (§2.5) |
| AAC | `aacparse` (same) | `avdec_aac` | |
| FLAC | `flacparse` (same) | `avdec_flac` | no libFLAC needed |
| ALAC | none (in MP4) | `avdec_alac` | |
| WAV, AIFF PCM | none | raw out of `wavparse`/`aiffparse` | |
| Vorbis | none | `vorbisdec` (base `vorbis`, libvorbis) | gst-libav has no `avdec_vorbis` |
| Opus | none | `avdec_opus`; base `opus` (libopus) if a fixture needs it | the fixture test decides |
| WMA 1, 2, Pro, Lossless | none | `avdec_wmav1`, `avdec_wmav2`, `avdec_wmapro`, `avdec_wmalossless` | |
| APE | none | `avdec_ape` | |
| AC-3, E-AC-3 | `ac3parse` (same) | `avdec_ac3`, `avdec_eac3` | downmix to stereo in `audioconvert` |
| DTS | `dcaparse` (same) | `avdec_dca` | same |
| SRT, ASS (embedded) | none | text out of `matroskademux`/`qtdemux` | OneAuto parses and draws them (R155) |

Also needed: base `audioconvert` and `audioresample`, which are already Buildroot defaults, and base
`videoconvertscale`, for software frames that aren't I420. All three are `default y` and turned off in the car
defconfig today.

### 2.3 FFmpeg in Buildroot 2025.02

From `package/ffmpeg/Config.in` and `ffmpeg.mk` (`FFMPEG_VERSION = 6.1.5`, `FFMPEG_LICENSE = LGPL-2.1+, libjpeg license`;
GPL-2.0+ is added only with `BR2_PACKAGE_FFMPEG_GPL`):

- `BR2_PACKAGE_FFMPEG_DECODERS`, `_DEMUXERS`, `_PARSERS`, `_ENCODERS`, `_MUXERS`, `_BSFS`, `_PROTOCOLS`, `_FILTERS` are
  each a space-separated list, or `all` (the default). Anything other than `all` becomes `--disable-<kind>s` plus one
  `--enable-<kind>=<x>` per entry, so an empty string turns that whole kind off.
- `BR2_PACKAGE_FFMPEG_FFMPEG` (the CLI) defaults to y, and `_INDEVS` and `_OUTDEVS` to y. `_FFPLAY` and `_FFPROBE`
  default to n. `BR2_PACKAGE_FFMPEG_SWSCALE` is selected by `BR2_PACKAGE_GST1_LIBAV`, and `_EXTRACONF` passes extra
  configure options.
- `--enable-avfilter --enable-avdevice` are always on. gst-libav 1.24 requires libavfilter.
- `--enable-neon` on aarch64, and `--enable-runtime-cpudetect`.
- `--enable-libdav1d` whenever `BR2_PACKAGE_DAV1D` is on. That's harmless here, because gst-libav exposes no
  `lib*`-backed decoder: its element list has no AV1 decoder at all.
- OpenSSL is linked only if the image has it (the car image doesn't).

`BR2_PACKAGE_GST1_LIBAV` `select`s FFmpeg and FFmpeg's swscale. Its help text: "The codecs, muxers, bitstreams and
filters to build can be selected in the ffmpeg package."

**LGPL is enough.** None of the decoders or demuxers we need is GPL-only in FFmpeg. GPL in FFmpeg only matters for
postproc, some filters and the x264/x265 wrappers, none of which we build. OneAuto is GPLv3 (spec 7.12), which could
take GPL FFmpeg too. Leaving `BR2_PACKAGE_FFMPEG_GPL` off keeps the library LGPL-2.1+, and keeps
`BR2_PACKAGE_FFMPEG_NONFREE` off (never set).

### 2.4 AV1

- FFmpeg's native `av1` decoder only drives hardware (hwaccel). Software AV1 in FFmpeg is libdav1d or libaom, which
  gst-libav doesn't expose (§2.3).
- Buildroot 2025.02 has `package/dav1d` (1.5.0, BSD-2-Clause). Its gst-plugins-bad has neither a dav1d nor an aom
  option.
- gst-plugins-rs' `dav1ddec` (crate `gst-plugin-dav1d`, MIT/Apache-2.0) links libdav1d through `dav1d-rs`. A Rust app
  can register it statically. That makes it a Cargo dependency of OneAuto, not a Buildroot package. The crate's
  version must match `gstreamer` 0.25 in `Cargo.lock`, to be checked in Phase 3's task.

### 2.5 Gapless and clipping

GStreamer's `mpegaudioparse` reads the LAME/Xing header's encoder delay and padding, and marks the trim with
`GstAudioClippingMeta` (upstream commit "mpegaudioparse: Support gapless playback";
[mirror](https://git.fasttube.de/FaSTTUBe/GST-Tensordecoder-ov_ep/commit/0431a0845c140408fe55e672440bb6b863dd5247)).
`qtdemux` does the same for AAC from the MP4 edit list. An audio sink honours the meta. OneAuto's appsink must too, by
dropping `start` samples at the front and `end` at the back. The plan's gapless fixture test checks the sample count.

### 2.6 What changes from the M5 image

The car defconfig turns `PLAYBACK`, `TYPEFIND`, `AUDIOCONVERT`, `AUDIORESAMPLE` and `VIDEOCONVERTSCALE` off today.
`post-build.sh` keeps only `app coreelements videoparsersbad video4linux2 pbtypes`. `check-config.sh` refuses any
GStreamer plugin the defconfig doesn't name. M6 adds the list above to both. `car-packages.txt` (R79a) gains
`ffmpeg`, `gst1-libav`, `gst1-plugins-ugly`, `libogg` and `libvorbis`, plus `exfatprogs` and, in Phase 3, `dav1d` and
`libass` with `fribidi` and `harfbuzz`.

## 3. Software decode on a Cortex-A72

| Source | Conditions | Result |
|---|---|---|
| [DrEVILish/raspberry-pi-video-codec-performance](https://github.com/DrEVILish/raspberry-pi-video-codec-performance), table dated 12 Nov 2026 | Pi 4 B 4 GB, active cooling, ARM 2.0 GHz, codec/core/V3D 650 MHz, Pi OS Trixie, kernel 6.18.50, GStreamer 1.26.2, FFmpeg 7.1.5, dav1d 1.5.1. `playbin` → `fakesink sync=false`, median of 3. **Clips are FFmpeg `testsrc2`.** | VP9 (libvpx) 1080p30: 113–117 fps. AV1 1080p60: libaom `av1dec` 32.1 fps, a dav1d element 76.4 fps (round 2: 115 → 133). H.264 High 10 1080p30 (FFmpeg): 73–78 fps. MPEG-2 1080i25: 178 fps. MPEG-4 Part 2 720p30: 401–414 fps, 1080p: 200 fps. HEVC hardware 1080p30/60/4K30: 140/143/110 fps; Main 10 1080p30: 102–106 fps. |
| [Tom's Hardware](https://www.tomshardware.com/raspberry-pi/tested-os-update-solves-raspberry-pis-age-old-youtube-frame-rate-problem) | YouTube in a browser, 1080p60, Pi 4, Wayfire or labwc | 58.9 % and 60.5 % of frames dropped (codec not stated; YouTube serves VP9 or AV1) |
| [Raspberry Pi forums sticky](https://forums.raspberrypi.com/viewtopic.php?t=317511&start=25) (about five years old) | dav1d, Pi 4 | "720p okay … 1080p is unlikely" (pre-dates newer dav1d NEON work) |

**How to read it.** `testsrc2` is a synthetic pattern that compresses to almost nothing, so per-frame work is far
below real footage. Real 1080p VP9 or AV1 at streaming bitrates is several times harder (the browser result). So:

- **MPEG-2, MPEG-4 ASP, VP8, H.264 software:** 1080p30 is safe. MPEG-4 ASP and MPEG-2 content is mostly SD or 720p
  anyway.
- **VP9 and AV1 (dav1d, 4 threads):** 1080p30 likely; 1080p60 marginal; 4K impossible. 10-bit costs more.
- **HEVC in software** (only for 10-bit, or without our v4l2codecs package): 720p30 safe, 1080p30 marginal.
- **Everything over 1920×1088 in software is refused** with a message (R152). Below that, OneAuto plays and shows a
  banner when the clock pacer drops more than 10 % over 5 s. Hardware item M6-20 measures real clips (Blender's open
  movies, CC BY) and the numbers go into the hardware test plan.

The UI also renders in software (spec 7.5), and the audio thread must never starve. So software video decoders get
`max-threads=3` (one core stays free) and run at nice 5 (R152).

## 4. Filesystems

| | Kernel | Mac | Decision |
|---|---|---|---|
| exFAT | mainline since 5.7 (exfatprogs' Buildroot help); `CONFIG_EXFAT_FS=m` in `bcm2711_defconfig`; `iocharset` defaults to utf8 and needs no NLS module | Disk Utility: "ExFAT … Use for Windows volumes that are over 32 GB", read/write ([Apple](https://support.apple.com/guide/disk-utility/file-system-formats-dsku19ed921c/mac)) | **Internal p4 and USB.** A module, loaded after `ui-up`. |
| FAT12/16/32 | `CONFIG_VFAT_FS=y`, `MSDOS_FS=y`, `NLS_CODEPAGE_437=y`, `NLS_ASCII=y`, `FAT_DEFAULT_IOCHARSET="ascii"` (built in for p1); `NLS_UTF8` is not set, so long names use the `utf8` mount option | "MS-DOS (FAT) … 32 GB or less" | **USB.** Already built in. |
| ext4 | built in (p3) | none without third-party tools | **USB, read-only with `noload`** (no journal replay on someone else's disk). File modes are the drive's own: files must be world-readable. |
| NTFS (ntfs3) | `CONFIG_NTFS3_FS=m` in the defconfig. The new `ntfs` driver merged for 7.1, and ntfs3 was "hardened against corrupted or maliciously-crafted NTFS volumes" only in 7.4 ([Phoronix 7.1](https://phoronix.com/news/ntfs3-linux-7.1), [Phoronix 7.4](https://phoronix.com/news/Linux-7.4-NTFS3)); OneAuto's kernel is 6.18 | Disk Utility can't make NTFS (not in Apple's list) | **Left out.** See R143. |
| HFS+ | `HFSPLUS_FS=m` | Mac default for older disks | **Left out**; same reasoning. |
| APFS | no in-kernel driver | Mac default | **Not possible.** |

Mount options OneAuto uses (R144). All are read-only, so a power cut or a yank never leaves a filesystem dirty on our
side:
- exFAT: `ro,nodev,nosuid,noexec,noatime,uid=0,gid=1001,fmask=0137,dmask=0027,iocharset=utf8`;
- vfat: the same, with `utf8,shortname=mixed` instead of `iocharset=utf8`;
- ext4: `ro,nodev,nosuid,noexec,noatime,noload`.

A Mac that didn't eject leaves exFAT's dirty flag set. Linux mounts it read-only all the same.

**exfatprogs** (Buildroot `package/exfatprogs`, 1.2.5, GPL-2.0+, needs wchar): `mkfs.exfat` defaults are a 1 MiB
boundary alignment, and 32 KiB clusters up to 32 GiB and 128 KiB above that. It zeros the whole device only with
`-f/--full-format`, so the default touches only the metadata area
([mkfs.exfat(8)](https://github.com/exfatprogs/exfatprogs/blob/master/manpages/mkfs.exfat.8)). The FAT, bitmap and
root directory of a 16 GB card come to a few MiB of writes. It's a separate program, so its GPL-2.0 doesn't touch
OneAuto's licence.

**USB storage in the kernel.** `bcm2711_defconfig` has `SCSI=y`, `BLK_DEV_SD=y`, `USB_STORAGE=y` and `USB_UAS=y`.
m4c's K1 turned them off. M6 brings them back as modules (`=m`), with the partition parsers already built in
(`PARTITION_ADVANCED=y`, so `MSDOS_PARTITION` and `EFI_PARTITION` default to y: drives formatted on a Mac are GPT).
usb-storage waits `delay_use` (1 s by default) before scanning a new device's LUNs. A USB card reader reports a new
card only if the kernel polls it: `/sys/block/sdX/events_poll_msecs` (the system default `block.events_dfl_poll_msecs`
is 0, no polling).

## 5. Growing a partition on a running system without an initramfs

The image is 256 MiB: p1 (FAT, 64 MiB), p2 (squashfs), p3 (ext4, 64 MiB at 192 MiB). The rest of the card is
unpartitioned. p4 must fill it, on any card size, and the Mac must be able to write to it.

| Option | How | Power cut | Verdict |
|---|---|---|---|
| A. Write p4's MBR entry, tell the kernel with BLKPG, `mkfs.exfat` | one 512-byte write to sector 0, `ioctl(BLKPG, BLKPG_ADD_PARTITION)`, mkfs inside p4 | the sector-0 write is the only step that can hurt p1–p3, and it happens once (twice with R146's type flip) per flash; mkfs only writes inside p4 | **Chosen** (R146) |
| B. Pre-create p4 in `genimage.cfg`, grow it at first boot | exFAT has no resize tool in exfatprogs, so "grow" means rewriting the entry's size, then reformatting | same sector-0 write, and a format of whatever the maintainer copied there before the first boot | rejected: no gain over A, plus data loss |
| C. A p4 entry in the image running past any card's end | Linux truncates a partition that "extends beyond EOD" to the disk's end (`block/partitions/core.c`) | no runtime table write at all | rejected: a table that lies about the disk may stop macOS mounting the card at all (unverified), which would also hide p1 (`config.txt`, the certificate import) |
| D. Write the table with BusyBox `fdisk`, then reboot | BusyBox has no BLKPG tool, and BLKRRPART fails while p2 and p3 are in use | as A | rejected: one more reboot, and a scripted interactive tool |
| E. util-linux `sfdisk` and `partx` | `sfdisk` comes only with `BR2_PACKAGE_UTIL_LINUX_BINARIES` (the basic set: libblkid, libmount, libfdisk, libsmartcols, libuuid); `partx` (`BR2_PACKAGE_UTIL_LINUX_PARTX`) needs libblkid, libsmartcols and libuuid | as A | rejected: the same two syscalls for about 1 MB of tools and libraries |
| F. GPT | rewriting MBR to GPT means writing both GPT headers and a protective MBR | more sectors at risk | rejected |

**Raspberry Pi OS does option A's kind of write on every first boot.** `init_resize.sh` and, later, pi-gen's
`firstboot` run as init, resize the root partition in the table, then grow the filesystem
([pi-gen PR 649](https://www.github.com/RPi-Distro/pi-gen/pull/649)). The difference: OneAuto writes after the first
frame, from a running system, because it only adds a partition, never moves one in use.

**What the kernel needs.** `BLKPG_ADD_PARTITION` (`include/uapi/linux/blkpg.h`) adds a partition to a disk whose other
partitions are in use. It doesn't read or write the disk. That's what `partx --add` and `addpart` do. A uevent
follows, and mdev makes `/dev/mmcblk0p4`. On every later boot, the kernel reads p4 from the table like p1–p3.

**Power-cut analysis of the chosen steps** (R146):
1. **Write sector 0** with p4's entry as type `0xDA` ("being formatted"). It's one sector, written with `O_DSYNC`,
   then read back and compared. The bytes for p1–p3 are unchanged. A cut mid-write is the one risk to the card's
   bootability: SD cards don't promise that a sector write is atomic. Most write a whole page copy-on-write, so the
   old or the new table survives. It happens once per flash, the same exposure as Pi OS's first boot. Hardware item
   M6-4 pulls power at this step.
2. **BLKPG add.** Kernel memory only.
3. **`mkfs.exfat -L ONEAUTO`** on p4. A cut leaves a half-made exFAT inside p4. p1–p3 can't be touched.
4. **Flip p4's type to `0x07`** (exFAT): a second one-sector write, the same as step 1.
5. **Mount read-only.**

After a cut, the next boot sees type `0xDA` and formats again, so it resumes. The helper formats only a p4 of type
`0xDA`, and only it writes `0xDA`. So a p4 the maintainer has filled, or reformatted on a Mac (`0x07` or `0x0B`), is never
formatted. If the table is reflashed and p4's entry is gone, but the area at 256 MiB still holds an exFAT whose boot
region checksum is valid, the helper writes the entry as `0x07` straight away: **reflashing keeps the maintainer's media.**

**G1.** None of this runs before `ui-up`: the helper is started by `oneauto-modules` after the first frame. Its work
is a few MiB of writes with `ionice -c3`. On later boots the kernel parses a fourth MBR entry, which costs
microseconds.

## 6. DAC rate switching with ALSA `hw:`

- `hw:` "communicates directly with the ALSA kernel driver" and is "a raw communication without any conversions".
  `plug` "converts channels, rate and format on request"
  ([alsa-lib PCM plugins](https://www.alsa-project.org/alsa-doc/alsa-lib/pcm_plugins.html)). OneAuto already opens
  `hw:CARD=…` with an exact rate and falls back to `plughw:` (`audio/out.rs`, R97).
- A rate is part of hw_params. To change it, play out what's queued (`snd_pcm_drain`), then set new hw_params. That
  means `snd_pcm_hw_free` and `snd_pcm_hw_params` on the same handle, or simpler, closing and reopening, which
  `out.rs` already does on errors. `snd_pcm_hw_params_test_rate` asks the device whether it takes a rate without
  setting it, which is how the supported list is found once per device.
- A USB Audio Class 2 DAC changes its clock at hw_params/prepare (the driver sends SET_CUR for the sampling
  frequency). DACs relock in tens to hundreds of ms, and some click or mute. A rate change is therefore a short,
  audible gap, and the plan allows it only at a track boundary or when a phone connects (R150).
- Gapless playback is possible only between tracks of the same rate. Across rates, the gap is by design.
- The software volume (R54, R97) keeps 100 % bit-exact. Below 100 % the samples are scaled, so "bit-perfect" holds at
  100 % with the amplifier's volume doing the rest. That's R97's rule today.
- HDMI goes through alsa-lib's `hdmi:` (IEC958 framing) and the jack through bcm2835. Both are opened the same way
  with the new rate; `test_rate` decides.

## 7. Audio focus: taking the music from the phone

`docs/protocol/input-audio-and-focus.md` §3: the head unit answers each `AudioFocusRequest` (18) with an `AudioFocusResponse` (19). The
response's field 2 is `unsolicited`. LIVI never sends one, and §3.3 lists "a head-unit-initiated loss (for example a
native radio)" as out of scope. M6 needs exactly that: an unsolicited `AudioFocusResponse{focus_state: 3 (LOSS),
unsolicited: true}` when local music starts, so the phone pauses its own. Whether the realme GT 6 honours it is
**unverified** (hardware item M6-12). The plan's fallbacks (R149): the media key `KEYCODE_MEDIA_PAUSE` (127) on the
input channel, and the mixer dropping the phone's media stream while local music owns the output.

## 8. Tags: lofty or the GStreamer discoverer

| | lofty ([lofty-rs](https://github.com/Serial-ATA/lofty-rs)) | `GstDiscoverer` |
|---|---|---|
| Reads | AAC (ADTS), APE, AIFF, DSF, FLAC, MP3, MP4, MPC, Opus, Ogg Vorbis, Speex, WAV, WavPack; tags, pictures and properties (rate, bit depth, channels, duration) | anything GStreamer can open |
| Cost per file | headers only, no decoding | a pipeline per file, prerolled through the decoders |
| Safety | Rust, bounds-checked parsing of untrusted files | C demuxers and decoders, in OneAuto's process |
| Gaps | ASF (WMA) and Matroska | none |
| Licence | MIT or Apache-2.0 | LGPL (already linked) |

**lofty** for the background scan (R156). WMA and video files show their file name until they're played, and then the
pipeline's `TAG` messages fill in their entry. Its MSRV (1.89, from its badge) is below the toolchain's 1.100.

## 9. Licences and patents (for the maintainer)

**Licences.** FFmpeg's LGPL-2.1+ build, gst-libav and GStreamer (LGPL) link into GPLv3 OneAuto without issue.
exfatprogs (GPL-2.0+) is a separate program. lofty, gst-plugin-dav1d and zune-jpeg are MIT/Apache, dav1d is BSD-2,
and libass is ISC. `br.sh release`'s legal-info tar already collects sources (`docs/dev/buildroot.md`), and the Rust
crates' notices go in through `cargo vendor`.

**Patents** (not legal advice):
- **Expired** in most countries: MP3 (2017), AC-3 (2017) and MPEG-2 video (2018).
- **Still active:** H.264/AVC (Via LA pool) and HEVC (Access Advance and Via LA). AAC is licensed through Via LA.
  E-AC-3, DTS and WMA patents may remain in some countries.
- **Royalty-free:** VP8, VP9 and AV1 are published under royalty-free licences by Google and AOMedia, although
  third-party pools claim patents on them.
- **What it means here.** A personal build for the maintainer's car is the usual hobby case. Giving or selling images with
  these decoders to others could need licences in some countries. GStreamer keeps such plugins in "-ugly" and libav
  for patent reasons, not licence ones.
- **DRM.** Protected content (Widevine, FairPlay, PlayReady, or DTCP on discs) is out: no decoder here can or will
  play it.

## 10. What QEMU can and can't show

QEMU 10's `raspi4b` has no VCHIQ (no `v4l2h264dec`), no HEVC block, no audio output, and no USB host (no PCIe). So
CI and QEMU cover:
- the software decoders (Docker: Trixie's GStreamer 1.26 and FFmpeg 7.1; QEMU: the image's 1.24.13 and 6.1.5);
- the partition helper on a 512 MiB card copy, including a cut at the format step;
- the read-only exFAT mount and the module order and lock;
- `oneauto --media-check` on fixtures copied to p4;
- the boot-time line.

Everything about USB drives, the DAC, hardware decode, A/V sync on screen and the phone is a hardware item.

## Sources

- Kernel: [HEVC v6](https://lkml.iu.edu/hypermail/linux/kernel/2603.0/06622.html),
  [patchew v6](https://patchew.org/linux/20260304-media-rpi-hevc-dec-v6-0-93868ae6dff8@raspberrypi.com),
  [v5](https://lkml.indiana.edu/2602.3/07802.html), [v1](https://lkml.iu.edu/hypermail/linux/kernel/2412.2/07435.html),
  [Dufresne on NC12 in GStreamer](https://lkml.iu.edu/hypermail/linux/kernel/2501.1/01256.html); pinned tree
  `raspberrypi/linux@cff533ae`: `drivers/media/platform/raspberrypi/hevc_dec/{Kconfig,hevc_d_video.c}`,
  `include/uapi/linux/videodev2.h`, `arch/arm64/configs/bcm2711_defconfig`.
- GStreamer: [v4l2slh265dec](https://gstreamer.freedesktop.org/documentation/v4l2codecs/v4l2slh265dec.html),
  [libav elements](https://gstreamer.freedesktop.org/documentation/libav/index.html),
  [1.24 release notes](https://gstreamer.freedesktop.org/releases/1.24/) (DMA_DRM caps; "v4l2codecs: DMA_DRM caps
  support for decoders" in 1.24.1; playbin3/decodebin3 stable),
  [1.26 release notes](https://gstreamer.freedesktop.org/releases/1.26/),
  [GstDRMDumbAllocator, since 1.24](https://gstreamer.freedesktop.org/documentation/allocators/gstdrmdumb.html);
  `GStreamer/gstreamer@1.24.13` and `@1.26.0`: `subprojects/gst-plugins-bad/sys/v4l2codecs/{gstv4l2format.c,meson.build}`.
- Pi and issues: [raspberrypi/linux#7137](https://github.com/raspberrypi/linux/issues/7137),
  [GStreamer forum: SAND formats](https://discourse.gstreamer.org/t/v4l2codecs-feasibility-of-adding-support-for-raspberry-pi-hevc-sand-formats-nc12-nc30/3522),
  [Pi 4 product brief](https://pip-assets.raspberrypi.com/categories/545-raspberry-pi-4-model-b/documents/RP-008344-DS-2-raspberry-pi-4-product-brief.pdf),
  [Pi forums sticky](https://forums.raspberrypi.com/viewtopic.php?t=317511).
- Measurements: [DrEVILish table](https://github.com/DrEVILish/raspberry-pi-video-codec-performance),
  [Tom's Hardware](https://www.tomshardware.com/raspberry-pi/tested-os-update-solves-raspberry-pis-age-old-youtube-frame-rate-problem).
- Buildroot `2025.02.x`: `package/gstreamer1/{gstreamer1/gstreamer1.mk,gst1-libav/Config.in,gst1-libav/gst1-libav.mk,gst1-plugins-base/Config.in,gst1-plugins-good/Config.in,gst1-plugins-bad/Config.in,gst1-plugins-ugly/Config.in}`,
  `package/ffmpeg/{Config.in,ffmpeg.mk}`, `package/exfatprogs/{Config.in,exfatprogs.mk}`, `package/dav1d/dav1d.mk`,
  `package/util-linux/Config.in`.
- Filesystems: [Apple Disk Utility formats](https://support.apple.com/guide/disk-utility/file-system-formats-dsku19ed921c/mac),
  [mkfs.exfat(8)](https://github.com/exfatprogs/exfatprogs/blob/master/manpages/mkfs.exfat.8),
  [Phoronix ntfs3 7.1](https://phoronix.com/news/ntfs3-linux-7.1), [Phoronix ntfs3 7.4](https://phoronix.com/news/Linux-7.4-NTFS3).
- First-boot resize: [pi-gen PR 649](https://www.github.com/RPi-Distro/pi-gen/pull/649).
- ALSA: [PCM plugins](https://www.alsa-project.org/alsa-doc/alsa-lib/pcm_plugins.html).
- Tags: [lofty-rs](https://github.com/Serial-ATA/lofty-rs). Gapless: [mpegaudioparse commit (mirror)](https://git.fasttube.de/FaSTTUBe/GST-Tensordecoder-ov_ep/commit/0431a0845c140408fe55e672440bb6b863dd5247).
