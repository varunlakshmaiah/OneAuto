// SPDX-License-Identifier: GPL-3.0-or-later
//! The radio arbiter (docs/design/radio-design.md §3 to §5): the one owner of the RTL-SDR. Moved here from oneauto-sensors
//! (where it had the modes `Off` and `Tyres`) when FM arrived; its teardown is unchanged. It runs exactly one worker
//! program at a time, and every change of worker follows the same sequence: "switching", SIGTERM, up to 500 ms for
//! the worker to exit, SIGKILL and reap if it has not, 200 ms for the kernel's USB side to let the bulk endpoint go,
//! then the next mode's profile and worker, and "active". Between two in-process modes (FM, AM, spectrum, the general
//! receiver) whose hardware profile is the same, it is a retune: no restart.
//!
//! The in-process modes' worker is `rtl_sdr`, which streams the dongle's raw 8-bit I/Q to our stdin: librtlsdr's C
//! stays out of this process, and a retune that leaves the sample window is a restart of that child (about 0.7 s).
//!
//! This is the plan, pure and tested; the engine (crate::engine) carries it out.

use std::time::{Duration, Instant};

/// The worker's grace after SIGTERM, and the USB settle after it is gone.
pub const TERM_WAIT: Duration = Duration::from_millis(500);
pub const SETTLE: Duration = Duration::from_millis(200);

/// FM's input rate: 4 x 228 kHz (the multiplex rate, 12 x 19 kHz, 96 x the RDS chip rate), inside the RTL2832U's
/// 0.9 to 3.2 MS/s.
pub const FM_RATE: u32 = 912_000;
/// AM, narrow FM and SSB: 5 x 48 kHz (the RTL2832U's low range is 225 to 300 kS/s).
pub const NARROW_RATE: u32 = 240_000;
/// The spectrum view, the scans and the calibration sweep: the widest rate the dongle streams without loss.
pub const SPECTRUM_RATE: u32 = 2_400_000;
/// A station is received at least this far, and at most `MAX_OFFSET`, from the hardware's centre (in rates): the
/// RTL2832U has a spike at DC. Inside that window a retune is digital (no restart).
pub const MIN_OFFSET: f64 = 0.10;
pub const MAX_OFFSET: f64 = 0.36;

/// The R820T/R828D tuners' gain steps in dB (the V4's R828D): a manual gain is one of these.
pub const GAINS: [f32; 29] = [0.0, 0.9, 1.4, 2.7, 3.7, 7.7, 8.7, 12.5, 14.4, 15.7, 16.6, 19.7, 20.7, 22.9, 25.4, 28.0, 29.7, 32.8, 33.8, 36.4, 37.2, 38.6, 40.2, 42.1, 43.4, 43.9, 44.5, 48.0, 49.6];

/// The step nearest `db`.
pub fn gain_step(db: f32) -> f32 {
    GAINS.iter().copied().min_by(|a, b| (a - db).abs().total_cmp(&(b - db).abs())).unwrap_or(32.8)
}

/// The general-coverage receiver's demodulators (docs/design/radio-design.md §12).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Demod {
    Am,
    /// Narrow FM: 12.5/25 kHz channels (marine VHF, amateur, weather).
    Nfm,
    Usb,
    Lsb,
}

impl Demod {
    pub const ALL: [Demod; 4] = [Demod::Am, Demod::Nfm, Demod::Usb, Demod::Lsb];
    pub fn name(self) -> &'static str {
        match self {
            Demod::Am => "am",
            Demod::Nfm => "nfm",
            Demod::Usb => "usb",
            Demod::Lsb => "lsb",
        }
    }
    pub fn by_name(s: &str) -> Option<Demod> {
        Demod::ALL.into_iter().find(|d| d.name() == s)
    }
}

