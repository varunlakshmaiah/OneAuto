# Hobby radio and DRM (0.19.0)

## Where things run

Everything runs in the existing radio process (uid `radio` 1011: no network socket, the oneauto-data system-call filter,
started on demand). No new uid, request byte or always-on process. Decoders in process (`aprs`, `sonde`) take the
dongle's 8-bit I/Q like FM and AM do; the one external program is Dream (DRM), a child of the radio process like
rtl_433, with an address-space limit (384 MB) and a watchdog in the engine's tick (a dead decoder is reported and the
mode falls back to measuring). The satellite predictor (`sat`) is pure computation on a file, run by OneAuto.
The new modes use the general receiver's gain setting.

## DRM: choice

Options: (1) Dream 2.1.1 console build, GPL-2.0+, builds without Qt (`CONFIG += console`); AAC through faad2's DRM
library (GPL-2.0+, already in Buildroot, installs `libfaad_drm`), Dream loads it with dlopen. (2) A from-scratch
decoder: OFDM, MLC with Viterbi, FAC/SDC/MSC, plus AAC, xHE-AAC, CELP and HVXC decoding: months, and unverifiable
without signals. Chosen: (1). Verified in a Debian container: all sources compile, the program links (1.6 MB), runs,
finds libfaad_drm, and prints its status screen. Not verified: decoding any DRM signal (no transmitter or recording).
Dream's own transmitter needs faac's DRM encoder, which was not built. xHE-AAC (used by newer services) is not in
Dream 2.1.1. Plumbing: I/Q in as 48 kHz 16-bit stereo through a FIFO (`-c 5 -f in.iq48`), audio out through a FIFO
(`-w out.wav`), status screen on stdout (the package patches ConsoleIO's tty to /dev/stdout).

Limits and supervision (review fixes, 2026-12): the radio opens both FIFOs itself (read-write, non-blocking), so a Dream
that dies before opening them leaves no thread blocked; every helper thread polls a stop flag, and each Dream start
has its own id (a late line of an earlier one is dropped). The WAV header is parsed (RIFF/fmt/data) and must say 48 kHz
16-bit stereo, else the decoder is stopped with a fault. Dream runs at nice 19 with `MALLOC_ARENA_MAX=2`, and is killed
when it draws no status screen for 20 s (a hang or a busy loop); the Radio then says "decoder stopped" (not "not
installed") and a re-tune starts it again. There is no CPU-time limit: listening for hours is its job. Address-space
limit 256 MB: measured natively (aarch64 Debian container, the package's own source list and flags, glibc 2.41) with
`ulimit -v` of 24, 32, 48, 64, 96, 128, 256 MB and none, fed 12 MB of noise I/Q for 12 s: it ran at every limit with VmPeak
17.5 MB and VmHWM 11 MB, so 256 MB is about 14 times what idle decoding needs. A locked signal's decoding buffers
were not measured (no DRM signal exists here), which is why the margin is wide. The same run showed Dream loads
`libfaad_drm.so` by that unversioned name only (`libfaad_drm.so.2` alone gives "No usable FAAD2 aac decoder library").

## Decoders

- APRS: narrow FM, the general receiver's audio with the squelch open; correlators for 1200/2200 Hz over a bit, a clock
  that follows transitions, NRZI, HDLC, FCS. Positions: plain, compressed, Mic-E.
- RS41: FM discriminator at 48 kHz (10 samples a bit); header search at every phase, the middle of the matching phases
  samples the bits; whitening mask; CRC-16 per block; Reed-Solomon (255,231 shortened, 24 parity, two interleaved
  codewords) only when a CRC fails, and a repaired frame is accepted only if its CRCs then pass. The frame layout,
  mask and RS parameters are from the public rs41ptu.c reading; the code is new. Not verified against a real recording:
  bit order, the mask's alignment and the RS codeword order (both orders are tried).
- SGP4: near-Earth, WGS-72; verified against Vallado's vectors (satellite 00005 at 0 and 360 minutes).

## The pages (ui/hobby.rs, ui/hobby.slint)

One screen with four tabs, reached from Radio tools. It reads the radio's events through `RadioView` (APRS and sonde
lists with when they were heard, frame counts, DRM's status). Settings (`aprs_hz`, `sonde_hz`, `tle`, `drm`) live in the
settings file; while an APRS or sonde mode is tuned, a changed setting retunes it. The passes are computed on a thread
(SGP4, 24 h, 200 satellites at most) when the Passes tab is open and the clock and position exist, and again after 10
minutes or 50 km. The map layers read the same lists (`hobby_targets`); a sonde's trail is kept by the map. Dream's
coding column decides the xHE-AAC message; its wording on a real signal is unverified.

## Not built

Lightning; the map layers do not make the radio sweep for APRS or sondes (one tuner: they show what the modes heard).
