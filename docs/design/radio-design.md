# Radio design: one RTL-SDR, many jobs

Written 2026-12-01. The specification for OneAuto's radio work (roadmap M8 and tyre pressure). It adapts the
maintainer's two documents, `docs/design/rtl-sdr-v4l-headunit-architecture.md` and
`docs/research/rtl-sdr-antenna-coverage.md`, to OneAuto's architecture. Where this document and those
differ, this one says why.

Receiver: RTL-SDR Blog V4L (the maintainer's choice). **To verify when it arrives:** that the pinned driver fork
supports its tuner (`rtl_test` lists it and tunes 100 MHz, 433.92 MHz and 1090 MHz). Until then every figure
about the V4L here comes from the maintainer's documents, not from a measurement.

## 1. Goals, in priority order
1. Tyre pressure and temperature, with pairing and alerts.
2. FM radio that sounds like a car radio: stereo, RDS station name and text, presets, scan.
3. Free extras on the same airtime: 433 MHz weather sensors.
4. A spectrum view, which is also the calibration tool.
5. AM radio; aircraft and ships as map layers.
6. Not now: weather satellites; airband voice (see §9).

## 2. Constraints
- One dongle listens to one slice of spectrum (about 2.4 MHz) at a time, and one program holds it.
- Nothing radio-related runs before the first frame (boot tiers). Everything loads when first used.
- The decoders parse signals from anyone nearby: untrusted input. No privileges, no network, bounded parsing.
- The Pi 4 also decodes 1080p Android Auto: the radio's CPU cost must be measured on the Pi with projection running.

## 3. Architecture

```
 UI (Media › Radio, Drive tiles, Map layers, Settings › Devices)
        │  line protocol, as oneauto-obd and oneauto-sensors use
        ▼
 oneauto-radio  (own user `radio`; started by root's power helper on first use;
        │        access to the dongle's USB node only; no network; seccomp)
        ├── arbiter: modes, priorities, hand-over, status
        ├── in-process decoders: FM (stereo + RDS), AM, spectrum
        └── worker programs, one at a time: rtl_433 (tyres, weather sensors),
            an ADS-B decoder, an AIS decoder
        │
        ├─► channel store (values with their age)        → Drive tiles, alerts
        ├─► audio mixer, as one more stream               → ducking, calls, volume as for any source
        └─► target cache (aircraft, vessels, with age)    → map layers
```

Differences from the maintainer's architecture document, with reasons:
- **Unprivileged, not a privileged daemon.** It needs one USB device, nothing else.
- **No udev, systemd, PipeWire, SQLite, D-Bus or MQTT.** OneAuto has its own device rules (mdev), launcher,
  mixer, safe-file store and process links. The arbiter uses those.
- **FM, AM and spectrum are decoded in-process**, in Rust, from the raw samples. `rtl_fm` gives mono audio and
  no RDS; presets and station names need our own decoder. In-process modes also switch without stopping and
  starting a program.
- **`rtl_433` and the aircraft and ship decoders stay external programs**: mature, and not worth rewriting.
- **No satellite decoder** in the image: very large, and the simple APT satellites are believed switched off
  (to confirm).

Today's state: tyre support is being built inside `oneauto-sensors` in this arbiter shape (modes `Off` and
`Tyres`). When FM arrives it moves to `oneauto-radio`; the mode table, hand-over and status carry over.

## 4. Modes and profiles
Gains are settings found by calibration (§7); the maintainer's two documents give different figures, so the values
below are starting points only. AGC is always off.

| Mode | Frequency | Sample rate | Decoder | Output |
|---|---|---|---|---|
| Tyres + weather sensors | 433.92 MHz (315 MHz as a setting) | 250 k | `rtl_433 -F json` | channels |
| FM | 87.5–108 MHz | about 1 M, decimated | in-process | audio stream, RDS |
| AM | 530–1700 kHz | low | in-process | audio stream |
| Spectrum | chosen | up to 2.4 M | in-process FFT | UI |
| Aircraft | 1090 MHz | 2.0–2.4 M | `readsb` (package/readsb: RTL-SDR only, no --net) | target cache |
| Ships | 162.0 MHz (both channels) | 250 k–1 M | `AIS-catcher` (package/ais-catcher: no web or HTTP) | target cache |