/// What the dongle does. Gains and the frequency correction are the calibration's (§7): `Tuning`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Off,
    /// TPMS (and 433 MHz weather sensors) through rtl_433; 315 MHz where the region's sensors use it.
    Tyres { mhz315: bool },
    /// Broadcast FM, 87.5 to 108 MHz: in process, stereo and RDS.
    Fm { hz: u32 },
    /// Broadcast AM: medium wave (9 kHz steps in India) and the shortwave broadcast bands.
    Am { hz: u32 },
    /// The general-coverage receiver: AM, narrow FM or SSB at any frequency, tuned by hand.
    General { hz: u32, demod: Demod },
    /// The spectrum view, a scan's or the calibration's window.
    Spectrum { hz: u32 },
    /// ADS-B at 1090 MHz through an external decoder.
    Aircraft,
    /// AIS at 161.975 and 162.025 MHz through an external decoder.
    Ships,
    /// Digital Radio Mondiale on medium and short wave: a stub (CHANGELOG.md, "DRM").
    Drm { hz: u32 },
    /// APRS (AFSK 1200 on narrow FM, 144 to 146 MHz), decoded in process (crate::aprs); the audio is heard too.
    Aprs { hz: u32 },
    /// Radiosondes (RS41, 400 to 406 MHz), decoded in process (crate::sonde); no audio.
    Sonde { hz: u32 },
}

/// A mode's kind: what its gain setting is filed under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Tyres,
    Fm,
    Am,
    General,
    Spectrum,
    Aircraft,
    Ships,
}

impl Kind {
    pub const ALL: [Kind; 7] = [Kind::Tyres, Kind::Fm, Kind::Am, Kind::General, Kind::Spectrum, Kind::Aircraft, Kind::Ships];
    pub fn name(self) -> &'static str {
        match self {
            Kind::Tyres => "tyres",
            Kind::Fm => "fm",
            Kind::Am => "am",
            Kind::General => "gen",
            Kind::Spectrum => "spectrum",
            Kind::Aircraft => "aircraft",
            Kind::Ships => "ships",
        }
    }
    pub fn by_name(s: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.name() == s)
    }
    /// Starting points only (§4: the maintainer's two documents disagree); the calibration wizard finds the real ones.
    pub fn default_gain(self) -> f32 {
        match self {
            Kind::Tyres => 32.8,
            Kind::Fm => 28.0,
            Kind::Am => 40.2,
            Kind::General => 33.8,
            Kind::Spectrum => 28.0,
            Kind::Aircraft => 40.2,
            Kind::Ships => 38.6,
        }
    }
}

/// The calibration's results: a manual gain per kind (AGC is always off) and the frequency correction in ppm.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tuning {
    pub gains: [f32; 7],
    pub ppm: i32,
}

impl Default for Tuning {
    fn default() -> Self {
        Tuning { gains: Kind::ALL.map(Kind::default_gain), ppm: 0 }
    }
}

impl Tuning {
    pub fn gain(&self, k: Kind) -> f32 {
        self.gains[k as usize]
    }
}

/// A mode's RF profile: the hardware's centre frequency, sample rate, and a manual gain (AGC off).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Profile {
    pub hz: u32,
    pub rate: u32,
    pub gain_db: f32,
}

impl Profile {
    /// Whether `hz` can be received digitally inside this window (away from DC, inside the band edge).
    pub fn holds(&self, hz: u32) -> bool {
        let off = (f64::from(hz) - f64::from(self.hz)).abs() / f64::from(self.rate);
        (MIN_OFFSET..=MAX_OFFSET).contains(&off)
    }
}

pub const RTL_433: &str = "/usr/bin/rtl_433";
pub const RTL_SDR: &str = "/usr/bin/rtl_sdr";
/// readsb and AIS-catcher are Buildroot packages since 0.15.0 (buildroot/package); their command lines are unproven on the Pi.
pub const ADSB: &str = "/usr/bin/readsb";
pub const AIS: &str = "/usr/bin/AIS-catcher";
/// readsb writes its aircraft.json here (the radio's own run directory).
pub const ADSB_DIR: &str = "/run/oneauto-radio/adsb";

impl Mode {
    pub fn kind(self) -> Option<Kind> {
        Some(match self {
            Mode::Off => return None,
            Mode::Tyres { .. } => Kind::Tyres,
            Mode::Fm { .. } => Kind::Fm,
            Mode::Am { .. } | Mode::Drm { .. } => Kind::Am,
            // The hobby decoders use the general receiver's gain (one setting; the calibration does not know them).
            Mode::General { .. } | Mode::Aprs { .. } | Mode::Sonde { .. } => Kind::General,
            Mode::Spectrum { .. } => Kind::Spectrum,
            Mode::Aircraft => Kind::Aircraft,
            Mode::Ships => Kind::Ships,
        })
    }

