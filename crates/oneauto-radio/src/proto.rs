// SPDX-License-Identifier: GPL-3.0-or-later
//! The radio process's line protocol, on the pattern of oneauto-sensors' (one connection, one line a message).
//!
//! OneAuto to the radio (`Cmd`, at most `CMD_MAX` bytes): what it wants (§5's inputs), the settings, and the
//! one-shot requests (seek, scan, calibrate, detect). Anything malformed or unknown is ignored.
//!
//! The radio to OneAuto (`Event`, at most `LINE` bytes): the tyre lines and statuses exactly as oneauto-sensors sent
//! them (`oneauto_sensors::chan::Line`: `tpms`, `@tpms`, `@radio`), and the radio's own: the mode, the signal, RDS,
//! scan results, spectrum rows, noise floors, calibration results and targets. OneAuto decodes them as untrusted:
//! bounded, printable text only, numbers in range, or `None`.
//!
//! The audio is not here: it is raw S16LE stereo 48 kHz on the process's second socket (`audio`).

use crate::arbiter::{Demod, Kind, Mode, TyreCheck};
use oneauto_sensors::chan::Line;

pub const CMD_MAX: usize = 128;
pub const LINE: usize = 400;
/// RDS radio text is at most 64 characters; a station name 8.
pub const TEXT_MAX: usize = 64;
/// A spectrum row: this many bins, one byte each (0 is -120 dBFS, 255 is +7.5, half a dB a step).
pub const BINS: usize = 128;

#[derive(Clone, Debug, PartialEq)]
pub enum Cmd {
    /// The tyres added (`use tpms` or `use tpms315`; `use` alone: none), as oneauto-sensors' word.
    Use { tyres: Option<bool> },
    /// The radio is the audio source, at this mode; `None`: another source.
    Source(Option<Mode>),
    /// The source is heard: not paused, muted or under a call.
    Audible(bool),
    /// A radio view open (spectrum, calibration): the foreground.
    View(Option<Mode>),
    Check(TyreCheck),
    Gain(Kind, f32),
    Ppm(i32),
    /// FM de-emphasis in µs: 50 (India, Europe) or 75 (the Americas).
    Deemph(u32),
    /// Seek up (true) or down from the source's frequency.
    Seek(bool),
    /// Scan the source's band and report every station (`found`, then `scanned`).
    Scan,
    Layers { aircraft: bool, ships: bool },
    /// The general receiver's squelch in dB above the noise floor (0: open).
    Squelch(f32),
    Calibrate,
    Detect,
}

fn mode_words(m: Option<Mode>) -> String {
    match m {
        None | Some(Mode::Off) => "off".into(),
        Some(Mode::General { hz, demod }) => format!("gen {hz} {}", demod.name()),
        Some(m) => match m.hz() {
            Some(hz) if m.in_process() => format!("{} {hz}", m.name()),
            _ => m.name().into(),
        },
    }
}

fn parse_mode(p: &mut std::str::SplitWhitespace) -> Option<Option<Mode>> {
    let name = p.next()?;
    let mut hz = || p.next()?.parse::<u32>().ok().filter(|h| (9_000..=1_766_000_000).contains(h));
    Some(Some(match name {
        "off" => return Some(None),
        "fm" => Mode::Fm { hz: hz()? },
        "am" => Mode::Am { hz: hz()? },
        "spectrum" => Mode::Spectrum { hz: hz()? },
        "drm" => Mode::Drm { hz: hz()? },
        "aprs" => Mode::Aprs { hz: hz()? },
        "sonde" => Mode::Sonde { hz: hz()? },
        "gen" => {
            let hz = hz()?;
            Mode::General { hz, demod: Demod::by_name(p.next()?)? }
        }
        _ => return None,
    }))
}

impl Cmd {
    pub fn encode(&self) -> String {
        match self {
            Cmd::Use { tyres } => match tyres {
                None => "use".into(),
                Some(false) => "use tpms".into(),
                Some(true) => "use tpms315".into(),
            },
            Cmd::Source(m) => format!("source {}", mode_words(*m)),
            Cmd::Audible(on) => format!("audible {}", u8::from(*on)),
            Cmd::View(m) => format!("view {}", mode_words(*m)),
            Cmd::Check(c) => format!("check {}", c.name()),
            Cmd::Gain(k, db) => format!("gain {} {db:.1}", k.name()),
            Cmd::Ppm(n) => format!("ppm {n}"),
            Cmd::Deemph(us) => format!("deemph {us}"),
            Cmd::Seek(up) => format!("seek {}", if *up { "up" } else { "down" }),
            Cmd::Scan => "scan".into(),
            Cmd::Layers { aircraft, ships } => ["layers", if *aircraft { " aircraft" } else { "" }, if *ships { " ships" } else { "" }].concat(),
            Cmd::Squelch(db) => format!("squelch {db:.1}"),
            Cmd::Calibrate => "calibrate".into(),
            Cmd::Detect => "detect".into(),
        }
    }