## 5. Priorities and time-sharing
1. **Foreground:** radio being listened to, or a radio view the maintainer has open.
2. **Tyre check at natural gaps:** when the radio is paused or muted, a call starts, or the audio source
   changes to Android Auto or local media.
3. **Idle default:** tyres and weather sensors whenever the radio is not playing. Most driving is with Android
   Auto audio, so tyres are covered almost continuously.
4. **Background sweeps** (aircraft, ships): only while their map layer is on, a few seconds every few minutes.

During long FM listening the periodic tyre check is a **setting**: off, at gaps only (default), or a short
check every 20 minutes with a small "Updating tyre pressures…" note. The maintainer's document makes the periodic
check mandatory; a 35-second silence in the middle of a song is a high price, so it is a choice here.

Hand-over between external workers follows the maintainer's document: status `switching`, SIGTERM, up to 500 ms,
SIGKILL, 200 ms settle, apply the profile, spawn, status `active`. Between in-process modes it is a retune.

## 6. Data and freshness
- Every value has a time and a source; the UI shows fresh, stale (with its age) or "last known", never a zero.
- Tyre records: sensor ID → wheel (FL, FR, RL, RR, spare) from the pairing page; pressure, temperature,
  battery flag; last known values kept across restarts.
- A low-pressure alert goes through the existing three alert tiers regardless of the current mode.
- Aircraft and vessels: cached with an age; dropped after 5 minutes.
- **Tyre monitoring is advisory.** With one shared dongle a warning can be late. It is not a certified system.

## 7. Calibration wizard (Settings › Devices › Radio)
1. A sweep of 80–1100 MHz with the engine off, then idling: the noise floor and the strongest FM carriers.
2. Per-mode gain: step in 3 dB while counting good packets (tyres) or measuring signal-to-noise (FM), keep the best.
3. Frequency correction from a known FM station or the tyre sensors' carrier.
The results are saved as the per-mode settings of §4. The Pi, its screen and USB 3 are close noise sources:
this wizard is how their effect is seen.

## 8. Hardware
- **Antennas:** the stock roof mast for FM and AM; a 433 MHz whip on the rear parcel shelf for tyres and
  aircraft; joined by a VHF/UHF duplexer (split around 170/350 MHz), not a passive Y-piece. With the duplexer
  each band uses one antenna: below 170 MHz the roof mast, above 350 MHz the whip.
- **To verify on the car before buying adapters:** the antenna plug behind the 2016 radio (Motorola DIN or
  Fakra), and that the antenna lead carries no voltage with the ignition on.
- **AM** through a 50-ohm input from a short mast will be weak: expect to need an AM antenna amplifier.
- **Mounting:** on a short flexible lead, on the powered hub, away from the Pi's USB 3 ports, with ferrites.
- **Strongly recommended: a second, plain RTL-SDR for tyres.** It removes every sharing compromise: tyres are
  continuous, and the V4L is free for radio and maps. The arbiter treats it as a second device with one mode.
- **Tyre sensors must be 433 MHz RF, not Bluetooth**, and a protocol `rtl_433` decodes: confirm with one
  sensor before buying four.

## 9. Left out, and why
- **Airband voice:** not in the roadmap; whether listening is permitted in India without a licence is not
  established. Not built until the maintainer confirms.
- **Police, pager, phone and trunked radio decoding:** declined earlier; unchanged.
- **Weather satellites:** large software for a parked-only feature, and the APT satellites are believed off.

## 10. Phases
| Phase | Delivers | Needs |
|---|---|---|
| 1 | Tyres, pairing, alerts, weather sensors | the dongle; sensors confirmed decodable |
| 2 | FM with stereo and RDS, presets, scan, in Media's sources; spectrum and the calibration wizard | the FM decoder (about 3–5 agent-days) |
| 3 | AM | an AM amplifier if reception is weak |
| 3 | Aircraft and ships as layers | the offline map milestone |