    /// Decoded here from raw samples (rtl_sdr), not by an external decoder.
    pub fn in_process(self) -> bool {
        matches!(self, Mode::Fm { .. } | Mode::Am { .. } | Mode::General { .. } | Mode::Spectrum { .. } | Mode::Drm { .. } | Mode::Aprs { .. } | Mode::Sonde { .. })
    }

    /// The frequency listened to.
    pub fn hz(self) -> Option<u32> {
        match self {
            Mode::Fm { hz } | Mode::Am { hz } | Mode::General { hz, .. } | Mode::Spectrum { hz } | Mode::Drm { hz } | Mode::Aprs { hz } | Mode::Sonde { hz } => Some(hz),
            Mode::Tyres { mhz315 } => Some(if mhz315 { 315_000_000 } else { 433_920_000 }),
            Mode::Aircraft => Some(1_090_000_000),
            Mode::Ships => Some(162_000_000),
            Mode::Off => None,
        }
    }

    /// The same mode at another frequency (a digital retune or a new window).
    pub fn at(self, hz: u32) -> Mode {
        match self {
            Mode::Fm { .. } => Mode::Fm { hz },
            Mode::Am { .. } => Mode::Am { hz },
            Mode::General { demod, .. } => Mode::General { hz, demod },
            Mode::Spectrum { .. } => Mode::Spectrum { hz },
            Mode::Drm { .. } => Mode::Drm { hz },
            Mode::Aprs { .. } => Mode::Aprs { hz },
            Mode::Sonde { .. } => Mode::Sonde { hz },
            m => m,
        }
    }

    /// The §4 table. `now` is the window running (if any): an in-process mode keeps it while it holds the station, so
    /// seeking and presets nearby retune without a restart; otherwise the station sits a quarter of the rate above the
    /// centre.
    pub fn profile(self, t: &Tuning, now: Option<Profile>) -> Option<Profile> {
        let gain_db = t.gain(self.kind()?);
        let (hz, rate) = match self {
            Mode::Off => return None,
            Mode::Tyres { .. } => (self.hz()?, 250_000),
            Mode::Aircraft => (self.hz()?, SPECTRUM_RATE),
            Mode::Ships => (self.hz()?, 1_600_000),
            Mode::Spectrum { hz } => (hz, SPECTRUM_RATE),
            Mode::Fm { hz } | Mode::Am { hz } | Mode::General { hz, .. } | Mode::Drm { hz } | Mode::Aprs { hz } | Mode::Sonde { hz } => {
                let rate = if matches!(self, Mode::Fm { .. }) { FM_RATE } else { NARROW_RATE };
                if let Some(p) = now.filter(|p| p.rate == rate && p.gain_db == gain_db && p.holds(hz)) {
                    return Some(p);
                }
                (hz.saturating_sub(rate / 4).max(rate / 4), rate)
            }
        };
        Some(Profile { hz, rate, gain_db })
    }

    pub fn name(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Tyres { .. } => "tyres",
            Mode::Fm { .. } => "fm",
            Mode::Am { .. } => "am",
            Mode::General { .. } => "gen",
            Mode::Spectrum { .. } => "spectrum",
            Mode::Aircraft => "aircraft",
            Mode::Ships => "ships",
            Mode::Drm { .. } => "drm",
            Mode::Aprs { .. } => "aprs",
            Mode::Sonde { .. } => "sonde",
        }
    }

    /// The worker's command line. A numeric gain is a manual gain (AGC off); `-p` the correction in ppm.
    pub fn worker(self, p: &Profile, ppm: i32) -> Option<(&'static str, Vec<String>)> {
        let (hz, rate, gain, ppm) = (p.hz.to_string(), p.rate.to_string(), format!("{:.1}", p.gain_db), ppm.to_string());
        let (bin, args): (&'static str, Vec<&str>) = match self {
            Mode::Off => return None,
            Mode::Tyres { .. } => (RTL_433, vec!["-F", "json", "-M", "level", "-f", &hz, "-s", &rate, "-g", &gain, "-p", &ppm]),
            Mode::Aircraft => (ADSB, vec!["--device-type", "rtlsdr", "--gain", &gain, "--ppm", &ppm, "--write-json", ADSB_DIR, "--write-json-every", "1", "--quiet"]),
            Mode::Ships => (AIS, vec!["-d:0", "-gr", "TUNER", &gain, "RTLAGC", "off", "-p", &ppm, "-o", "1"]),
            _ => (RTL_SDR, vec!["-f", &hz, "-s", &rate, "-g", &gain, "-p", &ppm, "-"]),
        };
        Some((bin, args.into_iter().map(String::from).collect()))
    }

    /// The status line's text: the mode and its profile.
    pub fn describe(self, p: Option<&Profile>) -> String {
        match p {
            None => "radio off".into(),
            Some(p) => format!("{}: {:.3} MHz, {} kS/s, gain {:.1} dB (AGC off)", self.name(), f64::from(self.hz().unwrap_or(p.hz)) / 1e6, p.rate / 1000, p.gain_db),
        }
    }
}