    pub fn decode(l: &str) -> Option<Cmd> {
        if l.len() > CMD_MAX || !l.bytes().all(|b| (0x20..0x7f).contains(&b)) {
            return None;
        }
        let mut p = l.split_whitespace();
        let c = match p.next()? {
            // oneauto-sensors' word, with its other devices among it: only the tyres are the radio's.
            "use" => {
                let w: Vec<&str> = p.by_ref().collect();
                Cmd::Use { tyres: if w.contains(&"tpms315") { Some(true) } else if w.contains(&"tpms") { Some(false) } else { None } }
            }
            "source" => Cmd::Source(parse_mode(&mut p)?),
            "view" => Cmd::View(parse_mode(&mut p)?),
            "audible" => Cmd::Audible(p.next()? == "1"),
            "check" => Cmd::Check(TyreCheck::by_name(p.next()?)?),
            "gain" => Cmd::Gain(Kind::by_name(p.next()?)?, p.next()?.parse::<f32>().ok().filter(|g| (0.0..=50.0).contains(g))?),
            "ppm" => Cmd::Ppm(p.next()?.parse::<i32>().ok().filter(|n| n.abs() <= 200)?),
            "deemph" => Cmd::Deemph(p.next()?.parse::<u32>().ok().filter(|u| [50, 75].contains(u))?),
            "seek" => Cmd::Seek(match p.next()? {
                "up" => true,
                "down" => false,
                _ => return None,
            }),
            "scan" => Cmd::Scan,
            "layers" => {
                let w: Vec<&str> = p.by_ref().collect();
                Cmd::Layers { aircraft: w.contains(&"aircraft"), ships: w.contains(&"ships") }
            }
            "squelch" => Cmd::Squelch(p.next()?.parse::<f32>().ok().filter(|d| (0.0..=60.0).contains(d))?),
            "calibrate" => Cmd::Calibrate,
            "detect" => Cmd::Detect,
            _ => return None,
        };
        p.next().is_none().then_some(c)
    }
}

/// Text from the air (RDS) or a decoder, made safe for a line: printable ASCII, others as '?', at most `max` chars.
pub fn clean(s: &str, max: usize) -> String {
    s.chars().take(max).map(|c| if (' '..='~').contains(&c) { c } else { '?' }).collect()
}

#[derive(Clone, Debug, PartialEq)]
pub enum Rds {
    /// The programme identification code.
    Pi(u16),
    /// The station name (programme service), 8 characters.
    Ps(String),
    /// The radio text, up to 64 characters.
    Rt(String),
    /// The programme type (0 to 31).
    Pty(u8),
    /// The clock time: UTC seconds since 1970, and the local offset in minutes.
    Ct(i64, i32),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// A tyre line or a status, as oneauto-sensors sent them.
    Sensor(Line),
    /// The mode now active, its frequency (0: none), and a note for the maintainer (the periodic tyre check's).
    Mode { name: String, hz: u32, note: String },
    /// The in-process receiver's signal: level in dBFS, signal-to-noise in dB, the stereo blend (0 mono, 100 stereo).
    Signal { hz: u32, level: f32, snr: f32, stereo: u8 },
    Rds(Rds),
    /// A station a scan or a seek found, and its level above the noise in dB.
    Found { hz: u32, db: f32 },
    /// A scan or a seek ended; how many found.
    Scanned(u32),
    /// One spectrum row: the centre, the span, `BINS` bins.
    Spectrum { hz: u32, span: u32, bins: Vec<u8> },
    /// The noise floor around `mhz` in dBFS (the radio health readout, the calibration sweep).
    Noise { mhz: u32, db: f32 },
    /// A calibration result: a kind's best gain and its score, or `ppm`.
    Cal { what: String, value: f32, score: f32 },
    /// An aircraft or a vessel heard (crate::targets: `ac ...`, `ship ...`).
    Target(crate::targets::Target),
    /// An APRS station heard (crate::aprs).
    Station(crate::aprs::Station),
    /// A radiosonde's position (crate::sonde).
    Sonde(crate::sonde::Fix),
    /// A hobby decoder's counters: frames whose start was heard, and those that decoded.
    Frames { heard: u32, ok: u32 },
    /// The DRM decoder's status screen, read (crate::drm).
    Drm(crate::drm::Status),
}

