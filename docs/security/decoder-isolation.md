# Where untrusted audio and media are decoded (0.16.0 inventory)

Read for ADR 0007. Which parsers of outside bytes run in a restricted helper (own uid, no new privileges, a seccomp
filter, bounded buffers, respawned on the next use) and which still run inside OneAuto's process (uid `oneauto`).

| Input | Decoded by | Where | Status |
|---|---|---|---|
| USB drive file systems | kernel, `oneauto-storage` mounts `ro,nodev,nosuid,noexec` | `storage` helper | isolated |
| PMTiles map files | `oneauto-mapread` | `maps` helper | isolated |
| Bluetooth music: RTP, SBC, AAC (LATM, FFmpeg through GStreamer) | `oneauto-btaudio` | `btaudio` helper (uid 1013, Unix sockets only, 10 s watchdog); OneAuto reads only whole S16 stereo samples | isolated (M5, 0.12.0) |
| Radio signals (RDS, ADS-B, AIS, DAB decoders) | C decoders | `radio` helper | isolated |
| Reverse camera | explicit `v4l2jpegdec` or raw caps, no `decodebin` | in OneAuto | in-process by design: hardware decoder or raw frames only (M5 fix 2) |
| **Local music and video files (USB, library): demuxers and FFmpeg decoders for AAC/M4A, MP3, FLAC, ALAC, WMA, AC-3, DTS, Opus, APE, H.264/HEVC/MPEG-4/VP9...** | GStreamer `parsebin`/`decodebin`, `media/pipeline.rs` | **in OneAuto** | **not isolated: the largest remaining untrusted decode** |
| Local file tags, art, playlists, subtitles | `lofty`, `image`, Rust parsers, with size caps and `catch_unwind` | in OneAuto | in-process, safe Rust, bounded |
| mSBC call audio (opt-in, off by default) | libsbc (`dlopen`ed at first use), `aa-wireless/src/sco.rs` | in OneAuto | not isolated; 57-byte frames, 120 samples out, fixed buffers; CVSD is plain PCM |
| Android Auto video | `v4l2h264dec` (the firmware) | in OneAuto | in-process by design; no software FFmpeg path |

## Why local files are the biggest gap

A crafted file on a USB stick reaches a C demuxer and decoder with OneAuto's rights (the head-unit key, D-Bus to
BlueZ, root's request socket: C1, M2, M3 of the 0.12.0 review). No pairing or opt-in is needed beyond plugging the
drive in and playing the file. Bluetooth music, the other large decoder, is already contained.

## Why it is not moved in 0.16.0

The seam exists: `media/run.rs` makes tracks through an engine factory returning `Box<dyn Track>` (play, pause, seek,
`audio`, `events`, `video_out`). A `RemoteTrack` for audio-only files is the right shape. It is not small, and cannot be
verified without the car's image, so it was left as a plan rather than shipped half-checked:

1. The helper needs `Pipeline` (today inside the `oneauto` crate with Slint and the UI), so it first moves into its own
   crate (`oneauto-mediadec`), or the helper is a mode of the binary (which defeats minimal mappings).
2. The protocol carries more than PCM: format, duration, tags, track list, seek, pause, end, errors, and gapless
   trimming must stay identical. The file is handed over as an open file descriptor (`SCM_RIGHTS`, read-only), so the
   helper needs no access to drives.
3. Video files keep decoding in OneAuto unless the video path (dmabufs for the display thread) is moved too.
4. Root's start request, a `users.table` uid, an `oneauto-power` start function and `test-rootfs.sh`, `test-power.sh`,
   `build-br-app.sh`, `test-br-app.sh` entries follow the `btaudio` ones; GStreamer's plugin directory and registry
   must be readable under the filter.
5. Tests: decoded PCM identical to the in-process pipeline on `tools/make-media-fixtures.sh`'s files; a truncated and a
   bit-flipped fixture must end the track (the helper dies, the player moves to the next track) without stopping
   OneAuto.

Next smaller step: opt-in mSBC through the existing `btaudio` helper (a request of 57 bytes, a reply of 240).