/// One step of a change of mode.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Switching,
    Term,
    /// Wait for the worker's exit, at most this long.
    WaitExit(Duration),
    /// SIGKILL if it is still there, then reap it.
    KillReap,
    Settle(Duration),
    Spawn(&'static str, Vec<String>),
    /// The same worker keeps running: only the in-process receiver moves (a digital retune).
    Retune,
    Active,
    Off,
}

/// A worker's command line.
pub type Cmdline = (&'static str, Vec<String>);

/// From the worker running (its command line, if any) to `to`'s: the fixed sequence, or a retune when the command line
/// is the same.
pub fn switch(running: Option<&Cmdline>, to: Option<Cmdline>) -> Vec<Step> {
    if running.is_some() && running == to.as_ref() {
        return vec![Step::Retune, Step::Active];
    }
    let mut s = vec![Step::Switching];
    if running.is_some() {
        s.extend([Step::Term, Step::WaitExit(TERM_WAIT), Step::KillReap, Step::Settle(SETTLE)]);
    }
    match to {
        Some((bin, args)) => s.extend([Step::Spawn(bin, args), Step::Active]),
        None => s.push(Step::Off),
    }
    s
}

// --- §5: priorities and time-sharing ---

/// The tyre check while the radio is listened to (a setting).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TyreCheck {
    /// The dongle stays on the station while the radio is the source, even paused (un-pausing is instant).
    Off,
    /// The default: tyres whenever the radio is paused or muted, a call runs, or another source plays.
    #[default]
    Gaps,
    /// As Gaps, and a 35 s check every 20 minutes of listening, with "Updating tyre pressures...".
    Every20,
}

impl TyreCheck {
    pub const ALL: [TyreCheck; 3] = [TyreCheck::Off, TyreCheck::Gaps, TyreCheck::Every20];
    pub fn name(self) -> &'static str {
        match self {
            TyreCheck::Off => "off",
            TyreCheck::Gaps => "gaps",
            TyreCheck::Every20 => "20min",
        }
    }
    pub fn by_name(s: &str) -> Option<TyreCheck> {
        TyreCheck::ALL.into_iter().find(|c| c.name() == s)
    }
    pub fn label(self) -> &'static str {
        match self {
            TyreCheck::Off => "off",
            TyreCheck::Gaps => "at gaps only",
            TyreCheck::Every20 => "every 20 minutes",
        }
    }
}

pub const CHECK_EVERY: Duration = Duration::from_secs(20 * 60);
pub const CHECK_FOR: Duration = Duration::from_secs(35);
/// A map layer's background sweep: this long in every `SWEEP_EVERY`, each layer in turn.
pub const SWEEP_EVERY: Duration = Duration::from_secs(180);
pub const SWEEP_FOR: Duration = Duration::from_secs(15);
pub const CHECK_NOTE: &str = "Updating tyre pressures...";
/// DRM's stub: the mode tunes and measures the signal; the decoder is not built (CHANGELOG.md, "DRM").
pub const DRM_NOTE: &str = "DRM: Dream is not installed; the signal is measured only";
/// The decoder is installed but stopped (crashed, hung or gave unusable audio): re-tune to start it again.
pub const DRM_STOPPED: &str = "DRM: decoder stopped, signal measured only; re-tune to retry";

