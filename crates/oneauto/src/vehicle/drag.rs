// SPDX-License-Identifier: GPL-3.0-or-later
//! drag: Track day's standing-start timers, a pure state machine (no clock, no I/O: the caller feeds speed samples
//! with their times) and the saved results log. One run times both the speed target (100 km/h, 60 mph in imperial
//! units) and the quarter mile (402 m, integrating speed). Arming needs the car to stand still; a rolling start, a
//! simulated source or a source that drops out never gives a time.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::units::KM_PER_MI;

/// Below this the car is standing; arming needs it held for `HOLD`, and a run starts when it is left.
pub const STILL_KPH: f64 = 2.0;
pub const HOLD: f64 = 1.0;
/// The run's start: the first sample above this (the time is the last standing sample's).
pub const LAUNCH_KPH: f64 = 3.0;
/// A launch that has not reached `FALSE_KPH` after `FALSE_AFTER` s was a creep: the timer waits for a standstill again.
pub const FALSE_KPH: f64 = 10.0;
pub const FALSE_AFTER: f64 = 4.0;
/// Longest gap between samples inside a run, and the run's longest duration.
pub const GAP: f64 = 1.5;
pub const MAX_RUN: f64 = 60.0;
/// The quarter mile, metres.
pub const QUARTER_M: f64 = 402.0;
/// Results kept.
pub const CAP: usize = 50;
pub const LOG_PATH: &str = "/var/lib/oneauto/drag-runs.toml";

/// The speed target for the units in force: 100 km/h, or 60 mph.
pub fn target_kph(mph: bool) -> f64 {
    if mph { 60.0 * KM_PER_MI } else { 100.0 }
}

/// Where a speed came from: the car's (OBD-II or CAN) is preferred, else the GNSS's; a simulated one is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SpeedSrc {
    Car,
    Gps,
    Simulated,
}

