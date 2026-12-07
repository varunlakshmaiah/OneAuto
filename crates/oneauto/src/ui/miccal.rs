// SPDX-License-Identifier: GPL-3.0-or-later
//! Settings › Sound › Phone calls › Calibrate microphone: the guided "tap and talk" step of `oneauto_dsp::mic_eq`. Start takes
//! the mic thread's tap (the raw periods, before any call clean-up or earlier correction), 8 seconds of the owner's voice are
//! collected while the page shows the level, then the octave-band corrections are measured and returned to be saved as
//! `call_mic_eq`. A capture that is too short, too quiet or clipped is refused with the reason `mic_eq` gives, and nothing is
//! changed. No thread of its own: the display thread polls it each frame while the page is open.

use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::time::{Duration, Instant};

use oneauto_dsp::{MicEqRefused, MicEqTarget, mic_eq_design, mic_eq_format, mic_eq_measure, mic_eq_parse};

/// The mic thread's rate (audio/mic.rs).
pub const RATE: u32 = 16_000;
/// How long the owner talks.
pub const SECONDS: usize = 8;
const TOTAL: usize = RATE as usize * SECONDS;
/// No period at all for this long after Start: there is no microphone.
const NO_MIC_AFTER: Duration = Duration::from_secs(3);
/// The mic thread looks for a missing microphone every second: its `missing` flag is stale before this.
const LOOKED: Duration = Duration::from_millis(1500);
/// The periods stop for this long mid-capture: it ends with what came (and is refused if that is too short).
const STALL: Duration = Duration::from_secs(2);
/// Octave band centres, for the text.
const BANDS: [&str; 7] = ["125 Hz", "250 Hz", "500 Hz", "1 kHz", "2 kHz", "4 kHz", "8 kHz"];

#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    Idle,
    Recording,
    /// Saved: the setting's new text (empty: the microphone needs no correction).
    Saved(String),
    Refused(MicEqRefused),
    NoMic,
    /// A call has the microphone.
    Busy,
}

/// What the page shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Page {
    pub status: String,
    pub hint: String,
    pub current: String,
    pub action: &'static str,
    /// 0 to 100 along the capture; -1 when none is running.
    pub percent: i32,
    /// The level meter, 0 to 100.
    pub level: i32,
    pub failed: bool,
    /// Whether Reset has anything to reset.
    pub reset_on: bool,
}

pub struct Cal {
    phase: Phase,
    buf: Vec<i16>,
    rx: Option<Receiver<Vec<i16>>>,
    started: Option<Instant>,
    last: Option<Instant>,
    level: f32,
    /// Gives the tap back (called once, whenever the capture ends).
    release: Option<Box<dyn FnOnce()>>,
}

impl Default for Cal {
    fn default() -> Self {
        Cal { phase: Phase::Idle, buf: Vec::new(), rx: None, started: None, last: None, level: 0.0, release: None }
    }
}

/// The meter's 0 to 100 for a period's peak: -60 dBFS to full scale.
fn meter(peak: u16) -> f32 {
    let db = 20.0 * (f32::from(peak.max(1)) / 32768.0).log10();
    ((db + 60.0) / 60.0 * 100.0).clamp(0.0, 100.0)
}

/// "125 Hz +2, 500 Hz -3": the nonzero corrections of a setting's text; "none" when flat.
pub fn describe(setting: &str) -> String {
    let Some(g) = mic_eq_parse(setting) else { return "none".into() };
    let v: Vec<String> = g.iter().zip(BANDS).filter(|(g, _)| **g != 0).map(|(g, b)| format!("{b} {g:+} dB")).collect();
    if v.is_empty() { "none (flat)".into() } else { v.join(", ") }
}

impl Cal {
    pub fn recording(&self) -> bool {
        self.phase == Phase::Recording
    }

    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    /// A page in a given phase without a capture (the render tests' states).
    pub fn set_phase_for_render(&mut self, p: Phase) {
        self.phase = p;
    }

