// SPDX-License-Identifier: GPL-3.0-or-later
//! The audio thread: the session's audio from an `AudioRx`, through the `Mixer`, out to ALSA. Local music plays at
//! the file's rate while no session is up (R150): a track at another rate drains the device and reopens it, and the
//! media clock follows the samples at the speaker (R151). The DSP stage (`oneauto_dsp`, tier 3) sits between the mixer
//! and the device only while its setting is on, from the first period played; off, nothing of it exists.

use std::ffi::{c_char, c_int};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};

use alsa::pcm::{Access, Format, HwParams, PCM};
use alsa::{Ctl, Direction, ValueOr};
use log::Level;
use rustix::io::Errno;

use super::mixer::{Duck, MixStats, Mixer};
use super::{AudioMsg, AudioRx, MediaClock, Stream};
use oneauto_dsp::{Dsp, DspSettings};
use crate::display::run::once_per;
use crate::settings::SettingsHub;

const RATE: u32 = 48_000;
/// 10 ms periods, 4 to the buffer.
const PERIODS: usize = 4;
const PERIOD_TIME: Duration = Duration::from_millis(10);
/// The rates local music may run the device at (R150).
pub const LOCAL_RATES: [u32; 6] = [44_100, 48_000, 88_200, 96_000, 176_400, 192_000];

/// A 10 ms period's frames at `rate`.
fn frames(rate: u32) -> usize {
    rate as usize / 100
}

/// R150: 48 kHz with a session up or no local music; else the file's own rate if the device takes it, else 48 kHz.
/// Empty `takes` (no device opened yet) tries the file's rate: a card that refuses it goes through `plughw:`, and its
/// probed rates decide from the next track on.
pub fn device_rate(session_up: bool, local: Option<u32>, takes: &[u32]) -> u32 {
    match local {
        Some(r) if !session_up && LOCAL_RATES.contains(&r) && (takes.is_empty() || takes.contains(&r)) => r,
        _ => RATE,
    }
}

/// What the audio thread shares with the media thread (R150): whether a session is up (set at `SessionStart` or the
/// phone's first audio, cleared at `EndSession`; the media thread may set it first), and the rates the device takes
/// (`LOCAL_RATES` its card passes with `test_rate`, probed at each open; empty before the first), and whether the DSP
/// stage is on the output. O-17: `moved` counts the times the output moved to another card under a stream (a DAC
/// unplugged or plugged in), for the media thread to check its track's rate against the new card's; `cards` lists a
/// test's sound cards in place of ALSA's.
#[derive(Clone, Default)]
pub struct OutShared {
    pub session_up: Arc<AtomicBool>,
    pub takes: Arc<Mutex<Vec<u32>>>,
    pub dsp: Arc<AtomicBool>,
    pub moved: Arc<AtomicU64>,
    pub cards: Option<Arc<dyn Fn() -> Vec<Card> + Send + Sync>>,
}

/// An open output: ALSA's, or a test's stand-in.
pub trait Pcm {
    /// Interleaved stereo at 32-bit scale (the mixer's); waits for room as a device does. `Ok(Some(e))`: `e`
    /// happened and the device was prepared again; `Err`: the device is gone.
    fn write(&mut self, samples: &[i32]) -> Result<Option<String>, Error>;
    /// Frames written and not yet played, if the device says.
    fn delay(&self) -> Option<i64>;
    /// Plays out what was written.
    fn drain(&mut self);
}

/// What an `Opener` opened: the output, and the rates its card takes.
pub struct Opened {
    pub pcm: Box<dyn Pcm>,
    pub takes: Vec<u32>,
}

/// Opens a target at a rate: `open` (ALSA), or a test's stand-in.
pub type Opener = Box<dyn FnMut(&Target, u32) -> Result<Opened, Error> + Send>;
/// How long until a device that did not open, or was lost again within it, is tried again.
const RETRY: Duration = Duration::from_secs(5);
/// O-17: how often the cards are looked at while a device plays.
const CARDS_EVERY: Duration = Duration::from_millis(500);
pub(super) const ERROR_EVERY: Duration = Duration::from_secs(60);

/// The output formats to try, widest first (R97): 16-bit Android Auto PCM goes out shifted up, bit-perfect.
const FORMATS: [Format; 4] = [Format::S32LE, Format::S24LE, Format::S243LE, Format::S16LE];

/// The diagnostics page's audio line (R97), set at each open. One audio thread per process.
pub static DIAG_LINE: Mutex<String> = Mutex::new(String::new());
/// The DSP stage is on the output: `status_line` says so.
static DSP_ON: AtomicBool = AtomicBool::new(false);
/// pre2: the open output has the External DSP profile: `status_line` says so.
static EXTERNAL: AtomicBool = AtomicBool::new(false);
/// pre2: the External DSP profile's fade from silence at every open, in frames at its 48 kHz: 300 ms.
const EXT_FADE: usize = RATE as usize * 3 / 10;

/// The audio line for the diagnostics page: `DIAG_LINE`, saying "DSP" in place of "bit-perfect" while the DSP runs,
/// and "to external DSP" on an External DSP output.
pub fn status_line() -> String {
    let line = DIAG_LINE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if EXTERNAL.load(Relaxed) {
        ext_line(&line)
    } else if DSP_ON.load(Relaxed) {
        dsp_line(&line)
    } else {
        line
    }
}

/// pre2: an External DSP output runs at 48 kHz, resampling anything else: never "bit-perfect".
pub const TO_EXTERNAL: &str = "to external DSP";

fn ext_line(line: &str) -> String {
    match line.strip_suffix("bit-perfect").or_else(|| line.strip_suffix("resampled")) {
        Some(head) => format!("{head}{TO_EXTERNAL}"),
        None => line.to_string(),
    }
}

/// pre2: `device` is a card (`hw:CARD=<id>,DEV=0`) with the External DSP profile (`ids`, the setting's).
fn is_ext(ids: &[String], device: &str) -> bool {
    device.strip_prefix("hw:CARD=").and_then(|d| d.strip_suffix(",DEV=0")).is_some_and(|id| ids.iter().any(|c| c == id))
}

fn dsp_line(line: &str) -> String {
    match line.strip_suffix("bit-perfect") {
        Some(head) => format!("{head}DSP"),
        None if line.is_empty() => String::new(),
        None => format!("{line}, DSP"),
    }
}

/// `ONEAUTO_AUDIO_OUT`, an ALSA device that overrides the `audio_out` setting (for debugging); empty if unset.
pub fn output_device() -> String {
    std::env::var("ONEAUTO_AUDIO_OUT").unwrap_or_default()
}

/// A sound card, as ALSA names it: its id ("vc4hdmi0"), driver ("USB-Audio") and name ("USB Audio Device"); pre2:
/// whether its device 0 plays and records.
#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub id: String,
    pub driver: String,
    pub name: String,
    pub play: bool,
    pub capture: bool,
}

/// The kinds of output, in `auto`'s order, with the `audio_out` word for each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// An I2S audio board the boot options turned on (docs/design/storage.md): the first choice in `auto`, set to 0 dB
    /// when it is opened (`board_unity`).
    Board,
    Usb,
    Hdmi,
    Jack,
}

impl Kind {
    fn of(c: &Card) -> Option<Kind> {
        match c.driver.as_str() {
            "USB-Audio" => Some(Kind::Usb),
            "vc4-hdmi" => Some(Kind::Hdmi),
            d if d.starts_with("bcm2835") && c.name.contains("Headphones") => Some(Kind::Jack),
            _ if oneauto_update::bootopts::is_board_card(&c.id, &c.driver, &c.name) => Some(Kind::Board),
            _ => None,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Kind::Board => "board",
            Kind::Usb => "usb",
            Kind::Hdmi => "hdmi",
            Kind::Jack => "jack",
        }
    }
}