/// What OneAuto wants of the radio (its commands, crate::proto).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Wants {
    /// A radio view open (the spectrum, the calibration): the foreground.
    pub view: Option<Mode>,
    /// The radio is the audio source, tuned here.
    pub source: Option<Mode>,
    /// And it is heard: not paused or muted, no call.
    pub audible: bool,
    /// The tyres are added (`Some(mhz315)`).
    pub tyres: Option<bool>,
    /// The map layers on.
    pub aircraft: bool,
    pub ships: bool,
    pub check: TyreCheck,
}

/// §5's priorities, with the times they need.
#[derive(Clone, Debug)]
pub struct Policy {
    epoch: Instant,
    /// When the current stretch of listening began (the periodic check counts from it).
    listening: Option<Instant>,
}

impl Policy {
    pub fn new(now: Instant) -> Policy {
        Policy { epoch: now, listening: None }
    }

    /// The mode the dongle should be in now, and a note for the maintainer while it is away from what they listen to.
    pub fn choose(&mut self, w: &Wants, now: Instant) -> (Mode, Option<&'static str>) {
        // 1. The foreground: a radio view open.
        if let Some(v) = w.view {
            return (v, None);
        }
        let tyres = w.tyres.map(|mhz315| Mode::Tyres { mhz315 });
        if let Some(src) = w.source {
            if w.audible {
                let since = *self.listening.get_or_insert(now);
                if let (TyreCheck::Every20, Some(t)) = (w.check, tyres) {
                    let at = now.saturating_duration_since(since);
                    if at >= CHECK_EVERY + CHECK_FOR {
                        self.listening = Some(now);
                    } else if at >= CHECK_EVERY {
                        return (t, Some(CHECK_NOTE));
                    }
                }
                return (src, None);
            }
            // 2. A natural gap: paused, muted, a call.
            self.listening = None;
            return match (w.check, tyres) {
                (TyreCheck::Off, _) | (_, None) => (src, None),
                (_, Some(t)) => (t, None),
            };
        }
        self.listening = None;
        // 3. Idle: tyres; 4. the layers' sweeps.
        let layers: Vec<Mode> = [(w.aircraft, Mode::Aircraft), (w.ships, Mode::Ships)].into_iter().filter(|l| l.0).map(|l| l.1).collect();
        let t = now.saturating_duration_since(self.epoch);
        match (tyres, layers.len()) {
            (t0, 0) => (t0.unwrap_or(Mode::Off), None),
            (None, n) => (layers[(t.as_secs() / 60) as usize % n], None),
            (Some(t0), n) => {
                let i = ((t.as_secs() % SWEEP_EVERY.as_secs()) / SWEEP_FOR.as_secs()) as usize;
                (if i < n { layers[i] } else { t0 }, None)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn worker(m: Mode, t: &Tuning) -> Option<Cmdline> {
        m.worker(&m.profile(t, None)?, t.ppm)
    }

    #[test]
    fn every_switch_tears_down_then_settles_then_spawns() {
        let t = Tuning::default();
        let tyres = Mode::Tyres { mhz315: false };
        let fm = worker(Mode::Fm { hz: 98_300_000 }, &t);
        let plan = switch(fm.as_ref(), worker(tyres, &t));
        assert_eq!(&plan[..5], [Step::Switching, Step::Term, Step::WaitExit(Duration::from_millis(500)), Step::KillReap, Step::Settle(Duration::from_millis(200))]);
        assert_eq!(plan[5], Step::Spawn("/usr/bin/rtl_433", ["-F", "json", "-M", "level", "-f", "433920000", "-s", "250000", "-g", "32.8", "-p", "0"].map(String::from).to_vec()));
        assert_eq!(plan[6], Step::Active);
        assert_eq!(switch(None, worker(tyres, &t))[1], Step::Spawn("/usr/bin/rtl_433", worker(tyres, &t).unwrap().1), "nothing to tear down");
        assert_eq!(switch(fm.as_ref(), None).last(), Some(&Step::Off));
        assert_eq!(Mode::Tyres { mhz315: true }.profile(&t, None).map(|p| p.hz), Some(315_000_000));
        assert_eq!(tyres.describe(tyres.profile(&t, None).as_ref()), "tyres: 433.920 MHz, 250 kS/s, gain 32.8 dB (AGC off)");
    }

    #[test]
    fn a_station_inside_the_window_is_a_retune_not_a_restart() {
        let t = Tuning::default();
        let a = Mode::Fm { hz: 98_300_000 };
        let p = a.profile(&t, None).unwrap();
        assert_eq!((p.hz, p.rate), (98_072_000, FM_RATE), "the station a quarter of the rate above the centre");
        let near = Mode::Fm { hz: 98_400_000 }.profile(&t, Some(p)).unwrap();
        assert_eq!(near, p, "100 kHz up stays in the window");
        let w = |m: Mode, now| m.worker(&m.profile(&t, now).unwrap(), 0);
        assert_eq!(switch(w(a, None).as_ref(), w(Mode::Fm { hz: 98_400_000 }, Some(p))), [Step::Retune, Step::Active]);
        let far = Mode::Fm { hz: 104_000_000 }.profile(&t, Some(p)).unwrap();
        assert_ne!(far.hz, p.hz, "far away: a new window");
        assert!(!p.holds(p.hz), "never at DC");
        let am = Mode::Am { hz: 1_035_000 }.profile(&t, None).unwrap();
        assert_eq!((am.hz, am.rate), (975_000, NARROW_RATE));
        assert_eq!(Mode::Am { hz: 30_000 }.profile(&t, None).unwrap().hz, 60_000, "never below zero");
        assert_eq!(gain_step(30.0), 29.7);
    }

    #[test]
    fn priorities_and_the_tyre_check() {
        let t0 = Instant::now();
        let fm = Mode::Fm { hz: 98_300_000 };
        let tyres = Mode::Tyres { mhz315: false };
        let mut p = Policy::new(t0);
        let mut w = Wants { tyres: Some(false), ..Wants::default() };
        assert_eq!(p.choose(&w, t0).0, tyres, "idle: tyres");
        w.source = Some(fm);
        w.audible = true;
        assert_eq!(p.choose(&w, t0).0, fm, "listening: the station");
        w.audible = false;
        assert_eq!(p.choose(&w, t0).0, tyres, "a gap (paused, muted, a call): tyres");
        w.check = TyreCheck::Off;
        assert_eq!(p.choose(&w, t0).0, fm, "check off: the station even paused");
        w.view = Some(Mode::Spectrum { hz: 100_000_000 });
        assert_eq!(p.choose(&w, t0).0, Mode::Spectrum { hz: 100_000_000 }, "a view open is the foreground");
        w.view = None;
        // Every 20 minutes: 35 s of tyres, with the note, then the station again for another 20 minutes.
        (w.check, w.audible) = (TyreCheck::Every20, true);
        let mut p = Policy::new(t0);
        let s = Duration::from_secs;
        assert_eq!(p.choose(&w, t0), (fm, None));
        assert_eq!(p.choose(&w, t0 + s(1199)), (fm, None));
        assert_eq!(p.choose(&w, t0 + s(1200)), (tyres, Some(CHECK_NOTE)));
        assert_eq!(p.choose(&w, t0 + s(1234)), (tyres, Some(CHECK_NOTE)));
        assert_eq!(p.choose(&w, t0 + s(1235)), (fm, None));
        assert_eq!(p.choose(&w, t0 + s(2400)), (fm, None), "the next check counts from the last");
        w.check = TyreCheck::Gaps;
        assert_eq!(p.choose(&w, t0 + s(5000)), (fm, None), "gaps only: never in the middle of a song");
        // The layers sweep a few seconds every few minutes beside the tyres, and take the dongle when there are none.
        let mut p = Policy::new(t0);
        let idle = Wants { tyres: Some(false), aircraft: true, ships: true, ..Wants::default() };
        assert_eq!(p.choose(&idle, t0).0, Mode::Aircraft);
        assert_eq!(p.choose(&idle, t0 + s(16)).0, Mode::Ships);
        assert_eq!(p.choose(&idle, t0 + s(31)).0, tyres);
        assert_eq!(p.choose(&idle, t0 + s(180)).0, Mode::Aircraft);
        let layers = Wants { aircraft: true, ..Wants::default() };
        assert_eq!(p.choose(&layers, t0 + s(100)).0, Mode::Aircraft);
        assert_eq!(p.choose(&Wants::default(), t0).0, Mode::Off);
    }
}
