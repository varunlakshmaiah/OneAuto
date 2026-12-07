# Changelog

## v0.19.0 — unreleased

- **Vehicle parts, library layer (simulated; tests only, nothing on hardware; the settings, Devices panels, Climate page and runtime wiring are in the next bullet):** new crate `oneauto-ctl` (second-knob encoder decoder, per-page knob mapping table, WS2812 SPI byte stream and ring colours, temperature fan curve with full-speed failure default); Bluetooth OBD-II adapter logic (`oneauto_obd::btdev`) and a BlueZ GATT link so the broker opens BLE ELM327 clones, with a recorded-conversation test; BLE tyre sensor decoding for two families; Climate profile format and DBC signal writing in `oneauto-can`, six new `climate.*` channels. See `docs/user/knobs-and-rings.md` and `docs/user/vehicle-bluetooth-and-climate.md`.
- **Vehicle parts, settings, Devices panels, Climate page and runtime (simulated; nothing on hardware):** new `[parts]` settings table (remembered Bluetooth adapter, BLE tyre sensors, fan curve, second knob pins and turn table, ring, Climate profile) with rows in Settings (Connections > Bluetooth, Vehicle > Knob and ring, Power > Cooling fan) and panels on Devices (Bluetooth scan, pair with the PIN walk and forget; learn each wheel's BLE sensor by letting air out; fan status; knob and ring status; a new Fan and LED ring entry). A Climate page (key on the Vehicle page once a profile is loaded and its signals are seen; all five looks share the shell page; 64 px targets; "Read-only" without a `bus` interface), the CAN process loads `*.profile` files (copied by oneauto-canup with the DBC files) and sends frames only on the bus interface (`climate` and `climset` commands). BlueZ: our own Agent1 answers the PIN walk, a reconnect backoff for the remembered adapter (restarted at ignition on), and an active LE scan with BlueZ's duplicate filtering for the tyre sensors (passive scanning needs bluetoothd's experimental flag and was not done). Second knob: a 1 ms thread reads three sysfs GPIOs; fan and ring threads; `oneauto-power` request `i` exports the pins, `oneauto-modules` loads `spidev` only for a ring that is on. The OBD broker's filter was checked against what zbus needs and needs no change (a test says so). `config.txt` gains two commented owner lines (`gpio=...=pu`, `dtparam=spi=on`); the default image is unchanged otherwise (a `spidev` module is built, not loaded).

- **Cameras review fixes (software complete, simulated; never on a Pi):** the reverse view while recording is mirrored/flipped as the `[camera]` settings say; the dashcam runs on its own worker thread (a stalled drive can no longer freeze the screen), and the power stays on while a stopped recording finishes its file; libcamera's `v4l-subdev*` and `vcsm-cma` nodes are oneauto's in mdev.conf; the dashcam drive is no media source, update drive or map-pack source (and the root update helper refuses it); **a drive labelled OneAutoCam is recorded to only after you tap Use this drive** (its FAT serial or ext4 UUID is kept in root's state, `oneauto-power` bytes `j` pair and `l` forget, `oneauto-storage pair|forget`); a FAT dashcam drive is `fsck.fat -a` checked before the read-write mount (new `dosfstools`, `fsck.fat` only); the scan is bounded (20,000 entries, each clip counted at most 1 GiB), the page lists the newest 200; an unreadable marker protects its clip; a refused incident protection is shown; no microphone or a chosen card gone records video without sound and says so; retention also runs when a segment opens and every 30 s; the warm reverse capture lets go of a camera the dashcam wants; the incident detector ignores NaN, reseeds a wrong gravity estimate and uses real sample times; the CSI camera is asked for 1080p itself for HD; Devices no longer says a fitted CSI camera is not plugged in.
- **Dashcam page, settings and indicators (software complete, rendered and unit-tested; never on a Pi):** Apps › Dashcam says in plain words what the dashcam is doing (recording, off, storage needed with what to plug in and nothing destructive, drive full, an error), the drive's free space and about how many hours it keeps, and lists the clips newest first in the unit's time zone (file names stay UTC) with their length and a lock if protected. Play (through the media player, from the dashcam drive's source), Protect or Unprotect, Delete (asks first) and **Save incident now** work on the clip tapped. A red dot and REC sit in the status bar while recording; a saved incident shows a strip for a few seconds. Settings › Vehicle › Cameras and Dashcam recording: record with the ignition, camera, clip length, storage cap, incident sensitivity, sound (off by default). Devices has a Dashcam entry, and the camera choices (reverse and dash) now offer Automatic and the CSI camera beside USB ones. The dashcam's microphone is the card chosen under Sound, and the muxer's end-of-stream wait on stop no longer blocks the display thread.
- **CSI camera and dashcam (software complete, simulated; never on a Pi, a camera or a drive):** a Raspberry Pi Camera Module 2, 3 or HQ works through libcamera's GStreamer element (device `csi`, or `auto` which prefers it to USB); reverse view and recording share one camera. The new `oneauto-dashcam` crate records hardware-H.264 MPEG-TS segments (default 1 minute) with a once-a-second `.srt` sidecar (speed, position), keeps the newest N GB, protects incident clips (an accelerometer hit over a threshold, default 2.5 G, protects the current and previous segment) and finishes its file when the ignition goes off. Storage is a USB drive or SSD labelled `OneAutoCam` (ext4 or FAT32), the only drive `oneauto-storage` mounts read-write; the media card stays read-only (analysis in `docs/design/cameras.md`). Settings `[dashcam]` (off by default). Buildroot: libcamera (RPi VC4 handler), mpegtsmux, splitmuxsink, ALSA source and AAC encoder; sensor overlays are owner options in config.txt and the CSI modules load only when the device tree has a sensor. **Not done:** the Dashcam page, settings rows, status-bar indicator and clip playback UI; a real encoder, camera, drive or power cut never ran.
- Storage review fixes: new hardware options are tried in the trial boot sector and kept only once the unit runs (a display change needs Keep); installs refuse to arm when the options do not fit; USB drive mode survives an early stop and double starts and ends before a power off; second screen capped at 1080p, HDMI only, unplug and mirror fixes; the audio board comes from the booted sector; an update never takes a USB stick's p5 for the boot disk.

- **USB SSD boot and hardware boot options (storage branch; software only, simulated, untested on hardware):** the same image boots from `/dev/sda` as from `/dev/mmcblk0`: every root script, the update helper and oneauto-storage derive p1/p4/root from the disk holding the data partition (kernel `p` rule), and an SSD is never mounted as a USB drive; `tools/ssd-boot-prepare.sh` prints the EEPROM steps without applying them. `bootopts.rs` writes a DSI display, I2S audio-board or USB-C device-mode overlay into the boot sector (any two of three fit); no Settings row yet. USB drive mode, the second screen and the board output selection are not built (docs/design/storage.md).

- **USB drive mode, hardware options page, audio board output, second screen (storage2; simulated, untested on hardware):** car kernel gets dwc2/libcomposite/usb_f_mass_storage as modules loaded only with the USB-C device-mode boot option; root `oneauto-storage-mode` (power bytes `z`/`l`) shares the media partition with a computer and takes it back with a read-only check; Devices gets Hardware options (display, audio board, USB-C, booted-from), USB drive mode and Second screen pages; I2S board cards are the default output with the mixer at 0 dB; a second HDMI monitor shows mirror, cluster, navigation or media (own night, brightness, rotation; off by default). Main-screen rotation is not offered. Also fixes test-br-config's patch count on macOS.
- **Radio review fixes (simulated; untested on hardware):** DRM: FIFOs opened by the radio (no blocked threads), stall watchdog (20 s without a status screen), "decoder stopped" note distinct from "not installed", WAV header parsed, no L/R swap on short reads, per-start helper ids, nice 19, `MALLOC_ARENA_MAX=2`, 256 MB limit (measured), radio process undumpable, `-ldl`, a build check and a rootfs test for `libfaad_drm.so`. Hobby: the element files are listed by name (16 at most, entry caps) and only those read, stale (30 days) and repeated element sets dropped, passes at nice 19, Sondes keys step 10 kHz, no "C/N 0 dB". APRS: Mic-E range checks, printable symbols only, compressed altitude is not a course, heard counts bad frames; RS41 needs 4 satellites; TLE fields must be finite. New 20,000-mutation fuzz tests (APRS, RS41, TLE).
- **Hobby page and map layers (simulated, untested on hardware):** Radio > Tools > Hobby has four tabs: APRS stations heard (call, symbol, distance and bearing from the GNSS position in the chosen units, age, comment; a tap shows the details), radiosondes (serial, altitude, climb, distance, frequency, signal), satellite passes (name, rise time, maximum elevation, length, and a live sky plot from the GNSS position and the clock; a message when no `tle/*.txt` is on the media partition or the clock is not set by a real source) and DRM (service, text, mode, SNR, audio state, and plainly that xHE-AAC services cannot be decoded). Settings > Connections > Hobby radio: APRS region (presets; a custom frequency in settings.toml), radiosonde frequency (400 to 406 MHz), TLE file (auto or one file), DRM on or off, saved as `aprs_hz`, `sonde_hz`, `tle`, `drm`. The Map's layer keys gain APRS and Sondes (a sonde keeps a trail; the demo shows both). The DRM status gains the service's coding column. The satellite predictor runs on a thread, only while the Passes tab is open.
- **DRM30 decoder and hobby radio (simulated; nothing here ran on a Pi or with a real signal):** `crates/oneauto-radio` gains `drm` (the Dream 2.1.1 console build, `buildroot/package/dream`, with faad2's DRM library, run as the radio process's child with a 384 MB address-space limit and a watchdog; the I/Q goes in through a FIFO, the audio comes out of a second, its status screen is parsed for SNR, mode, service label and text message), `aprs` (Bell 202 AFSK 1200, HDLC, AX.25, plain/compressed/Mic-E positions; the frequency a regional preset: ISS/India 145.825, Americas 144.390, Europe 144.800, Australia 145.175, Japan 144.640), `sonde` (Vaisala RS41: GFSK 4800, whitening mask, Reed-Solomon, CRC-checked blocks, ECEF position) and `sat` (SGP4 for near-Earth satellites checked against Vallado's verification vectors, TLE file parsing, pass prediction and sky track). New modes `aprs` and `sonde`, events `aprs`, `sonde`, `frames`, `drm`; the simulator transmits an APRS channel and a sonde. Tested: unit tests, the engine end to end from simulated 8-bit I/Q, a stand-in for Dream for the plumbing. Dream's real no-signal status screen is a test fixture. Not done: the Hobby page, map layers, Settings rows, lightning (not credible with an RTL-SDR), decoding real DRM, xHE-AAC. See docs/user/radio-hobby.md.
- **Kannada, Hindi, Tamil, Telugu and Bengali (software complete; renders and unit tests only, no Pi, no listening by a native speaker):** the map renderer shapes Devanagari, Kannada, Tamil, Telugu and Bengali labels with harfrust (already in the build through Slint; no new package) and Noto Sans of each script (SIL OFL, 880 KB in all, linked into the map helper and the UI only); `[map] label_language` (auto, local, english; Settings > Connections > Offline maps) picks between `name`, `name:kn/hi/ta/te/bn` and `name:en`, added to the reader's protocol as an optional last word of the `tile` line (old lines unchanged). The UI registers the same fonts as script fallbacks, so place, track and Wi-Fi names in those scripts render correctly (the screen's own text stays English). `[speech] language` (en, hi, kn, ta, te; Settings > Connections > Offline maps) speaks the directions in Hindi, Kannada, Tamil or Telugu through the espeak-ng voices the image already carries; the helper's text bound rose from 200 to 400 bytes for the native scripts. See `docs/user/languages.md`. **Visible change: map labels now show local-script names (Kannada, Hindi, ...) by default (`[map] label_language = "auto"`); set `[map] label_language = "english"` (Settings > Connections > Offline maps > Map label language) for the old look.**
- **Styled ASS/SSA subtitles (basic subset):** an external .ass/.ssa file's cues now carry font, colour, bold, italic, size, `\an`/`\a` alignment, `\pos` and `\fad` (one style per cue; mid-line changes, karaoke, `\move`, drawings ignored); bounded and fuzz-style tested (`media/ass.rs`). Embedded tracks and SRT stay plain. Rendered in all video renders; not seen on a Pi.
- **Drive alert sliders drag** (coolant, battery, tyre; applied on release, taps unchanged). `tools/sim.sh` and `docs/user/simulator.md`: PNG-frame desktop simulator (no live window).
- **Microphone auto-EQ for calls (software complete; synthetic captures and the simulator only, no real microphone):** `oneauto_dsp::mic_eq` measures a capture's octave-band spectrum and designs seven whole-dB corrections (at most 9 dB, level kept, refusing short, quiet or clipped captures); `call_mic_eq` in settings.toml holds them and the call's microphone path applies them in front of the clean-up (`CallCleaner::set_mic_eq`). Tested on synthetic noise through a dull microphone. Settings > Sound > Phone calls > **Calibrate microphone** is the guided "tap and talk" step: Start, talk for 8 seconds (live level meter), the corrections are measured on the raw microphone and saved; too short, too quiet or clipped captures are refused with the reason and change nothing; Reset clears them; the correction now also applies when Call clean-up is off. Echo cancellation and noise suppression already exist (0.16). See `docs/user/call-audio.md`.
- **Real-time audio thread with the Performance setting (software, untested on a Pi):** Settings > System > Performance ("Dedicated core", still off by default) now also puts the audio thread in `SCHED_FIFO` priority 20 where the process may (needs `CAP_SYS_NICE`); a refusal is logged once and the thread stays normal, the core pinning unchanged. Details and the optional `isolcpus` command-line words (not set by the image) in `docs/dev/performance.md`.
- **Boot-time plan and opt-in fast boot, GPU option (software only; nothing built, nothing run on a Pi, all OFF by default):** `docs/design/boot-6s.md` breaks the 7.8 s down (6.6 s before the kernel, 4.1 s of it the bootloader) and lists each trim with gain and risk: software can reach about 7.0 to 7.5 s, the rest is the bootloader's. Opt-in builds, each in its own output: `ONEAUTO_FAST_KERNEL=1` adds `linux-fast.fragment` (`-Os`, 32-bit compat, io_uring, bpf syscall, swap, kexec, debugfs off), `ONEAUTO_FAST_BOOT=1` boots `Image.gz` (0.14 s faster, measured earlier) with expedited RCU, `ONEAUTO_GPU=1` adds Mesa with V3D/VC4 and the kernel's V3D driver (`buildroot/configs/oneauto_gpu.fragment`). `tools/boot-fast.sh` applies or reverts the boot lines on a mounted boot partition or an `sdcard.img`; `tools/boot-eeprom-prepare.sh` only prints the bootloader experiments. New setting `[perf] renderer = "software" | "gpu"` (default software; `gpu` runs software with a log line until a GPU path exists, which needs a Pi). Tests: `tools/test-boot-fast.sh`, two new sections of `tools/test-br-config.sh` (the default and dev configs have no fast or GPU lines), `perf_renderer` in the settings tests.
- **Review fixes (0.19.0 merge of languages, roadmap, boot, hardening):** `--check-settings` rejects an unknown key inside a table again (a typo like `[speech] volum`), while a table missing newer keys still passes; spoken street names are cut at 120 bytes as well as 60 characters and a street named `{a}` is no longer expanded; of two partly drawable map names the one that draws most wins, at most 1500 names are shaped per tile, and glyphs the font lacks are never cached; ASS `\t(...)` animation tags no longer apply as the cue's static style; the real-time audio thread has an `RLIMIT_RTTIME` cap (200 ms) set before it goes real-time; the call microphone's correction applies with Call clean-up off; the subtitle cue is compared by reference each frame; drive alert sliders send the absolute value. Boot tooling: `tools/boot-fast.sh apply` works on a default card (makes `Image.gz` from the slot's `Image`, or takes `--gz FILE`), writes `Image.gz`, then `cmdline.txt`, then `config.txt` last and checks free space first, and revert always drops `driver_async_probe`; opt-in builds get their own output (`-fastkernel`, `-fastboot`, `-gpu`) and release name; `post-image.sh` fails a build whose `cmdline.txt` passes 511 bytes; the sandbox check times out the probe; the QEMU smoke's boot budget is 15 s off arm64 hosts.
- **Navigation screens for stops and speed limits (wave 3b; simulator and unit tests only, never on a Pi or a road):** the route preview has **Add stop** (up to five places, the last the destination), a **Stops** list with a **Remove** key each, and the whole trip's distance and time; guidance says "Stop 2 of 3", shows a flag and "Stop reached" with the next stop at a stop (and says it once), and has **Skip stop**; each leg is routed on its own (the preview asks for all of them) and a reroute keeps the stops. A round **speed-limit sign** (number only, in your speed unit, ring in the warning colour when over) shows on the map while guiding and beside the speed on the Drive page's Touring view where the pack has a limit; new setting Settings > Connections > Offline maps > **Speed limit alert** (`[navigation] speed_alert`, default off) says the limit once per excursion. Home's idle turn card gets a **Navigate** key in all five looks when an installed pack has road data. "The map packs do not connect here" shows as a route problem with the Maps settings button. The map's names (labels) are Latin script only: documented in `docs/user/offline-maps.md`. New screen `Screen::NavStops`; the simulated city has no speed limits, so the sign shows only in the test renders.
- **Speed limits, several stops (navigation, wave 3; unit tests and simulator only):** `route.oar` version 2 stores OSM `maxspeed` per road in a spare byte (no size change; old packs open with no limits); routes and the position snap carry the limit, guidance reports it with a `speeding` flag (limit + 3 km/h or 5%, with hysteresis), and an optional spoken "Speed limit N" warning (`[navigation] speed_alert`, default off). The navigator takes up to five stops, announces "Stop reached" and requests the next leg when you drive off or after 15 s; stops survive reroutes and can be skipped. Lane hints were not done (data too rare and unreliable).
- **Map labels in the vector renderer:** place names, road names along the road and (from zoom 16) POI names, with a halo so they read over any fill in day and night, no overlaps (places before roads before POIs) and no word cut at a tile edge. Latin letters only for now (Barlow Condensed, already shipped): Kannada, Hindi or Tamil names are skipped, and the English `name:en` is shown instead where the map has one. Unit tests and PNG renders on the dev machine only; not run on a Pi (a dense tile costs about 2 ms more than without labels on the dev machine).
- **Routes across map packs; Check no longer blocks routing (unit tests on synthetic grids only, nothing run on a Pi):** a route whose start and destination lie in different packs now works when the packs overlap (up to four in a chain). The helper finds the chain of overlapping packs, finds crossings (points that lie on the same road in both graphs, same direction), routes each candidate and keeps the cheapest, then joins the legs into one route: one Depart, one Arrive, street names in order, no stop at the join. A pack whose road graph does not open is left out; if that leaves no route the error names it. Packs that do not connect say "the map packs do not connect here" (`RouteError::PacksDoNotConnect`, error kind `NoRoute`; this was `NoPack` before). `oneauto-mappack fetch|build --margin KM` grows the box on every side so neighbouring packs overlap (packs that only touch cannot be joined). Measured in a debug build on a laptop-class CPU: 4 ms for two 12-column grids, 11 ms for three in a chain, 8 ms through the helper for three packs (graphs open). Limits: a crossing is found by sampling the overlap (a grid of 100 points and 13 along the straight line, 8 candidates); a road that lies in only one pack is never a crossing; the best total is exact only among those candidates. A **Check** (pack checksums) no longer holds up other requests: the helper answers one waiting route, search, snap or packs request between each megabyte it hashes (no thread; a second Check meanwhile is refused), and the client runs Checks on their own connection. The restricted process and its limits are unchanged. Also: a flaky test file name in the helper's tests, and clippy hints in `oneauto-route`'s tests.

## v0.18.0 — 3 December 2026

- **Offline navigation screens, software-complete and untested on real roads (wave 2b):** Map page > **Navigate** opens a Search page (the on-screen keyboard, category chips for Fuel, Charging, Parking, Food, Hospital and ATM, typed coordinates, saved places and recent ones, each result with its distance and bearing in your units); a result opens the route preview on the map (the whole route fitted, distance, time and arrival in your units and clock format, **Start** or **Cancel**, plain messages for no position, no map for the area, no road data, no road near, no route and a busy helper, with a button to Settings > Maps); **Start** runs guidance (`oneauto-guidance`) from the app's fixes: the map follows heading up with the route and the next turn marked, a banner with the turn, distance, street, "then ...", remaining distance and time, arrival and **End**, **Recalculating** and a new route from the helper when you leave the route (with the guidance engine's backoff), and an arrival card. Home's turn card (all five cores), the Drive page's Touring view and a new strip over the status bar on other pages show the same data as Android Auto's guidance does; Android Auto's guidance outranks ours (nothing of ours shows or speaks while the phone guides). Spoken prompts go through `oneauto-speech` in your units, silent during calls. A saved place has **Go to**. In the demo drive the car follows the route by itself. **Not verified:** nothing here has run on a Pi, in a car or with a real map pack: the flow is tested headless and as renders against the simulated city.

- **Turn-by-turn guidance logic, software only (wave 2a, `oneauto-guidance`):** a pure state machine (std and `oneauto-navtypes` only, no I/O or threads) that takes a route and a stream of GNSS fixes and returns, per fix, Idle, on route (snapped position, distance along, remaining distance and time, next and following maneuver with a Prepare/Now/Passed stage, street), off route, rerouting, lost or arrived, plus once-only prompt events for `oneauto-speech`'s phrases and a rate-limited, backed-off reroute request. Map matching uses heading and accuracy with hysteresis and never moves backwards, rides through tunnels by dead reckoning for 30 s, and tells the return leg of a dual carriageway from the outbound one. The ETA scales the route's time by the observed speed (bounded) and stays put at a standstill. The route carries no speed limits, so none is shown. Tested by replaying synthetic drives (clean, 5 m noise, tunnel, wrong turn, U-turn, parallel road, lights, crawling, arrival, a GPX recording); not wired to any screen or navd yet and not run on a Pi.
- **Offline maps, vector renderer (library, not wired to the Map page yet):** `oneauto-mapread` draws Mapbox Vector Tiles (Protomaps basemap schema v4) from PMTiles to 256x256 tiles with day and night styles, thick glanceable roads with casing, parks, water, buildings, rail and boundaries, and overzoom from the deepest tile; a bounded MVT decoder with its own protobuf reader (hostile-input caps, fuzz-style tests); `tile z x y day|night` in the reader protocol (the old line and raster tiles are unchanged); `tools/render-tile.sh` renders a tile to a PNG. No new crates. Place and road labels are not drawn yet, and nothing has run on a Pi. See `docs/design/offline-maps.md` section 6.
- **Offline routing library (`oneauto-route`), software only:** the road graph file `route.oar` (documented, versioned, bounded random reads; layout in the crate docs), a host-only builder from OSM PBF (cargo feature `build`, which pulls in `osmpbf`; the image never enables it) for the car profile (access, one-ways, roundabouts, `maxspeed` with India class defaults, signals, turn restrictions with a via node), a contraction hierarchy over directed edges (turn costs and restrictions exact), and the reader: validated open, heading-aware snap, via-point routing, geometry, time and manoeuvres (turns, roundabout exits, merges, street names). Tested against plain Dijkstra on synthetic cities and with hostile files; not tried on a Pi, not wired into any app yet. Limits: via-way restrictions and conditional restrictions are ignored; the builder holds the whole input's drivable-way node references in RAM (use a regional extract, not a country).
Offline maps and navigation, in progress.

- **Offline place search, library only (`oneauto-search`):** the `search.oas` index (documented, versioned, little-endian, read with bounded positioned reads, never loaded whole) and its query engine: multi-word AND with a prefix last word, ranking by match, kind and distance to the map's position, one typo in words of 5+ letters, category words (petrol, fuel, atm, hospital, ...) nearest first, typed coordinates, accents folded, Kannada/Hindi/Tamil/Telugu words as opaque tokens plus `name:en`, `alt_name` and transliterations. A host-side builder from OSM PBF is behind the cargo feature `build` (the `osmpbf` crate, MIT, never in the image). Tested on hand-built OSM fixtures and hostile files; not wired into any screen yet, and not run on a Pi. Real extracts have few mapped addresses in India, so most hits are places, roads and points of interest.
- **Map packs (library and host tool, not yet wired into the Map page):** `oneauto-maps::packs` finds map packs (a folder with `manifest.json`, `tiles.pmtiles` and optionally `route.oar` and `search.oas`, or a loose `.pmtiles` file) on Internal storage and USB drives, validates the manifest with a small bounded reader of its own (no new crate; no links, no `..`, bounded counts and sizes), lists each pack as usable or unusable with the reason, and answers which packs cover a point, which route graph to open and which search indexes to query, several packs at once (smaller area first, then newer). A new host-only tool `oneauto-mappack` (never in the image) lists regions (India's states and union territories, cities, countries), fetches a region's vector tiles from Protomaps' daily build by HTTP range requests (tried live: a Bengaluru extract), builds, verifies and installs packs with SHA-256 checksums. Route and search files are built only once `oneauto-route` and `oneauto-search` are merged and its `with-route-search` feature is turned on. Guide: `docs/user/offline-maps.md`, including the caution that following Indian law on how borders are shown is the user's responsibility and still needs checking.
- **Offline spoken directions, software only (wave 1):** the new `oneauto-speech` crate. The image gets the espeak-ng speech engine (`package/espeak-ng`, 1.52.0, GPL-3.0+; the library and the data of English, Hindi, Kannada, Tamil and Telugu, about 2.8 MB installed; no audio output, sonic, mbrola or speech-player), which runs only in the new restricted helper `oneauto-speechd` (own uid `speech` 1016, no network, no files written, 256 MiB, 5 s watchdog, no exec or thread; root starts it on the first spoken prompt, request byte `v`). OneAuto sends it at most 200 bytes of text and gets mono 16-bit PCM back. A phrase layer turns a manoeuvre, its distance and the speed into "In 500 metres, turn left onto MG Road" and "Turn right" in the user's units (metric or miles and feet), each once per stage; a queue with priorities, a cache of rendered phrases and playback on the mixer's Speech stream, which ducks the music. **Settings › Sound › Spoken directions** has **Voice prompts** (on by default) and **Voice volume**. Nothing speaks yet: there is no route or guidance engine to ask (wave 2), and the Pi image with the engine has not been built or run. Tested in Docker with the real library: the helper's filters, limits, hostile requests, a killed helper started again, all five languages rendered.

- **Route and place search helper, client, Map page and Maps settings (software only, wave 2a):** the new `oneauto-navd` crate: a restricted helper (uid `navd` 1017 with group `oneauto` to read the read-only volumes, no socket can be created, no exec, no thread, no file written, 512 MiB, watchdog; root starts it on request byte `q`, only at the first request) that serves Packs, Search, Route, Snap and Check requests from the packs through `oneauto-route` and `oneauto-search` (without their `build` feature), with bounded frames and typed errors (no pack covers a point, no road graph, damaged file, no road near, no route). The app's client `oneauto::nav::Nav` (a thread, non-blocking `Pending` answers, lazy start, restarted when it stops, given up for 30 s after three failed requests in a row) has a simulated city (`Nav::demo()`). The Map page now opens map packs (several, manifest credit line on the map, vector packs in the day or night style by Night mode, the style part of the tile cache key; loose `.pmtiles` files still work). `oneauto-mappack` builds `route.oar` and `search.oas` (feature on by default; tested end to end on a hand-written OSM file). Settings > Connections > **Maps** lists the packs (size, area, date, usable or why not), **Check files** (checksums against the manifest with progress), free space and the credit. **Not run on a Pi or in the image build:** the helper's uid, group access to the volumes, memory limit and filters are checked in Docker only.

## v0.17.0 — 3 December 2026

A restricted media-decoding helper (opt-in), a power button, and Bluetooth sensor groundwork (not usable yet).

- **Bluetooth tyre sensors and a Bluetooth LE OBD adapter, software only:** a decoder for the common "external cap" BLE tyre sensors (`oneauto_sensors::ble`, format in `docs/user/drive-sensors.md`), a simulator, and a BLE GATT transport (FFF0/FFE0) under the unchanged OBD engine with a loopback test. The BlueZ scan and the BlueZ GATT connection are marked seams and not written, so neither works on a car yet. Nothing has run against a real sensor or adapter, and the formats are from public third-party documentation.
- **Power button:** an optional momentary switch to GND on GPIO 5 (or 19, 21), chosen in Settings › Power › **Power button** (off by default). A tap blanks the screen to the backlight's floor or wakes it (or is "Stay on" during the grace period); holding 2 s is the clean Power off, waiting for an update's write; a held-at-boot or stuck button is ignored, and contact bounce is filtered. Wiring and pin map in `docs/user/power-button-wiring.md`. The press logic is tested; the pin, the pull-up and the wake-up are not tried on a Pi.
- **Local music can decode in a restricted helper (opt-in):** audio files (AAC/M4A, MP3, FLAC, ALAC, Ogg, Opus, WMA, AC-3, DTS) are decoded by the new `oneauto-mediad` process (its own uid, no network, no files written, a watchdog) from a read-only descriptor OneAuto hands it, not by GStreamer inside OneAuto; Off by default until the Pi has run it: set `[media] isolate_decode = true` in settings.toml to use it; otherwise (and for video) files decode in process as before. PCM is byte-identical to the in-process path on the CI fixtures; a crafted file ends its own track only. Its system-call filters are deny lists and have not run on the Pi image: see `docs/security/decoder-isolation.md`.

## v0.16.0 — 2 December 2026

Cleaner phone calls, a longer shutdown delay choice, Drag runs and night-mode polish, and a decoder-isolation analysis.

- **Call clean-up:** echo cancellation, noise suppression and a high-pass on your voice during Bluetooth calls (Settings › Sound › Phone calls, on by default). Pure Rust, no new dependency. Tested only on synthetic signals; tuning needs a real car.
- **Shutdown delay from 0 to 30 minutes:** Settings › Power › Grace period now offers 0:00 and 30:00 beside the old choices, and `docs/user/ignition-wiring.md` describes starting and stopping with the ignition (wiring and behaviour; not yet tried in a car).
- **Decoder isolation inventory:** `docs/security/decoder-isolation.md` lists what is decoded in restricted helpers and what still runs in OneAuto (local music and video files, opt-in mSBC calls), with the plan to move local files out. No behaviour change.
- **Boot, software only:** `oneauto-dev-perms` sets the device owners with one `chgrp` and one `chmod` instead of a pair per node (about 50 fewer process starts before the first frame; saving is an estimate until the image is timed). The other levers looked at are in `docs/dev/boot-times.md`.
- **Drag runs:** a **Clear results** button under the list, with a second press to confirm.
- **Night brightness:** Settings › Devices › Display and touch lists Off, By hours and By sun as three choices; with By sun the hour rows are labelled as fallbacks.

## v0.15.0 — 2 December 2026

Aircraft and ship decoders in the image, drag runs, and night mode by the sun.

- **Aircraft and ships on the map:** the image now includes the ADS-B decoder (readsb) and the AIS decoder (AIS-catcher), both RTL-SDR only, with no network or web features. Not yet tried on real signals.

- **Drag runs** (Drive's eighth view): a standing-start timer for 0 to 100 km/h (0 to 60 mph with imperial speed
  units) and the quarter mile (402 m), times to 0.01 s. Arm, stop, go. It uses the car's speed (OBD-II or CAN), else
  the GNSS's; a rolling start, a lost signal or a simulated speed gives no time. Results (newest 50, bests kept) are
  saved in `/var/lib/oneauto/drag-runs.toml` and listed on the page.
- **Night mode by the sun:** Settings › Devices › Display and touch: Off, By hours or By sun (sunset to sunrise at the last GPS position; the hours without one).

## v0.14.1 — 2 December 2026

Source archives with every release, draggable sliders, and navigation that stays in place inside Android Auto.

- **GPL source with every release:** each image's corresponding source (`*.legal-info.tar`) is attached to the
  release, now also for 0.12.1, 0.12.2, 0.13.0 and 0.14.0. `tools/publish-release.sh` creates a release and refuses
  to publish without the images, checksums, source archives and update files.
- **Draggable sliders:** Settings' brightness and volume sliders follow a finger. Brightness applies live, volumes on
  release; the − and + buttons, a tap beside the thumb and the knob keys work as before.
- **Android Auto keeps each core's navigation:** inside Android Auto, Cockpit keeps its dock, Editorial its tabs and
  Mosaic its tile column (before, every core fell back to the left rail). Main and Race are unchanged.
- **SPDX licence headers** on every source file, with a check in the shell suites; `SAFETY` comments on every
  `unsafe` block outside tests.
- A screenshot export tool: `tools/export-screens.sh` renders every screen at both sizes.

## v0.14.0 — 2 December 2026

Units for every value, HDMI display control, a Performance setting, and updated dependencies.

- **Updates when the download folder is too small:** the "not enough room" message and the update page now say what to do:
  copy the `.oaupd` file onto the card's music partition from a computer, or onto a USB stick; either is found by
  itself. The media partition stays read-only and is not used for downloads (exFAT has no per-directory permissions, and a
  writable window risks the volume on a power cut): the options and trade-offs are in `docs/dev/update-staging.md`.

- **Performance setting:** Settings › System › Performance, *Dedicated core*, keeps core 3 for the video decode and
  pacing threads and the audio mixer, and the rest of OneAuto on cores 0 to 2, with `sched_setaffinity` at run time (no
  `isolcpus`, no change to the boot line, no reboot). The once-a-minute video line in the log and on the Diagnostics page
  now ends with the setting, so drops and late frames can be compared with it off and on. Off by default; untried on a Pi.
- **Fan wiring guide:** `docs/user/fan-wiring.md`: switching an optional fan from GPIO 24 (pin 18) with a logic-level
  MOSFET, the `dtoverlay=gpio-fan,gpiopin=24,temp=60000` line (commented in the image's `config.txt`), and a `gpio-fan`
  kernel module loaded after the first frame. A plain 5 V fan on the 5 V pins cannot be controlled in software.

- **HDMI display control (software only, not tried on a monitor):** Devices › HDMI display control detects whether the
  HDMI monitor answers DDC/CI (brightness) and CEC (power). Added, Night mode sets the monitor's own brightness instead of
  the software dim (changes only, at most once a second; any error puts the software dim back for 10 minutes), and a
  switch under Settings › Display & Home › Advanced (off by default) turns the screen off with the ignition by CEC
  standby or the DDC/CI power mode. A new root-started helper, `oneauto-hdmi`, opens the DDC bus and `/dev/cec0`, then
  drops to its own uid with a system-call filter and limits. The kernel gains HDMI CEC (built into vc4; check-kernel
  will confirm the symbols on the next image build); no module and nothing before the first frame.

- **Units:** pick the unit of every value (Settings › Display & Home › Units): a Metric / UK / US preset with a live
  preview, and speed (km/h, mph), distance (km, mi, m, ft), temperature (°C, °F), pressure (bar, psi, kPa), fuel economy
  (L/100 km, km/L, MPG US, MPG UK), clock (12 or 24 hour), date order, altitude (m, ft) and coordinates (decimal or
  degrees-minutes-seconds). Everything stays stored and computed in metric; the Drive and Vehicle pages, Devices, the
  map, the clock, the alert levels (shown and stepped in the chosen unit), the alert texts and the mesh distances follow.
  The old tyre unit becomes the pressure unit and the clock still follows the layout until you choose, so no display
  changes until you do. Android Auto's own picture keeps the phone's units. A test fails on a raw unit in the UI source.

## v0.13.0 — 2 December 2026

A new look and a new Settings.

- **Themes are a core × a colour scheme:** five cores with their own layout, navigation, shapes and type (Main, Race,
  Cockpit with round dials and a dock, Editorial with large type and top tabs, Mosaic with edge-to-edge tiles), and
  12 colour schemes that work with every core, including a light Daylight scheme. The previous theme carries over.
- **Settings redesigned:** seven groups (Display & Home, Sound, Phone & Android Auto, Connections, Vehicle, Power,
  System) on a home of tiles with live summaries and quick toggles; inside a group, sections and their controls.
  Sliders with − and +, switches, segmented choices, choice sheets with every option, a theme picker, phone cards,
  and confirmation sheets for Restart and Power off. Every earlier setting is kept.
- README: new screenshots, logo, roadmap and the Raspberry Pi 4 capability plan; static design mockups in
  `docs/design/mockups/`.

## v0.12.2 — 2 December 2026

Fixes from the first over-the-air update on hardware, and a new Software update page.

- **Installing from the screen works again:** the update helper's request pipe lost OneAuto's write permission to the
  boot umask, so every install started on the page failed ("the update helper isn't taking requests").
- **Room for the download:** an earlier bundle left in the download folder (for example one copied in by hand) is
  removed when the room is short, instead of stopping the update.
- **The demo drive never blocks an install:** only a real OBD-II adapter's speed means the car is moving.
- **A new Software update page:** a stage tracker (check, download, verify, install, restart), a large progress bar
  with megabytes, speed and time left, failures as a card with what to do, and a drive check that says why a USB
  stick's file wasn't offered (another image kind, older, incomplete, inside a folder, unreadable format).

## v0.12.1 — 1 December 2026

First public release. Same features as 0.12.0; the tree is prepared for publication: documents reorganised under
`docs/` (user, dev, protocol, design with ADRs, security, research), internal working notes removed, the Raspberry Pi
OS path moved to `legacy/`, test fixtures regenerated with documented recipes, attribution for LIVI and aasdk in
`NOTICE`, and README, SECURITY, CONTRIBUTING, CODE_OF_CONDUCT and GitHub templates added.

## v0.12.0 — 1 December 2026

0.12.0-pre1's six features, with every finding of the security review of them dealt with, the map reader and the
Bluetooth music decoder in their own restricted processes, and a batch of small gaps. Verified on the maintainer's Pi
(dev image, over-the-air from 0.12.0-pre1, build 2359149): boot, first frame 1.33 s, Bluetooth music's SBC and AAC
endpoints registered. The new features themselves are still software-only until their parts arrive.

### Security (`docs/security/review-0.12.0-new-features.md`)
- **C1:** only the CAN interface named in `oneauto-canbus.txt` on the boot partition may ever transmit; with no file
  every interface is listen-only. OneAuto and the network helper can no longer open CAN sockets.
- **H1:** root's helpers never write, chown or chmod below a directory a restricted user owns.
- **M1:** an ignition reading that is missing counts as off after 60 s; root's own backstop (opt-in,
  `oneauto-ignition.txt` on the boot partition) powers off after 2 hours with the ignition off.
- **M2–M4:** reverse view and channel choices never taken from untrusted sources while driving; a puncture alert needs
  two low readings 30 s apart; every time source is checked against the last trusted time.
- **M5:** Bluetooth music (RTP, SBC, AAC) decodes in `oneauto-btaudio` (own user, memory and descriptor limits, no
  files, no exec, a watchdog). Local files' AAC and opt-in mSBC calls still decode in OneAuto.
- **L1:** map files are read and decoded in `oneauto-maps` (own user, no network, bounded). **L2–L8** fixed.

### Added and changed
- Each USB serial port's role (automatic, mesh radio, OBD-II) under Devices, so CH340 mesh boards work.
- Map: a drag moves the last picture; GPX tracks are kept on the data partition, with an optional copy to a USB drive.
- Messenger: Share my position saved; mesh nodes on the Map without opening Messages; a Home card for unread messages.
- The voice assistant pauses the radio; Drive tiles for doors, parking sensors, steering and wheel speeds; media search
  grouped under headings, Recently played, covers in Folders.
- Canbox keys act only once taught, at most 5 presses a second, never Select on security pages.
- Flaky timing tests made robust; clippy clean for `oneauto`. Tests: 1688 passed, 26 shell suites.

### Maintainer decisions (1 December 2026)
- Dev image in the car until the repository is public; one RTL-SDR; the unit does not announce itself for call history.

## v0.12.0-pre1 — 1 December 2026, six features merged (software only: nothing hardware-verified)

The final feature push's six branches, merged into `int` and joined; every feature is tested against simulators,
fixtures and fakes. The image changes they need are written or listed, not built: CHANGELOG.md is
the one check list for the next image build, and the hardware checks in the order parts arrive.

### Added
- **Reverse camera, in-dash display and installation** (`f-install`): the reverse camera (`oneauto-camera`) and the
  Camera app; display mode and touch calibration; ignition, power latch and the amplifier; held and double-pressed
  keys; the network helper's hardening (M1, L1, L2, L3); soak tools and the support bundle; dropbear's limits.
- **Vehicle networks** (`f-vehnet`): the CAN process (`oneauto-can`, listen-only on the car's buses), a DBC subset,
  the live sniffer, the private sensor bus, the canbox reader (Raise, HiWorld), OBD freeze frame and identifier table,
  learnt gear ratios, Oil, Oil pressure and EGT tiles.
- **Bluetooth music** (`f-btmusic`): A2DP sink with SBC and AAC, AVRCP and absolute volume, the Phone page's
  "Use for music", mSBC falling back to CVSD.
- **Mesh messenger** (`f-mesh`): `oneauto-mesh` (Meshtastic), the Messages app, SOS, the alert strip.
- **Offline map** (`f-maps`): `oneauto-maps` (PMTiles raster), the Map app, places, the drive's track, GPX, layers.
- **Radio** (`f-radio`): `oneauto-radio` (the RTL-SDR's one owner: tyres, FM with RDS, AM and shortwave, spectrum,
  calibration, pause and record, general coverage), the Radio page and the Emergency app.

### Joined at the merge
- Mesh nodes and the radio's aircraft and ships are the Map page's layers; the canbox's reverse shows the reverse
  camera; the radio is one more source under the music arbiter's rule (the newest to start has the music: local,
  Android Auto, Bluetooth, radio); the clock from RDS is the lowest source, held to the network time's bounds.
- Renumbered: the mesh's power request is `n` (`m` is the amplifier's), the radio user is 1011 (the mesh has 1010).
- Radio recordings are capped at 24 MiB together while they live on the data partition.

## v0.11.0 — 1 December 2026

The first release on `main` since 0.6.0. It gathers 0.7 to 0.11.0-pre2: see the entries below for each.

**Verified on the maintainer's Pi (dev image):** boot (first frame about 1.28 s after the kernel starts), wired and
wireless Android Auto inside the UI, calls, local music and video, the media library, the watchdog and safe mode,
and over-the-air updates (install, trial, confirm, and fallback after a crash, a power cut and a hang).

**In this release but not yet verified on hardware:** the Drive displays against real sensors, the Devices page's
detection of real devices, tyre sensors over the RTL-SDR, joining a Wi-Fi network with the rebuilt hotspot hand-over,
the External DSP output profile with the maintainer's amplifier, OBD-II with a real adapter, and the whole car image
(it has only run in the emulator). The maintainer's re-test of the two fix rounds is also still open.

**Known open items:** security review findings M1 (in part), L1, L2 and L3; a Wi-Fi network on a radar channel
(52–144) can't be joined; freeze-frame fault data; SSH on the dev image stalls for some minutes after a large file
copy (cause unknown).

## v0.11.0-pre2 — 1 December 2026, Devices: detect and add the hardware (hardware checks pending)

### Added
- **Settings › Vehicle › Devices** (also from the Drive Sensors view). There is one row for each kind of device:
  OBD-II adapter, motion sensor, GNSS, temperature probes, tyre sensors (RTL-SDR), clock module, ignition and power
  latch, reverse and lights inputs, sound devices, control knob, and analogue inputs (ADS1115). Each row shows its
  state and why.
  - **Detect hardware** probes each device in turn, by reads alone. **Add all found** adds what it found, and the
    summary says what still needs one more step. Running it again never removes or resets anything.
  - Each device has a panel with its live values, settings and calibration. What is added starts by itself at every
    start, after the first frame.
  - Connect at start is the OBD-II adapter's Add now.
- **rtl_433** and **librtlsdr**, the rtl-sdr-blog fork's newest release (V1.4.0: V3, V4 with the R828D, V4L with the R828S), are in the image. The
  tyre pairing lists each sensor heard with its protocol and pressure. Tyre units (bar, kPa, psi) are a setting.
- **Run-time bring-up by root:**
  - The clock module's driver: `new_device`. It is read at start and written when GNSS sets the clock.
  - The GNSS module's UART5: a configfs overlay. To verify on the Pi.
  - The GPIO inputs and outputs: sysfs.
  - None of this needs a config.txt line.
- **The ignition, wired:** the power machine follows a GPIO input once it is added. After a clean power-off, the
  keep-power and amplifier outputs are released (inittab). With nothing added, the simulated input works as before.
- **New channels:** `body.ignition`, `body.reverse`, `body.lights`, `cabin.temp_c`, `analog.0` to `analog.3` (named and
  scaled by the maintainer, shown as Engine tiles), `fuel.level_pct` (PID 0x2F) and `fuel.left_l` (estimated, with
  Fill-up).
- The lights input can switch the day and night brightness.
- `docs/user/pi4-pin-plan.md`: the header, USB, HDMI and camera plan. `hardware/knob-pico/`: CircuitPython firmware for a
  Pico knob (untested).

### Changed
- The tyre tiles' pressures fill their cells, and the Track day note fits.

## v0.11.0-pre1 — 1 December 2026, the Drive displays (hardware checks pending)

### Added
- **The Drive displays** (docs/user/drive-sensors.md, the canvas "OneAuto Drive displays"). The Drive page has seven
  views: Main (the rpm bar, the gear and speed, six tiles including the four tyres, the trip), Touring, Engine (only
  what this diesel reports), Diagnostics (the codes, with Clear on a second press), Track day (the friction circle
  with peak hold, and a lap timer whose line is set by "Mark here", with best, last and the delta to best), Night and
  Sensors. A swipe or the strip's keys change the view. It opens from Vehicle and from Apps.
- **One store of named channels** that the OBD-II telemetry, the sensor process and the demo publish to. Each value
  is fresh, stale (dimmed, with its age) or absent: an absent tile collapses or a substitute takes its place, never a
  zero. The gear comes from speed and engine speed against a ratio table (a setting; its defaults still need
  calibrating on the car).
- **Alerts:** a strip (tier 1), a block for 2.5 s (tier 2), and a takeover until Acknowledge (tier 3). They come from
  coolant, battery voltage, tyre pressure and a new fault code, with thresholds in Settings › Vehicle › Drive displays
  and a "Test alert" row. A ringing call and Android Auto outrank the strip and the block. The takeover leaves the
  projection.
- **A demo drive** (Settings › Vehicle › Drive displays): a synthetic drive through every channel, with tyres,
  G-forces and a timed lap.
- **The sensor process** `oneauto-sensors` (uid `sensors`, sandboxed, started by root on the first Drive view). It
  reads an MPU-6050 IMU on I2C bus 1, NMEA GNSS on a UART or a u-blox USB receiver (and sets the clock once from a
  good fix, through root), a DS18B20 on 1-Wire, and, later, TPMS through rtl_433. Each sensor has a simulator and is
  found with no setting. Its state shows on the Sensors view and on Diagnostics.

### Changed
- The UI draws only the regions that changed in the last two frames (Slint's swapped buffers over the display's two
  UI buffers). It draws a whole frame only for a blank buffer or after a failed commit.
- config.txt turns on I2C bus 1 and the 1-Wire bus on GPIO 4. Their drivers are late modules.

## v0.9.0-rc1 — 30 November 2026, hardware verification pending

The four wave branches merged into one release: w1-sys (0.9.0-pre2, below: the 2 GiB A/B-ready layout, `dev-push
--image`, the backlight row, the clock's "?"), w1-dsp (the audio DSP and Settings › Sound's pages, in 0.9.0-pre1's list
below), w1-lib and w1-calls. **This flash moves the music drive and resets the data partition: copy the music off,
pair the phone again** (docs/user/install.md, "0.9.0-rc1: read this before you flash"). Cards must be 8 GB or larger.

### Added
- **Bluetooth hands-free calls** (w1-calls): the incoming-call panel on the overlay layer, over every screen (the
  projection and a local video included); the call card, a keypad with tones in a call, the Phone page's tabs
  (Phones, Keypad, Recents over CPBR); call audio over the controller's SCO route (the board overlay's RB1 property);
  local music or video paused for a call and played again after it. Narrowband (CVSD) only: `libsbc` is in no image.
- **The media library** (w1-lib): Artists, Albums, Songs, Videos, Playlists and Search tabs, built at the first use
  (tier 3); local album art on Home's Now Playing card and beside the projection; the on-screen keyboard (with a
  symbols layer); saved playlists (Save the queue, Play, Delete).

### Changed
- **A call goes around the DSP**: the DSP is media's; a call's samples are added after the stage.
- The pairing fixes (w1-calls): a phone that refuses the car's bond is no longer paged into a lockout; its row says to
  remove OneAuto on the phone and pair again; Forget and a new bond clear old state; a pairing that never finishes says so.
- "p3" in the code and docs is "the data partition" now; the crate `oneauto-p3` is `oneauto-data`.

### Fixed
- Local H.264 video showed no picture (its plain NV12 frames are hardware frames).
- **A phone whose sessions keep failing no longer makes the watchdog reset the Pi** (bug audit C1): the back-off
  between failed sessions grows to 30 s, the session loop's whole watchdog limit, so a missing or rejected certificate
  or an unanswered consent dialog reset the head unit every 1.5–2 minutes. The wait is idle for the watchdog now.

## v0.9.0-pre2 (w1-sys) — 29 November 2026, not released on its own

**One re-flash, and the music on the card goes with it** (copy it off first): the card's layout changes once, for
good (ruling R116). From then on a re-flash keeps the music again, and updates never need one for room.

### Changed
- **The card layout (R116):** two 2 GiB system slots (root A in use, root B for the coming A/B updates), a 128 MiB
  data partition, and the music drive from 4300 MiB to the card's end (less its last MiB, which Raspberry Pi Imager
  zeroes). MBR: p1 boot (4–68 MiB), p2 an extended partition holding p5 data and p6 root A, p3 root B, p4 media.
  The image file still ends after the system (about 236 MiB), so flashing is as quick as before. Cards must be 8 GB
  or larger; on a smaller one the Pi boots but makes no music drive, and says so on the Media screen.
- The data partition mounts by device, not by label, so the boot probes no other partition.
- The storage helper knows the new table, never reads the old music drive's place (inside root A now), and leaves
  the EBRs and the card's last MiB alone.

### Added
- **`tools/dev-push.sh --image DIR [--boot]`**: a whole dev build over the network, written over the running system
  (found on the Pi, size-checked), checked on the Pi before writing, read back before the reboot, and checked again
  after it; `--boot` also writes the kernel, device tree, overlays and `config.txt`, keeping the card's `root=` and
  never touching your files on the boot partition. A dropped connection says `connection lost; nothing was written`.
- **Settings › Display › Backlight**: the software dim or PWM on GPIO 18. To keep Display's rows at R114's 64 px,
  **Android Auto layout moves to Settings › Media**, beside Video and DPI, the other two that shape the phone's picture.
- **The status bar's clock** gets a small `?` while no reliable source (an RTC, the network, the phone) has set it.

## v0.9.0-pre1 (stage A integration) — 29 November 2026, hardware verification pending

Wireless Android Auto (M5, through 0.7.0-pre3's access-point and reconnect fixes), M6 Phase 1's local music (0.8.0, below) and five
wave-2 modules in one tree, built and tested in QEMU on the x86_64 server. Nothing here has run on the Pi yet; the
hardware items are in the hardware test plan (M6-1 to M6-15, 37, PC-1 to PC-10, and the modules' own).

### Added
- **Reliability:** a hardware watchdog fed by OneAuto's loops from tier 2, crash and restart counts on p3, safe mode
  after 3 crashes in 10 minutes (wireless and resume off until a power cycle), a health model, and a fuzz suite.
- **Power and clock:** the clock restored from p3's saved time (then an RTC, or the dev image's NTP), the ignition grace
  period and clean power-off through root's `oneauto-power`, a software dim, the clock in Diagnostics.
- **Vehicle (OBD-II):** an ELM327 over USB serial or Bluetooth (or a simulator), the Vehicle screen from Home, trouble
  codes, a trip and CSV logs.
- **Updates:** the `oneauto-update` crate (signed A/B update files, tryboot slots, rollback) and its design; no layout
  change yet.
- **Dev image:** the USB-C port as a network link to a Mac (`oneauto-usb`), `tools/dev-push.sh --script`, safer boot
  partition writes, `tools/ui-preview.sh`.
- **The UI shell and two themes** (w2-ui-shell, reshaped to the maintainer's design R114): every page but the splash and the projection sits in a shell. The **rail**: Home, Android Auto, Media, Phone, one pinnable slot (Vehicle by default; the `pinned` setting picks Vehicle, Settings or Diagnostics), Apps, and a voice key (the phone's Assistant). The **status bar**: the time in the `time_zone` setting's zone (a long press opens Settings), the date, the page's name, slots for the features there are (today the vehicle's OBD-II once its polling runs; GPS, radio and a call are reserved), the USB, wireless, Bluetooth and Wi-Fi links, the phone's own name (from its service discovery) and where the audio goes. The **bottom bar** (volume, the source, day/night, mute) on the normal pages. **One app registry** feeds the **Apps page** (five columns from 1280 px wide, four at 800×480; an app shows only when it is usable, never a dead tile), Home's cards and the pinned slot. **Home**: the next turn and Now Playing, large, then a row of up to three small cards (Phone, Vehicle with the live speed). **Settings by category** (Display, Sound, Phone and wireless, Media, Vehicle, System), at most five rows each, with new rows for the grace period, what its end does, the time zone, brightness by day and night, the pinned app and the theme. A **knob focus** on every screen: the arrows or a rotary encoder move an accent outline over every target, Enter presses, Back goes up; a touch clears the outline. The **Drive** page (from Vehicle): speed, rpm and the shift lights, four figures and the trip, in both themes. Reserved: a map-class page type (the rail collapses to its icons) and an overlay layer for a reverse camera. The `theme` setting (`oneauto`, the default: rounded cards on black, amber, Chakra Petch; or `race`: squared panels with chamfers, orange, Barlow Condensed and Share Tech Mono) changes the look, never the layout. Icons are original drawings (`crates/oneauto/ui/icons/icons.txt`) rasterised at build time. Load tier 2: the first frame is still the text splash alone; the icons and the two Race fonts (SIL OFL 1.1, `crates/oneauto/ui/fonts/race/`) load 400 ms after it, then a boot animation of at most 0.8 s, which any input skips. The projection is untouched and nothing repaints during it.
- **Android Auto inside the shell** (b2-split, with w2-aa-split's regions; the maintainer's feedback from the Pi): by default
  the projection fills the shell's page area, the rail and the status bar around it (no bottom bar), and the phone is
  offered that area exactly (both margins) so it draws it 1:1. The `aa_layout` setting (Settings › Display): `shell`
  (the default), `full` (as before), `split` (a side column on the right) or `strip` (a band along the foot), applied at
  once (the HVS rescales) and laid out by the phone at its next connection. The side shows the clock, the next turn and
  Now Playing with play/pause and next, Home and Full. The rail's Auto key (and the side's Full) puts Android Auto on
  the whole screen for now; F2/Menu gives the layout back. F2/Menu also gives the shell the knob during the projection,
  Back returns it to the phone. Pages opened from the projection's rail leave it as Home does.
- **Audio DSP and its screens** (w2-dsp, w1-dsp): off by default, and off nothing of it exists and the output is
  bit-perfect at every rate. On: a 10-band parametric EQ with presets (Flat, Bass, Vocal, Night, and up to 8 of the
  user's, saved as "User 1" and on), each channel's level, delay (time alignment) and LR4 high- and low-pass, loudness
  that follows the volume, and a 0 dBFS limiter; every change crossfades. Settings › Sound: Sound processing on or off
  ("Off keeps the output bit-perfect"), the Equaliser and Speakers pages (sliders by touch, or by the knob: push to hold,
  turn to change, push to keep, Back to undo), Loudness. The status bar says "Bit-perfect" or "DSP" beside the DAC, and
  Now Playing's line says "DSP" in place of "bit-perfect" while it runs. Tier 3: the DSP stage is made at the first audio
  played with it on.
- **Local video** (M6 Phase 2, stage B3): videos in Media's folders play on a full-screen Video screen (a tap shows
  the controls for 4 s: −10 s, play/pause, +10 s, the seek bar, the audio track, subtitles, Start over after a
  resume). H.264 on the Pi's H.264 block, 8-bit HEVC on its HEVC block (`rpi-hevc-dec`, a late module, through a
  rebuilt v4l2codecs; software when it fails, with one log line), MPEG-4 ASP (Xvid, DivX), MPEG-1/2, VP8 and VP9 in
  software; MP4, MOV, MKV/WebM, AVI, FLV, TS and PS. Not supported, by ruling R115 (the 32 MiB system partition):
  VC-1/WMV, Flash's own codecs, MS-MPEG4 (DivX 3), Theora, and AV1 for now; such a file is skipped and the screen says
  "format not supported: … video". The sound goes through the mixer as the
  clock; SRT and ASS beside the file or inside it. While the Video screen is up it holds the decoders and the plane:
  the phone's request for the screen waits until the video is paused, and leaving the screen pauses it. Tier 3: none
  of it loads before the first video. A video is never resumed at start; it starts where it stopped when played again.
- **Builds fail without the head-unit certificate** pair in `secrets/` (or with files the build can't read), unless
  `ONEAUTO_NO_CERT=1` (CI, QEMU).

### Changed
- **One late-module loader:** `oneauto-modules` loads every late module after the first frame (storage, power and
  clock, USB serial, the radios, the dev gadget), locks module loading once (the car keeps a 90 s backstop), then
  starts the storage helper, `oneauto-power`, `oneauto-usb` (dev) and the wireless launcher. Nothing it starts polls
  before the first frame.
- **Files on p3** go through one helper (`oneauto-p3`) in every crate: no open waits on a FIFO or follows a link, and a
  directory planted where a file goes is moved aside.

## v0.8.0 (M6 Phase 1: local music) — 29 November 2026, hardware verification pending

The first phase of M6, local media (plan the m6-media plan, rulings R140–R164 in
docs/design/adr/). It also ships the unreleased work below it. Built and tested in QEMU on the x86_64 server; the
hardware items are M6-1 to M6-15 in the hardware test plan.

### Added
- **Music on the card:** the first boot makes an `ONEAUTO` exFAT partition from the card's free space, after Home is up;
  the Mac fills it, the Pi reads it, and a reflash keeps it (R146). A power cut during that first format is safe: the
  next boot formats again.
- **USB drives:** exFAT, FAT, ext4 and NTFS (R164) sticks, card readers and disks appear in Media as they're plugged in,
  always read-only, `nodev,nosuid,noexec`. Mac OS Extended and APFS drives get a note saying to format them exFAT.
- **Playback:** MP3, AAC, FLAC, ALAC, WAV, AIFF, Ogg Vorbis, Opus, WMA, APE, AC-3, E-AC-3 and DTS through GStreamer and
  an LGPL, decode-only FFmpeg (R140, R162). Home's Media tile, the sources, a folder browser, Now Playing (seek,
  previous, next, shuffle, repeat) and the queue (R163).
- **Bit-perfect USB DAC** at the file's own rate (44.1–192 kHz) while no phone is connected, gapless between tracks of
  the same rate; 48 kHz while a phone is connected (R150).
- **One music source with Android Auto:** local music pauses the phone's (an unsolicited focus loss, then the pause
  key), the phone takes it back with play; prompts duck local music to 30 %, the assistant pauses it (R149). Media keys
  follow the music's owner (R159).
