# Where untrusted audio and media are decoded (0.16.0 inventory, updated for 0.17.0)

Read for ADR 0007. Which parsers of outside bytes run in a restricted helper (own uid, no new privileges, a seccomp
filter, bounded buffers, respawned on the next use) and which still run inside OneAuto's process (uid `oneauto`).

| Input | Decoded by | Where | Status |
|---|---|---|---|
| USB drive file systems | kernel, `oneauto-storage` mounts `ro,nodev,nosuid,noexec` | `storage` helper | isolated |
| PMTiles map files | `oneauto-mapread` | `maps` helper | isolated |
| Spoken-direction text (OneAuto's own prompts, up to 200 bytes) | espeak-ng, a C library, loaded by `oneauto-speechd` with `dlopen` | `speech` helper (uid 1016, Unix sockets only, no exec, no thread, no file made or written, 256 MiB, 5 s watchdog, one request at a time); OneAuto reads only a reply of at most 2 MiB of whole S16 samples at 8 to 48 kHz | isolated (0.18.0, software only; the filters have run in Docker on the x86 and arm64 test image, not on the Pi image). The text is OneAuto's own (phrase layer plus a street name from a map pack, control and markup characters removed, 60 characters), not a phone's |
| Map pack road graphs and place indexes (`route.oar`, `search.oas`, from any USB drive) and the checksums of pack files | `oneauto-route` and `oneauto-search` readers (Rust, bounded reads), `oneauto-navd` | `navd` helper (uid 1017, group oneauto to read the read-only volumes; no socket can be created, so no network and no talk to other helpers; no exec, no thread, no file made or written, 512 MiB, 64 descriptors, 10 s watchdog re-armed per megabyte of a pack check; OneAuto reads only frames of at most 4 MiB, every count and position range-checked) | isolated (0.18.0, software only; the filters have run in Docker on the test image, not on the Pi image; the memory limit is a guess to measure) |
| Bluetooth music: RTP, SBC, AAC (LATM, FFmpeg through GStreamer) | `oneauto-btaudio` | `btaudio` helper (uid 1013, Unix sockets only, 10 s watchdog); OneAuto reads only whole S16 stereo samples | isolated (M5, 0.12.0) |
| Radio signals (RDS, ADS-B, AIS, DAB decoders) | C decoders | `radio` helper | isolated |
| Reverse camera | explicit `v4l2jpegdec` or raw caps, no `decodebin` | in OneAuto | in-process by design: hardware decoder or raw frames only (M5 fix 2) |
| Local music files (USB, library): demuxers and FFmpeg decoders for AAC/M4A, MP3, FLAC, ALAC, Ogg, Opus, WMA, AC-3, DTS, APE... | GStreamer `parsebin`/`decodebin`, `oneauto-mediad` | `mediad` helper (uid 1015, Unix sockets only, no file writes, 20 s watchdog); the file arrives as an open read-only descriptor; OneAuto reads only whole S32 stereo samples and bounded metadata frames | isolated (0.17.0; `[media] isolate_decode`, default on) |
| **Local video files: demuxers and decoders for H.264/HEVC/MPEG-4/VP9... (and an audio file played where the image has no helper, or with `isolate_decode = false`)** | GStreamer `parsebin`/`decodebin`, `media/pipeline.rs` | **in OneAuto** | **not isolated: video frames go to the display thread as dmabufs** |
| Local file tags, art, playlists, subtitles | `lofty`, `image`, Rust parsers, with size caps and `catch_unwind` | in OneAuto | in-process, safe Rust, bounded |
| mSBC call audio (opt-in, off by default) | libsbc (`dlopen`ed at first use), `aa-wireless/src/sco.rs` | in OneAuto | not isolated; 57-byte frames, 120 samples out, fixed buffers; CVSD is plain PCM |
| Android Auto video | `v4l2h264dec` (the firmware) | in OneAuto | in-process by design; no software FFmpeg path |

## Why local files are the biggest gap

A crafted file on a USB stick reaches a C demuxer and decoder with OneAuto's rights (the head-unit key, D-Bus to
BlueZ, root's request socket: C1, M2, M3 of the 0.12.0 review). No pairing or opt-in is needed beyond plugging the
drive in and playing the file. Bluetooth music, the other large decoder, is already contained.

## What moved in 0.17.0: local audio files

`oneauto-mediad` (crate `oneauto-mediad`, binary `/usr/sbin/oneauto-mediad`) decodes audio-only local files. Root starts
it on the first local audio file (oneauto-power request `e`, as `mediad:mediad`, no new privileges, in root's
`/run/oneauto-mediad` `mediad:oneauto 0750`, GStreamer's prebuilt registry, one malloc arena per thread) and again after
it died (`pidof` finds none). OneAuto (`media/remote.rs`: `RemoteTrack`, the `Track` the media thread plays) opens the
file read-only, checks it is a regular file (a FIFO or device planted as a track name is refused), and sends the
descriptor with an `Open` frame over a Unix socket (`SCM_RIGHTS`): the helper never gets a path, and needs no access to
a drive (the drives' files are `fmask=0137`, owner `maps`, group `oneauto`: the helper's uid cannot open them, and does
not have to). Nothing starts before the first frame: the helper is asked for at the first play, the engine is chosen at
start from `[media] isolate_decode` (default false until the helper has run on the Pi image) (a change takes effect at the next boot).

- **Decoder:** the in-process pipeline's audio half: a random-access `appsrc` reading the descriptor with `pread` (so
  parsebin pulls as from a `filesrc`: Ogg and Opus keep their length and end trimming, MP4 with the index at the end
  works; `fdsrc`'s push mode lost both), `parsebin ! decodebin ! audioconvert ! audioresample ! capsfilter ! appsink`,
  S32LE stereo at the rate OneAuto's rule gives (the rule is a closure in the app, so `Open` carries its answers for 16
  native rates and the helper uses the nearest). GstAudioDecoder's gapless trimming is unchanged. Every other stream
  (a cover's picture, subtitles) goes to a fakesink.
- **Protocol:** `[kind u8][len u32][payload]`, payload at most 64 KiB, strings at most 256 bytes, at most 64 tracks and
  32 rates; every frame is parsed strictly (all bytes accounted for) and anything malformed or unknown ends the
  connection, on either side. Frames: `Open`, `Play`, `Pause`, `Seek`; `Opened`, `Format`, `Tags`, `Duration`, `Tracks`,
  `Pcm` (at most 32 KiB, whole stereo S32 samples), `Eos`, `Error`. `Pcm` and `Eos` carry the seek epoch, so what a
  flush left in flight is dropped; the end is reported only after the last sample was taken.
- **Failure:** a helper that dies, hangs (its watchdog ends it after 20 s without progress; a write blocked on a paused
  OneAuto does not count), or sends anything malformed ends that track with an error (the player skips it); OneAuto and
  the other tracks go on; the next open finds the socket refusing and asks root for a new helper. A file the helper
  fails is never retried in process. Four connections at most (playing, the next of a gapless join, ones ending).
- **Limits:** 1 GiB address space, no byte written (RLIMIT_FSIZE 0), 128 descriptors, no core; a Unix-sockets-only
  system-call filter and a second: no exec, no file made or changed, no socket bound or connected.
- **Tests (Docker, `cargo test -p oneauto-mediad`):** the real process, with its filters, against the in-process
  pipeline on 16 fixtures: the PCM, format, duration, tags and track list identical, and a start position; 13 hostile
  files (zero-length, text, truncated, bit-flipped, random, the repo's two bad fixtures) each end only their track and a
  good file plays after; kill -9 mid-track, then respawn on the next open; seek, pause, end and seek back; the protocol's
  bounds on a live connection (oversized, unknown, short, wrong-direction frames, an `Open` without a descriptor); the
  connection cap. Frame and bounds unit tests are in the crate.

## What is left

1. **Video files** still decode in OneAuto (`media/pipeline.rs`, dmabufs for the display thread). The helper would have
   to hand dmabuf descriptors back, or decode software frames into shared memory.
2. **The system-call filters are deny lists** (the same two the Bluetooth decoder runs under), not an allow list. An
   allow list needs every call GStreamer, libav and the registry make on the image (strace on the Pi; the Docker image
   has no strace and Debian's libc differs from Buildroot's), so none was written blind. Until then a compromised helper
   can still use what a deny list leaves: read any file `mediad` can read (the squashfs, `/proc`), and talk to sockets
   it is handed. It has no network, no exec, no file written, and no access to the drives or to OneAuto's data.
3. **Not run on the image:** the start request (`e`, checked only as script text in `test-power.sh`), the uid, the
   directory modes, the prebuilt GStreamer registry under the helper's uid, `MALLOC_ARENA_MAX`, the 1 GiB limit with the
   image's plugin set, and a drive's files through the helper on the Pi are unverified. The helper is not in a built
   image yet (`build-br-app.sh` and the tests that read it were updated, not run).
4. **Dream (DRM) shares the radio's uid.** Off-air data is parsed by legacy C++ in a child of the radio process, with
   the radio's uid and its system-call filter (Unix and netlink sockets only, so no network). The radio sets `PR_SET_DUMPABLE=0` on itself, so Dream cannot read `/proc/<radio>/mem` or ptrace it; it
   can still signal the radio, read the radio's other files and use the dongle. A separate `dream` uid with its own
   FIFO directory, started by `oneauto-power` like the other helpers, is not done (the radio starts Dream as its
   child from its own state; a root-side launcher needs the radio to hand over the I/Q stream across uids).
5. **mSBC call audio** (opt-in) is still in OneAuto; the next small step is the `btaudio` helper.
6. The in-process audio path stays for desktop builds, `isolate_decode = false`, and images without the helper; the
   stream-linking functions are copied between `pipeline.rs` and the helper's `decode.rs` (a `shortcut:` note says merge
   them when video moves).

