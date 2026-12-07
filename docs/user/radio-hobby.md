# Hobby radio: what to buy and what works

Status (0.19.0): software complete in the radio process, tested with simulated signals only. The Hobby page
(Radio, Tools, Hobby) has a tab each for APRS, sondes, passes and DRM; Listen tunes the tab's mode and the two keys
next to it step the region, the sonde frequency (10 kHz a press, sondes sit on a 10 kHz raster; Settings' list jumps 0.5 MHz), DRM's frequency or the pass shown. Settings, Connections, Hobby radio
hold the APRS region (a custom frequency goes in settings.toml as `aprs_hz`), the sonde frequency, the TLE file and DRM
on or off. The Map's layer keys show APRS stations and radiosondes (with a trail). Nothing has been tried on a Pi or
with a real signal.

## One tuner

The RTL-SDR is one tuner. A mode switch stops the previous decoder first (about 0.7 s), tyre sensors take the dongle at
the gaps as before. Nothing here runs until you open a radio mode.

## Hardware by mode

| Mode | Frequency | Antenna | Notes |
|---|---|---|---|
| DRM30 (All India Radio) | medium wave 531 to 1602 kHz, shortwave bands | The RTL-SDR V4 receives HF directly (no upconverter needed); a long wire or an active loop away from the car's electrics, not the car's FM antenna | The decoder needs a signal 10 dB or more above the noise; AM-band noise from the car is the main problem. AIR's DRM services may be xHE-AAC, which Dream 2.1.1 does not decode (AAC-LC and older only). |
| APRS | 144.390 (Americas), 144.800 (Europe, Africa), 145.175 (Australia), 144.640 (Japan), 145.825 (the ISS, and India) | A quarter-wave whip or a 2 m dipole, vertical | The frequency is a setting with these presets. The ISS is audible only during passes (below), with a good antenna. Receive only: nothing is transmitted. |
| Radiosondes (RS41) | 400 to 406 MHz (about 403 MHz in India; IMD flies several types) | A 70 cm quarter-wave or a discone, outdoors | Only Vaisala RS41 is decoded. RS92, DFM, M10 and IMD's own sondes are not. Bias tee off. |
| Satellite passes | none (prediction only) | none | Needs `tle/*.txt` on the media partition and a GNSS fix; see below. |

Bias tee: leave it off for all of these unless your antenna is an active one that needs it (it is a setting of the
dongle, not of OneAuto). The V4's HF input is automatic below 28 MHz.

## Satellite passes

Put one or more `.txt` files of two- or three-line element sets, as CelesTrak publishes them, in a folder named `tle` on
the media partition from your laptop (for example `tle/weather.txt`; at most 256 KB a file, 200 satellites in all). The
Settings row chooses all files (auto) or one. The unit needs a GNSS fix and a clock set by GNSS, an RTC, the network or a
phone: the saved time of the last run is not trusted, and the page says so. Elements older than about two weeks drift: refresh them now and
then. The unit predicts the next passes for its GNSS position and clock with SGP4, offline. Deep-space satellites
(period over 225 minutes) are skipped.

## Lightning

Not implemented. An RTL-SDR cannot receive the VLF/LF sferics lightning detectors use (it starts near 500 kHz, and
the V4 down to about 10 kHz only through a noisy direct-sampling path); impulse noise on an AM or VHF channel is
indistinguishable from ignition and switching noise in a car. A detector that cannot tell them apart would be a fake.

## Troubleshooting

- "Dream is not installed; the signal is measured only": the image was built without the dream package.
- Nothing decodes: check the signal level on the Radio page; adjust the general gain; fit a proper antenna.
- Sondes: a decoded frame needs its CRC to pass; weak signals give "frames heard" above "decoded".