    /// Start: `open` hands the mic thread the tap and says whether it was free (false: a call has it). `release` gives it back.
    pub fn start(&mut self, now: Instant, open: impl FnOnce(SyncSender<Vec<i16>>) -> bool, release: impl FnOnce() + 'static) {
        self.finish();
        let (tx, rx) = sync_channel(1000); // all 8 s of 10 ms periods, so a slow frame loses none
        if !open(tx) {
            self.phase = Phase::Busy;
            return;
        }
        (self.phase, self.rx, self.buf, self.level) = (Phase::Recording, Some(rx), Vec::with_capacity(TOTAL), 0.0);
        let release: Box<dyn FnOnce()> = Box::new(release);
        (self.started, self.last, self.release) = (Some(now), None, Some(release));
    }

    /// Cancel (Back, Cancel): nothing is saved.
    pub fn cancel(&mut self) {
        if self.recording() {
            self.phase = Phase::Idle;
        }
        self.finish();
    }

    fn finish(&mut self) {
        self.rx = None;
        self.level = 0.0;
        if let Some(r) = self.release.take() {
            r();
        }
    }

    /// One frame: takes the periods that came; at the end of the capture, the setting's new text to save. `missing`: the mic
    /// thread says no card can record.
    pub fn poll(&mut self, now: Instant, missing: bool) -> Option<String> {
        let rx = self.rx.as_ref().filter(|_| self.recording())?;
        loop {
            match rx.try_recv() {
                Ok(p) => {
                    self.last = Some(now);
                    let peak = p.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
                    self.level = meter(peak).max(self.level * 0.85);
                    let room = TOTAL - self.buf.len();
                    self.buf.extend_from_slice(&p[..p.len().min(room)]);
                    if self.buf.len() >= TOTAL {
                        break;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }
        let since = |t: Option<Instant>| t.map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
        // `missing` is the mic thread's last verdict: believed only once it has had a second to look again.
        if self.last.is_none() && ((missing && since(self.started) >= LOOKED) || since(self.started) >= NO_MIC_AFTER) {
            self.phase = Phase::NoMic;
            self.finish();
            return None;
        }
        if self.buf.len() < TOTAL && (self.last.is_none() || since(self.last) < STALL) {
            return None;
        }
        // Done (or the periods stopped): measure what there is.
        let out = match mic_eq_measure(&self.buf, RATE) {
            Err(r) => {
                self.phase = Phase::Refused(r);
                None
            }
            Ok(m) => {
                let text = mic_eq_format(&mic_eq_design(&m, MicEqTarget::Speech));
                self.phase = Phase::Saved(text.clone());
                Some(text)
            }
        };
        self.finish();
        out
    }

    /// The page for the setting's current text.
    pub fn page(&self, setting: &str) -> Page {
        let flat = mic_eq_parse(setting).is_none_or(|g| g.iter().all(|&v| v == 0));
        let mut p = Page { current: describe(setting), reset_on: !flat, percent: -1, level: self.level.round() as i32, action: "Start", ..Default::default() };
        match &self.phase {
            Phase::Idle => {
                p.status = "Ready".into();
                p.hint = "Press Start, then talk in your normal voice for 8 seconds, as on a call: read a few lines of this page aloud. Sit as you drive, with the music off. The corrections apply to every call from then on.".into();
            }
            Phase::Recording => {
                p.status = "Talk now".into();
                p.hint = "Keep talking until the time bar is full. The level bar should move well past the first third but never reach the end.".into();
                p.percent = (self.buf.len() * 100 / TOTAL) as i32;
                p.action = "Cancel";
            }
            Phase::Saved(t) => {
                p.status = if t.is_empty() { "No correction needed".into() } else { "Saved".into() };
                p.hint = if t.is_empty() {
                    "Your microphone is already close to a natural voice. Calls use it as it is.".into()
                } else {
                    format!("Calls now use: {}. Calibrate again whenever the microphone moves.", describe(t))
                };
                p.action = "Calibrate again";
            }
            Phase::Refused(r) => {
                p.status = "Nothing saved".into();
                p.hint = format!("The capture was {r}. The setting is unchanged.");
                p.failed = true;
                p.action = "Try again";
            }
            Phase::NoMic => {
                p.status = "No microphone".into();
                p.hint = "No sound card that can record was found. Plug in a USB sound card or microphone, then try again.".into();
                p.failed = true;
                p.action = "Try again";
            }
            Phase::Busy => {
                p.status = "A call is on".into();
                p.hint = "The microphone is in use. Calibrate after the call ends.".into();
                p.failed = true;
                p.action = "Try again";
            }
        }
        p
    }
}

impl Drop for Cal {
    fn drop(&mut self) {
        self.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    /// A capture's periods of 160 samples, fed through the tap as the mic thread would.
    fn feed(tx: &SyncSender<Vec<i16>>, pcm: &[i16]) {
        for p in pcm.chunks(160) {
            tx.try_send(p.to_vec()).unwrap();
        }
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> f64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 33) as f64 / (1u64 << 31) as f64) - 0.5
        }
    }

    /// Eight seconds of noise through a dull microphone (a one-pole low-pass), RMS about `rms`.
    fn dull(rms: f64) -> Vec<i16> {
        let mut r = Rng(11);
        let (mut lp, mut v) = (0.0, Vec::new());
        for _ in 0..TOTAL {
            lp += 0.35 * (r.next() - lp);
            v.push(lp);
        }
        let m = (v.iter().map(|x| x * x).sum::<f64>() / v.len() as f64).sqrt();
        v.iter().map(|x| (x / m * rms).clamp(-32768.0, 32767.0) as i16).collect()
    }

    type Tap = Rc<Cell<Option<SyncSender<Vec<i16>>>>>;

    fn started() -> (Cal, Tap, Rc<Cell<u32>>, Instant) {
        let (tap, released, t0) = (Rc::new(Cell::new(None)), Rc::new(Cell::new(0)), Instant::now());
        let (t, r) = (tap.clone(), released.clone());
        let mut c = Cal::default();
        c.start(t0, move |tx| { t.set(Some(tx)); true }, move || r.set(r.get() + 1));
        (c, tap, released, t0)
    }

    #[test]
    fn a_good_capture_is_measured_saved_and_gives_the_tap_back() {
        let (mut c, tap, released, t0) = started();
        let tx = tap.take().unwrap();
        assert_eq!(c.page("").action, "Cancel");
        // Half of it: the bar is half full, the meter moves, nothing is saved yet.
        let pcm = dull(3000.0);
        feed(&tx, &pcm[..TOTAL / 2]);
        assert_eq!(c.poll(t0 + Duration::from_secs(4), false), None);
        let p = c.page("");
        assert!((45..=55).contains(&p.percent) && p.level > 30, "{p:?}");
        feed(&tx, &pcm[TOTAL / 2..]);
        let text = c.poll(t0 + Duration::from_secs(8), false).expect("saved at the end");
        let want = mic_eq_format(&mic_eq_design(&mic_eq_measure(&pcm, RATE).unwrap(), MicEqTarget::Speech));
        assert_eq!(text, want, "what mic_eq says for this capture");
        assert!(mic_eq_parse(&text).is_some_and(|g| g.iter().any(|&v| v != 0)), "a real correction: {text}");
        assert_eq!(c.phase(), &Phase::Saved(text.clone()));
        assert_eq!(released.get(), 1, "the tap is given back");
        let p = c.page(&text);
        assert_eq!((p.status.as_str(), p.action, p.reset_on, p.failed), ("Saved", "Calibrate again", true, false));
        assert!(p.hint.contains("4 kHz") && p.current.contains("kHz"), "{p:?}");
    }

    #[test]
    fn quiet_clipped_and_short_captures_are_refused_with_mic_eqs_reason_and_save_nothing() {
        for (pcm, want) in [(dull(20.0), MicEqRefused::Quiet), (dull(60000.0), MicEqRefused::Clipped)] {
            let (mut c, tap, released, t0) = started();
            feed(&tap.take().unwrap(), &pcm);
            assert_eq!(c.poll(t0 + Duration::from_secs(8), false), None, "{want:?}");
            assert_eq!(c.phase(), &Phase::Refused(want));
            let p = c.page("0,0,0,0,0,3,3");
            assert!(p.failed && p.hint.contains(&want.to_string()) && p.hint.contains("unchanged"), "{p:?}");
            assert_eq!((p.action, p.current.as_str()), ("Try again", "4 kHz +3 dB, 8 kHz +3 dB"), "the old setting stays");
            assert_eq!(released.get(), 1);
        }
        // The periods stop after a second of voice: what came is too short.
        let (mut c, tap, _, t0) = started();
        feed(&tap.take().unwrap(), &dull(3000.0)[..16_000]);
        assert_eq!(c.poll(t0 + Duration::from_secs(1), false), None, "still waiting");
        assert_eq!(c.poll(t0 + Duration::from_secs(4), false), None);
        assert_eq!(c.phase(), &Phase::Refused(MicEqRefused::Short));
    }

    #[test]
    fn no_microphone_a_busy_one_and_cancel() {
        let (mut c, _tap, released, t0) = started();
        assert_eq!(c.poll(t0 + Duration::from_secs(1), false), None);
        assert!(c.recording(), "still waiting for the first period");
        assert_eq!(c.poll(t0 + Duration::from_secs(1), true), None);
        assert!(c.recording(), "a verdict older than the mic thread's last look is not believed yet");
        assert_eq!(c.poll(t0 + Duration::from_secs(2), true), None);
        assert_eq!(c.phase(), &Phase::NoMic, "the mic thread says no card records");
        assert_eq!(released.get(), 1);
        assert!(c.page("").failed);
        let (mut c, _tap, _r, t0) = started();
        c.poll(t0 + NO_MIC_AFTER, false);
        assert_eq!(c.phase(), &Phase::NoMic, "or nothing arrives for 3 s");
        // A call has the tap.
        let mut c = Cal::default();
        c.start(t0, |_| false, || panic!("never opened, nothing to give back"));
        assert_eq!(c.phase(), &Phase::Busy);
        assert_eq!(c.page("").status, "A call is on");
        // Cancel gives the tap back and saves nothing.
        let (mut c, tap, released, t0) = started();
        feed(&tap.take().unwrap(), &dull(3000.0)[..16_000]);
        c.poll(t0, false);
        c.cancel();
        assert_eq!((c.phase(), released.get()), (&Phase::Idle, 1));
        assert_eq!(c.poll(t0 + Duration::from_secs(9), false), None);
    }

    #[test]
    fn a_microphone_that_needs_nothing_says_so_and_the_text_is_plain() {
        assert_eq!(describe(""), "none (flat)");
        assert_eq!(describe("0,0,0,0,0,0,0"), "none (flat)");
        assert_eq!(describe("2,0,-3,0,0,0,0"), "125 Hz +2 dB, 500 Hz -3 dB");
        assert_eq!(describe("loud"), "none");
        let mut c = Cal::default();
        c.phase = Phase::Saved(String::new());
        let p = c.page("");
        assert_eq!((p.status.as_str(), p.reset_on), ("No correction needed", false));
        assert_eq!(Cal::default().page("").percent, -1);
    }

    #[test]
    fn the_meter_runs_from_minus_60_dbfs_to_full_scale() {
        assert_eq!(meter(0), 0.0);
        assert!(meter(33) < 1.0 && (meter(1000) - 49.5).abs() < 1.0);
        assert!(meter(32768) > 99.9 && meter(32767) > 99.9);
    }
}