- **Resume:** music playing when the power goes resumes at the next boot, where it was, skipping a file that crashed
  OneAuto (R148, R157).
- **Nothing before the first frame:** the storage and filesystem modules load after `ui-up` through one loader
  (`oneauto-modules`, which then turns module loading off, R142); GStreamer and the codecs load at the first play or a
  due resume (R158).
- **The brand wordmark and title font:** the splash is the "OneAuto" wordmark ("One" white, "Auto" amber `#FFB020`, Chakra Petch Bold) centred on black, and Home has it as its title above the status line. Page titles and buttons use Chakra Petch SemiBold; the status line, settings values and Diagnostics text keep the default font. The two TTFs (SIL OFL 1.1, `crates/oneauto/ui/fonts/`, see `NOTICE`) are embedded in the binary by Slint's font import, so they need no fontconfig lookup: the release binary grows by 153,336 bytes.
- **The FAT debug log** (both images): with a file named `oneauto-debug` on the boot partition, OneAuto logs at debug level and the logs (OneAuto's, GStreamer's, dmesg) are copied to `ONEAUTO-LOG/<boot>/` on that partition every 10 s and at shutdown, capped at 20 MiB. Without the file, p1 is only looked at and unmounted. The boot partition is now 64 MiB (was 32). See `docs/user/install.md` §7.
- **Dev image Wi-Fi from `wifi.txt`** on the boot partition (ssid, psk, optional country), with brcmfmac built into the dev kernel only; Diagnostics shows `ip: wlan0 <ip>` for SSH. The car image keeps both radios off.
- **The live development loop** (dev image only, R103): `tools/dev-push.sh <ip>` builds OneAuto alone (`tools/br.sh app dev`), copies it to a running dev image over SSH as root and restarts it, with no re-flash; `--revert`, `--restart-only`, `--logs`, and `--config-txt`, `--cmdline` and `--kernel` (`tools/br.sh kernel dev`) for the boot partition, keeping `.bak`s. `--boot-times` prints the boot's time before the kernel, `/sbin/init`, `oneauto started` and the first frame; `--ab-config <file> [--boots N]` boots N times with a candidate `config.txt` and prints the medians, then puts the old one back. The pushed binary lives in `/run`, so a reboot goes back to the image's own. The dev key now logs in as root too (key-only), and the dev image keeps its SSH host key on p3. `oneauto --version` prints the version and git describe (in both images' binary); the car image's other files are unchanged. See `docs/user/install.md` §7.
- **One USB-C cable from a Mac** (dev image only): the Pi's USB-C port becomes a USB network adapter (CDC NCM, no driver needed on macOS) a few seconds after the first frame, so the Mac both powers the Pi and reaches it by SSH at `10.55.0.1` (the Mac gets `10.55.0.2` from the Pi, with no route or DNS). Diagnostics' `ip:` line shows `usb0 10.55.0.1` beside Wi-Fi's. It needs `dtoverlay=dwc2,dr_mode=peripheral`, which the dev image's `config.txt` now has; without it nothing loads. Not yet tried on hardware; mind the Mac port's power (`docs/user/install.md` §7).
- `tools/dev-push.sh <ip> --script oneauto-wifi|oneauto-usb` runs the repo's copy of that script in place of the image's until a reboot (dev images built from now on), and `--clean-p1` removes what older dev-push runs left on the boot partition. `tools/ui-preview.sh` renders every UI screen to PNGs with the Pi's renderer, in Docker, and opens them on the Mac.
- `Image.gz` on the boot partition beside `Image`: `kernel=Image.gz` in `config.txt` boots it instead, for timing both. `tools/boot-trace.sh` collects a boot trace from the dev image over SSH.

### Changed
- **Boot (m4c quick levers):** the firmware no longer drives HDMI (`max_framebuffers=0`, and `DISABLE_HDMI=1` in the bootloader's EEPROM settings), so the monitor locks once, when vc4 sets the mode. `oneauto-dev-perms` sets the owners of the nodes OneAuto opens before it starts, and mdev's full scan runs beside OneAuto instead of before it. About 20 unused built-in kernel features are off (KVM, NFS, SCSI and USB storage, NVMe, F2FS, MD, USB gadget and network adapters, netfilter and others): the car `Image` is 16,288,256 B, down from 19,212,800 B.
- **Image trims (spec 7.10):** only the five GStreamer plugins the pipeline uses are kept (app, coreelements, videoparsersbad, video4linux2, pbtypes), with no tracer hooks; libstdc++ and unused GStreamer libraries, GLib and PCRE2 tools, and all DejaVu faces but Sans and Sans Bold are dropped. The car root filesystem is 15,601,664 B, down from 19,087,360 B.
- **Audio:** auto output now falls through to the next card when one is present but won't open (HDMI 0 without a monitor). S16 and S24 output rounds instead of truncating.
- Video caps are logged only when they change, and each decoder restart logs one line with its reason.
- The certificate import refuses a file over 64 KiB and its outcome shows in OneAuto's log (Diagnostics). The build fails on a `secrets/` certificate and key that don't match. `pieeprom.upd` has a fixed default timestamp. The legal tar includes the Rust standard library's notices.
- **Audio output (R97):** the `audio_out` setting is now auto, usb, hdmi or headphones (Settings cycles it; auto is the default). Auto plays on a USB audio card first, then HDMI 0, HDMI 1, then the 3.5 mm jack, chosen again at each device open, so a DAC plugged in later is used from the next audio start. The card opens as `hw:` at 48 kHz in the widest format it takes (S32_LE, S24_LE, S24_3LE, S16_LE); the mix, volume and ducking run above 16 bits, so at 100% the phone's PCM reaches the DAC bit-perfect. A card that refuses 48 kHz or those formats falls back to `plughw:` (vc4 HDMI: `hdmi:`, which builds its IEC958 frames), with a warning. Diagnostics shows the line, such as `audio: USB Audio DAC (usb) 48000 Hz S32_LE bit-perfect`. `ONEAUTO_AUDIO_OUT` still overrides, for debugging; the launcher and unit no longer set it.

### Fixed
- **Wireless Android Auto after a reboot (0.7.0-pre3, hardware run 2):** the phone's Bluetooth came back at 4.7 s, but the AP only at 14.7 s, WPP gave up at 14 s, and nothing was ever tried again.
  - The AP comes up fast: hostapd's neighbour scan before 40 and 80 MHz (and brcmfmac's 3 s channel survey after it) is skipped with `noscan=1`, from OpenWrt's hostapd patch, which the image now carries; the launcher's 5 s wait for channel 36 is gone (iw 6.9 prints `5180.0 MHz`, so its check never matched), and hostapd starts once cfg80211 has the country, up to 1 s, so its own 5 s country step doesn't wait. Trade-off in `docs/protocol/wireless.md` §3.2.
  - WPP holds the AA link quiet until the AP is up, then runs VersionRequest and StartRequest straight through.
  - A phone left on Bluetooth with no AA link (a page of it was a no-op), or one BlueZ answered InProgress, is disconnected and paged again once the AP is up: 2 s after it is seen stuck, then 4, 8, 16, 32, then every 60 s.
  - A trusted phone that pairs again closes the pairing window.
  - For "working but slow": every 30 s, a `wireless: station …` line (signal, rates, failed frames, width, power save) and a `session: …` line (frames in, shown, late, dropped, queue depths, audio underruns). hostapd's relayed lines carry their own times, and a station hostapd never had (logged `disassociated` every 20 s) is relayed once.
- **Wireless Android Auto's access point (0.7.0-pre2, R145):** on the maintainer's Pi, 0.7.0-pre1's hostapd refused its config at every width ("Failed to initialize interface"), because `noscan` is an OpenWrt patch that upstream hostapd 2.12 doesn't know. It is gone, and the QEMU smoke now has the image's hostapd read each width's file.
  - The launcher sets the country once `wlan0` exists, and waits up to 5 s for channel 36 to be usable for an AP.
  - It tries 80, 40, then 20 MHz a second apart, then 20 MHz once more at debug level.
  - A failure puts every line of hostapd's output in the kernel log (so in the FAT debug log), with the passphrase and the SSID's digits replaced, then `iw reg get`, the 5 GHz channel flags and `iw dev wlan0 info`. Home says why.
  - `ap-ready` gives the AP's real frequency.
- **Bluetooth firmware (dev image):** the chip ran its ROM firmware because `BCM4345C0.hcd` was missing from the dev image. The dev build area had installed the firmware package before its Bluetooth option was set, and Buildroot never reinstalls a package for that. The build now fails if any radio firmware file it keeps is missing.
- **Car boot:** the car kernel has no Ethernet driver (GENET), whose synchronous probe (with its MDIO bus) took 0.19 s on the maintainer's Pi before the SD card's and USB's drivers. The dev image keeps Ethernet.
- **No setuid BusyBox (R141):** `/bin/busybox` is no longer setuid root in either image. Root runs `su`, `passwd` and `ping` as before; on the dev image the `dev` user's `su` (to root, whose serial-console password is empty), `passwd` and `ping` now refuse.
- **`tools/dev-push.sh` and the boot partition (hardware, 2026-11-28):** p1 was found 100 % full of a hidden `.off/` folder holding copies of its own files. A hand-typed command in that session made it, but dev-push itself kept `.new` and `.bak` copies on p1 (up to 47 MB of 64 for a kernel). Now the old file is saved on the Mac (`dist/dev-push/p1-backup/`) and only the file being changed is written on the card, in place, after a free-space check; nothing else there is read or copied, never `wifi.txt`. An interrupted `--ab-config` puts the old `config.txt` back. Delete the `.off` folder on the Mac, or with `--clean-p1`.
- **Dev image Wi-Fi drops (hardware, 2026-11-28):** every join ended after 10 s, then the network was paused for minutes. brcmfmac let the chip run the WPA2 handshake but never reported the port authorized, which wpa_supplicant 2.12 waits for. `oneauto-wifi` now loads brcmfmac with `feature_disable=0x2000`, so wpa_supplicant runs the handshake, sees the join, and turns power save off. The config also has `disable_btm=1`, so the AP's band steering no longer sends the Pi to a DFS channel it can't join. udhcpc tries again after 3 s instead of 20, so the address no longer comes up to 23 s after the join. On the maintainer's Pi: 6 minutes with no drop, and SSH worked first time on every try. `tools/dev-push.sh --ab-config` retries a dropped SSH connection and re-sends a reboot that never arrived.
- **Dev image Wi-Fi (R104):** 5 GHz joins now. cfg80211 is built in and asked for `regulatory.db` before `/` was mounted, then never again, so `country=` was ignored; `oneauto-wifi` reloads it with `iw reg reload`. Power save goes off after each join (brcmfmac's made the link drop in and out). Diagnostics has a `wifi:` line (`scanning`, `network not found`, `wrong password`, `network is WPA3-only`, `connected <ip>`, `wifi.txt unreadable (line N)` and more), and each change goes to the kernel log, never with the network's name or password. `wifi.txt` may have spaces around values, `#` comments and TextEdit's curly quotes.
- Home names a certificate and key that don't match, apart from a missing certificate.
- The dev kernel's Wi-Fi: cfg80211 and brcmfmac were silently left out (a fragment comment named a symbol, and rfkill as a module capped cfg80211 at a module).
- A head-unit key that does not match its certificate fails at load again, with `head-unit certificate … / key …: the key does not match the certificate`, by comparing the key's public key with the certificate's SubjectPublicKeyInfo bytes (no webpki, so X.509 v1 is fine).

## v0.6.0 (M4b) — 28 November 2026

The sixth milestone, the OneAuto Buildroot image: a 256 MiB card that boots a minimal kernel straight into OneAuto, with BusyBox init, a read-only squashfs root, a private data partition and no GPU stack. Flash it and plug in the phone (`docs/user/install.md`). Plan: the m4b plan. Build and measurements: `docs/dev/buildroot.md`.

**Status: code complete, hardware verification pending.** On the maintainer's Pi 4 (2026-11-28), the image boots to Home, Settings and Diagnostics work, the USB AOAP switch works, and the TLS session runs with the baked certificate; audio PCM and the navigation and media status arrive. **Video on the screen does not work yet** and is being fixed separately. Power-on to Home was about 13 s by eye, against G1's 6 s target; boot tuning is a separate track. The rest is in the hardware test plan, items 28 to 36. Boot-tested in QEMU (`tools/qemu-smoke.sh`).

### Added
- **The Buildroot image** (`buildroot/`, `tools/br.sh`): Buildroot 2025.02.20 in Docker, a pinned 6.18 kernel with no modules, pinned firmware, and the fast-boot `config.txt`. Three partitions: the FAT boot partition, the squashfs root and an ext4 data partition for OneAuto's settings, log and caches. Two profiles: **car** (no network, SSH or login) and **dev** (Ethernet, key-only SSH as `dev`, the serial console, triage tools).
- **Init and launcher:** BusyBox init and mdev only, and `oneauto-run`, which runs OneAuto as `oneauto` with no new privileges and a 2 GiB data limit (R73, R82a).
- **The cross-built app** (`tools/build-br-app.sh`), checked to need only the target's libraries (R74).
- **The release** (`tools/br.sh release [dev]`): `.img.xz`, its `.sha256` and a legal-info tar with Buildroot's and OneAuto's sources and the vendored crates. It refuses a dirty tree or an image without OneAuto.
- **The certificate in the image** (R89): the maintainer's builds bake `secrets/headunit.{crt,key}` into `/etc/oneauto`. Copying a pair onto the boot partition overrides it: the first boot moves it to the data partition and deletes it from FAT (R84). OneAuto picks the pair at each connection.
- **The EEPROM self-apply** (R83): the card carries the bootloader with R59's settings, applied once on the first boot.
- **The build-time font cache** (R85a), so no boot scans fonts.
- **Home names a missing certificate** (R88): "No Android Auto certificate. Copy headunit.crt and headunit.key to the card's boot partition."
- **The QEMU smoke test** (`tools/qemu-smoke.sh`): two boots of each profile in `raspi4b`, the p3-less boot and the certificate import.
- `docs/user/install.md`, the maintainer's install guide, and `COPYING` (GPL-3.0).

### Fixed
- **Throttling on the Diagnostics page** comes from the firmware mailbox, with the hwmon alarm as a fallback (R80).
- **TLS:** OneAuto accepts the phone's certificate and handshake signature, which can't be verified (R90), and loads X.509 v1 head-unit certificates (R91). Both were found on hardware.
- **Video:** the SPS level is clamped for the Pi 4's decoder, and decoder errors name the reason (R92).

### Rulings
R69 to R92 are in the plan and the M4b ledger. The main ones: R70 to R75 (the image's shape), R77, R84 and R89 (where the certificate comes from), R83 (the EEPROM), R85a (the font cache) and R88 (Home's message).

### Note
**Don't publish the release images.** They contain the head-unit certificate's private key (the publicly available Desktop Head Unit key).

### Next
Video on hardware, then boot tuning toward G1's 6 s; then M5, wireless Android Auto.

## v0.5.0 (M4) — 28 November 2026

The fifth milestone, a fast-boot, power-cut-safe Raspberry Pi OS Lite image (G1 phase 1, G6): a read-only root with a small writable data partition for OneAuto's settings and log, a first-boot finaliser, a boot-partition seed for the `dev` profile, a conversion of a deployed dev card to the `car` profile, tuned firmware and kernel command line, a unit that starts early, and the tools to measure both goals. Plan: the m4 plan. Research: `docs/research/boot-and-buildroot.md`. Decisions: docs/design/adr/.

**Status: code complete, hardware verification pending.** Nothing in M4 has run on the Pi yet, and neither has M0 to M3. Every test that needs the hardware (the first boot and its reboot, the EEPROM config, the boot time for G1, 50 power pulls for G6, the car profile and the deploy on a read-only root) is a step in the hardware test plan, items 23 to 27, with its command and the expected output. The shell suites run in Docker against a fake root and a disk image, including one run of the whole first boot (`m4_end_to_end_dry_run`).

### Added
- **`image/m4-tune.sh`:** the first-boot finaliser, nine steps with markers (plus the early reservation of p3) so a re-run skips finished ones: reserves a data partition (p3) at the end of the card and grows p2 up to it (`--early`, from cloud-init's bootcmd), services per profile, EEPROM config (old one saved to `/var/lib/oneauto/eeprom-before.conf`), p3 formatting, fstab, volatile journal, machine id, tmpfs links, the final command line and cloud-init off. The read-only switch waits for the steps it needs. `--to-car` turns a finished, deployed dev card into a car card (no SSH, no network): it redoes only the services step and reboots read-only. `--dry-run` runs it on a fake root and a disk image.
- **`image/prepare-bootfs.sh`:** `--profile dev`; `--profile car` is refused with a pointer to `m4-tune.sh --to-car`, because OneAuto arrives only by `tools/deploy.sh` over SSH. It removes ` resize` so p3 fits; the fast-boot command line; copies `m4-tune.sh` to the boot partition.
- **`image/config.txt.append`:** the fast-boot firmware keys, with the camera and display probes off.
- **`system/oneauto.service`:** `DefaultDependencies=no` and `PrivateTmp=disconnected`, so it starts early.
- **`tools/deploy.sh`:** remounts a read-only root read-write around the deploy and restores it, also when the build fails.
- **`tools/g6-check.sh`:** the check to run after each power pull, one PASS or FAIL line per check, plus a boot count.
- **`tools/boot-report.sh`:** the R55 columns (power-on to first commit, estimated; kernel to first commit).
- **`oneauto --check-settings [PATH]`:** a strict settings parse; exits 1 on any fallback or clamp (R66).

### Rulings
In full in docs/design/adr/; the plan has R55 to R61.
- **R55:** the firmware takes 3.3 to 3.5 s, so G1 is timed power-on to first commit, with kernel to first commit beside it.
- **R57, R58, R59:** the fstab, p3 and the `resize` removal, and the EEPROM values.
- **R60a:** `PrivateTmp=disconnected`, because `yes` adds mount dependencies that defeat the early start.
- **R56a, R57a:** the car profile is a conversion of a deployed dev card; p3's device timeout is 10 s.
- **R62 to R67:** where `--profile` lives, `fsck.repair=yes` kept, no `ignore_lcd` or `audio=off`, `--check-settings`, and the G6 check's details.

### Tests
- Shell suites in Docker (`bash tools/ci-shell.sh`, with shellcheck): the finaliser's steps, idempotence, resuming, the partition pins, the profiles, the end-to-end dry run, the seed, the unit, the deploy and the G6 check.
- The Rust tests (`bash tools/ci.sh`), with `--check-settings` added.

### Next
**M4b:** a Buildroot image (minimal kernel, BusyBox init, no GPU stack), target 6 s or less from power-on to the UI.

## v0.4.0 (M3) — 28 November 2026

The fourth milestone, complete wired Android Auto (G5): night mode and driving status that follow the settings; the phone's navigation and now-playing metadata; a settings file and a settings page; a diagnostics page; a minimal home screen, reached from Android Auto's own exit and left with an "Android Auto" button; keyboard keys to the phone; and the log in RAM and in a capped file. It also fixes M2's residuals. Plan: the m3 plan. Protocol notes: `docs/protocol/sensors-navigation-and-media.md`. Decisions: docs/design/adr/.

**Status: code complete, hardware verification pending.** Nothing in M3 has run on the Pi or against a phone yet, and neither has M1 or M2. Every test that needs the hardware (night mode, bench mode, the metadata on the diagnostics page, Android Auto's exit and the way back, keyboard keys, settings across a reboot, the diagnostics page's sensors, and the boot time again for G1) is a step in the hardware test plan, items 15 to 22, with its command and the expected output. The open protocol questions for that run are in `docs/protocol/sensors-navigation-and-media.md` §9.

### Added
- **`aa-proto`:** the navigation status, media status and key event messages of `docs/protocol/sensors-navigation-and-media.md`, with byte-literal wire tests.
- **`aa-channels`:**
  - The sensor channel (1) offers night mode and driving status only, answers each subscription with the current value, and pushes a batch when night or bench mode changes mid-session (m3-protocol §2).
  - The navigation status (12) and media status (13) channels: next turn, distance, route state and position, playback and track, logged per message id at the 1st, 2nd, 4th, ... arrival. A 0x8006 or 0x8007 body over 64 KiB is dropped before decoding (R48).
  - The input channel offers the keycodes of m2-protocol §5.5 (R42). The video channel answers a native focus request native, `08 02 10 00` (R45).
- **`oneauto`:**
  - Settings (R37, R38): `/var/lib/oneauto/settings.toml`, read at start (timed and logged: `settings loaded in <n> ms`) and written atomically on each change. A bad file or field gives the defaults with a log line. Bench mode lives in memory only and is off at every boot.
  - Settings take effect (R39): night and bench at once, as a sensor push; volume at once, as the mixer's gain; display mode at once, by reopening the display at that 60 Hz size; video tier and DPI at the phone's next connection.
  - The home screen (R40): "Connect your phone" or "Phone connected", with **Settings** and **Diagnostics**, plus **Android Auto** while a phone is connected. Android Auto's exit shows it; the **Android Auto** button gives the screen back to the phone (`08 01 10 01`). `ONEAUTO_NATIVE_FOCUS=0` keeps M1's always-projected answer.
  - Input routing (R41): touch, mouse and keys go to the phone in projection and to OneAuto's pages otherwise. **F2** (or Menu) toggles the home screen from anywhere and tells the phone (R50).
  - Keyboard keys (R42): arrows, Enter, Escape, Backspace, Home, search and the media keys to the phone; the volume keys step OneAuto's own volume. Devices with media keys count as keyboards, and a held key's autorepeat moves the focus but never steps a setting (R51).
  - The settings page (R39): display mode (the display's 60 Hz sizes), video tier, DPI, volume, day/night and bench mode, by touch, mouse or keys.
  - The diagnostics page (R44): boot times, display mode, the last G2 minute, temperature, throttling, navigation, media and the last 30 log lines. A helper thread reads sysfs about once a second, and only while the page is shown.
  - Logging (R43): a `log` backend with the same stderr lines as before, a RAM ring of the last 500 lines, and a 1 MiB capped file with one rotation at `/var/lib/oneauto/oneauto.log`, opened on its own thread. It never blocks the caller.
- **`system/`:** `oneauto.service` gets `StateDirectory=oneauto` for the settings and the log file.

### Fixed (M2 residuals, R36)
- The outbox is renewed at the input channel's open before the open's reply is written.
- An undecodable `SensorStartRequest` still gets an OK, as LIVI does.
- A device that panics every time it is opened can no longer block the input scan.
- `tools/deploy.sh` runs `apt-get update` when an install fails on stale package lists.

### Rulings
In full in docs/design/adr/.
- **R36:** M2's residuals go into M3 Task 1.
- **R37:** the settings file and the capped log live in `/var/lib/oneauto` (`StateDirectory=oneauto`).
- **R38:** the settings keys and ranges; bench mode is never stored.
- **R39:** when each setting takes effect.
- **R40:** the home screen, native focus, and the `ONEAUTO_NATIVE_FOCUS=0` fallback.
- **R41:** input routing by screen, and F2 or Menu for the home screen.
- **R42:** the keycodes offered and the keyboard map. The rotary encoder waits for hardware.
- **R43:** logging to stderr, a RAM ring and a capped file, never blocking.
- **R44:** where the diagnostics page's values come from.
- **R45–R53:** the focus indication bytes, the settings page's mode list, where the hub is created, the 64 KiB cap before decoding, F2 telling the phone, autorepeat, screen renders for review, and the video tier in the session config.

### Tests
- The Rust tests run in Docker (`bash tools/ci.sh`). New in M3: the settings file (bad files, ranges, atomic save), the hub, the sensor pushes, the navigation and media status channels against hostile payloads, the metadata snapshot, the logger (env_logger's exact format, the ring, rotation, never blocking), the home, settings and diagnostics pages, input routing, the key map, and the display mode choice.
- End to end, with the TLS fake phone: the phone opens the sensors, navigation and media status; its next turn and song reach the metadata, a night toggle reaches it as a sensor batch, its native focus request is answered native, and the Android Auto button's projected message reaches it (`fake_phone_g5_round_trip`).
- `#[ignore]`d: `render_screens_to_png` draws Home (with and without a phone), Settings and Diagnostics at 800x480 and 1920x1080 with the real software renderer, into PNGs under `$ONEAUTO_RENDER_DIR` (R52).

### Next
**M4:** boot tuning on Pi OS Lite, a read-only root and power-cut safety.

## v0.3.0 (M2) — 28 November 2026

The third milestone: touch and mouse input to the phone, with a mouse cursor on the KMS cursor plane; the phone's media, guidance and system audio, mixed in-process with guidance ducking the music, through ALSA to the HDMI monitor; and a USB microphone for the voice assistant. It also fixes M1's residuals. Plan: the m2 plan. Protocol notes: `docs/protocol/input-audio-and-focus.md`. Decisions: docs/design/adr/.

**Status: code complete, hardware verification pending.** Nothing in M2 has run on the Pi or against a phone yet, and neither has M1. Every test that needs the hardware (the cursor plane, audio and ducking, the microphone, mouse and touch, click to photon for G4, and the boot time again for G1) is a step in the hardware test plan, items 9 to 14, with its command and the expected output. The open protocol questions for that run are in `docs/protocol/input-audio-and-focus.md` §10.

### Added
- **`aa-proto`:** the audio, microphone, input and voice-session messages of `docs/protocol/input-audio-and-focus.md`, with byte-literal wire tests.
- **`aa-channels`:**
  - The media (4), speech (5) and system (6) audio channels, and the microphone channel (9). Phones below 5.0 get one ack per media message.
  - The input channel (8) sized to the phone's content area, touch messages, and the key-binding reply (R34).
  - Projection geometry: the content area (the video tier minus its margins), and screen pixels mapped to touch coordinates.
- **`aa-session`:** audio and microphone events, `Session::is_open`, an answer (a loss) to an undecodable audio-focus request, and voice-session lines in the log.
- **`aa-transport`:** a 10 ms USB read timeout, so a touch waits about 10 ms at most for an idle read (R20).
- **`oneauto`:**
  - The session outbox (R20): the input and mic threads queue ready-made messages, and the session drains them on every loop pass. It sends only on channels the phone opened, and nothing from an old session reaches the next one.
  - `AudioSink`: the session's audio to the audio thread, bounded by count and by bytes (4 MiB), and never blocking the session.
  - The mixer (R18, R23): jitter buffers that start a stream at 40 ms and cap it at 250 ms, 16 kHz upsampled to 48 kHz, and media ducked to 30% while guidance or system audio plays, 100 ms down and 1000 ms up.
  - The audio thread: one ALSA playback PCM on `ONEAUTO_AUDIO_OUT` (48 kHz stereo). It opens at a session's first audio, retries every 5 s, and logs errors once a minute.
  - The microphone: 10 ms periods of 16 kHz mono from `ONEAUTO_MIC` or the first sound card that can capture, opened and closed as the phone asks and closed when the session ends. No mic data follows the answer to the phone's close.
  - Input: evdev touchscreens (multi-touch protocol B, 10 fingers) and mice (one finger), looked for every 2 s and mapped through the session's projection (R31). A press outside the content is dropped, a drag off it is clamped, and every press sent gets a release. After `SYN_DROPPED`, every pointer is lifted.
  - The mouse cursor on the KMS cursor plane (R22): an arrow, hidden 10 s after the last movement. The display tries it with a test commit when it opens. A position the driver rejects hides the pointer there, without losing a frame or reopening the display.
  - The video plane is cropped to the phone's content area, so its UI fills the screen (R19). The session config takes the real display size (R21).
  - Audio, mic and input start after the display's first commit, or after 3 s without one (G1). The phone search doesn't wait.
- **`system/`:** `oneauto.service` gets device access to ALSA and input devices (`DeviceAllow=char-alsa`, `char-input`) and `ONEAUTO_AUDIO_OUT=hdmi:CARD=vc4hdmi0,DEV=0`, the Pi's HDMI 0 port.
- **`image/`:** `libasound2-dev` and `alsa-utils` in the first-boot seed.

### Fixed (M1 residuals)
- `CarInfo` field numbers, and the video and input channel ids (3 and 8), now match LIVI (R17).
- The version exchange waits 60 s, for the phone's first-connect consent dialog; TLS keeps 10 s (R16).
- The pacer shows a single frame once it has waited a prebuffer timeout, so a still screen's one update isn't held back (R15). The decoder and restart state are cleared at a Stop (R16).

### Fixed in the final review (for a hardware run with no developer present)
- The log answers `docs/protocol/input-audio-and-focus.md` §10: each audio channel's start (with its session id) and stop, every audio focus request with our answer, the first 3 media messages per channel per session (size and timestamp), the phone's mic acks counted at each close, and the mixer's and the queue's drop counts at each session's end. Checklist items 10 and 11 list the exact lines.
- A busy ALSA device is logged as `busy (another program has it open?)` and retried, where the blocking open used to hang without a word. A device that won't run at exactly 48 kHz (output) or 16 kHz (mic) is an error, not wrong-speed audio.
- A thread's panic is logged as `<thread> thread panicked: <message> at <location>`. The audio, mic and input-scan threads restart themselves 1 s later, rather than taking the video down.
- The documented fallbacks can be switched on without a developer: `ONEAUTO_DUCK=focus` (LIVI's focus-type-3 ducking) and `ONEAUTO_MIC_CLOCK=wall` (wall-clock mic timestamps), each set in a drop-in given in the checklist.
- A press held when the phone opens the input channel is dropped until it lifts, so the phone never gets moves or an Up without the Down.
- The mic's commands go over a bounded channel, and the latest command always wins. `tools/deploy.sh` installs `libasound2-dev` and `alsa-utils` on a Pi seeded before M2.

### Rulings
In full in docs/design/adr/.
- **R17:** M1 errata: `CarInfo` renumbered 1–9, video on channel 3 and input on 8.
- **R18:** mixing is done in-process into one ALSA PCM, not through `dmix`.
- **R19:** the video plane's source rect is the content area, and touch space is the content area.
- **R20:** a session outbox, and a 10 ms USB read timeout for G4.
- **R21:** the session config takes the real display size, and 1920x1080 until it is known.
- **R22:** the mouse cursor is an ARGB arrow on the KMS cursor plane. The mouse works without it.
- **R23:** ducking ramps take 100 ms down and 1000 ms up, and the jitter buffers start at 40 ms and cap at 250 ms.
- **R24:** keyboard and rotary keys move to M3, and the input channel offers no keycodes.
- **R25–R30:** test-only corrections to the plan: the decoder restart-storm window, `to_touch` expectations from the real fit, mic flags 0x0b, the upsampling test's start threshold, the null PCM's unpaced timestamps, and the mouse starting at the screen centre.
- **R31:** the session's projection is the single source for the crop and for the touch mapping.
- **R32:** `SessionIo` carries the session's projection, outbox, audio and mic.
- **R33:** `tools/ci.sh` builds with line-table debug info and 6 link jobs, so the links fit in the 8 GB Docker VM.
- **R34:** the input channel answers a key-binding request with status 0.

### Tests
- The Rust tests run in Docker (`bash tools/ci.sh`). New in M2: the audio, mic and input channels against hostile payloads, the outbox, the mixer (stalls, bursts, ducking, upsampling), the audio thread and the mic on ALSA's null device, touch and mouse gestures from synthetic evdev events, and the projection geometry.
- End to end, with the TLS fake phone: media audio reaches the audio thread, and the mic and a touch reach the phone (`fake_phone_audio_mic_touch_round_trip`). A touch reaches the phone within 20 ms whether the link is idle or streaming continuously (`queued_message_reaches_the_phone_within_20ms`, `outbox_drains_while_the_phone_streams`).
- Pi-only, `#[ignore]`d and in the hardware test plan: `kms_pi cursor_moves` joins `decode_pi`, `kms_pi` and `ui_bench`.

### Next
**M3:** a settings file (TOML), the diagnostics page with the phone's metadata, and keyboard and rotary keys (R24).

## v0.2.0 (M1) — 27 November 2026

The second milestone: the Android Auto session over TLS, and the phone's H.264 video decoded in hardware, paced to the display's vblanks and shown on two KMS planes at native 1080p60, under a Slint UI with a splash and a "Connect your phone" screen. Plan: the m1 plan. Protocol notes: `docs/protocol/transport-and-session.md`.

**Status: code complete, hardware verification pending.** Nothing in M1 has run on the Pi or against a phone yet. Every test that needs the hardware (decoder, display, UI benchmark, the 5-minute video acceptance for G2 and G3, unplugging, and the boot time for G1) is a step in the hardware test plan, with its command and the expected output. The M0 boot-time baseline is still to be recorded too (checklist item 7).

### Added
- **`aa-proto`:** protobuf definitions for M1 (version, TLS, service discovery, channel open, AV setup and media, ping), with byte-literal wire tests.
- **`aa-session`:**
  - Per-channel message reassembly, with bounded memory.
  - A TLS client (rustls) with the head-unit certificate, carried inside `SslHandshake` messages.
  - A session with the control channel (service discovery, channel open, ping) and pluggable channel handlers.
- **`aa-channels`:** the video, sensor and input channels; the video channel offers 1080p60 H.264 and reports the config the phone accepted.
- **`aa-transport`:** a 500 ms USB read timeout, so the session can send pings while the phone is quiet, and a 2 s write timeout, so a phone that stops reading ends the session.
- **`oneauto`:**
  - The M1 session: version exchange and TLS (10 s each at most), service discovery, then the video events to a `VideoSink`.
  - A frame pacer: a FIFO jitter buffer with depth control and latency catch-up (rulings R8–R10), with G2 simulation tests.
  - A V4L2 H.264 decoder (`v4l2h264dec`) to NV12 dmabufs, that never blocks the session, and restarts with the cached codec config and frames since the last IDR (the frames once per IDR).
  - A KMS display on the first DRM card with a display connected: the connector's 60 Hz mode, the video on the primary plane and the UI on an overlay above it (ruling R13), or, if test commits show the driver rejects that, the video on an overlay above a black primary (R14); one atomic commit per vblank.
  - The UI: Slint's software renderer drawing into the display's UI buffer (splash, "Connect your phone", and a transparent projection screen).
  - The display thread, started before USB discovery so the splash comes first. It decodes, paces and commits, draws both UI buffers after a screen change, and turns the video off (with the pacer flushed first) when the video stops. It retries every 5 s when the display does not open (logging it once a minute), reopens it after 3 failed page flips in a row (a frame it cannot import is skipped instead), drops the decoder at a Stop and for 5 s when it fails again within 1 s of a restart, and logs `first frame on screen` (G1) and, once a minute, `video: shown … idle … (… % bad)` (G2), where vblanks with nothing new from the phone are idle, not repeats.
  - `PipelineSink`: a channel to the display thread, bounded by count and by bytes (32 MiB), that drops frames, never Start or Stop, and never blocks the session. `ONEAUTO_CAPTURE=1` also writes the stream to `/run/oneauto/capture.h264` for debugging.
- **`system/`:** `oneauto.service` gets `RuntimeDirectory=oneauto`, device access to DRM, V4L2 and dmabuf heaps (`DeviceAllow=char-drm`, `char-video4linux`, `char-dma_heap`), and `MemoryMax=512M`.
- **`image/`:** GStreamer and font packages in the first-boot seed.
- **`tools/`:** `ci.sh`, which runs the tests in a Debian Trixie arm64 Docker image (ruling R11).

### Tests
- The Rust tests run in Docker (`bash tools/ci.sh`): the protocol and session crates, the pacer simulations, the decoder against software stand-ins, the display's mode choice, the UI screens, the display thread's controller, and `PipelineSink`.
- Pi-only tests are `#[ignore]`d and listed in the hardware test plan: `decode_pi`, `kms_pi` and `ui_bench`.

### Next
**M2:** touch and mouse input, audio (media, guidance and system) through ALSA, and the microphone.

## v0.1.0 (M0) — 27 November 2026

The first milestone of OneAuto, a from-scratch Android Auto head unit for the Raspberry Pi 4. Design: `docs/design/overview.md`. Plan: the m0 plan.

**Status: code complete, not hardware-verified.** Nothing has run on the Pi or against a phone yet. The 1080p60 feasibility check and the boot-time baseline (`docs/dev/boot-times.md`) are still to do, and so is the first USB session. The protocol constants are unconfirmed defaults (`docs/protocol/checked-values.md`).

### Added
- **`aa-session`:** the Android Auto frame codec (header, fragment total length, flags), with `MAX_MESSAGE` set to 8 MiB for untrusted input. Also a stream `FrameReader` that copes with frames split or joined across reads, and the version request and response messages.
- **`aa-transport`:**
  - Android Open Accessory (AOAP) rules: accessory IDs, hub skipping, GET_PROTOCOL parsing and the identification strings.
  - A USB link built on `nusb` 0.2. It switches the phone into accessory mode, retries during the udev window after the phone re-enumerates, and ends each write with a zero-length packet.
  - A probe cache, so non-phones aren't queried every second.
  - Errors whose log messages say what to fix.
- **`oneauto`:**
  - A service binary that logs `oneauto started N.NNs after boot`, sends the version hello and logs every frame from the phone.
  - It waits between rounds (1 s, or 5 s after a permission error), and recovers when the phone is unplugged.
- **`image/prepare-bootfs.sh`:**
  - A cloud-init seed for Raspberry Pi OS Lite (64-bit), with a developer user `dev` (SSH key only) and a `oneauto` service user.
  - US keyboard, SSH turned on, and the Pi 4 overclock (2.0 GHz CPU, 750 MHz GPU) with the CPU kept at full speed.
  - Optional Wi-Fi; the password is scrubbed from the boot partition after first boot.
- **`system/`:**
  - A hardened `oneauto.service`: unprivileged, no network address families, a closed device policy with USB only, no capabilities, and no start limit.
  - A udev rule for non-hub USB devices.
- **`tools/`:** `deploy.sh`, which builds on the Pi and installs the service, and `boot-report.sh`, which prints a `docs/dev/boot-times.md` row.

### Tests
- 25 Rust tests: framing, hostile and random input, AOAP rules, error mapping, the probe cache, zero-length packets, the session loop, unplugging, retry delays and logging.
- Shell checks for the boot-partition seed, the service unit and the udev rule, and a boot-report self-test.

### Next
**M1:** TLS, service discovery and the video channel, then H.264 video on a KMS plane at native 1080p60 with frame pacing. The first step is the hardware check M0 skipped.