/// R97: the cards to try for the `audio_out` setting, best first: "auto" lists every card it knows that plays, a USB
/// card (pre2: one that only plays, a DAC, before one that records too), then HDMI 0, then HDMI 1, then the headphone
/// jack; a kind lists its card only (or auto's first without one), which is retried as it is; pre2: "card:<id>" lists
/// that card first while it is plugged in, then auto's. Empty: no card we know.
pub fn pick_cards<'a>(cards: &'a [Card], setting: &str) -> Vec<(&'a Card, Kind)> {
    let saved = setting.strip_prefix("card:");
    let wanted = match setting {
        "usb" => Some(Kind::Usb),
        "hdmi" => Some(Kind::Hdmi),
        "headphones" => Some(Kind::Jack),
        _ => None,
    };
    let mut known: Vec<_> = cards.iter().filter(|c| c.play).filter_map(|c| Some((c, Kind::of(c)?))).collect();
    // HDMI 0 before 1 by id ("vc4hdmi0" < "vc4hdmi1"); otherwise ALSA's card order (the sort is stable).
    known.sort_by_key(|&(c, k)| (Some(c.id.as_str()) != saved, Some(k) != wanted, k, c.capture, if k == Kind::Hdmi { c.id.as_str() } else { "" }));
    if wanted.is_some() {
        known.truncate(1);
    }
    known
}

/// Every card ALSA has, in its order.
/// N-2: the trial's audio check (docs/design/ota-design.md D11): "ok" once an output the `audio_out` setting would play on
/// opens (or is busy: the output thread holds it open), "none" on a board with no sound card at all (QEMU); None while
/// none opens yet. Each open is non-blocking and let go at once.
pub fn probe(setting: &str) -> Option<&'static str> {
    let (env, cards) = (output_device(), cards());
    if env.is_empty() && cards.is_empty() {
        return Some("none");
    }
    let opens = |t: &Target| PCM::new(&t.device, Direction::Playback, true).map_or_else(|e| e.errno() == Errno::BUSY.raw_os_error(), |_| true);
    Target::choose(&env, setting, &cards).iter().any(opens).then_some("ok")
}

pub fn cards() -> Vec<Card> {
    let info = |card: alsa::Card| {
        let i = Ctl::from_card(&card, false).ok()?.card_info().ok()?;
        // Its device 0's streams as the kernel lists them: nothing is opened.
        let has = |dir: char| std::path::Path::new(&format!("/proc/asound/card{}/pcm0{dir}", card.get_index())).exists();
        Some(Card { id: i.get_id().ok()?.into(), driver: i.get_driver().ok()?.into(), name: i.get_name().ok()?.into(), play: has('p'), capture: has('c') })
    };
    alsa::card::Iter::new().filter_map(|c| info(c.ok()?)).collect()
}

/// Where to play: the ALSA device, and for the log and the diagnostics page its card's name and kind.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub device: String,
    pub name: String,
    pub kind: Option<Kind>,
}

impl Target {
    /// The devices to try, best first: `env` if set, else the setting's cards on `hw:` (R97), else "default".
    fn choose(env: &str, setting: &str, cards: &[Card]) -> Vec<Target> {
        let one = |d: &str| vec![Target { device: d.into(), name: d.into(), kind: None }];
        if !env.is_empty() {
            return one(env);
        }
        let picked = pick_cards(cards, setting);
        if picked.is_empty() {
            return one("default");
        }
        picked.into_iter().map(|(c, k)| Target { device: format!("hw:CARD={},DEV=0", c.id), name: c.name.clone(), kind: Some(k) }).collect()
    }

    /// The device to try when `hw:` refuses the rate or every format: vc4's HDMI takes IEC958 frames only, which
    /// alsa-lib's `hdmi:` builds; anything else goes through `plughw:`, which converts and resamples.
    /// `ONEAUTO_AUDIO_OUT`'s device is taken as it is: none.
    fn fallback(&self) -> Option<String> {
        let card = self.device.strip_prefix("hw:").filter(|_| self.kind.is_some())?;
        Some(if self.kind == Some(Kind::Hdmi) { format!("hdmi:{card}") } else { format!("plughw:{card}") })
    }
}

/// The diagnostics line: "audio: USB Audio Device (usb) 48000 Hz S32_LE bit-perfect".
fn diag_line(t: &Target, opened: &str, rate: u32, format: Format) -> String {
    let kind = t.kind.map_or("env", Kind::word);
    let how = if opened.starts_with("hw:") {
        "bit-perfect".to_string()
    } else if opened.starts_with("plughw:") {
        "resampled".to_string()
    } else {
        format!("via {opened}")
    };
    format!("audio: {} ({kind}) {rate} Hz {format} {how}", t.name)
}