fn f(s: Option<&str>, lo: f32, hi: f32) -> Option<f32> {
    s?.parse::<f32>().ok().filter(|v| v.is_finite() && (lo..=hi).contains(v))
}

fn hz(s: Option<&str>) -> Option<u32> {
    s?.parse::<u32>().ok().filter(|h| *h <= 2_000_000_000)
}

impl Event {
    pub fn encode(&self) -> String {
        match self {
            Event::Sensor(l) => l.encode(),
            Event::Mode { name, hz, note } => format!("mode {name} {hz} {}", clean(note, TEXT_MAX)),
            Event::Signal { hz, level, snr, stereo } => format!("sig {hz} {level:.1} {snr:.1} {stereo}"),
            Event::Rds(r) => match r {
                Rds::Pi(pi) => format!("rds pi {pi:04x}"),
                Rds::Ps(s) => format!("rds ps {}", clean(s, 8)),
                Rds::Rt(s) => format!("rds rt {}", clean(s, TEXT_MAX)),
                Rds::Pty(n) => format!("rds pty {n}"),
                Rds::Ct(t, off) => format!("rds ct {t} {off}"),
            },
            Event::Found { hz, db } => format!("found {hz} {db:.1}"),
            Event::Scanned(n) => format!("scanned {n}"),
            Event::Spectrum { hz, span, bins } => {
                let hex: String = bins.iter().map(|b| format!("{b:02x}")).collect();
                format!("spec {hz} {span} {hex}")
            }
            Event::Noise { mhz, db } => format!("noise {mhz} {db:.1}"),
            Event::Cal { what, value, score } => format!("cal {what} {value:.1} {score:.1}"),
            Event::Target(t) => t.encode(),
            Event::Station(s) => {
                let o = |v: Option<f32>| v.map_or("-".to_string(), |v| format!("{v:.0}"));
                let c = clean(&s.comment, 43).replace(' ', "_");
                format!("aprs {} {:.5} {:.5} {}{} {} {} {}", s.call, s.lat, s.lon, s.symbol.0, s.symbol.1, o(s.course), o(s.speed_kt), if c.is_empty() { "-" } else { &c })
            }
            Event::Sonde(f) => format!("sonde {} {:.5} {:.5} {:.0} {:.1} {} {}", f.serial, f.lat, f.lon, f.alt_m, f.climb, f.frame, f.sats),
            Event::Frames { heard, ok } => format!("frames {heard} {ok}"),
            Event::Drm(s) => crate::drm::encode(s),
        }
    }

