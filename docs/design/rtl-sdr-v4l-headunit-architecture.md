# System Architecture Specification: Single-Dongle RTL-SDR Blog V4L Automotive Headunit Integration

**Document Type:** Hardware & Software Architecture Blueprint  
**Target Platform:** Linux-based Automotive Headunit (ARM64 / x86_64)  
**Primary RF Hardware:** Single RTL-SDR Blog V4L (Rafael Micro R828S Tuner + RTL2832U ADC)  
**Design Philosophy:** Stack-agnostic process & architecture specification. The implementing AI agent must inspect the existing host OS, init system, audio server, UI framework, and IPC mechanisms before selecting concrete implementation libraries.

---

## 1. System Objectives & Physical Constraints

The objective is to integrate a **single RTL-SDR Blog V4L** USB receiver into an existing Linux automotive headunit to deliver multi-modal RF capabilities without duplicating hardware:
1. **Continuous Background Safety Telemetry:** Tire Pressure Monitoring System (TPMS) decoding (433.92 MHz / 315 MHz) with persistent state caching and low-pressure/high-temperature alerting.
2. **Broadcast Audio Entertainment:** Wideband FM (87.5–108 MHz) and AM/Shortwave (530 kHz–28.8 MHz via the V4L's integrated upconverter) routed into the headunit's native audio mixer.
3. **Situational Awareness Radars:** On-demand and periodic background snapshots of nearby aircraft (1090 MHz ADS-B) and marine vessels (161.975 / 162.025 MHz dual-channel AIS).
4. **Environmental & Spectrum Tools:** Opportunistic 433 MHz local weather sensor decoding, parked 137 MHz weather satellite pass capture (NOAA APT / Meteor LRPT), and real-time FFT spectrum/waterfall visualization.

### Hard Physical & RF Constraints
* **Single USB Exclusive Lock:** `librtlsdr` grants exclusive USB bulk-transfer access to one process at a time. Concurrent multi-band capture across distant frequencies is physically impossible on one dongle.
* **2.56 MHz Instantaneous Bandwidth:** The receiver can only observe a 2.56 MHz slice of spectrum at any instant. Frequencies within the same 2.56 MHz window (e.g., dual AIS channels at 161.975 MHz and 162.025 MHz, or TPMS + 433 MHz ISM weather sensors) can be decoded simultaneously by a single worker.
* **V4L Diplexer Architecture (No Triplexer):** Unlike the discontinued V4, the V4L uses a 2-path diplexer (HF vs. combined VHF/UHF). Because a single-dongle setup must also receive 88–108 MHz FM radio, **do not install an inline FM band-stop filter**. Instead, the software controller must enforce per-mode manual RF gain profiles (`AGC OFF`) to prevent urban FM broadcast overload.
* **R828S Driver Requirement:** Standard distro repositories may ship legacy `librtlsdr` builds lacking R828S tuner support. The agent must verify `librtlsdr >= v2.0.3` (from the official `rtlsdrblog` fork).

---

## 2. Hardware Integration Architecture

```
+-----------------------------------------------------------------------------------+
|                            VEHICLE RF & POWER ENVELOPE                            |
|                                                                                   |
|  [Wideband Roof/Glass Antenna]                                                    |
|    (500 kHz - 1.766 GHz)                                                          |
|             |                                                                     |
|       (50-Ohm Coax)                                                               |
|             v                                                                     |
|  +-----------------------+     +-----------------------------------------------+  |
|  |   RTL-SDR Blog V4L    |     |        Automotive 12V -> 5V/3A+ Buck PSU       |  |
|  | - R828S + RTL2832U    |     | (Ignition-switched ACC + clean USB power rail)|  |
|  | - 1 PPM TCXO          |     +-----------------------+-----------------------+  |
|  | - 4.5V Bias Tee (off) |                             |                          |
|  +-----------+-----------+                             |                          |
|              | (Short Shielded USB Pigtail)            |                          |
|              v                                         v                          |
|  +-----------------------------------------------------------------------------+  |
|  |                    LINUX AUTOMOTIVE HEADUNIT SBC / COMPUTE                  |  |
|  |  - USB Host Port (250-270 mA continuous draw budget)                        |  |
|  |  - Kernel DVB driver blacklisted (dvb_usb_rtl28xxu)                         |  |
|  |  - Persistent udev rule (/dev/rtlsdr_v4l)                                   |  |
|  |  - Audio Output -> Vehicle Amplifier / DSP                                  |  |
|  |  - Touch Display + CAN/GPIO Ignition State                                  |  |
|  +-----------------------------------------------------------------------------+  |
+-----------------------------------------------------------------------------------+
```

### Hardware Requirements & Installation Rules
1. **Mechanical Isolation:** Connect the aluminum V4L enclosure to the headunit via a short, flexible, shielded USB extension pigtail (15–30 cm). Never plug the rigid dongle directly into a board-mounted USB port due to vehicle vibration and thermal stress.
2. **Thermal Envelope:** Mount the dongle away from windshield solar load and heater ducts, ensuring airflow across the aluminum heatsink case.
3. **Power Integrity:** Ensure the USB host port supplies a clean, ripple-free 5V rail capable of sustaining 300 mA continuous draw without voltage droop during engine cranking or peak CPU load.
4. **Antenna Interface:** Use a single wideband VHF/UHF whip or passive splitter connected to the factory roof antenna. Keep the V4L's software-controlled 4.5V bias tee **disabled (`OFF`)** by default unless explicitly powering a verified wideband LNA.

---

## 3. Software Architecture Overview

The software layer follows a **decoupled Control-Plane / Data-Plane architecture**:
* **SDR Arbiter Daemon (Control Plane):** A privileged background service that owns the USB device lifecycle, enforces mutual exclusion, executes state transitions, manages gain profiles, and schedules background telemetry sweeps.
* **Ephemeral Worker Processes (Data Plane):** Proven, standalone CLI decoders spawned on demand by the Arbiter (`rtl_433`, `rtl_fm`, `readsb`/`dump1090`, `AIS-catcher`, `satdump`, `rtl_power`). Only **one** worker may hold the USB handle at any time.
* **State Store & Event Bus:** A local persistence layer (for last-known TPMS tire values, radar caches, and radio presets) paired with an IPC bus (WebSocket / Unix Domain Socket / D-Bus / MQTT—to be chosen based on existing headunit conventions) feeding the UI.

```
+-----------------------------------------------------------------------------------+
|                        HEADUNIT UI LAYER (EXISTING STACK)                         |
|  [TPMS Widget]   [FM/AM Tuner]   [Flight/Vessel Map]   [Weather]   [Spectrum]     |
+--------+---------------+------------------+---------------+-------------+---------+
         |               |                  |               |             |
         +---------------+--------+---------+---------------+-------------+
                                  | (IPC: Commands & State Subscriptions)
                                  v
+-----------------------------------------------------------------------------------+
|                        SDR ARBITER DAEMON (CONTROL PLANE)                         |
|                                                                                   |
|  +-----------------------+  +-----------------------+  +-----------------------+  |
|  |  Priority & Mode FSM  |  |  Background Sweep     |  |  RF Profile & Gain    |  |
|  | (User > Safety > Idle)|  |  Scheduler            |  |  Lookup Table         |  |
|  +-----------+-----------+  +-----------+-----------+  +-----------+-----------+  |
|              |                          |                          |              |
|              +--------------------------+--------------------------+              |
|                                         | (Process Lifecycle: Spawn / SIGTERM)    |
|                                         v                                         |
|  +-----------------------------------------------------------------------------+  |
|  |                   EPHEMERAL WORKER POOL (1 ACTIVE AT A TIME)                |  |
|  |                                                                             |  |
|  |  [rtl_433]        [rtl_fm]         [readsb]      [AIS-catcher]   [satdump]  |  |
|  |  TPMS + Wx       FM/AM Audio      1090 ADS-B      162 MHz AIS    137 MHz    |  |
|  +------+----------------+----------------+---------------+-------------+------+  |
|         |                |                |               |             |         |
+---------|----------------|----------------|---------------|-------------|---------+
          | (JSON)         | (PCM Audio)    | (JSON)        | (NMEA/JSON) | (Files)
          v                v                v               v             v
+-------------------+ +-------------------+ +---------------------------------------+
|  Persistent State | | Headunit Audio    | | Local Radar & Imagery Cache           |
|  Store (TPMS/Wx)  | | Server (PipeWire/ | | (/run/sdr_cache/aircraft, vessels)    |
|                   | | PulseAudio/ALSA)  | |                                       |
+-------------------+ +-------------------+ +---------------------------------------+
```

---

## 4. Arbiter State Machine & Time-Slicing Process

Because only one worker can access the V4L at a time, the Arbiter implements a deterministic **Finite State Machine (FSM)** governed by priority rules and clean USB teardown delays.

### Priority Hierarchy
1. **Priority 1 — Active Foreground Interactive Mode:** User is actively viewing Flights, Vessels, Spectrum Analyzer, Satellite Capture, or actively listening to unmuted FM/AM Radio.
2. **Priority 2 — Safety-Critical TPMS Burst Check:** Triggered automatically on vehicle ignition/boot, upon manual user refresh, or via periodic interruption during extended radio playback.
3. **Priority 3 — Default Idle Background Mode (`IDLE_TPMS_WX`):** Continuous monitoring of 433.92 MHz (or 315 MHz) for TPMS packets and opportunistic 433 MHz weather sensors whenever no foreground view or audio stream is active.
4. **Priority 4 — Opportunistic Radar Heartbeat (`BG_RADAR_SWEEP`):** When in `IDLE_TPMS_WX` (radio muted/off and UI on home/navigation/TPMS screen), briefly pause TPMS every 3–5 minutes for a short sweep (e.g., 8 seconds of ADS-B, 8 seconds of AIS) to keep background map caches warm.

### Mode Transition & USB Teardown Protocol
Every transition from `Worker_A` to `Worker_B` MUST follow this exact sequence to prevent `libusb_claim_interface` errors:
1. **Emit Transition State:** Publish `status: SWITCHING` to the UI so controls briefly debounce.
2. **Graceful Termination:** Send `SIGTERM` to `Worker_A` and wait up to `500 ms` for process exit.
3. **Forced Fallback:** If `Worker_A` has not exited after `500 ms`, send `SIGKILL` and reap the zombie process.
4. **USB Settle Delay:** Sleep `200 ms` to guarantee the Linux kernel USB subsystem releases the bulk endpoint and resets tuner registers.
5. **Apply Mode RF Profile:** Load target center frequency, sample rate, manual RF gain, and PPM offset.
6. **Spawn `Worker_B`:** Launch the new worker process, attach stdout/stderr stream parsers, and publish `status: ACTIVE`.

### Handling TPMS Updates During Long FM/AM Radio Sessions
TPMS sensors transmit RF bursts approximately once every 30–60 seconds while tires are rotating. When the user is listening to FM/AM radio for an extended drive:
* **Non-Intrusive Policy:** Do **not** interrupt FM/AM audio every minute.
* **Opportunistic Hijack:** Immediately switch to `rtl_433` for a 45-second window whenever the user pauses/mutes radio audio, takes a Bluetooth phone call, or switches audio source to media/navigation.
* **Scheduled Safety Check:** If no opportunistic window occurs within 15–20 minutes of driving, execute a 35-second TPMS check (displaying a subtle *"Updating Tire Pressures..."* badge on the radio bar) and automatically resume the previous FM/AM station.

---

## 5. Functional Mode Specifications & RF Profiles

The implementing agent should configure each worker mode according to the following baseline parameters:

| Mode ID | Use Case | Center Frequency | Sample Rate | RF Gain Strategy (V4L) | Decoder & Output Interface |
| :--- | :--- | :--- | :--- | :--- | :--- |
| `TPMS_WX` | Tyre pressure + local 433 MHz weather stations | `433.92 MHz` *(or `315.0 MHz` per region)* | `250 kSPS` | Manual (`28–35 dB`), AGC OFF | `rtl_433 -F json` -> Parse JSON lines to State Store |
| `RADIO_FM` | Wideband FM Broadcast | `87.5–108.0 MHz` | `200 kSPS` (resample `48 kHz`) | Manual (`20–30 dB`), AGC OFF | `rtl_fm -M wbfm` -> Pipe PCM to system audio sink |
| `RADIO_AM` | Medium Wave AM / Shortwave | `530–1700 kHz` *(or HF up to `28.8 MHz`)* | `12 kSPS` (resample `48 kHz`) | Manual (`30–40 dB`), AGC OFF | `rtl_fm -M am` -> Pipe PCM to system audio sink *(Direct tuning; V4L handles upconversion automatically)* |
| `RADAR_ADSB` | Nearby Aircraft Tracking | `1090.0 MHz` | `2.0` or `2.4 MSPS` | Manual (`38–44 dB`), AGC OFF | `readsb` / `dump1090` -> Poll `aircraft.json` (`1 Hz`) |
| `RADAR_AIS` | Nearby Marine Vessels | `162.0 MHz` *(captures `161.975` & `162.025 MHz`)* | `250 kSPS` or `1.0 MSPS` | Manual (`32–38 dB`), AGC OFF | `AIS-catcher` -> Local UDP NMEA / HTTP JSON |
| `WX_SAT` | NOAA APT / Meteor LRPT Weather Satellites *(Parked)* | `137.10` / `137.62` / `137.90 MHz` | `1.024 MSPS` | Manual (`35–42 dB`), AGC OFF | `satdump` CLI -> Render image + telemetry to cache |
| `SPECTRUM` | Live Band Scanner / Waterfall | User-defined (`500 kHz – 1.766 GHz`) | `1.0–2.4 MSPS` | User-adjustable (`0–49.6 dB`) | FFT power bins (`rtl_power` / IQ stream) -> UI Canvas |

---

## 6. Data Persistence, Caching & UI Integration Contract

Because time-slicing means only one RF band is live at any moment, the headunit UI must **never** render empty or broken screens when a mode is inactive.

### Data Model & Freshness Metadata
Every cached entity stored in the local database/memory store must include a `last_updated_utc` timestamp and `source_mode` status:
* **TPMS Tire Records:** Map sensor hardware IDs to wheel positions (`FL`, `FR`, `RL`, `RR`, `SPARE`) during an initial pairing/learning workflow. Store `pressure_kpa` (convert to PSI/Bar in UI), `temperature_c`, `battery_ok`, and `last_updated_utc`. Trigger an immediate high-priority UI toast/audio alert if pressure drops below the configured threshold, regardless of active SDR mode.
* **Radar Entities (Aircraft & Vessels):** Display cached positions with an age indicator (e.g., *"Live"* vs. *"Cached 2m ago"*). Automatically expire stale targets older than 5 minutes.
* **Audio Routing:** Register the FM/AM audio pipeline as a first-class media stream in the headunit's existing audio manager (so steering-wheel volume keys, navigation voice ducking, and phone call muting work natively).

---

## 7. Implementation Roadmap for the Integrating AI Agent

When handing this specification to an AI coding agent on the target Linux headunit, instruct the agent to execute the following discovery-first workflow:

1. **Phase 1 — Host System Discovery:**
   * Inspect OS distribution, kernel version, CPU architecture, init system (`systemd`, `OpenRC`, etc.), audio stack (`PipeWire`, `PulseAudio`, `ALSA`), and existing headunit UI framework/IPC bus.
   * Check installed `librtlsdr` version; if `< 2.0.3` or missing R828S support, build and install the official `rtlsdrblog` driver fork and blacklist `dvb_usb_rtl28xxu`.
2. **Phase 2 — Hardware & udev Provisioning:**
   * Create a persistent `udev` rule matching the RTL-SDR Blog V4L USB VID/PID (`0bda:2838`) to grant non-root `plugdev` permissions and trigger the Arbiter service on hotplug.
3. **Phase 3 — Worker Binary Verification:**
   * Verify or build `rtl_433`, `rtl_fm` (from `librtlsdr`), `readsb` (or `dump1090`), `AIS-catcher`, and optionally `satdump`. Validate each binary in isolation against `/dev/rtlsdr_v4l`.
4. **Phase 4 — Arbiter Daemon & State Store:**
   * Implement the Arbiter FSM daemon in the host's primary backend language (e.g., Python, Go, Rust, or Node.js) with strict process lifecycle management (`SIGTERM` -> `SIGKILL` -> `200 ms` settle), persistent state storage (e.g., SQLite), and IPC endpoints matching the headunit UI.
5. **Phase 5 — Headunit UI Integration & Field Calibration:**
   * Build the headunit app views (TPMS Dashboard + Sensor Pairing, FM/AM Tuner with RDS/Presets, Combined Flight/Vessel Map, Weather & Waterfall) and calibrate per-band RF gain values for the vehicle's installed antenna.