## 11. To measure on the Pi
CPU of FM decoding during 1080p projection; hand-over times; tyre packet rate at each antenna position;
the noise floor with the screen and USB 3 devices on and off; audio latency of the FM stream through the mixer.

## 12. What else the dongle can do (reviewed 2026-12-01)
The sections above don't cover everything an RTL-SDR can receive. The rest, sorted by what is worth doing.

**Add to the plan (cheap once FM exists, useful in a car):**
| Feature | Notes |
|---|---|
| Clock from FM RDS (the CT time signal) | Free with RDS; a time source with no network and no GNSS. Sanity-checked like the others |
| Pause and rewind live radio; record a programme | A ring buffer of the decoded audio on the media partition |
| Station list by place | With GNSS: remember which stations were found where, and offer them on arrival |
| Shortwave broadcast bands | The AM decoder already covers them; add band presets. Needs the HF path and a suitable antenna |
| DRM digital radio | All India Radio transmits DRM on medium wave. Already in roadmap M8; needs a DRM decoder (large: OFDM and an AAC/xHE-AAC audio decoder, with codec licensing to check). After FM and AM |
| Radio health readout | Noise floor per band over time, in the Devices panel: shows a failing antenna lead or a new noise source |

**Hobby value: on the future roadmap (the maintainer's decision, 2026-12-01):**
weather balloons (radiosondes, about 400–406 MHz); amateur radio position beacons (APRS); amateur and
shortwave voice (needs SSB decoding); the space station's amateur transmissions; LoRa and other 433/865 MHz
telemetry; lightning static on the AM band.

**Not practical on this hardware:** GPS/NavIC reception by SDR (an inexpensive GNSS receiver does it properly);
direction finding and passive radar (need several synchronised receivers); DAB (not broadcast in India);
RDS-TMC traffic messages (not broadcast in India); reading toll or RFID tags (they need a transmitter).

**Emergency and off-grid receiving: on the future roadmap (the maintainer's decision, 2026-12-01).** The maintainer
lives in a remote, off-grid place and wants the unit to help in natural disasters. What serves that:
| Feature | What it gives in an emergency |
|---|---|
| A general-coverage receiver: AM, narrow FM and SSB, tuned by hand, with memory channels and a scan | One tool for every open voice service below |
| Disaster and public broadcast: All India Radio on FM, medium wave, shortwave and DRM | Official warnings and news when networks are down |
| Marine VHF, with the distress channel (16) first in the list | Coastal and river emergencies |
| Airband, with the emergency frequency (121.5 MHz) first in the list | Search-and-rescue activity |
| Amateur radio bands and emergency nets; APRS positions and messages | Volunteers carry disaster traffic when other links fail |
| Weather: balloons, 433 MHz stations, and the satellites still transmitting | Local conditions with no internet |
| Ships and aircraft positions (already planned) | Who is nearby |
| An "Emergency" page: these channels as one list, a scan, the clock, position, and recording to the drive | One screen to open when it matters |
Each of these is switched on by the maintainer, who is responsible for holding whatever licence the law requires
for receiving a given service where they live: the licence position in India for reception beyond broadcast
radio is **to be confirmed by the maintainer** before a service is enabled.
Receiving is half of it: the dongle cannot transmit. For calling for help or passing messages off-grid, the
roadmap adds two options beside it: a licence-free LoRa mesh messenger (Meshtastic-type, 865–867 MHz in India)
on USB or serial, and an amateur transceiver for a licensed operator.

**Not to be built:** mobile-phone and cordless-phone signals; pagers; decoding or following trunked or
encrypted police and emergency-service systems; other people's key fobs, alarms or meters. These are other
people's private or protected communications: intercepting them is unlawful in most places, and they carry
nothing that helps in a disaster (the open voice channels, broadcasts and amateur nets above are where the
useful information is). Other vehicles' tyre sensors are heard unavoidably while looking for the maintainer's
four: their IDs are shown only on the pairing page and never stored. The dongle only receives; nothing here
transmits.