    pub fn decode(l: &str) -> Option<Event> {
        if l.len() > LINE || !l.bytes().all(|b| (0x20..0x7f).contains(&b)) {
            return None;
        }
        if l.starts_with('@') || l.starts_with("tpms ") {
            return Line::decode(l).map(Event::Sensor);
        }
        let (head, rest) = l.split_once(' ').unwrap_or((l, ""));
        let mut p = rest.split(' ');
        let e = match head {
            "mode" => {
                let mut q = rest.splitn(3, ' ');
                let name = q.next().filter(|n| crate::arbiter::Kind::by_name(n).is_some() || ["off", "drm", "aprs", "sonde"].contains(n))?.to_string();
                let hz = hz(q.next())?;
                return Some(Event::Mode { name, hz, note: clean(q.next().unwrap_or(""), TEXT_MAX) });
            }
            "sig" => Event::Signal { hz: hz(p.next())?, level: f(p.next(), -200.0, 50.0)?, snr: f(p.next(), -50.0, 150.0)?, stereo: p.next()?.parse::<u8>().ok().filter(|s| *s <= 100)? },
            "rds" => {
                let (what, text) = rest.split_once(' ')?;
                return Some(Event::Rds(match what {
                    "pi" => Rds::Pi(u16::from_str_radix(text, 16).ok().filter(|_| text.len() == 4)?),
                    "ps" if text.len() <= 8 && text.is_ascii() => Rds::Ps(text.into()),
                    "rt" if text.len() <= TEXT_MAX && text.is_ascii() => Rds::Rt(text.into()),
                    "pty" => Rds::Pty(text.parse::<u8>().ok().filter(|n| *n < 32)?),
                    "ct" => {
                        let (t, off) = text.split_once(' ')?;
                        Rds::Ct(t.parse::<i64>().ok().filter(|t| (0..=4_102_444_800).contains(t))?, off.parse::<i32>().ok().filter(|o| o.abs() <= 16 * 60)?)
                    }
                    _ => return None,
                }));
            }
            "found" => Event::Found { hz: hz(p.next())?, db: f(p.next(), -50.0, 150.0)? },
            "scanned" => Event::Scanned(p.next()?.parse::<u32>().ok().filter(|n| *n <= 1000)?),
            "spec" => {
                let (c, span, hex) = (hz(p.next())?, hz(p.next())?, p.next()?);
                if hex.len() != BINS * 2 {
                    return None;
                }
                let bins = (0..BINS).map(|i| u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok()).collect::<Option<Vec<u8>>>()?;
                Event::Spectrum { hz: c, span, bins }
            }
            "noise" => Event::Noise { mhz: p.next()?.parse::<u32>().ok().filter(|m| *m <= 2000)?, db: f(p.next(), -200.0, 50.0)? },
            "aprs" => {
                let call = p.next().filter(|c| (1..=9).contains(&c.len()) && c.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))?.to_string();
                let d = |s: Option<&str>, hi: f64| s?.parse::<f64>().ok().filter(|v| v.is_finite() && v.abs() <= hi);
                let (lat, lon) = (d(p.next(), 90.0)?, d(p.next(), 180.0)?);
                let sym: Vec<char> = p.next()?.chars().collect();
                let opt = |s: Option<&str>, hi: f32| -> Option<Option<f32>> {
                    match s? {
                        "-" => Some(None),
                        v => f(Some(v), 0.0, hi).map(Some),
                    }
                };
                let (course, speed_kt) = (opt(p.next(), 360.0)?, opt(p.next(), 2000.0)?);
                let comment = match p.next()? {
                    "-" => String::new(),
                    c => clean(&c.replace('_', " "), 43),
                };
                if sym.len() != 2 || !sym.iter().all(char::is_ascii_graphic) {
                    return None;
                }
                Event::Station(crate::aprs::Station { call, lat, lon, symbol: (sym[0], sym[1]), course, speed_kt, comment })
            }
            "sonde" => {
                let serial = p.next().filter(|c| (1..=8).contains(&c.len()) && c.bytes().all(|b| b.is_ascii_alphanumeric()))?.to_string();
                let d = |s: Option<&str>, lo: f64, hi: f64| s?.parse::<f64>().ok().filter(|v| v.is_finite() && (lo..=hi).contains(v));
                let (lat, lon) = (d(p.next(), -90.0, 90.0)?, d(p.next(), -180.0, 180.0)?);
                let (alt_m, climb) = (d(p.next(), -500.0, 60_000.0)?, d(p.next(), -500.0, 500.0)?);
                let (frame, sats) = (p.next()?.parse::<u16>().ok()?, p.next()?.parse::<u8>().ok()?);
                Event::Sonde(crate::sonde::Fix { serial, frame, lat, lon, alt_m, climb, sats })
            }
            "drm" => return crate::drm::decode(l).map(Event::Drm),
            "frames" => Event::Frames { heard: p.next()?.parse().ok()?, ok: p.next()?.parse().ok()? },
            "ac" | "ship" => return crate::targets::Target::decode(l).map(Event::Target),
            "cal" => Event::Cal { what: p.next().filter(|w| Kind::by_name(w).is_some() || *w == "ppm")?.into(), value: f(p.next(), -200.0, 200.0)?, score: f(p.next(), -1e6, 1e6)? },
            _ => return None,
        };
        p.next().is_none().then_some(e)
    }
}