impl SpeedSrc {
    pub fn name(self) -> &'static str {
        match self {
            SpeedSrc::Car => "car",
            SpeedSrc::Gps => "GNSS",
            SpeedSrc::Simulated => "simulated",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    Simulated,
    SourceLost,
    SourceChanged,
    Stopped,
    TooLong,
}

impl Why {
    pub fn text(self) -> &'static str {
        match self {
            Why::Simulated => "Simulated speed: no timing",
            Why::SourceLost => "Speed signal lost: run void",
            Why::SourceChanged => "Speed source changed: run void",
            Why::Stopped => "Stopped before the end: run void",
            Why::TooLong => "Run too long: void",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Run {
    pub target_kph: f64,
    /// Seconds to the target speed; none when the quarter mile came first.
    pub t_target: Option<f64>,
    pub t_quarter: f64,
    pub trap_kph: f64,
    pub src: SpeedSrc,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Phase {
    Idle,
    /// Waiting for the car to stand still (`since`: the first still sample of the current stretch).
    Arming { since: Option<f64> },
    /// Standing; `still_t` is the last standing sample's time.
    Armed { still_t: f64 },
    Running,
    Done(Run),
    Invalid(Why),
}

#[derive(Clone, Copy, Debug)]
struct Go {
    t0: f64,
    prev: (f64, f64),
    dist: f64,
    max: f64,
    t_target: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct Timer {
    pub phase: Phase,
    target: f64,
    src: SpeedSrc,
    go: Option<Go>,
    /// Creeps that sent the timer back to waiting for a standstill this arming.
    pub false_starts: u32,
}

impl Default for Timer {
    fn default() -> Self {
        Timer { phase: Phase::Idle, target: 100.0, src: SpeedSrc::Car, go: None, false_starts: 0 }
    }
}

impl Timer {
    /// Arms (from anywhere but a run in progress); the car must then stand still before it will time.
    pub fn arm(&mut self, target_kph: f64) {
        if self.phase != Phase::Running {
            (self.phase, self.target, self.go, self.false_starts) = (Phase::Arming { since: None }, target_kph, None, 0);
        }
    }

    pub fn cancel(&mut self) {
        (self.phase, self.go) = (Phase::Idle, None);
    }

    /// Arming, armed or running.
    pub fn active(&self) -> bool {
        matches!(self.phase, Phase::Arming { .. } | Phase::Armed { .. } | Phase::Running)
    }

    /// Seconds into the run at `t`.
    pub fn elapsed(&self, t: f64) -> Option<f64> {
        self.go.map(|g| (t - g.t0).max(0.0))
    }

    fn void(&mut self, why: Why) {
        (self.phase, self.go) = (Phase::Invalid(why), None);
    }

    /// One look at the speed at time `t` (seconds, any epoch, not going back): `Some((kph, source))`, or none when
    /// there is no fresh speed. Returns the run when this sample finished it.
    pub fn feed(&mut self, t: f64, speed: Option<(f64, SpeedSrc)>) -> Option<Run> {
        let Some((kph, src)) = speed.filter(|(k, _)| k.is_finite() && *k >= 0.0) else {
            match self.phase {
                Phase::Arming { .. } | Phase::Armed { .. } => self.phase = Phase::Arming { since: None },
                Phase::Running if self.go.is_some_and(|g| t - g.prev.0 > GAP) => self.void(Why::SourceLost),
                _ => {}
            }
            return None;
        };
        if !self.active() {
            return None;
        }
        if src == SpeedSrc::Simulated {
            self.void(Why::Simulated);
            return None;
        }
        if self.phase == Phase::Running && src != self.src {
            self.void(Why::SourceChanged);
            return None;
        }
        self.src = src;
        match self.phase {
            Phase::Arming { since } if kph < STILL_KPH => {
                let since = since.unwrap_or(t);
                self.phase = if t - since >= HOLD { Phase::Armed { still_t: t } } else { Phase::Arming { since: Some(since) } };
            }
            // Moving while arming (a rolling start): wait for it to stop.
            Phase::Arming { .. } => self.phase = Phase::Arming { since: None },
            Phase::Armed { .. } if kph < STILL_KPH => self.phase = Phase::Armed { still_t: t },
            Phase::Armed { still_t } if kph > LAUNCH_KPH => {
                self.phase = Phase::Running;
                self.go = Some(Go { t0: still_t, prev: (still_t, 0.0), dist: 0.0, max: 0.0, t_target: None });
                return self.run(t, kph);
            }
            Phase::Running => return self.run(t, kph),
            _ => {}
        }
        None
    }

    fn run(&mut self, t: f64, kph: f64) -> Option<Run> {
        let mut g = self.go?;
        let (pt, pk) = g.prev;
        let dt = t - pt;
        if dt > GAP {
            self.void(Why::SourceLost);
            return None;
        }
        if dt <= 0.0 {
            return None;
        }
        let at = |f: f64| pt + f * dt;
        let d = g.dist + (pk + kph) / 7.2 * dt;
        if g.t_target.is_none() && kph >= self.target && pk < self.target {
            g.t_target = Some(at((self.target - pk) / (kph - pk)) - g.t0);
        }
        if d >= QUARTER_M {
            let f = (QUARTER_M - g.dist) / (d - g.dist);
            let run = Run { target_kph: self.target, t_target: g.t_target, t_quarter: at(f) - g.t0, trap_kph: pk + f * (kph - pk), src: self.src };
            (self.phase, self.go) = (Phase::Done(run), None);
            return Some(run);
        }
        (g.prev, g.dist, g.max) = ((t, kph), d, g.max.max(kph));
        if t - g.t0 > MAX_RUN {
            self.void(Why::TooLong);
        } else if t - g.t0 > FALSE_AFTER && g.max < FALSE_KPH {
            self.false_starts += 1;
            (self.phase, self.go) = (Phase::Arming { since: None }, None);
        } else if kph < STILL_KPH && g.max >= FALSE_KPH {
            self.void(Why::Stopped);
        } else {
            self.go = Some(g);
        }
        None
    }
}

/// A saved run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Unix time.
    pub at: i64,
    /// The speed target was 60 mph, not 100 km/h.
    pub mph: bool,
    #[serde(default)]
    pub t_target: Option<f64>,
    pub t_quarter: f64,
    pub trap_kph: f64,
    pub src: SpeedSrc,
}

impl Entry {
    pub fn new(r: &Run, at: i64) -> Self {
        Entry { at, mph: (r.target_kph - 100.0).abs() > 1.0, t_target: r.t_target, t_quarter: r.t_quarter, trap_kph: r.trap_kph, src: r.src }
    }

    fn sane(&self) -> bool {
        let ok = |v: f64| v.is_finite() && v > 0.0 && v < 1000.0;
        ok(self.t_quarter) && ok(self.trap_kph) && self.t_target.is_none_or(ok) && self.src != SpeedSrc::Simulated
    }
}

/// The results, newest last, at most `CAP`; the best times are never the ones dropped.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Log {
    #[serde(default)]
    pub run: Vec<Entry>,
}

impl Log {
    /// The file's runs: untrusted, so a bad file is an empty log and a bad entry is skipped.
    pub fn parse(text: &str) -> Log {
        let mut l: Log = toml::from_str(text).unwrap_or_default();
        l.run.retain(Entry::sane);
        let extra = l.run.len().saturating_sub(CAP);
        l.run.drain(..extra);
        l
    }

    pub fn load(path: &Path) -> Log {
        crate::data::read_text(path, 64 * 1024).map(|t| Log::parse(&t)).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let text = toml::to_string(self).map_err(std::io::Error::other)?;
        crate::data::write_atomic(path, text.as_bytes())
    }

    pub fn best_target(&self, mph: bool) -> Option<f64> {
        self.run.iter().filter(|e| e.mph == mph).filter_map(|e| e.t_target).min_by(f64::total_cmp)
    }

    pub fn best_quarter(&self) -> Option<f64> {
        self.run.iter().map(|e| e.t_quarter).min_by(f64::total_cmp)
    }

    pub fn push(&mut self, e: Entry) {
        self.run.push(e);
        while self.run.len() > CAP {
            let (bq, b) = (self.best_quarter(), [self.best_target(false), self.best_target(true)]);
            let best = |e: &Entry| Some(e.t_quarter) == bq || (e.t_target.is_some() && e.t_target == b[usize::from(e.mph)]);
            // The oldest that is not a best goes (a log of nothing but bests drops its oldest).
            self.run.remove(self.run.iter().position(|e| !best(e)).unwrap_or(0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feeds `(t, kph)` samples from the car; returns the finished run.
    fn feed(t: &mut Timer, s: &[(f64, f64)]) -> Option<Run> {
        s.iter().filter_map(|&(at, k)| t.feed(at, Some((k, SpeedSrc::Car)))).last()
    }

    fn armed() -> Timer {
        let mut t = Timer::default();
        t.arm(100.0);
        feed(&mut t, &[(0.0, 0.0), (0.5, 0.0), (1.0, 0.0), (1.2, 0.0)]);
        assert!(matches!(t.phase, Phase::Armed { .. }), "{:?}", t.phase);
        t
    }

    /// A constant 4 m/s² launch from `t0`, sampled every 0.1 s, to `until` seconds.
    fn launch(t0: f64, until: f64) -> Vec<(f64, f64)> {
        (1..).map(|i| f64::from(i) * 0.1).take_while(|t| *t <= until).map(|t| (t0 + t, 4.0 * t * 3.6)).collect()
    }

    #[test]
    fn a_standing_start_gives_both_times() {
        let mut t = armed();
        // 4 m/s²: 100 km/h (27.78 m/s) at 6.94 s; 402 m at sqrt(2*402/4) = 14.18 s.
        let run = feed(&mut t, &launch(1.2, 20.0)).expect("finished");
        assert!((run.t_target.unwrap() - 6.94).abs() < 0.12, "{run:?}");
        assert!((run.t_quarter - 14.18).abs() < 0.2, "{run:?}");
        assert!((run.trap_kph - 4.0 * 14.18 * 3.6).abs() < 3.0);
        assert_eq!(t.phase, Phase::Done(run));
    }

    #[test]
    fn a_rolling_start_never_arms_or_times() {
        let mut t = Timer::default();
        t.arm(100.0);
        feed(&mut t, &[(0.0, 30.0), (1.0, 31.0), (2.0, 35.0), (3.0, 40.0), (4.0, 60.0)]);
        assert_eq!(t.phase, Phase::Arming { since: None });
        // A roll in the middle of the hold starts the hold again; a full second standing arms it.
        feed(&mut t, &[(5.0, 0.0), (5.5, 5.0), (6.0, 0.0), (6.9, 0.0)]);
        assert!(matches!(t.phase, Phase::Arming { .. }));
        feed(&mut t, &[(7.0, 0.0)]);
        assert!(matches!(t.phase, Phase::Armed { .. }));
        // An idle timer ignores speed altogether.
        let mut i = Timer::default();
        assert!(feed(&mut i, &launch(0.0, 20.0)).is_none() && i.phase == Phase::Idle);
    }

    #[test]
    fn a_false_start_waits_for_a_standstill() {
        let mut t = armed();
        let creep: Vec<_> = (1..=50).map(|i| (1.2 + f64::from(i) * 0.1, 6.0)).collect();
        feed(&mut t, &creep);
        assert!(matches!(t.phase, Phase::Arming { .. }) && t.false_starts == 1, "{:?}", t.phase);
        // Still creeping does not re-arm; standing still does, and a real launch afterwards times.
        feed(&mut t, &[(6.3, 6.0), (6.4, 0.0), (7.0, 0.0), (7.5, 0.0)]);
        assert!(matches!(t.phase, Phase::Armed { .. }), "{:?}", t.phase);
        assert!(feed(&mut t, &launch(7.5, 20.0)).is_some());
    }

    #[test]
    fn a_gps_dropout_voids_the_run() {
        let mut t = armed();
        feed(&mut t, &launch(1.2, 3.0));
        assert_eq!(t.phase, Phase::Running);
        assert!(t.feed(6.0, None).is_none());
        assert_eq!(t.phase, Phase::Invalid(Why::SourceLost));
        // A late sample after a gap voids it too, and nothing after that times.
        let mut t = armed();
        feed(&mut t, &launch(1.2, 3.0));
        feed(&mut t, &[(7.0, 80.0)]);
        assert_eq!(t.phase, Phase::Invalid(Why::SourceLost));
        assert!(feed(&mut t, &launch(7.0, 20.0)).is_none());
        // Dropping out while armed needs the standstill again.
        let mut t = armed();
        t.feed(3.0, None);
        assert_eq!(t.phase, Phase::Arming { since: None });
    }

    #[test]
    fn simulated_and_switched_sources_are_refused() {
        let mut t = Timer::default();
        t.arm(100.0);
        t.feed(0.0, Some((0.0, SpeedSrc::Simulated)));
        assert_eq!(t.phase, Phase::Invalid(Why::Simulated));
        let mut t = armed();
        feed(&mut t, &launch(1.2, 2.0));
        t.feed(3.3, Some((40.0, SpeedSrc::Gps)));
        assert_eq!(t.phase, Phase::Invalid(Why::SourceChanged));
        t.arm(100.0);
        assert!(matches!(t.phase, Phase::Arming { .. }));
        // A run in progress is not re-armed by accident; cancel ends it.
        let mut t = armed();
        feed(&mut t, &launch(1.2, 2.0));
        t.arm(60.0);
        assert_eq!(t.phase, Phase::Running);
        t.cancel();
        assert_eq!(t.phase, Phase::Idle);
    }

    #[test]
    fn stopping_mid_run_voids_it_and_a_slow_car_has_no_target_time() {
        let mut t = armed();
        feed(&mut t, &launch(1.2, 2.0));
        feed(&mut t, &[(3.4, 0.0)]);
        assert_eq!(t.phase, Phase::Invalid(Why::Stopped));
        // 2 m/s² to the quarter mile is 144 km/h at 20 s: a 150 km/h target is never reached.
        let mut t = Timer::default();
        t.arm(150.0);
        feed(&mut t, &[(0.0, 0.0), (1.0, 0.0), (1.1, 0.0)]);
        let s: Vec<_> = (1..=300).map(|i| (1.1 + f64::from(i) * 0.1, 2.0 * f64::from(i) * 0.1 * 3.6)).collect();
        assert_eq!(feed(&mut t, &s).unwrap().t_target, None);
    }

    #[test]
    fn the_target_follows_the_units() {
        assert_eq!(target_kph(false), 100.0);
        assert!((target_kph(true) - 96.56).abs() < 0.01);
    }

    fn entry(at: i64, tt: Option<f64>, tq: f64) -> Entry {
        Entry { at, mph: false, t_target: tt, t_quarter: tq, trap_kph: 150.0, src: SpeedSrc::Car }
    }

    #[test]
    fn the_log_is_bounded_keeps_its_bests_and_survives_the_file() {
        let mut l = Log::default();
        l.push(entry(1, Some(5.0), 13.0)); // the best of both, and the oldest
        for i in 0..CAP as i64 + 10 {
            l.push(entry(10 + i, Some(8.0 + i as f64 * 0.01), 15.0 + i as f64 * 0.01));
        }
        assert_eq!(l.run.len(), CAP);
        assert_eq!((l.best_target(false), l.best_quarter()), (Some(5.0), Some(13.0)));
        assert_eq!(l.run.last().unwrap().at, 10 + CAP as i64 + 9, "the newest is kept");
        assert_eq!(Log::parse(&toml::to_string(&l).unwrap()), l);
        let dir = std::env::temp_dir().join(format!("drag-log-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("runs.toml");
        l.save(&p).unwrap();
        assert_eq!(Log::load(&p), l);
        assert!(Log::load(&dir.join("none.toml")).run.is_empty());
        std::fs::remove_dir_all(&dir).ok();
        // A bad file or a bad entry is not trusted.
        assert!(Log::parse("not toml {{").run.is_empty());
        assert!(Log::parse("[[run]]\nat = 1\nmph = false\nt_quarter = -3.0\ntrap_kph = 1.0\nsrc = \"Car\"\n").run.is_empty());
    }
}