/// Opens the first of `targets` that opens (I1: an HDMI port with no display refuses with ENODEV, a card can be
/// busy); each one before it that refused goes to `skip`. Returns its index, or the last one's error.
fn first_open<T>(targets: &[Target], mut open: impl FnMut(&Target) -> Result<T, Error>, mut skip: impl FnMut(&Target, &Error)) -> Result<(usize, T), Error> {
    let mut last: Error = "no device to try".into();
    for (i, t) in targets.iter().enumerate() {
        match open(t) {
            Ok(v) => return Ok((i, v)),
            Err(e) if i + 1 < targets.len() => skip(t, &e),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Interleaved samples at 32-bit scale (the mixer's) as `format`'s bytes: S32 as they are, S24 the top 24 bits,
/// S16 the top 16, each rounded to the nearest (not floored: no -0.5 LSB bias at volumes below 100%).
pub fn encode(format: Format, samples: &[i32], out: &mut Vec<u8>) {
    // `bits` dropped, rounded half up, held in range at the top.
    let round = |v: i32, bits: u32| ((i64::from(v) + (1 << (bits - 1))) >> bits).min(i64::from(i32::MAX >> bits)) as i32;
    out.clear();
    for &v in samples {
        match format {
            Format::S32LE => out.extend_from_slice(&v.to_le_bytes()),
            Format::S24LE => out.extend_from_slice(&round(v, 8).to_le_bytes()),
            Format::S243LE => out.extend_from_slice(&round(v, 8).to_le_bytes()[..3]),
            _ => out.extend_from_slice(&(round(v, 16) as i16).to_le_bytes()),
        }
    }
}

/// The audio thread. Opens a device at the session's first audio and returns once the session
/// side hangs up. The device is `device` (`ONEAUTO_AUDIO_OUT`) if not empty, else the `audio_out`
/// setting's card, chosen again at each open (R97), and the output volume follows the `volume` setting (R39).
pub fn run(rx: &AudioRx, device: &str, settings: Option<&SettingsHub>) {
    run_with(rx, device, settings, OutShared::default(), MediaClock::default(), Box::new(open))
}

/// `run`, sharing the session flag and the device's rates with the media thread, publishing the media clock, and
/// opening devices with `opener`.
pub fn run_with(rx: &AudioRx, device: &str, settings: Option<&SettingsHub>, shared: OutShared, clock: MediaClock, opener: Opener) {
    quiet_alsa();
    let duck = Duck::from_env(std::env::var("ONEAUTO_DUCK").ok().as_deref());
    log::info!("audio ducking: {}", match duck {
        Duck::Streams => "media at 30% while guidance or system audio plays",
        Duck::Focus => "ONEAUTO_DUCK=focus, media at 20% from a focus request of type 3 until the next request",
    });
    let (env, settings) = (device.to_string(), settings.cloned());
    let mut out = Out {
        device: env.clone(),
        env,
        settings,
        seen: None,
        mixer: Mixer::with_duck(duck),
        pcm: None,
        wanted: false,
        retry: Instant::now(),
        logged: None,
        skipped: Vec::new(),
        warned: Vec::new(),
        rate: RATE,
        cards_at: Instant::now(),
        listed: Vec::new(),
        fade: None,
        moving: false,
        lost_at: None,
        switch_to: None,
        held: Vec::new(),
        drop_local: false,
        shared,
        clock,
        opener,
        dsp: None,
        dsp_next: None,
        ext: false,
        ext_ids: Vec::new(),
        down: false,
    };
    out.follow_settings();
    out.mixer = out.mixer.renew(); // at the setting from the start, not ramping to it
    let mut period = vec![0i32; frames(192_000) * 2];
    loop {
        crate::health::AUDIO.beat();
        if out.pcm.is_none() {
            // No device: wait for the session, or for the next open while it has audio for us.
            let wait = if out.wanted { out.retry.saturating_duration_since(Instant::now()) } else { Duration::MAX };
            if wait == Duration::MAX {
                crate::health::AUDIO.idle(); // no audio to play, for as long as no session sends any
            }
            match rx.recv_timeout(wait) {
                Ok(m) => out.apply(m, rx),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            if out.wanted && Instant::now() >= out.retry {
                out.open();
            }
            continue;
        }
        loop {
            match rx.try_recv() {
                Ok(m) => out.apply(m, rx),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        out.play(&mut period);
        out.follow_cards(&mut period);
    }
}

struct Out {
    /// The device chosen for the open one, or the last one tried (`Target::device`).
    device: String,
    /// The device from the environment, which overrides the `audio_out` setting.
    env: String,
    settings: Option<SettingsHub>,
    /// The settings version the mixer's volume is from.
    seen: Option<u64>,
    mixer: Mixer,
    pcm: Option<Box<dyn Pcm>>,
    /// The session or local music has started or sent audio: keep a device open.
    wanted: bool,
    /// When a device that did not open, or was lost, may be tried again.
    retry: Instant,
    /// When an error was last logged.
    logged: Option<Instant>,
    /// The devices the last open skipped because they refused: not tried again at a stream start.
    skipped: Vec<String>,
    /// The devices whose skip has been logged this session.
    warned: Vec<String>,
    /// The device's rate (and the mixer's): 48 kHz, or local music's (R150).
    rate: u32,
    /// O-17: when the cards are looked at next, the devices they gave last time, the fade in from silence (the device
    /// is new under a stream: frames done, its length; pre2: at every External DSP open), the next open is a move (the
    /// device was lost), and when a device was last lost.
    cards_at: Instant,
    listed: Vec<String>,
    fade: Option<(usize, usize)>,
    moving: bool,
    lost_at: Option<Instant>,
    /// A local track at this rate waits for what is queued to play out, then the device reopens at it.
    switch_to: Option<u32>,
    /// Local messages that came after that track's start, applied once the device is at its rate.
    held: Vec<AudioMsg>,
    /// A local track asked for a rate other than 48 kHz with a session up: its samples are dropped until the next.
    drop_local: bool,
    shared: OutShared,
    clock: MediaClock,
    opener: Opener,
    /// The DSP stage, while it is on (tier 3).
    dsp: Option<Box<Dsp>>,
    /// The DSP setting and the volume, changed since the last period: taken at the next.
    dsp_next: Option<(DspSettings, u32)>,
    /// pre2: the open output has the External DSP profile; the cards that have it (the setting's); shut down for good.
    ext: bool,
    ext_ids: Vec<String>,
    down: bool,
}

/// EPIPE: the device ran out of samples, the health layer's audio underrun. alsa-lib's calls return it negative.
fn is_underrun(e: &alsa::Error) -> bool {
    e.errno().abs() == Errno::PIPE.raw_os_error()
}

impl Out {
    /// `rx` is where `m` came from, for its counts.
    fn apply(&mut self, m: AudioMsg, rx: &AudioRx) {
        if self.down {
            return; // the shutdown closed the output for good
        }
        let phone = matches!(m, AudioMsg::Start(_) | AudioMsg::Data(..));
        let bt = matches!(m, AudioMsg::Bluetooth(Some(_)));
        if (phone || bt || matches!(m, AudioMsg::LocalStart { .. } | AudioMsg::LocalData { .. })) && !std::mem::replace(&mut self.wanted, true) {
            self.retry = Instant::now(); // open at once
        }
        // The phone's streams are 48 kHz only: its audio while local runs the device at another rate is a session start.
        // A Bluetooth call isn't one: the mixer takes its 16 kHz at any rate, and local keeps its own (w1-calls).
        let call = matches!(m, AudioMsg::Start(Stream::Call) | AudioMsg::Data(Stream::Call, _));
        if phone && !call && (self.rate != RATE || self.switch_to.is_some()) {
            self.session_start();
        }
        match m {
            // A card plugged in, or a changed setting, is taken while it plays (O-17, `follow_cards`).
            AudioMsg::Start(s) => self.mixer.start(s),
            // Phones send audio before its start and after its stop: it plays all the same.
            AudioMsg::Data(s, pcm) => self.mixer.push(s, &pcm),
            AudioMsg::Stop(s) => self.mixer.stop(s),
            AudioMsg::Focus(request) => self.mixer.focus(request),
            AudioMsg::EndSession => {
                let MixStats { underruns, dropped_samples } = self.mixer.stats();
                let queue = rx.dropped();
                log::info!(
                    "audio {}: session end; mixer underruns {underruns}, samples dropped {dropped_samples}; queue dropped {queue} messages since start",
                    self.device
                );
                self.shared.session_up.store(false, Relaxed);
                // Local plays on, at 48 kHz until its next track (R150); a Bluetooth call plays on, the device open
                // (bug audit L3: a session ending mid-call had cut the call's audio and reopened the device).
                if self.mixer.local_active() || self.switch_to.is_some() || self.mixer.call_active() || self.mixer.bt_active() {
                    self.mixer.reset_phone();
                } else {
                    (self.mixer, self.pcm, self.wanted) = (self.mixer.renew(), None, false);
                    // Made again at the next audio, so none of this session's tail is in its delay lines.
                    if self.dsp.take().is_some() {
                        self.mark_dsp(false);
                        self.seen = None;
                    }
                }
                self.warned.clear()
            }
            // pre2: the clean shutdown: the sound fades out before the device closes, and nothing opens it again.
            AudioMsg::Shutdown => {
                if let Some(pcm) = self.pcm.take() {
                    crate::power::amp::before_close(); // f-install: the amplifier off first, so the close is not heard
                    self.fade_out(pcm, &mut vec![0; frames(self.rate) * 2]);
                    log::info!("audio {}: faded out and closed for the shutdown", self.device);
                }
                (self.wanted, self.down) = (false, true);
            }
            AudioMsg::SessionStart => self.session_start(),
            AudioMsg::PhoneMediaMuted(muted) => self.mixer.mute_phone_media(muted),
            // O-3: at whatever rate the device runs, the feed resampling to it.
            AudioMsg::Bluetooth(feed) => self.mixer.set_bt(feed),
            // At once, so a pause during a play-out stops the track before it rather than after.
            AudioMsg::LocalPause(paused) => self.mixer.pause_local(paused),
            m if self.switch_to.is_some() => self.held.push(m),
            AudioMsg::LocalStart { rate } => self.local_start(rate),
            AudioMsg::LocalData { .. } if self.drop_local => {}
            AudioMsg::LocalData { pts_us, samples } => self.mixer.push_local(pts_us, &samples),
            AudioMsg::LocalFlush => self.mixer.flush_local(),
            AudioMsg::LocalEnd => self.mixer.end_local(),
        }
    }

    /// A local track at `rate`: the same rate runs on gapless; with nothing queued or open the device opens at it;
    /// otherwise what is queued plays out first (R150).
    fn local_start(&mut self, rate: u32) {
        // pre2: an External DSP output is at 48 kHz too: the media thread is told to open the track again at it.
        self.drop_local = rate != RATE && (self.shared.session_up.load(Relaxed) || self.ext);
        if self.drop_local && self.ext {
            self.shared.moved.fetch_add(1, Relaxed);
        }
        if self.drop_local {
            log::warn!("audio {}: a local track at {rate} Hz with a session up or an External DSP output: dropped until its rebuild at 48 kHz", self.device);
        } else if rate != self.rate {
            if self.pcm.is_none() && self.mixer.local_empty() {
                self.set_rate(rate);
            } else {
                self.switch_to = Some(rate);
            }
        }
    }

    /// The device runs at 48 kHz from now (R150): local music at another rate is dropped and the device reopens.
    fn session_start(&mut self) {
        self.shared.session_up.store(true, Relaxed);
        if self.rate == RATE && self.switch_to.is_none() {
            return; // local at 48 kHz plays on
        }
        log::info!("audio {}: a session is up; local music at {} Hz dropped, reopening at {RATE} Hz", self.device, self.rate);
        (self.switch_to, self.drop_local) = (None, false);
        self.held.clear();
        if self.pcm.take().is_some() {
            self.retry = Instant::now();
        }
        self.set_rate(RATE);
    }

    /// The device (closed) and the mixer at `rate`; local messages held for it are applied.
    fn set_rate(&mut self, rate: u32) {
        (self.rate, self.switch_to) = (rate, None);
        self.mixer.set_rate(rate);
        if let Some(d) = &mut self.dsp {
            d.set_rate(rate);
        }
        for m in std::mem::take(&mut self.held) {
            match m {
                m if self.switch_to.is_some() => self.held.push(m),
                AudioMsg::LocalStart { rate } => self.local_start(rate),
                AudioMsg::LocalData { .. } if self.drop_local => {}
                AudioMsg::LocalData { pts_us, samples } => self.mixer.push_local(pts_us, &samples),
                AudioMsg::LocalFlush => self.mixer.flush_local(),
                AudioMsg::LocalEnd => self.mixer.end_local(),
                _ => {}
            }
        }
    }

    /// Where to play now, best first: the environment's device, else the `audio_out` setting's cards.
    fn targets(&self) -> Vec<Target> {
        let setting = self.settings.as_ref().map(|h| h.get().audio_out).unwrap_or_default();
        let cards = match &self.shared.cards {
            _ if !self.env.is_empty() => vec![],
            Some(listed) => listed(),
            None => cards(),
        };
        Target::choose(&self.env, &setting, &cards)
    }

    /// The `volume` setting into the mixer (0 while muted), and the `dsp` setting for the next period; the settings are
    /// read again only when they change.
    fn follow_settings(&mut self) {
        let Some(hub) = &self.settings else { return };
        let version = hub.version();
        if self.seen != Some(version) {
            self.seen = Some(version);
            let s = hub.get();
            self.ext_ids = s.external_dsp;
            // pre2: an External DSP output never plays above its ceiling, and OneAuto's DSP is off on it (the
            // amplifier does all the processing).
            let volume = if self.ext { s.volume.min(s.volume_max) } else { s.volume };
            self.mixer.set_volume(if hub.muted() { 0 } else { volume });
            let mut dsp = s.dsp;
            dsp.on &= !self.ext;
            // Off with no stage to fade out: nothing is kept for it, not even the setting. Loudness follows the volume
            // as set, so a mute does not swing its curve.
            self.dsp_next = (dsp.on || self.dsp.is_some()).then_some((dsp, s.volume));
        }
    }

    /// Tier 3: the DSP stage is made at the first period played with its setting on, and dropped once it has faded
    /// out after the setting goes off. Without it, this does nothing and the output is the mixer's, bit for bit.
    fn dsp(&mut self, period: &mut [i32]) {
        if let Some((s, volume)) = self.dsp_next.take() {
            match &mut self.dsp {
                Some(d) => d.set(&s, volume),
                None if s.on => {
                    self.dsp = Some(Dsp::new(self.rate, &s, volume));
                    self.mark_dsp(true);
                }
                None => {}
            }
        }
        let Some(d) = &mut self.dsp else { return };
        d.process(period);
        if d.done() {
            self.dsp = None;
            self.mark_dsp(false);
        }
    }

    /// pre2: the open output's profile; a change takes the volume's ceiling and the DSP setting again.
    fn mark_ext(&mut self, ext: bool) {
        if std::mem::replace(&mut self.ext, ext) != ext {
            self.seen = None;
            log::info!("audio {}: {}", self.device, if ext { "External DSP profile: 48 kHz, OneAuto's DSP off, the volume at most its ceiling" } else { "this unit's DAC" });
        }
        EXTERNAL.store(ext, Relaxed);
    }

    fn mark_dsp(&self, on: bool) {
        DSP_ON.store(on, Relaxed);
        self.shared.dsp.store(on, Relaxed);
        log::info!("audio {}: {}", self.device, if on { "DSP on" } else { "DSP off: bit-perfect" });
    }

    /// Opens the best of `targets` that opens, from the top each time (I1), and logs each skip once a session.
    /// O-17: when none takes local music's rate (a 96 kHz track moved to an HDMI screen that takes 48 kHz), 48 kHz
    /// rather than silence: the track's samples are dropped until the media thread opens it again at a rate the card
    /// takes (it is told: `moved`, and the card's rates without the one it refused).
    fn open(&mut self) {
        let (targets, rate, ids) = (self.targets(), self.rate, self.ext_ids.clone());
        // pre2: an External DSP output runs at 48 kHz whatever plays.
        let rate_for = |t: &Target| if is_ext(&ids, &t.device) { RATE } else { rate };
        let (warned, opener) = (&mut self.warned, &mut self.opener);
        let mut skip = |t: &Target, e: &Error| {
            if !warned.contains(&t.device) {
                log::warn!("audio {}: cannot open it: {e}; trying the next card", t.device);
                warned.push(t.device.clone());
            }
        };
        let mut got = first_open(&targets, |t| opener(t, rate_for(t)), &mut skip);
        let refused = got.is_err() && rate != RATE;
        if refused {
            got = first_open(&targets, |t| opener(t, RATE), &mut skip);
        }
        let i = *got.as_ref().map(|(i, _)| i).unwrap_or(&(targets.len() - 1));
        self.skipped = targets[..i].iter().map(|t| t.device.clone()).collect();
        self.listed = targets.iter().map(|t| t.device.clone()).collect();
        self.device = targets[i].device.clone();
        match got {
            Ok((_, mut o)) => {
                let ext = is_ext(&ids, &self.device);
                let forced = ext && rate != RATE;
                if refused || forced {
                    let why = if refused { "no card takes" } else { "the External DSP profile is at 48 kHz, not" };
                    log::warn!("audio {}: {why} {rate} Hz; at {RATE} Hz, the track dropped until it is opened again at it", self.device);
                    self.set_rate(RATE);
                    self.drop_local = true;
                    o.takes.retain(|&r| r != rate);
                }
                // The media thread resamples to the one rate: GStreamer's audioresample (pipeline.rs).
                if ext {
                    o.takes = vec![RATE];
                }
                *self.shared.takes.lock().unwrap_or_else(|e| e.into_inner()) = o.takes;
                self.pcm = Some(o.pcm);
                crate::power::amp::opened(); // f-install: the amplifier on once the DAC has settled
                self.mark_ext(ext);
                let moved = std::mem::take(&mut self.moving) || refused || forced;
                // pre2: an External DSP output comes up from silence at every open (its amplifier, its speakers).
                self.fade = if ext { Some((0, EXT_FADE)) } else { moved.then_some((0, frames(self.rate))) };
                if moved {
                    self.shared.moved.fetch_add(1, Relaxed);
                }
            }
            Err(e) => self.lost(format_args!("cannot open it: {e}")),
        }
    }

    /// O-17: every `CARDS_EVERY` while a device plays, the cards again. When the open one has gone from them, or a
    /// better one is there (a USB DAC plugged in, a changed `audio_out`) and was there at the look before too (it has
    /// settled), the output moves to it. A card that refused stays skipped until the cards change. With
    /// `ONEAUTO_AUDIO_OUT` set there is one device and nothing to look at.
    fn follow_cards(&mut self, period: &mut [i32]) {
        // pre2: the open card's profile changed: it fades out and opens again for it, fading in.
        if let Some(pcm) = self.pcm.take_if(|_| is_ext(&self.ext_ids, &self.device) != self.ext) {
            log::info!("audio {}: its profile changed: opening it again", self.device);
            self.fade_out(pcm, period);
            (self.retry, self.moving) = (Instant::now(), true);
            return;
        }
        let now = Instant::now();
        if self.pcm.is_none() || now < self.cards_at {
            return;
        }
        self.cards_at = now + CARDS_EVERY;
        let targets = self.targets();
        let listed: Vec<String> = targets.iter().map(|t| t.device.clone()).collect();
        if listed != self.listed {
            (self.listed, self.skipped) = (listed, Vec::new());
            return;
        }
        if let Some(best) = targets.into_iter().find(|t| !self.skipped.contains(&t.device)).filter(|t| t.device != self.device) {
            self.move_to(best, period);
        }
    }

    /// O-17: the output moves to `to` at the stream's rate (bit-perfect where its card takes it). `to` opens beside the
    /// open device, which then plays one period fading to silence and plays out; `to`'s first period fades in: no
    /// bang either way. One that does not open is skipped, and the output stays where it is, untouched.
    fn move_to(&mut self, to: Target, period: &mut [i32]) {
        let ext = is_ext(&self.ext_ids, &to.device);
        let rate = if ext { RATE } else { self.rate };
        let o = match (self.opener)(&to, rate) {
            Ok(o) => o,
            Err(e) => {
                log::warn!("audio {}: cannot open it: {e}; staying on {}", to.device, self.device);
                return self.skipped.push(to.device);
            }
        };
        if let Some(old) = self.pcm.take() {
            self.fade_out(old, period);
        }
        log::info!("audio {}: moved to {} at {rate} Hz", self.device, to.device);
        if rate != self.rate {
            // A local track at another rate: dropped until the media thread opens it again at 48 kHz (`moved`).
            self.set_rate(RATE);
            self.drop_local = true;
        }
        *self.shared.takes.lock().unwrap_or_else(|e| e.into_inner()) = if ext { vec![RATE] } else { o.takes };
        (self.device, self.pcm, self.fade) = (to.device, Some(o.pcm), Some((0, if ext { EXT_FADE } else { frames(rate) })));
        self.mark_ext(ext);
        self.shared.moved.fetch_add(1, Relaxed);
    }

    /// O-17: `pcm` plays one period fading to silence and plays out: a device closing under a stream, without a bang.
    fn fade_out(&mut self, mut pcm: Box<dyn Pcm>, period: &mut [i32]) {
        let period = &mut period[..frames(self.rate) * 2];
        self.render(period);
        ramp(period, false);
        let _ = pcm.write(period);
        pcm.drain();
    }

    /// The next period: the mix, through the DSP stage while it is on, the call added after it.
    fn render(&mut self, period: &mut [i32]) {
        self.follow_settings();
        // The DSP is media's: a call goes around it, added after the stage (no stage: the mix as it always was).
        self.mixer.set_call_apart(self.dsp.is_some() || self.dsp_next.as_ref().is_some_and(|(s, _)| s.on));
        self.mixer.fill(period);
        self.dsp(period);
        self.mixer.add_call(period);
    }

    /// Plays one period. A real device's write waits for room in its buffer.
    fn play(&mut self, period: &mut [i32]) {
        let Some(mut pcm) = self.pcm.take() else { return };
        crate::power::amp::tick();
        let period = &mut period[..frames(self.rate) * 2];
        self.render(period);
        if let Some((at, len)) = self.fade {
            self.fade = fade_in(period, at, len);
        }
        match pcm.write(period) {
            Ok(None) => {}
            Ok(Some(e)) => self.log(Level::Warn, format_args!("{e}; prepared it again")),
            Err(e) => return self.gone(format_args!("{e}")),
        }
        let delay = pcm.delay();
        // A device that does not pace writes (the null PCM) holds nothing after one: pace them here.
        if matches!(delay, Some(d) if d <= 0) {
            sleep(PERIOD_TIME);
        }
        // R151: the pts at the speaker is the next sample's less what the device holds; frozen while paused.
        if !self.mixer.local_paused() {
            let behind = delay.unwrap_or(0).max(0) as u64 * 1_000_000 / u64::from(self.rate);
            self.clock.set(self.mixer.local_pts_next().map(|p| p.saturating_sub(behind)));
        }
        // R150: the track before the new rate is all written: play it out, then reopen at the new rate.
        if let Some(rate) = self.switch_to.filter(|_| self.mixer.local_empty()) {
            pcm.drain();
            drop(pcm);
            log::info!("audio {}: played out at {} Hz; reopening at {rate} Hz for the next track", self.device, self.rate);
            self.retry = Instant::now();
            return self.set_rate(rate);
        }
        self.pcm = Some(pcm);
    }

    /// No device (any open one is closed): try again in `RETRY`. The status bar no longer names a card.
    fn lost(&mut self, e: std::fmt::Arguments) {
        self.retry = Instant::now() + RETRY;
        DIAG_LINE.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.log(Level::Error, format_args!("{e}; trying again every {RETRY:?}"));
    }

    /// O-17: the open device failed a write: its card is gone (a USB DAC unplugged). The best card left opens at once,
    /// at the stream's rate, fading in; lost again within `RETRY`, it waits `RETRY`, so a device that opens and then
    /// fails cannot spin.
    fn gone(&mut self, e: std::fmt::Arguments) {
        let now = Instant::now();
        let again = self.lost_at.replace(now).is_some_and(|t| now.duration_since(t) < RETRY);
        (self.retry, self.moving) = (if again { now + RETRY } else { now }, true);
        log::warn!("audio {}: {e}; {}", self.device, if again { "lost again: trying the cards in 5 s" } else { "moving to the best card left" });
    }

    /// Once a minute at most.
    fn log(&mut self, level: Level, e: std::fmt::Arguments) {
        if once_per(ERROR_EVERY, &mut self.logged, Instant::now()) {
            log::log!(level, "audio {}: {e}", self.device);
        }
    }
}

/// O-17: a period faded out to silence, straight across its frames: a device stopping under a stream, without a bang.
fn ramp(period: &mut [i32], up: bool) {
    let n = (period.len() / 2) as i64;
    for (i, frame) in period.as_chunks_mut::<2>().0.iter_mut().enumerate() {
        let k = if up { i as i64 } else { n - 1 - i as i64 };
        frame.iter_mut().for_each(|s| *s = (i64::from(*s) * k / n) as i32);
    }
}

/// O-17: frames `at..` of a fade from silence `len` frames long, straight, on `period` (one period long: what a move
/// had; pre2: 300 ms on an External DSP output); what is left of it after.
fn fade_in(period: &mut [i32], at: usize, len: usize) -> Option<(usize, usize)> {
    for (i, frame) in period.as_chunks_mut::<2>().0.iter_mut().enumerate() {
        let k = (at + i).min(len) as i64;
        frame.iter_mut().for_each(|s| *s = (i64::from(*s) * k / len as i64) as i32);
    }
    let at = at + period.len() / 2;
    (at < len).then_some((at, len))
}

/// alsa-lib prints its own errors to stderr, which is the journal: on this thread, drop them.
/// Every failure comes back as an error the thread logs, once a minute.
pub(super) fn quiet_alsa() {
    unsafe extern "C" fn drop_it(
        _: *const c_char,
        _: c_int,
        _: *const c_char,
        _: c_int,
        _: *const c_char,
        _: *mut alsa_sys::__va_list_tag,
    ) {
    }
    // SAFETY: sets this thread's handler; `drop_it` touches none of its arguments.
    unsafe { alsa_sys::snd_lib_error_set_local(Some(drop_it)) };
}

/// An ALSA error, or one of ours (a busy device, a rate not exact), for the log.
pub type Error = Box<dyn std::error::Error>;

/// An ALSA device, open, at its sample format.
struct Alsa {
    pcm: PCM,
    format: Format,
    bytes: Vec<u8>,
}

impl Pcm for Alsa {
    fn write(&mut self, samples: &[i32]) -> Result<Option<String>, Error> {
        encode(self.format, samples, &mut self.bytes);
        match self.pcm.io_bytes().writei(&self.bytes) {
            Ok(_) => Ok(None),
            // An underrun (EPIPE) or a suspend: prepare the device and go on, counting an underrun for the health
            // layer. Anything else: it is gone.
            Err(e) => {
                let (what, underrun) = (e.to_string(), is_underrun(&e));
                self.pcm.try_recover(e, true)?;
                if underrun {
                    crate::health::AUDIO_UNDERRUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                Ok(Some(what))
            }
        }
    }

    fn delay(&self) -> Option<i64> {
        self.pcm.delay().ok()
    }

    fn drain(&mut self) {
        let _ = self.pcm.drain();
    }
}

/// Why one device did not do.
enum Refused {
    /// It did not open: no fallback.
    Open(Error),
    /// It opened but refused the rate or every format: its fallback is tried.
    Configure(Error),
}

/// Opens `t` with `dev` (open and configure one ALSA device); a card whose `hw:` opens but refuses is tried again
/// through its fallback, with a warning (R97). Returns what `dev` made and the device it opened.
fn open_or_fallback<T>(t: &Target, mut dev: impl FnMut(&str) -> Result<T, Refused>) -> Result<(T, String), Error> {
    match dev(&t.device) {
        Ok(v) => Ok((v, t.device.clone())),
        Err(Refused::Open(e)) => Err(e),
        Err(Refused::Configure(e)) => {
            let Some(other) = t.fallback() else { return Err(e) };
            log::warn!("audio {}: {e}; trying {other}, which converts: not bit-perfect", t.device);
            match dev(&other) {
                Ok(v) => Ok((v, other)),
                Err(Refused::Open(e) | Refused::Configure(e)) => Err(format!("{other}: {e}").into()),
            }
        }
    }
}

/// Opens `t` as stereo at `rate` in the widest of `FORMATS` it takes, with 10 ms periods, and logs what it got. A card
/// whose `hw:` opens but refuses the rate or every format goes through its fallback, which converts (R97). The
/// card's own rates (`LOCAL_RATES` its `hw:` passes with `test_rate`) come back for the next track's choice (R150).
pub fn open(t: &Target, rate: u32) -> Result<Opened, Error> {
    let mut takes = None;
    let ((pcm, format, params), opened) = open_or_fallback(t, |device| {
        let pcm = open_pcm(device, Direction::Playback).map_err(|e| Refused::Open(e.into()))?;
        takes.get_or_insert_with(|| rates(&pcm));
        let (format, params) = configure(&pcm, rate, 2, frames(rate), &FORMATS).map_err(Refused::Configure)?;
        Ok((pcm, format, params))
    })?;
    if t.kind == Some(Kind::Board) {
        board_unity(&t.device); // OneAuto's volume is software on the samples: the board's own gain stays at 0 dB
    }
    let line = diag_line(t, &opened, rate, format); // not inside log!: its arguments run only when info is on
    log::info!("{line}");
    log::info!("audio {}: opened {opened}, {params}", t.device);
    *DIAG_LINE.lock().unwrap_or_else(|e| e.into_inner()) = line;
    Ok(Opened { pcm: Box::new(Alsa { pcm, format, bytes: Vec::new() }), takes: takes.unwrap_or_default() })
}

/// An I2S board's own volume control to 0 dB (the board the boot options chose, `unity_control`): OneAuto applies its volume
/// to the samples, so a hardware gain on top would clip (pcm512x's Digital reaches +24 dB) or attenuate. A board with no
/// control (PCM5102A) or a card whose control is missing is left alone; every failure is a log line, never an error: the
/// sound plays either way.
fn board_unity(device: &str) {
    use alsa::mixer::{Mixer, MilliBel, Selem, SelemId};
    let Some(card) = device.strip_prefix("hw:CARD=").and_then(|d| d.strip_suffix(",DEV=0")) else { return };
    // The board the card is (cached: it can't change within a boot), by what the booted sector has, not by the file's pending choice.
    static BOARD: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let board = BOARD.get_or_init(|| {
        let booted = oneauto_update::bootopts::OptStatus::parse(&crate::data::read_text(std::path::Path::new("/run/oneauto-update/options"), 1024).unwrap_or_default()).map(|s| s.now.audio).unwrap_or_default();
        oneauto_update::bootopts::board_for(card, &booted).unwrap_or_default().to_string()
    });
    let Ok(mixer) = Mixer::new(&format!("hw:CARD={card}"), false) else { return log::info!("audio board {card}: no mixer") };
    let names: Vec<String> = mixer.iter().filter_map(Selem::new).filter_map(|s| s.get_id().get_name().ok().map(String::from)).collect();
    let controls: Vec<&str> = names.iter().map(String::as_str).collect();
    let Some(name) = oneauto_update::bootopts::unity_control(board, &controls) else { return log::info!("audio board {card} ({board:?}): no hardware volume to set") };
    let Some(selem) = mixer.find_selem(&SelemId::new(name, 0)) else { return };
    match selem.set_playback_db_all(MilliBel(0), alsa::Round::Floor) {
        Ok(()) => log::info!("audio board {card}: {name} set to 0 dB"),
        Err(e) => log::warn!("audio board {card}: {name} to 0 dB: {e}"),
    }
}

/// The `LOCAL_RATES` an open, unconfigured device takes for interleaved stereo.
fn rates(pcm: &PCM) -> Vec<u32> {
    let Ok(hw) = HwParams::any(pcm) else { return vec![] };
    if hw.set_access(Access::RWInterleaved).is_err() || hw.set_channels(2).is_err() {
        return vec![];
    }
    LOCAL_RATES.into_iter().filter(|&r| hw.test_rate(r).is_ok()).collect()
}

/// Opens `device` blocking, as the I/O wants. A non-blocking probe comes first: a device another
/// program holds would block the open itself, for ever and without a word.
pub(super) fn open_pcm(device: &str, dir: Direction) -> Result<PCM, String> {
    // shortcut: a program that takes the device between the probe and the open still blocks it; if
    // that is ever seen, open non-blocking and switch the PCM to blocking instead.
    drop(PCM::new(device, dir, true).map_err(|e| describe(&e))?);
    PCM::new(device, dir, false).map_err(|e| describe(&e))
}

/// An open's error for the log; a busy device says so.
fn describe(e: &alsa::Error) -> String {
    if e.errno() == Errno::BUSY.raw_os_error() { "busy (another program has it open?)".into() } else { e.to_string() }
}

/// The mixer makes the rate it was asked for and the phone takes 16 kHz only: a device at another rate is refused.
fn exact_rate(got: u32, want: u32) -> Result<(), String> {
    if got == want { Ok(()) } else { Err(format!("runs at {got} Hz, not {want} Hz")) }
}

/// Interleaved, the first of `formats` the device takes, `channels` at exactly `rate`, with `period`-frame periods
/// 4 to the buffer. Returns the format, and the parameters for the log.
pub(super) fn configure(pcm: &PCM, rate: u32, channels: u32, period: usize, formats: &[Format]) -> Result<(Format, String), Error> {
    let hw = HwParams::any(pcm)?;
    hw.set_access(Access::RWInterleaved)?;
    hw.set_channels(channels)?;
    hw.set_rate(rate, ValueOr::Nearest)?;
    let format = *formats.iter().find(|&&f| hw.test_format(f).is_ok()).ok_or_else(|| format!("takes none of {formats:?} at {rate} Hz"))?;
    hw.set_format(format)?;
    hw.set_period_size_near(period as _, ValueOr::Nearest)?;
    hw.set_buffer_size_near((period * PERIODS) as _)?;
    pcm.hw_params(&hw)?;
    let hw = pcm.hw_params_current()?;
    exact_rate(hw.get_rate()?, rate)?;
    let params = format!(
        "{} Hz, {} channels, {format}, period {} frames, buffer {} frames",
        hw.get_rate()?,
        hw.get_channels()?,
        hw.get_period_size()?,
        hw.get_buffer_size()?
    );
    Ok((format, params))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Docker has no device that can be made busy (the null PCM never is), so the classification is
    /// tested alone; `open`'s callers retry it like any open error (tests/audio.rs, missing device).
    #[test]
    fn busy_device_says_so() {
        assert_eq!(describe(&alsa::Error::new("snd_pcm_open", Errno::BUSY.raw_os_error())), "busy (another program has it open?)");
        let missing = describe(&alsa::Error::new("snd_pcm_open", Errno::NOENT.raw_os_error()));
        assert!(missing.contains("snd_pcm_open") && !missing.contains("busy"), "{missing}");
    }

    fn card(id: &str, driver: &str, name: &str) -> Card {
        Card { id: id.into(), driver: driver.into(), name: name.into(), play: true, capture: false }
    }

    /// The Pi 4's cards as its kernel names them, with a USB DAC.
    fn pi(usb: bool) -> Vec<Card> {
        let mut c = vec![card("Headphones", "bcm2835_headpho", "bcm2835 Headphones"), card("vc4hdmi1", "vc4-hdmi", "vc4-hdmi-1"), card("vc4hdmi0", "vc4-hdmi", "vc4-hdmi-0")];
        if usb {
            c.push(card("DAC", "USB-Audio", "USB Audio DAC"));
        }
        c
    }

    fn picked(cards: &[Card], setting: &str) -> Option<&'static str> {
        pick_cards(cards, setting).first().map(|(c, _)| ["Headphones", "vc4hdmi1", "vc4hdmi0", "DAC"].into_iter().find(|&i| i == c.id).unwrap())
    }

    /// R97: auto is USB, then HDMI 0, HDMI 1, the jack; a setting picks its kind, or auto's order without one.
    #[test]
    fn card_order() {
        assert_eq!(picked(&pi(true), "auto"), Some("DAC"));
        assert_eq!(picked(&pi(false), "auto"), Some("vc4hdmi0"));
        assert_eq!(picked(&pi(false)[..2], "auto"), Some("vc4hdmi1"));
        assert_eq!(picked(&pi(false)[..1], "auto"), Some("Headphones"));
        assert_eq!(picked(&pi(true), "hdmi"), Some("vc4hdmi0"));
        assert_eq!(picked(&pi(true), "headphones"), Some("Headphones"));
        assert_eq!(picked(&pi(false), "usb"), Some("vc4hdmi0"), "no USB card: auto's order");
        assert_eq!(picked(&[card("Loopback", "Loopback", "Loopback")], "auto"), None, "a card of no known kind");
        assert_eq!(picked(&[], "auto"), None);
        let two = [card("A", "USB-Audio", "first"), card("B", "USB-Audio", "second")];
        assert_eq!(pick_cards(&two, "auto")[0].0.name, "first", "ALSA's order among USB cards");
        let ids = |s| pick_cards(&pi(true), s).iter().map(|(c, _)| c.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids("auto"), ["DAC", "vc4hdmi0", "vc4hdmi1", "Headphones"], "auto lists every card, best first");
        assert_eq!(ids("hdmi"), ["vc4hdmi0"], "a kind keeps to its card");
    }

    /// An I2S board's card is the default output while it is there (docs/design/storage.md): before a USB DAC, HDMI and the
    /// jack in auto, opened on `hw:` like the others; a USB card or an HDMI port is never taken for a board by its name.
    #[test]
    fn a_board_card_is_first_in_auto_and_a_usb_card_is_not_a_board() {
        let mut cards = pi(true);
        cards.insert(0, card("sndrpihifiberry", "snd_rpi_hifiberry_dacplus", "snd_rpi_hifiberry_dacplus"));
        let ids = |c: &[Card]| pick_cards(c, "auto").iter().map(|(c, _)| c.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&cards), ["sndrpihifiberry", "DAC", "vc4hdmi0", "vc4hdmi1", "Headphones"]);
        assert_eq!(Target::choose("", "auto", &cards)[0], Target { device: "hw:CARD=sndrpihifiberry,DEV=0".into(), name: "snd_rpi_hifiberry_dacplus".into(), kind: Some(Kind::Board) });
        assert_eq!(Kind::Board.word(), "board");
        // A USB audio card with a board's word in its name stays a USB card.
        let boss = [card("BOSS", "USB-Audio", "BOSS GT-1 boss")];
        assert_eq!(pick_cards(&boss, "auto")[0].1, Kind::Usb);
        // The board's card falls back through plughw like the others.
        assert_eq!(Target::choose("", "auto", &cards)[0].fallback().as_deref(), Some("plughw:CARD=sndrpihifiberry,DEV=0"));
        // Its hardware gain: the control the boot options' table names, found by name on the card.
        assert_eq!(oneauto_update::bootopts::unity_control("hifiberry-dacplus", &["Digital", "Analogue"]), Some("Digital"));
        assert_eq!(oneauto_update::bootopts::unity_control("hifiberry-dac", &["Digital"]), None);
    }

    /// I1: auto goes past a card whose open fails (vc4 HDMI 0 with no display: ENODEV) to the next, skipping
    /// each once; the first that opens wins, and when none does the last one's error comes back.
    #[test]
    fn auto_goes_past_a_card_that_does_not_open() {
        let all = Target::choose("", "auto", &pi(false));
        let refuse = |bad: &'static [&'static str]| move |t: &Target| if bad.iter().any(|b| t.device.contains(b)) { Err(Error::from(format!("{}: ENODEV", t.device))) } else { Ok(t.device.clone()) };
        let mut skipped = Vec::new();
        let got = first_open(&all, refuse(&["vc4hdmi0"]), |t, _| skipped.push(t.device.clone()));
        assert_eq!(got.unwrap(), (1, "hw:CARD=vc4hdmi1,DEV=0".to_string()));
        assert_eq!(skipped, ["hw:CARD=vc4hdmi0,DEV=0"]);
        skipped.clear();
        let got = first_open(&all, refuse(&["vc4hdmi"]), |t, _| skipped.push(t.device.clone()));
        assert_eq!(got.unwrap().1, "hw:CARD=Headphones,DEV=0", "both HDMI ports refuse: the jack");
        let none = first_open(&all, refuse(&["CARD"]), |_, _| {}).unwrap_err().to_string();
        assert_eq!(none, "hw:CARD=Headphones,DEV=0: ENODEV", "the last one's error");
        assert_eq!(first_open(&all, refuse(&[]), |_, _| panic!("nothing to skip")).unwrap().0, 0);
        let hdmi = Target::choose("", "hdmi", &pi(false));
        assert!(first_open(&hdmi, refuse(&["vc4hdmi0"]), |_, _| panic!("a kind has nothing to skip to")).is_err(), "hdmi retries its own card");
    }

    #[test]
    fn target_and_its_fallback() {
        let dac = Target::choose("", "auto", &pi(true)).remove(0);
        assert_eq!(dac, Target { device: "hw:CARD=DAC,DEV=0".into(), name: "USB Audio DAC".into(), kind: Some(Kind::Usb) });
        assert_eq!(dac.fallback().as_deref(), Some("plughw:CARD=DAC,DEV=0"));
        let hdmi = Target::choose("", "auto", &pi(false)).remove(0);
        assert_eq!(hdmi.fallback().as_deref(), Some("hdmi:CARD=vc4hdmi0,DEV=0"), "vc4 HDMI takes IEC958 frames only");
        let env = Target::choose("hw:CARD=x,DEV=0", "auto", &pi(true)).remove(0);
        assert_eq!((env.device.as_str(), env.fallback()), ("hw:CARD=x,DEV=0", None), "ONEAUTO_AUDIO_OUT overrides, as it is");
        assert_eq!(Target::choose("", "auto", &[])[0].device, "default");
        assert_eq!(diag_line(&dac, "hw:CARD=DAC,DEV=0", 48_000, Format::S32LE), "audio: USB Audio DAC (usb) 48000 Hz S32_LE bit-perfect");
        assert_eq!(diag_line(&dac, "plughw:CARD=DAC,DEV=0", 48_000, Format::S32LE), "audio: USB Audio DAC (usb) 48000 Hz S32_LE resampled");
        let jack = Target::choose("", "headphones", &pi(true)).remove(0);
        assert_eq!(diag_line(&jack, &jack.device, 48_000, Format::S16LE), "audio: bcm2835 Headphones (jack) 48000 Hz S16_LE bit-perfect");
    }

    /// R97: each format carries the mixer's top bits; a 16-bit sample at 100% is `s << 16` in S32, `s << 8` in S24.
    #[test]
    fn encode_formats() {
        let mut b = Vec::new();
        let v = [i32::from(-2i16) << 16 | 0x1234, 0x7fff_0000];
        encode(Format::S32LE, &v, &mut b);
        assert_eq!(b, [0x34, 0x12, 0xfe, 0xff, 0x00, 0x00, 0xff, 0x7f]);
        encode(Format::S24LE, &v, &mut b);
        assert_eq!(b, [0x12, 0xfe, 0xff, 0xff, 0x00, 0xff, 0x7f, 0x00]);
        encode(Format::S243LE, &v, &mut b);
        assert_eq!(b, [0x12, 0xfe, 0xff, 0x00, 0xff, 0x7f]);
        encode(Format::S16LE, &v, &mut b);
        assert_eq!(b, [0xfe, 0xff, 0xff, 0x7f]);
    }

    /// M5: the dropped bits round to the nearest, and the top stays in range.
    #[test]
    fn encode_rounds() {
        let mut b = Vec::new();
        encode(Format::S16LE, &[0x7fff, 0x8000, -0x8000, -0x8001, i32::MAX, i32::MIN], &mut b);
        let got: Vec<i16> = b.chunks(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(got, [0, 1, 0, -1, i16::MAX, i16::MIN]);
        encode(Format::S24LE, &[0x80, 0x7f, i32::MAX], &mut b);
        let got: Vec<i32> = b.chunks(4).map(|c| i32::from_le_bytes(c.try_into().unwrap())).collect();
        assert_eq!(got, [1, 0, 0x7f_ffff]);
    }

    /// R150: a card whose `hw:` refuses the file's rate goes through `plughw:`, which resamples, and says so; once
    /// its rates are known the next track asks 48 kHz of it, which the pipeline resamples to.
    #[test]
    fn refused_rate_falls_back_to_48k_resampled() {
        let dac = Target::choose("", "auto", &pi(true)).remove(0);
        let mut tried = Vec::new();
        let (_, opened) = open_or_fallback(&dac, |d| {
            tried.push(d.to_string());
            if d.starts_with("hw:") { Err(Refused::Configure("runs at 48000 Hz, not 96000 Hz".into())) } else { Ok(()) }
        })
        .unwrap();
        assert_eq!(tried, ["hw:CARD=DAC,DEV=0", "plughw:CARD=DAC,DEV=0"]);
        assert_eq!(diag_line(&dac, &opened, 96_000, Format::S32LE), "audio: USB Audio DAC (usb) 96000 Hz S32_LE resampled");
        assert_eq!(device_rate(false, Some(96_000), &[44_100, 48_000]), 48_000);
        let refused = open_or_fallback(&dac, |_| Err::<(), _>(Refused::Open("ENODEV".into()))).unwrap_err().to_string();
        assert_eq!(refused, "ENODEV", "a card that does not open is not tried through its fallback");
        let both = open_or_fallback(&dac, |_| Err::<(), _>(Refused::Configure("no".into()))).unwrap_err().to_string();
        assert_eq!(both, "plughw:CARD=DAC,DEV=0: no");
    }

    #[test]
    fn diag_line_bit_perfect_96k() {
        let dac = Target::choose("", "auto", &pi(true)).remove(0);
        let (_, opened) = open_or_fallback(&dac, |_| Ok(())).unwrap();
        assert_eq!(diag_line(&dac, &opened, 96_000, Format::S32LE), "audio: USB Audio DAC (usb) 96000 Hz S32_LE bit-perfect");
        assert_eq!(frames(44_100), 441, "10 ms periods at every rate");
        assert_eq!(frames(192_000), 1920);
    }

    /// With the DSP on, the status line says "DSP" where it said "bit-perfect", and "DSP" after any other way out.
    #[test]
    fn status_says_dsp() {
        assert_eq!(dsp_line("audio: USB Audio DAC (usb) 48000 Hz S32_LE bit-perfect"), "audio: USB Audio DAC (usb) 48000 Hz S32_LE DSP");
        assert_eq!(dsp_line("audio: USB Audio DAC (usb) 96000 Hz S32_LE resampled"), "audio: USB Audio DAC (usb) 96000 Hz S32_LE resampled, DSP");
        assert_eq!(dsp_line(""), "", "no device yet");
    }

    /// pre2: a saved card first while it is plugged in (then auto's order), auto's alone while it is not; a card that
    /// only records is never an output.
    #[test]
    fn a_saved_output_card() {
        let ids = |cards: &[Card], s| pick_cards(cards, s).iter().map(|(c, _)| c.id.clone()).collect::<Vec<_>>();
        let mut cards = pi(true);
        cards.push(card("PO100", "USB-Audio", "S.M.S.L PO100"));
        assert_eq!(ids(&cards, "card:PO100"), ["PO100", "DAC", "vc4hdmi0", "vc4hdmi1", "Headphones"]);
        assert_eq!(ids(&pi(true), "card:PO100"), ["DAC", "vc4hdmi0", "vc4hdmi1", "Headphones"], "absent: automatic");
        cards.push(Card { play: false, capture: true, ..card("Mic", "USB-Audio", "USB Audio Device") });
        assert!(!ids(&cards, "auto").contains(&"Mic".to_string()) && !ids(&cards, "card:Mic").contains(&"Mic".to_string()));
    }

    /// pre2: the External DSP profile's line, its cards, and the fade from silence across periods.
    #[test]
    fn external_dsp_line_cards_and_fade() {
        assert_eq!(ext_line("audio: S.M.S.L PO100 (usb) 48000 Hz S32_LE bit-perfect"), "audio: S.M.S.L PO100 (usb) 48000 Hz S32_LE to external DSP");
        assert_eq!(ext_line("audio: S.M.S.L PO100 (usb) 48000 Hz S32_LE resampled"), "audio: S.M.S.L PO100 (usb) 48000 Hz S32_LE to external DSP");
        let ids = ["PO100".to_string()];
        assert!(is_ext(&ids, "hw:CARD=PO100,DEV=0") && !is_ext(&ids, "hw:CARD=PO1000,DEV=0") && !is_ext(&ids, "default"));
        let mut p = vec![1 << 20; 8];
        assert_eq!(fade_in(&mut p, 0, 8), Some((4, 8)));
        assert_eq!(p.iter().step_by(2).copied().collect::<Vec<_>>(), [0, 1 << 17, 2 << 17, 3 << 17]);
        let mut p = vec![1 << 20; 8];
        assert_eq!(fade_in(&mut p, 4, 8), None);
        assert_eq!(p.iter().step_by(2).copied().collect::<Vec<_>>(), [4 << 17, 5 << 17, 6 << 17, 7 << 17]);
        let mut one = vec![1 << 20; 8];
        let mut old = one.clone();
        fade_in(&mut one, 0, 4);
        ramp(&mut old, true);
        assert_eq!(one, old, "a period's fade is the move's ramp, as before");
    }

    #[test]
    fn an_underrun_is_epipe() {
        assert!(is_underrun(&alsa::Error::new("snd_pcm_writei", -32)));
        assert!(!is_underrun(&alsa::Error::new("snd_pcm_writei", -86)), "ESTRPIPE, a suspend, is no underrun");
    }

    #[test]
    fn rate_must_be_exact() {
        assert_eq!(exact_rate(48_000, 48_000), Ok(()));
        assert_eq!(exact_rate(16_000, 16_000), Ok(()));
        assert_eq!(exact_rate(44_100, 48_000), Err("runs at 44100 Hz, not 48000 Hz".to_string()));
    }
}