/// dBFS to a spectrum byte and back.
pub fn bin_byte(db: f32) -> u8 {
    ((db + 120.0) * 2.0).round().clamp(0.0, 255.0) as u8
}
pub fn byte_db(b: u8) -> f32 {
    f32::from(b) / 2.0 - 120.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_round_trip_and_junk_is_refused() {
        for c in [
            Cmd::Use { tyres: Some(false) },
            Cmd::Use { tyres: Some(true) },
            Cmd::Use { tyres: None },
            Cmd::Source(Some(Mode::Fm { hz: 98_300_000 })),
            Cmd::Source(Some(Mode::General { hz: 156_800_000, demod: Demod::Nfm })),
            Cmd::Source(Some(Mode::Am { hz: 1_035_000 })),
            Cmd::Source(Some(Mode::Aprs { hz: 145_825_000 })),
            Cmd::Source(Some(Mode::Sonde { hz: 403_000_000 })),
            Cmd::Source(None),
            Cmd::View(Some(Mode::Spectrum { hz: 100_000_000 })),
            Cmd::Audible(true),
            Cmd::Check(TyreCheck::Every20),
            Cmd::Gain(Kind::Fm, 28.0),
            Cmd::Ppm(-3),
            Cmd::Deemph(75),
            Cmd::Seek(false),
            Cmd::Scan,
            Cmd::Layers { aircraft: true, ships: false },
            Cmd::Squelch(10.0),
            Cmd::Calibrate,
            Cmd::Detect,
        ] {
            assert_eq!(Cmd::decode(&c.encode()), Some(c.clone()), "{}", c.encode());
        }
        assert_eq!(Cmd::decode("use imu gnss tpms adc"), Some(Cmd::Use { tyres: Some(false) }), "the sensors' word");
        for bad in ["", "source fm", "source fm 5", "source gen 145000000 cw", "gain fm 99", "ppm 9999", "deemph 60", "seek sideways", "scan now", "nope", "source fm 98300000\t"] {
            assert_eq!(Cmd::decode(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn events_round_trip_and_junk_is_refused() {
        for e in [
            Event::Sensor(Line::Tpms { id: "Toyota-1c2d3e4f".into(), kpa: 224.1, temp_c: Some(31.0) }),
            Event::Sensor(Line::Status { sensor: "radio".into(), state: "active".into(), text: "fm: 98.300 MHz".into() }),
            Event::Mode { name: "tyres".into(), hz: 433_920_000, note: crate::arbiter::CHECK_NOTE.into() },
            Event::Signal { hz: 98_300_000, level: -31.5, snr: 24.0, stereo: 100 },
            Event::Rds(Rds::Pi(0x1234)),
            Event::Rds(Rds::Ps("RADIO 1 ".into())),
            Event::Rds(Rds::Rt("Now playing: a song".into())),
            Event::Rds(Rds::Pty(10)),
            Event::Rds(Rds::Ct(1_764_580_000, 330)),
            Event::Found { hz: 91_100_000, db: 31.5 },
            Event::Scanned(12),
            Event::Spectrum { hz: 100_000_000, span: 2_400_000, bins: (0..BINS).map(|i| i as u8).collect() },
            Event::Noise { mhz: 100, db: -42.0 },
            Event::Cal { what: "fm".into(), value: 28.0, score: 31.5 },
            Event::Cal { what: "ppm".into(), value: -2.0, score: 0.0 },
            Event::Station(crate::aprs::Station { call: "VU2ABC-9".into(), lat: 13.0827, lon: 80.2707, symbol: ('/', '>'), course: Some(90.0), speed_kt: None, comment: "Test 73".into() }),
            Event::Sonde(crate::sonde::Fix { serial: "T1234567".into(), frame: 7, lat: 13.0827, lon: 80.2707, alt_m: 12345.0, climb: -4.5, sats: 9 }),
            Event::Frames { heard: 5, ok: 3 },
            Event::Drm(crate::drm::Status { snr: Some(17.4), fac: true, sdc: true, msc: false, mode: "B / 10 kHz".into(), label: "AIR Delhi".into(), text: "News at nine".into(), codec: "EEP Audio 18.2 kbps".into() }),
            Event::Target(crate::targets::Target { kind: crate::targets::Kind::Vessel, id: "419000123".into(), name: "SAGAR DEEP".into(), lat: 9.96667, lon: 76.24167, alt_ft: None, speed_kt: Some(12.3), course: Some(87.5) }),
        ] {
            assert_eq!(Event::decode(&e.encode()), Some(e.clone()), "{}", e.encode());
        }
        for bad in ["", "sig 1 2", "sig 98300000 NaN 1 1", "rds pi 12", "rds ps TOOLONGNAME", "rds pty 40", "rds ct 1 9999", "spec 1 2 00", "mode nope 1 x", "found 1", "aprs a/b 1 1 // - - -", "aprs N0CALL 91 1 // - - -", "sonde TOOLONGSERIAL 1 1 1 1 1 1", "frames x", "@nope data x", "tpms a/b 1 -"] {
            assert_eq!(Event::decode(bad), None, "{bad:?}");
        }
        assert_eq!(clean("Café\u{1}", 8), "Caf??");
        assert_eq!(byte_db(bin_byte(-42.5)), -42.5);
    }
}
