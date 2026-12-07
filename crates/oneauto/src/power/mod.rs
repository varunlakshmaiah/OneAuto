// SPDX-License-Identifier: GPL-3.0-or-later
//! Power behaviour (tier 2: the thread starts after the first frame; docs/design/power-clock.md). A pure state machine,
//! driven by an abstract ignition input and the firmware's under-voltage flag: running; ignition off starts a grace
//! period (the screen dims, Android Auto stays connected for a short stop); at its end, a clean shutdown (audio
//! stopped, the clock saved, sync), then root's `oneauto-power` powers off and init unmounts. An external power board
//! is told by the kernel (config.txt's gpio-poweroff, an owner option). The same thread keeps the backlight at the
//! day or night level and saves the clock.

pub mod amp;
pub mod backlight;
pub mod button;
pub mod ignition;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU64, AtomicU8, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::audio::AudioSink;
use crate::clock::{self, ClockState, Source};
use crate::screen::{FirstCommit, SPLASH_WAIT};
use crate::settings::{Settings, SettingsHub};
use backlight::Backlight;
use ignition::Ignition;

/// Root's FIFO (oneauto-power): one byte, `p` powers off, `r` reboots, `k` asks for a new hotspot passphrase at the
/// next start. oneauto may write it, never replace it.
pub const REQUEST_PATH: &str = "/run/oneauto-power/request";
/// Under-voltage samples (one a second, less one for each good one) before the warning, and before the shutdown.
pub const LOW_WARN: u32 = 3;
pub const LOW_SHUTDOWN: u32 = 60;
/// How often a power-off request that got no answer is sent again.
const RETRY: Duration = Duration::from_secs(10);
/// f-install: the ignition must read off this long before the grace period starts: the ACC line drops while the
/// engine cranks (a brown-out of a second or two), and that is not the driver leaving.
pub const IGN_DEBOUNCE: Duration = Duration::from_secs(3);
/// f-install: how long each hold may keep the unit on past the grace period's end (a call, an update's trial boot, a
/// recording); an update's write holds as long as it progresses, and stops holding once it has not moved for
/// `WRITE_STALL` (the updater's own rule: never cut the power mid-write).
pub const CALL_MAX: Duration = Duration::from_secs(30 * 60);
pub const TRIAL_MAX: Duration = Duration::from_secs(10 * 60);
pub const RECORD_MAX: Duration = Duration::from_secs(2 * 60);
pub const WRITE_STALL: Duration = Duration::from_secs(5 * 60);
/// f-install: the car's battery below the cut-off this long, with the ignition off, shuts down to protect it.
pub const BATT_FOR: Duration = Duration::from_secs(30);
/// M1 (security review 0.12.0): an ignition with no reading (the sensor process restarting or gone) counts as on this
/// long, then as off: the grace period, then a clean shutdown. After a reading of "off" it is off at once.
pub const UNKNOWN_FOR: Duration = Duration::from_secs(60);
/// f-install: "Stay on" keeps the unit on this long past the ignition off.
pub const STAY_MINUTES: u32 = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Ignition,
    LowVoltage,
    /// O-1: Settings › System's Restart or Power off.
    Asked(Request),
    /// f-install: the car's battery below the maintainer's cut-off with the ignition off (its own protection).
    Battery,
}

/// f-install: the updater's state as it bears on the power (root's status file, oneauto_update::helper::State).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Update {
    #[default]
    None,
    /// Writing the other slot: the bytes done so far (its progress).
    Writing(u64),
    /// This boot is an update's trial, until its verdict.
    Trial,
}

impl Update {
    /// From the updater's status file's text; anything unreadable is None.
    pub fn of_status(text: &str) -> Update {
        use oneauto_update::helper::{State, Status};
        match Status::parse(text).map(|s| s.state) {
            Some(State::Installing { done, .. }) => Update::Writing(done),
            Some(State::Trial { .. }) => Update::Trial,
            _ => Update::None,
        }
    }
}

/// f-install: what the power machine reads each second besides the clock.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Inputs {
    pub ignition: Option<bool>,
    /// The firmware's under-voltage flag (the Pi's own supply).
    pub under_voltage: bool,
    /// A phone call dialled, ringing or running.
    pub call: bool,
    /// A recording is open (the OBD-II log; a dashcam's later).
    pub recording: bool,
    pub update: Update,
    /// The car's battery, volts: a fresh, real reading (never the simulator's).
    pub battery: Option<f64>,
}

/// f-install: what keeps the unit on past the grace period, said on the banner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    Call,
    UpdateWrite,
    UpdateTrial,
    Recording,
}

impl Hold {
    fn words(self) -> &'static str {
        match self {
            Hold::Call => "on until the call ends",
            Hold::UpdateWrite => "finishing the software update first",
            Hold::UpdateTrial => "on until the updated system has checked itself",
            Hold::Recording => "on until the recording is closed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Running,
    /// The ignition went off at `since`; the screen is dimmed.
    Grace { since: Instant },
    /// For good: once begun, a shutdown is not called off.
    ShuttingDown(Reason),
}

/// The settings the machine follows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Config {
    pub grace: Duration,
    /// The `shutdown` setting's "stay": dim and warn, but never power off by itself.
    pub stay_on: bool,
    /// f-install: the car battery's cut-off, volts; None off (the default).
    pub battery_cut: Option<f64>,
}

impl Config {
    pub fn from(s: &Settings) -> Config {
        let cut = (s.low_battery_dv > 0).then(|| f64::from(s.low_battery_dv) / 10.0);
        Config { grace: Duration::from_secs(s.grace_s.into()), stay_on: s.shutdown == "stay", battery_cut: cut }
    }
}

/// The power state machine: no clock, no I/O; `step` takes each sample.
#[derive(Debug)]
pub struct Machine {
    phase: Phase,
    /// The under-voltage count: up one for each sample with the flag, down one for each without.
    low: u32,
    /// f-install: the ignition has read off since (the cranking debounce).
    off_since: Option<Instant>,
    /// "Stay on" was asked: the grace period ends no sooner than this.
    stay_until: Option<Instant>,
    /// The grace period ended and something has held the power since; what holds it now.
    held_since: Option<Instant>,
    hold: Option<Hold>,
    /// The update's write: its last progress, and when it last moved.
    write: Option<(u64, Instant)>,
    /// The car's battery below the cut-off since.
    battery_low: Option<Instant>,
    /// A Restart or Power off asked during an update's write: done once the write ends.
    asked: Option<Request>,
    /// M1: the last ignition reading, and since when there has been none.
    last_ignition: Option<bool>,
    unknown_since: Option<Instant>,
}

impl Default for Machine {
    fn default() -> Self {
        Machine { phase: Phase::Running, low: 0, off_since: None, stay_until: None, held_since: None, hold: None, write: None, battery_low: None, asked: None, last_ignition: None, unknown_since: None }
    }
}

impl Machine {
    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// One sample, about once a second, with the ignition and the Pi's supply alone (no call, update or battery).
    pub fn step(&mut self, now: Instant, ignition: Option<bool>, under_voltage: bool, cfg: &Config) -> Phase {
        self.step_with(now, &Inputs { ignition, under_voltage, ..Default::default() }, cfg)
    }

    /// One sample, about once a second. An ignition that reads as unknown (`None`) counts as on for `UNKNOWN_FOR` (a
    /// restarting input never powers the car's screen off), then as off; after a reading of "off" it stays off (M1).
    /// Off must last `IGN_DEBOUNCE` (cranking); the grace period counts from its first off
    /// reading, ends no sooner than a "Stay on", and then a call, an update or a recording may hold the power, each
    /// for its bound. An update's write holds against everything but a shutdown already begun.
    pub fn step_with(&mut self, now: Instant, i: &Inputs, cfg: &Config) -> Phase {
        self.low = if i.under_voltage { (self.low + 1).min(LOW_SHUTDOWN) } else { self.low.saturating_sub(1) };
        self.write = match (i.update, self.write) {
            (Update::Writing(done), Some((d, t))) if d == done => Some((d, t)),
            (Update::Writing(done), _) => Some((done, now)),
            _ => None,
        };
        let writing = self.writing(now);
        if matches!(self.phase, Phase::ShuttingDown(_)) {
            return self.phase;
        }
        let on = match i.ignition {
            Some(v) => {
                (self.last_ignition, self.unknown_since) = (Some(v), None);
                v
            }
            None => self.last_ignition != Some(false) && now.saturating_duration_since(*self.unknown_since.get_or_insert(now)) < UNKNOWN_FOR,
        };
        let off_since = if on { None } else { Some(*self.off_since.get_or_insert(now)) };
        self.off_since = off_since;
        match (self.phase, off_since) {
            (Phase::Running, Some(t)) if now.saturating_duration_since(t) >= IGN_DEBOUNCE => self.phase = Phase::Grace { since: t },
            // The ignition back within the grace period: a quick start, nothing shut down, the screen up again.
            (Phase::Grace { .. }, None) => (self.phase, self.stay_until, self.held_since, self.hold) = (Phase::Running, None, None, None),
            _ => {}
        }
        if let Phase::Grace { since } = self.phase
            && !cfg.stay_on
            && now >= self.grace_end(since, cfg)
        {
            self.hold = self.holding(now, i, writing);
            if self.hold.is_none() {
                self.phase = Phase::ShuttingDown(Reason::Ignition);
            }
        }
        // The car's battery: only with the ignition off (cranking and a charging alternator are not its state), over
        // "stay", "Stay on" and every hold but the update's write.
        let low_battery = !on && cfg.battery_cut.is_some_and(|cut| i.battery.is_some_and(|v| v < cut));
        self.battery_low = low_battery.then(|| self.battery_low.unwrap_or(now));
        if self.battery_low.is_some_and(|t| now.saturating_duration_since(t) >= BATT_FOR) && !writing {
            self.phase = Phase::ShuttingDown(Reason::Battery);
        }
        if self.low >= LOW_SHUTDOWN && !cfg.stay_on && !writing {
            self.phase = Phase::ShuttingDown(Reason::LowVoltage);
        }
        if !writing && let Some(r) = self.asked.take() {
            self.phase = Phase::ShuttingDown(Reason::Asked(r));
        }
        self.phase
    }

    /// An update's write is progressing (it moved within `WRITE_STALL`).
    fn writing(&self, now: Instant) -> bool {
        self.write.is_some_and(|(_, t)| now.saturating_duration_since(t) < WRITE_STALL)
    }

    /// When the grace period that began at `since` ends: its length, or a "Stay on"'s end if later.
    fn grace_end(&self, since: Instant, cfg: &Config) -> Instant {
        let end = since + cfg.grace;
        self.stay_until.map_or(end, |s| s.max(end))
    }

    /// What holds the power at the grace period's end, if anything: the bounds count from that end.
    fn holding(&mut self, now: Instant, i: &Inputs, writing: bool) -> Option<Hold> {
        let held = now.saturating_duration_since(*self.held_since.get_or_insert(now));
        let hold = if writing {
            Some(Hold::UpdateWrite)
        } else if i.update == Update::Trial && held < TRIAL_MAX {
            Some(Hold::UpdateTrial)
        } else if i.call && held < CALL_MAX {
            Some(Hold::Call)
        } else if i.recording && held < RECORD_MAX {
            Some(Hold::Recording)
        } else {
            None
        };
        if hold != self.hold
            && let Some(h) = hold
        {
            log::info!("power: ignition off; staying {} ({h:?})", h.words());
        }
        hold
    }

    /// O-1: a shutdown the user asked for (Restart, Power off), whatever the ignition and the "stay" setting; one
    /// already begun is kept. During an update's write it waits for the write's end (the banner says so).
    pub fn ask(&mut self, r: Request) {
        if matches!(self.phase, Phase::ShuttingDown(_)) {
            return;
        }
        match self.write.is_some() {
            true => self.asked = Some(r),
            false => self.phase = Phase::ShuttingDown(Reason::Asked(r)),
        }
    }

    /// f-install: "Stay on": the grace period runs to `minutes` from now at least (asked while the ignition is on, it
    /// is for the next stop within that time).
    pub fn stay(&mut self, now: Instant, minutes: u32) {
        self.stay_until = Some(now + Duration::from_secs(u64::from(minutes) * 60));
        (self.held_since, self.hold) = (None, None);
    }

    /// f-install: the banner offers "Stay on" (the grace period runs).
    pub fn offers_stay(&self) -> bool {
        matches!(self.phase, Phase::Grace { .. }) && self.hold.is_none()
    }

    pub fn dimmed(&self) -> bool {
        !matches!(self.phase, Phase::Running)
    }

    pub fn low_voltage(&self) -> bool {
        self.low >= LOW_WARN
    }

    /// The line the UI shows over every screen; empty when there is nothing to say.
    pub fn banner(&self, now: Instant, cfg: &Config) -> String {
        match self.phase {
            Phase::ShuttingDown(Reason::LowVoltage) => "Low voltage: shutting down".into(),
            Phase::ShuttingDown(Reason::Battery) => "The car's battery is low: shutting down to protect it".into(),
            Phase::ShuttingDown(Reason::Asked(Request::Reboot)) => "Restarting".into(),
            Phase::ShuttingDown(_) => "Shutting down".into(),
            _ if self.asked.is_some() => "Finishing the software update first, then shutting down".into(),
            _ if self.battery_low.is_some() => "The car's battery is low".into(),
            _ if self.low_voltage() => "Low voltage: check the power supply".into(),
            Phase::Grace { .. } if cfg.stay_on => "Ignition off".into(),
            Phase::Grace { .. } if let Some(h) = self.hold => format!("Ignition off: {}", h.words()),
            Phase::Grace { since } => {
                let left = self.grace_end(since, cfg).saturating_duration_since(now).as_secs();
                format!("Ignition off: power off in {}:{:02}", left / 60, left % 60)
            }
            Phase::Running => String::new(),
        }
    }
}

/// What the power thread tells the display thread (the dim and the banner), the status bar (the clock) and the
/// diagnostics page (`line`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PowerView {
    /// The software dim's black overlay, percent.
    pub dim: u8,
    pub banner: String,
    /// "14:05" in the `time_zone` setting, or "--:--" before any time.
    pub clock: String,
    /// False until a real source set the clock: the status bar marks the time as a guess.
    pub clock_verified: bool,
    pub line: String,
    /// f-install: the banner offers "Stay on" (a tap on it): the grace period runs.
    pub stay: bool,
}

/// The power thread's view, with a version that grows with each change, and the phone's time for the next tick.
#[derive(Clone, Default)]
pub struct PowerShared {
    view: Arc<Mutex<PowerView>>,
    version: Arc<AtomicU64>,
    phone: Arc<AtomicI64>,
    /// O-1: the user's Restart ('r') or Power off ('p') for the next tick; 0 for none.
    asked: Arc<AtomicU8>,
    /// f-install: what the display thread sees for the power machine: a call (1) and a recording (2) open, the car's
    /// battery in mV (0: no fresh real reading), and "Stay on" asked (minutes, taken at the next tick).
    busy: Arc<AtomicU8>,
    battery_mv: Arc<std::sync::atomic::AtomicU32>,
    stay: Arc<std::sync::atomic::AtomicU32>,
    /// f-install (L1): the maintainer confirmed the time shown, for the next tick.
    confirm_clock: Arc<std::sync::atomic::AtomicBool>,
    /// The HDMI monitor: what it can do as the helper last said, and Detect asked for a new look (taken at the next tick).
    hdmi: Arc<Mutex<Option<oneauto_screen::hdmi::Caps>>>,
    hdmi_detect: Arc<std::sync::atomic::AtomicBool>,
    /// The power button's short press blanked the screen (the backlight's floor); not saved, so every start is lit.
    screen_off: Arc<std::sync::atomic::AtomicBool>,
}

impl PowerShared {
    pub fn get(&self) -> PowerView {
        self.view.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn version(&self) -> u64 {
        self.version.load(Relaxed)
    }

    pub fn set(&self, v: PowerView) {
        let mut cur = self.view.lock().unwrap_or_else(PoisonError::into_inner);
        if *cur != v {
            *cur = v;
            self.version.fetch_add(1, Relaxed);
        }
    }

    /// The Devices page: what the HDMI monitor can do (`None` before the first look), and a new look.
    pub fn hdmi(&self) -> Option<oneauto_screen::hdmi::Caps> {
        *self.hdmi.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn hdmi_detect(&self) {
        self.hdmi_detect.store(true, Relaxed);
    }

    /// O-1: Settings › System's Restart or Power off, for the power thread's next tick (within a second): it shuts down
    /// as cleanly as at the ignition's end, then asks root.
    pub fn ask(&self, r: Request) {
        self.asked.store(byte(r), Relaxed);
    }

    /// f-install: from the display thread at each pass: a call dialled, ringing or running; a recording open; the
    /// car's battery (a fresh, real reading, never the simulator's).
    pub fn set_busy(&self, call: bool, recording: bool, battery: Option<f64>) {
        self.busy.store(u8::from(call) | u8::from(recording) << 1, Relaxed);
        self.battery_mv.store(battery.filter(|v| v.is_finite() && *v > 0.0).map_or(0, |v| (v * 1000.0).min(60_000.0) as u32), Relaxed);
    }

    /// f-install (L1): the maintainer says the clock shown is right (Devices › Clock module).
    pub fn confirm_clock(&self) {
        self.confirm_clock.store(true, Relaxed);
    }

    /// f-install: the banner's "Stay on" tapped: `STAY_MINUTES` from now, at the next tick.
    pub fn stay_on(&self) {
        self.stay.store(STAY_MINUTES, Relaxed);
    }

    /// The power button, pressed briefly: "Stay on" while the banner offers it, else the screen off or on again.
    pub fn button_short(&self) {
        if self.get().stay {
            self.stay_on();
        } else {
            self.screen_off.fetch_xor(true, Relaxed);
        }
    }

    /// The request asked and not yet taken, taken.
    pub fn take_ask(&self) -> Option<Request> {
        match self.asked.swap(0, Relaxed) {
            b'r' => Some(Request::Reboot),
            b'p' => Some(Request::PowerOff),
            _ => None,
        }
    }

    /// seam(aa-session): a time from the phone, Unix seconds, for the clock's next tick. Nothing calls it yet: no
    /// Android Auto or Bluetooth message is known to carry the phone's time (docs/design/power-clock.md).
    pub fn offer_phone(&self, unix_s: i64) {
        self.phone.store(unix_s, Relaxed);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    PowerOff,
    Reboot,
    /// Security audit M1: a phone was forgotten: root removes the hotspot's ap.conf, and its next start makes a new
    /// passphrase.
    NewPassphrase,
    /// S-H2: the OBD broker (oneauto-obd), started as its own uid if none runs.
    StartObd,
    /// f-mesh: the mesh messenger's process (oneauto-mesh), started as its own uid if none runs.
    StartMesh,
    /// N-1: the network helper (oneauto-net), Wi-Fi internet, started if none runs.
    StartNet,
    /// drive: the sensor process (oneauto-sensors), started as its own uid if none runs.
    StartSensors,
    /// f-radio: the radio process (oneauto-radio), started as its own uid if none runs; and the clock from RDS (the
    /// radio process's clock file, which root reads; only if nothing better set the time).
    StartRadio,
    RdsClock,
    /// drive: the clock from the GNSS receiver's first good fix (the sensor process's clock file, which root reads).
    GnssClock,
    /// devices: the Devices page changed what is added: root reads OneAuto's hw file again and brings up what needs
    /// root (the clock module's driver, the GNSS UART, the GPIO pins); a removal takes effect at the next start.
    Devices,
    /// f-install: the amplifier's remote-on output high, and low (`amp`): sequenced with the audio device.
    AmpOn,
    AmpOff,
    /// f-install: OneAuto's newest support bundle onto the card's boot partition.
    SupportCopy,
    /// vehnet: the CAN process (oneauto-can), after root brings up the interfaces OneAuto's can file names (a car's
    /// listen-only); started as its own uid if none runs.
    StartCan,
    /// M5 (security review 0.12.0): Bluetooth music's decoder (oneauto-btaudio), started as its own uid if none runs.
    StartBtAudio,
    /// g-mapproc: the map reader (oneauto-maps), started as its own uid if none runs.
    StartMaps,
    /// Decoder isolation (0.17.0): local music's decoder (oneauto-mediad), started as its own uid if none runs.
    StartMedia,
    /// g-mapproc: OneAuto's newest GPX track (the data partition's tracks/) copied to the first USB drive.
    CopyTrack,
    /// The HDMI display helper (oneauto-hdmi: the monitor's DDC/CI and CEC), started as root and dropping itself to its
    /// own uid, if none runs.
    StartHdmi,
    /// Offline spoken directions: the speech helper (oneauto-speechd, espeak-ng), started as its own uid if none runs.
    StartSpeech,
    /// Offline route and place search: the navigation helper (oneauto-navd), started as its own uid if none runs.
    StartNav,
    /// Vehicle parts: the second knob's and the fan's GPIO pins (OneAuto's `parts` file), exported and given to oneauto.
    Parts,
    /// The dashcam page's "Use this drive": root's storage helper pairs the labelled drive that is plugged in (its volume id
    /// is recorded) and mounts it read-write from then on; "Forget drive" removes the pairing.
    PairDashcam,
    ForgetDashcam,
    /// USB drive mode (docs/design/storage.md): root's oneauto-storage-mode takes the media partition away from OneAuto
    /// (which stopped using it first), shows it to a computer on the USB-C port and gives it back; and its end.
    StorageMode,
    StorageModeEnd,
}

/// Asks root's oneauto-power for `r`: one byte into its FIFO, opened without blocking, so with no helper reading
/// (ENXIO) this fails at once instead of waiting.
pub fn request(path: &Path, r: Request) -> std::io::Result<()> {
    use rustix::fs::{Mode, OFlags};
    let fd = rustix::fs::open(path, OFlags::WRONLY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY, Mode::empty())?;
    rustix::io::write(&fd, &[byte(r)])?;
    Ok(())
}

fn byte(r: Request) -> u8 {
    match r {
        Request::PowerOff => b'p',
        Request::Reboot => b'r',
        Request::NewPassphrase => b'k',
        Request::StartObd => b'o',
        Request::StartMesh => b'n',
        Request::StartNet => b'w',
        Request::StartSensors => b's',
        Request::StartRadio => b'f',
        Request::StartBtAudio => b'u',
        Request::RdsClock => b't',
        Request::GnssClock => b'g',
        Request::Devices => b'd',
        Request::AmpOn => b'a',
        Request::AmpOff => b'm',
        Request::SupportCopy => b'b',
        Request::StartCan => b'c',
        Request::StartMaps => b'y',
        Request::StartMedia => b'e',
        Request::CopyTrack => b'x',
        Request::StartHdmi => b'h',
        Request::StartSpeech => b'v',
        Request::StartNav => b'q',
        Request::Parts => b'i',
        Request::PairDashcam => b'j',
        Request::ForgetDashcam => b'J',
        Request::StorageMode => b'z',
        Request::StorageModeEnd => b'l',
    }
}

/// Where the power thread reads and writes; `Default` is the image's paths.
#[derive(Clone, Debug)]
pub struct Paths {
    pub saved: PathBuf,
    pub source: PathBuf,
    pub sim: PathBuf,
    /// Where sysfs is ("/"): the hwmon driver's throttling flags (diagnostics::read_throttled).
    pub root: PathBuf,
    pub pwm: PathBuf,
    pub request: PathBuf,
    /// The clean-shutdown marker the health layer looks for at the next boot (health::Config::clean).
    pub clean: PathBuf,
    /// N-1: the network helper's word once SNTP set the clock ("network <seconds>").
    pub net_clock: PathBuf,
    /// devices: the wired ignition from the sensor link (vehicle::Vehicle::ignition): 0 none (the simulated file),
    /// 1 off, 2 on.
    pub wired: std::sync::Arc<AtomicU8>,
    /// f-install: root's updater status (oneauto_update::helper::Status), for its write and trial.
    pub update: PathBuf,
    /// M4: root's base, the last trusted time (`oneauto_net::CLOCK_BASE`).
    pub base: PathBuf,
    /// The HDMI display helper's socket (oneauto_screen::hdmi::SOCKET).
    pub hdmi: PathBuf,
}

impl Default for Paths {
    fn default() -> Self {
        Paths {
            saved: clock::SAVED_PATH.into(),
            source: clock::SOURCE_PATH.into(),
            sim: ignition::SIM_PATH.into(),
            root: "/".into(),
            pwm: backlight::PWM_DIR.into(),
            request: REQUEST_PATH.into(),
            clean: crate::health::Config::on_the_pi().clean,
            net_clock: oneauto_net::CLOCK.into(),
            wired: Default::default(),
            update: crate::update::STATUS.into(),
            base: oneauto_net::CLOCK_BASE.into(),
            hdmi: oneauto_screen::hdmi::SOCKET.into(),
        }
    }
}

/// How often the threads' cores are looked at again (a thread started since is placed; off, the last pass resets them).
const PERF_EVERY: Duration = Duration::from_secs(2);

/// The HDMI helper is given this long to start before it is first asked.
const HDMI_START: Duration = Duration::from_secs(3);

/// The power thread's state; `tick` is one pass.
struct Power {
    paths: Paths,
    shared: PowerShared,
    machine: Machine,
    /// seam(car-integration): the simulated ignition until the car's input is built.
    ignition: Box<dyn Ignition>,
    /// The output with the setting it was opened for: a changed setting opens a new one.
    backlight: (String, Box<dyn Backlight>),
    level: Option<u8>,
    clock: ClockState,
    saved: Option<i64>,
    last_save: Instant,
    save_failed: bool,
    /// M4: root's base, and when this thread first saw that value.
    base: Option<(i64, Instant)>,
    /// When the shutdown was last asked of root; `None` before the first time.
    asked: Option<Instant>,
    /// The HDMI monitor (oneauto_screen::hdmi): its helper asked for at, OneAuto's side of the logic, and the link.
    hdmi: (Option<Instant>, oneauto_screen::hdmi::Control, Box<dyn oneauto_screen::hdmi::Link + Send>),
    /// Settings › System › Performance: the threads' cores, looked at every `PERF_EVERY`.
    perf: (crate::performance::Placer, Box<dyn crate::performance::Threads + Send>, Option<Instant>),
}

impl Power {
    fn new(paths: Paths, shared: PowerShared, now: Instant) -> Power {
        // An empty setting: the first tick opens the setting's own output.
        let hdmi_socket = paths.hdmi.clone();
        Power {
            saved: clock::read_saved(&paths.saved),
            ignition: Box::new(ignition::Wired { sim: ignition::Sim(paths.sim.clone()), wired: paths.wired.clone() }),
            backlight: (String::new(), backlight::open("", &paths.pwm)),
            paths,
            shared,
            machine: Machine::default(),
            level: None,
            clock: ClockState::default(),
            last_save: now,
            save_failed: false,
            base: None,
            asked: None,
            hdmi: (None, Default::default(), Box::new(oneauto_screen::hdmi::UnixLink(hdmi_socket))),
            perf: (Default::default(), Box::new(crate::performance::Proc), None),
        }
    }

    /// The HDMI monitor, when added (Devices) or being detected: starts the helper once, then lets the monitor hold the
    /// brightness (true) where it can, and turns the screen off and on with the ignition when that is chosen. Any error
    /// is the Control's: the software dim, and no retry for ten minutes.
    fn hdmi_tick(&mut self, now: Instant, s: &Settings, level: u8, phase: Phase, cfg: &Config) -> bool {
        let wanted = s.drive.has("hdmi");
        if !wanted && !self.shared.hdmi_detect.load(Relaxed) {
            return false;
        }
        let started = *self.hdmi.0.get_or_insert_with(|| {
            let _ = request(&self.paths.request, Request::StartHdmi);
            now
        });
        if now.saturating_duration_since(started) < HDMI_START {
            return false;
        }
        let (_, control, link) = &mut self.hdmi;
        if self.shared.hdmi_detect.swap(false, Relaxed) {
            control.probe(link.as_mut(), now);
        }
        if !wanted {
            *self.shared.hdmi.lock().unwrap_or_else(PoisonError::into_inner) = control.caps();
            return false;
        }
        let took = s.backlight == "software" && control.brightness(link.as_mut(), now, level);
        if s.screen.hdmi_off_with_ignition {
            let off = match phase {
                Phase::Running => false,
                Phase::Grace { since } => now >= since + cfg.grace,
                Phase::ShuttingDown(_) => true,
            };
            control.screen(link.as_mut(), now, !off);
        }
        *self.shared.hdmi.lock().unwrap_or_else(PoisonError::into_inner) = control.caps();
        took
    }

    /// One pass, about once a second, with the kernel's time `kernel` (Unix seconds). Returns the reason when the
    /// shutdown is to be asked of root now: at the first pass that decides it, then every `RETRY`.
    fn tick(&mut self, now: Instant, kernel: i64, s: &Settings) -> Option<Reason> {
        let p = &self.paths;
        if self.backlight.0 != s.backlight {
            (self.backlight, self.level) = ((s.backlight.clone(), backlight::open(&s.backlight, &p.pwm)), None);
        }
        if self.perf.2.is_none_or(|t| now.saturating_duration_since(t) >= PERF_EVERY) {
            self.perf.2 = Some(now);
            let n = self.perf.0.pass(self.perf.1.as_mut(), s.performance == "dedicated");
            if n > 0 {
                log::info!("power: performance {}: {n} threads placed", s.performance);
            }
        }
        let on = self.ignition.on();
        // Bit 0 of the firmware's flags, under-voltage now (R80), as the kernel polled it; an unpatched kernel's alarm
        // has only the sticky bit 16 (S-M3).
        let low = crate::diagnostics::read_throttled(&p.root).is_some_and(|(f, all)| f & if all { 1 } else { 1 << 16 } != 0);
        let cfg = Config::from(s);
        if let Some(r) = self.shared.take_ask() {
            self.machine.ask(r);
        }
        let stay = self.shared.stay.swap(0, Relaxed);
        if stay > 0 {
            log::info!("power: stay on for {stay} minutes, asked");
            self.machine.stay(now, stay);
        }
        let busy = self.shared.busy.load(Relaxed);
        let update = crate::data::read_text(&p.update, oneauto_update::helper::MAX_STATUS).map_or(Update::None, |t| Update::of_status(&t));
        let mv = self.shared.battery_mv.load(Relaxed);
        let inputs = Inputs { ignition: on, under_voltage: low, call: busy & 1 != 0, recording: busy & 2 != 0, update, battery: (mv > 0).then(|| f64::from(mv) / 1000.0) };
        let before = self.machine.phase();
        let phase = self.machine.step_with(now, &inputs, &cfg);
        if std::mem::discriminant(&before) != std::mem::discriminant(&phase) {
            log::info!("power: {before:?} -> {phase:?} (ignition {on:?}, under-voltage {low})");
        }
        let monitor = if self.shared.screen_off.load(Relaxed) { backlight::MIN_LEVEL as u8 } else { backlight::level(s, self.machine.dimmed()) };
        // The monitor's own brightness, when it holds it: the software dim then draws nothing.
        let took = self.hdmi_tick(now, s, monitor, phase, &cfg);
        let level = if took { 100 } else { monitor };
        if self.level != Some(level) {
            if let Err(e) = self.backlight.1.set(level) {
                log::warn!("power: backlight {}: {e}; using the software dim", s.backlight);
                self.backlight.1 = backlight::open("software", &self.paths.pwm);
                let _ = self.backlight.1.set(level);
            }
            self.level = Some(level);
        }
        self.clock_tick(now, kernel);
        let tz = clock::zone(&s.time_zone).or_else(|| clock::zone(clock::DEFAULT_ZONE));
        let hhmm = tz.as_ref().map_or_else(|| "--:--".into(), |z| clock::hhmm(z, self.clock.now(kernel)));
        let state = match phase {
            Phase::Running => "running".to_string(),
            Phase::Grace { .. } => format!("grace, {}", self.machine.banner(now, &cfg)),
            Phase::ShuttingDown(r) => format!("shutting down ({r:?})"),
        };
        let words = |on: Option<bool>| on.map_or("unknown", |on| if on { "on" } else { "off" });
        let (src, verified) = (self.clock.source.word(), self.clock.verified());
        let line = format!(
            "power: ignition {} (sim), {state}{}; backlight {} {monitor}%{}\nclock: {hhmm} {}, {}",
            words(on),
            if self.machine.low_voltage() { ", low voltage" } else { "" },
            s.backlight,
            if took { " (the monitor's own, over DDC/CI)" } else { "" },
            s.time_zone,
            if verified { format!("from the {src}") } else { format!("unverified ({src})") },
        );
        let (stay, mut banner) = (self.machine.offers_stay(), self.machine.banner(now, &cfg));
        if stay {
            banner += &format!(" · tap to stay on {STAY_MINUTES} min");
        }
        self.shared.set(PowerView { dim: self.backlight.1.overlay(), banner, clock: hhmm, clock_verified: verified, line, stay });
        match phase {
            Phase::ShuttingDown(r) if self.asked.is_none_or(|t| now.saturating_duration_since(t) >= RETRY) => Some(r),
            _ => None,
        }
    }

    /// Root's source and the phone's offer; a save when one is due, or when the clock has just become verified.
    fn clock_tick(&mut self, now: Instant, kernel: i64) {
        let was = self.clock.verified();
        let base = crate::data::read(&self.paths.base, 16).ok().and_then(|b| String::from_utf8_lossy(&b).trim().parse::<i64>().ok());
        if base != self.base.map(|b| b.0) {
            self.base = base.map(|b| (b, now));
        }
        let word = crate::data::read(&self.paths.source, 16).ok().map(|b| String::from_utf8_lossy(&b).trim().to_string());
        let from_root = word.as_deref().map_or(Source::None, Source::parse);
        // N-1: the network helper's SNTP (docs/design/network-design.md N16); L1 (f-install): unauthenticated, so a guess until
        // GNSS sets the clock or the maintainer confirms it (Devices › Clock module).
        let net = crate::data::read(&self.paths.net_clock, 32).is_ok_and(|b| b.starts_with(b"network "));
        self.clock.root(if net && !from_root.verified() { Source::Sntp } else { from_root });
        if self.shared.confirm_clock.swap(false, Relaxed) {
            self.clock.confirm();
            log::info!("clock: the user confirmed the time ({})", if self.clock.verified() { "the network's, now verified" } else { "nothing to confirm" });
        }
        // Root said "none": it found no usable saved time (none, garbage, or a planted one past its cap), so the file's
        // value is no floor for ours, and the next save replaces it.
        if word.as_deref() == Some("none") {
            self.saved = None;
        }
        let phone = self.shared.phone.swap(0, Relaxed);
        if phone != 0 && self.clock.phone(phone, kernel) {
            log::info!("clock: the phone's time, {}s from the kernel's", self.clock.offset);
        }
        if (self.clock.verified() && !was) || now.saturating_duration_since(self.last_save) >= clock::SAVE_EVERY {
            self.save(now, kernel);
        }
    }

    /// Saves the clock if time moves on, or a verified source set it.
    fn save(&mut self, now: Instant, kernel: i64) {
        self.last_save = now;
        let t = clock::to_save(self.clock.now(kernel), self.clock.verified(), self.base.map(|(b, at)| (b, now.saturating_duration_since(at))));
        if !clock::should_save(self.saved, t, self.clock.verified()) {
            return;
        }
        match clock::write_saved(&self.paths.saved, t) {
            Ok(()) => (self.saved, self.save_failed) = (Some(t), false),
            Err(e) if !std::mem::replace(&mut self.save_failed, true) => log::warn!("clock: cannot save {}: {e}", self.paths.saved.display()),
            Err(_) => {}
        }
    }

    /// The clean shutdown's own part: the audio stopped, the clock saved and synced, then root asked. Init's shutdown
    /// lines stop OneAuto and unmount the data partition.
    fn shut_down(&mut self, reason: Reason, now: Instant, kernel: i64, audio: Option<&AudioSink>) {
        if self.asked.is_none() {
            log::warn!("power: shutting down ({reason:?})");
            if let Some(a) = audio {
                a.shutdown(); // the audio thread fades out and closes the card (pre2), the amplifier off first (amp)
            }
            self.save(now, kernel);
            // This stop is asked for: the next boot counts no unclean stop. The data partition's atomic write: a FIFO, link or directory
            // planted there never blocks the shutdown (init's shutdown line writes it too, for a stop that isn't ours).
            if let Err(e) = crate::data::write_atomic(&self.paths.clean, b"") {
                log::warn!("power: clean-shutdown marker {}: {e}", self.paths.clean.display());
            }
            std::thread::sleep(Duration::from_millis(300)); // for the audio thread to close it
            rustix::fs::sync();
        }
        self.asked = Some(now);
        let r = if let Reason::Asked(r) = reason { r } else { Request::PowerOff };
        match request(&self.paths.request, r) {
            Ok(()) => log::info!("power: {r:?} asked of oneauto-power"),
            Err(e) => log::error!("power: cannot ask oneauto-power for {r:?} ({}: {e}); again in {RETRY:?}", self.paths.request.display()),
        }
    }
}

fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Tier 2: the power thread, which does nothing until the first frame is on screen (or `SPLASH_WAIT` without a
/// display), then samples once a second.
pub fn spawn(gate: FirstCommit, hub: SettingsHub, shared: PowerShared, audio: AudioSink, wired: std::sync::Arc<AtomicU8>) {
    spawn_with(gate, hub, shared, Some(audio), Paths { wired, ..Paths::default() }, Duration::from_secs(1));
}

pub fn spawn_with(gate: FirstCommit, hub: SettingsHub, shared: PowerShared, audio: Option<AudioSink>, paths: Paths, every: Duration) -> std::thread::JoinHandle<()> {
    let run = move || {
        if !gate.wait(SPLASH_WAIT) {
            log::warn!("no frame on screen within {SPLASH_WAIT:?}; starting power anyway");
        }
        // A panic starts it again 1 s later, in a new grace period if one was running: it must not stop for good.
        crate::panics::restarting("power", || {
            let mut p = Power::new(paths.clone(), shared.clone(), Instant::now());
            loop {
                let (now, kernel) = (Instant::now(), unix_now());
                if let Some(reason) = p.tick(now, kernel, &hub.get()) {
                    p.shut_down(reason, now, kernel, audio.as_ref());
                }
                std::thread::sleep(every);
            }
        })
    };
    std::thread::Builder::new().name("power".into()).spawn(run).expect("start the power thread")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::AudioMsg;

    const T0: i64 = 1_795_941_000; // 2026-11-29 08:30 UTC

    fn cfg(grace: u64, stay_on: bool) -> Config {
        Config { grace: Duration::from_secs(grace), stay_on, battery_cut: None }
    }

    #[test]
    fn grace_then_shutdown() {
        let (c, t) = (cfg(60, false), Instant::now());
        let mut m = Machine::default();
        assert_eq!(m.step(t, Some(true), false, &c), Phase::Running);
        assert!(!m.dimmed() && m.banner(t, &c).is_empty());
        assert_eq!(m.step(t, Some(false), false, &c), Phase::Running, "not yet: the ignition drops for a second while cranking");
        assert_eq!(m.step(t + IGN_DEBOUNCE, Some(false), false, &c), Phase::Grace { since: t }, "the grace period counts from the first off");
        assert!(m.dimmed());
        assert_eq!(m.banner(t + Duration::from_secs(1), &c), "Ignition off: power off in 0:59");
        assert_eq!(m.step(t + Duration::from_secs(59), Some(false), false, &c), Phase::Grace { since: t });
        assert_eq!(m.step(t + Duration::from_secs(60), Some(false), false, &c), Phase::ShuttingDown(Reason::Ignition));
        assert_eq!(m.banner(t, &c), "Shutting down");
        assert_eq!(m.step(t + Duration::from_secs(61), Some(true), false, &c), Phase::ShuttingDown(Reason::Ignition), "too late to call off");
    }

    #[test]
    fn ignition_back_within_grace_keeps_running() {
        let (c, t) = (cfg(300, false), Instant::now());
        let mut m = Machine::default();
        m.step(t, Some(false), false, &c);
        m.step(t + IGN_DEBOUNCE, Some(false), false, &c);
        assert_eq!(m.banner(t + Duration::from_secs(28), &c), "Ignition off: power off in 4:32");
        assert_eq!(m.step(t + Duration::from_secs(120), Some(true), false, &c), Phase::Running);
        assert!(!m.dimmed());
        // A second stop starts its own grace period.
        let t2 = t + Duration::from_secs(400);
        m.step(t2, Some(false), false, &c);
        assert_eq!(m.step(t2 + IGN_DEBOUNCE, Some(false), false, &c), Phase::Grace { since: t2 });
    }

    #[test]
    fn zero_grace_shuts_down_at_once_and_unknown_is_on() {
        let (c, t) = (cfg(0, false), Instant::now());
        let mut m = Machine::default();
        assert_eq!(m.step(t, None, false, &c), Phase::Running, "an unreadable ignition is on (for UNKNOWN_FOR)");
        assert_eq!(m.step(t, Some(false), false, &c), Phase::Running, "debounced even with no grace period: cranking");
        assert_eq!(m.step(t + IGN_DEBOUNCE, Some(false), false, &c), Phase::ShuttingDown(Reason::Ignition));
    }

    /// M1 (security review 0.12.0): a missing ignition reading is on only for `UNKNOWN_FOR` (a sensor process
    /// restarting), then off: the grace period, then a clean shutdown. After a known "off", unknown stays off, so a
    /// crash-looping input never resets the grace period.
    #[test]
    fn a_missing_ignition_reading_ends_in_the_safe_default() {
        let (c, t) = (cfg(60, false), Instant::now());
        let mut m = Machine::default();
        assert_eq!(m.step(t, Some(true), false, &c), Phase::Running);
        assert_eq!(m.step(t + Duration::from_secs(1), None, false, &c), Phase::Running, "a moment without a reading: on");
        let gone = t + Duration::from_secs(1) + UNKNOWN_FOR;
        assert_eq!(m.step(gone, None, false, &c), Phase::Running, "off from now: the debounce first");
        assert_eq!(m.step(gone + IGN_DEBOUNCE, None, false, &c), Phase::Grace { since: gone });
        assert_eq!(m.step(gone + Duration::from_secs(60), None, false, &c), Phase::ShuttingDown(Reason::Ignition), "a clean shutdown");
        // Off, then the input crash-loops: unknown readings keep it off and never restart the grace period.
        let mut m = Machine::default();
        assert_eq!(m.step(t, Some(false), false, &c), Phase::Running);
        assert_eq!(m.step(t + IGN_DEBOUNCE, Some(false), false, &c), Phase::Grace { since: t });
        for k in 4..60 {
            let i = if k % 2 == 0 { None } else { Some(false) };
            assert_eq!(m.step(t + Duration::from_secs(k), i, false, &c), Phase::Grace { since: t }, "{k}");
        }
        assert_eq!(m.step(t + Duration::from_secs(60), None, false, &c), Phase::ShuttingDown(Reason::Ignition));
    }

    #[test]
    fn stay_dims_but_never_powers_off() {
        let (c, t) = (cfg(0, true), Instant::now());
        let mut m = Machine::default();
        for i in 0..200 {
            let want = if Duration::from_secs(i) < IGN_DEBOUNCE { Phase::Running } else { Phase::Grace { since: t } };
            assert_eq!(m.step(t + Duration::from_secs(i), Some(false), true, &c), want);
        }
        assert!(m.dimmed() && m.low_voltage());
        assert_eq!(m.banner(t, &c), "Low voltage: check the power supply");
        let mut m = Machine::default();
        m.step(t, Some(false), false, &c);
        m.step(t + IGN_DEBOUNCE, Some(false), false, &c);
        assert_eq!(m.banner(t, &c), "Ignition off");
    }

    #[test]
    fn low_voltage_warns_then_shuts_down() {
        let (c, t) = (cfg(300, false), Instant::now());
        let mut m = Machine::default();
        m.step(t, Some(true), true, &c);
        m.step(t, Some(true), true, &c);
        assert!(!m.low_voltage(), "a cranking dip of two samples says nothing");
        m.step(t, Some(true), true, &c);
        assert!(m.low_voltage());
        assert_eq!(m.banner(t, &c), "Low voltage: check the power supply");
        // A flickering flag still counts: two bad samples for each good one.
        let mut phase = Phase::Running;
        for i in 0..200 {
            phase = m.step(t, Some(true), i % 3 != 0, &c);
            if phase != Phase::Running {
                break;
            }
        }
        assert_eq!(phase, Phase::ShuttingDown(Reason::LowVoltage));
        assert_eq!(m.banner(t, &c), "Low voltage: shutting down");
        // Good samples bring the count down again.
        let mut m = Machine::default();
        for _ in 0..10 {
            m.step(t, Some(true), true, &c);
        }
        for _ in 0..10 {
            m.step(t, Some(true), false, &c);
        }
        assert!(!m.low_voltage() && m.banner(t, &c).is_empty());
    }

    /// f-install: Inputs with the ignition off and the rest as given.
    fn off(f: impl FnOnce(&mut Inputs)) -> Inputs {
        let mut i = Inputs { ignition: Some(false), ..Default::default() };
        f(&mut i);
        i
    }

    /// The machine with its grace period run out at `t + grace` (the debounce passed at `t + IGN_DEBOUNCE`).
    fn at_grace_end(c: &Config, t: Instant, i: &Inputs) -> (Machine, Instant) {
        let mut m = Machine::default();
        m.step_with(t, i, c);
        m.step_with(t + IGN_DEBOUNCE, i, c);
        (m, t + c.grace)
    }

    #[test]
    fn a_cranking_brown_out_is_ignored() {
        let (c, t) = (cfg(60, false), Instant::now());
        let mut m = Machine::default();
        for ms in (0..2_500).step_by(500) {
            assert_eq!(m.step(t + Duration::from_millis(ms), Some(false), true, &c), Phase::Running, "ACC dropped while cranking");
            assert!(!m.dimmed());
        }
        m.step(t + Duration::from_millis(2_600), Some(true), false, &c);
        // A new drop starts its own debounce.
        assert_eq!(m.step(t + Duration::from_secs(4), Some(false), false, &c), Phase::Running);
        assert_eq!(m.step(t + Duration::from_secs(7), Some(false), false, &c), Phase::Grace { since: t + Duration::from_secs(4) });
    }

    #[test]
    fn a_call_holds_the_power_until_it_ends_bounded() {
        let (c, t) = (cfg(60, false), Instant::now());
        let call = off(|i| i.call = true);
        let (mut m, end) = at_grace_end(&c, t, &call);
        assert_eq!(m.step_with(end, &call, &c), Phase::Grace { since: t });
        assert_eq!(m.banner(end, &c), "Ignition off: on until the call ends");
        assert!(!m.offers_stay());
        assert_eq!(m.step_with(end + Duration::from_secs(600), &call, &c), Phase::Grace { since: t });
        assert_eq!(m.step_with(end + Duration::from_secs(601), &off(|_| {}), &c), Phase::ShuttingDown(Reason::Ignition), "the call ended");
        // A call that never ends: the bound.
        let (mut m, end) = at_grace_end(&c, t, &call);
        m.step_with(end, &call, &c);
        assert_eq!(m.step_with(end + CALL_MAX, &call, &c), Phase::ShuttingDown(Reason::Ignition));
    }

    #[test]
    fn an_update_write_is_never_cut_and_its_trial_is_waited_for() {
        let (c, t) = (cfg(0, false), Instant::now());
        let w = |done| off(|i| i.update = Update::Writing(done));
        let (mut m, end) = at_grace_end(&c, t, &w(1));
        let end = end + IGN_DEBOUNCE;
        for n in 0..100u64 {
            assert!(matches!(m.step_with(end + Duration::from_secs(n * 60), &w(n + 2), &c), Phase::Grace { .. }), "an hour and more while it progresses");
        }
        assert_eq!(m.banner(end, &c), "Ignition off: finishing the software update first");
        // The Pi's own supply failing and the car's battery low wait for it too; the user's Power off as well.
        m.ask(Request::PowerOff);
        let low = Inputs { under_voltage: true, battery: Some(10.0), ..w(102) };
        let c2 = Config { battery_cut: Some(11.6), ..c };
        for n in 0..70 {
            assert!(matches!(m.step_with(end + Duration::from_secs(6000 + n), &low, &c2), Phase::Grace { .. }));
        }
        assert_eq!(m.banner(end, &c2), "Finishing the software update first, then shutting down");
        // Written: the user's Power off now.
        assert_eq!(m.step_with(end + Duration::from_secs(7000), &off(|_| {}), &c2), Phase::ShuttingDown(Reason::Asked(Request::PowerOff)));
        // A write that stopped moving holds no longer.
        let (mut m, end) = at_grace_end(&c, t, &w(5));
        let end = end + IGN_DEBOUNCE;
        m.step_with(end, &w(5), &c);
        assert_eq!(m.step_with(end + WRITE_STALL, &w(5), &c), Phase::ShuttingDown(Reason::Ignition));
        // The trial boot: held until its verdict, bounded.
        let trial = off(|i| i.update = Update::Trial);
        let (mut m, end) = at_grace_end(&c, t, &trial);
        let end = end + IGN_DEBOUNCE;
        assert!(matches!(m.step_with(end, &trial, &c), Phase::Grace { .. }));
        assert_eq!(m.step_with(end + Duration::from_secs(30), &off(|_| {}), &c), Phase::ShuttingDown(Reason::Ignition), "its verdict came");
        let (mut m, end) = at_grace_end(&c, t, &trial);
        let end = end + IGN_DEBOUNCE;
        m.step_with(end, &trial, &c);
        assert_eq!(m.step_with(end + TRIAL_MAX, &trial, &c), Phase::ShuttingDown(Reason::Ignition));
    }

    #[test]
    fn a_recording_is_closed_first_bounded() {
        let (c, t) = (cfg(30, false), Instant::now());
        let rec = off(|i| i.recording = true);
        let (mut m, end) = at_grace_end(&c, t, &rec);
        assert!(matches!(m.step_with(end, &rec, &c), Phase::Grace { .. }));
        assert_eq!(m.banner(end, &c), "Ignition off: on until the recording is closed");
        assert_eq!(m.step_with(end + RECORD_MAX, &rec, &c), Phase::ShuttingDown(Reason::Ignition));
    }

    #[test]
    fn stay_on_extends_the_grace_and_the_ignition_back_cancels_it() {
        let (c, t) = (cfg(60, false), Instant::now());
        let (mut m, end) = at_grace_end(&c, t, &off(|_| {}));
        assert!(m.offers_stay());
        m.stay(t + Duration::from_secs(30), STAY_MINUTES);
        assert!(matches!(m.step_with(end, &off(|_| {}), &c), Phase::Grace { .. }), "stayed on");
        assert_eq!(m.banner(t + Duration::from_secs(30), &c), "Ignition off: power off in 30:00");
        let stay_end = t + Duration::from_secs(30 + 60 * u64::from(STAY_MINUTES));
        assert!(matches!(m.step_with(stay_end - Duration::from_secs(1), &off(|_| {}), &c), Phase::Grace { .. }));
        // A quick start: the ignition back during the grace period calls the shutdown off, the screen comes up.
        assert_eq!(m.step(stay_end - Duration::from_millis(500), Some(true), false, &c), Phase::Running);
        assert!(!m.dimmed());
        // The next stop has the plain grace period again.
        let t2 = stay_end + Duration::from_secs(10);
        let (mut m2, _) = (m, ());
        m2.step(t2, Some(false), false, &c);
        m2.step(t2 + IGN_DEBOUNCE, Some(false), false, &c);
        assert_eq!(m2.step(t2 + Duration::from_secs(60), Some(false), false, &c), Phase::ShuttingDown(Reason::Ignition));
    }

    #[test]
    fn the_battery_cut_off_protects_the_car_battery() {
        let t = Instant::now();
        let low = |v| off(|i| i.battery = Some(v));
        // Off by default: nothing happens however low it reads.
        let c = cfg(3600, true);
        let mut m = Machine::default();
        for n in 0..120 {
            assert!(!matches!(m.step_with(t + Duration::from_secs(n), &low(10.5), &c), Phase::ShuttingDown(_)));
        }
        // On at 11.6 V: 30 s below it with the ignition off shuts down, over "stay" and a call.
        let c = Config { battery_cut: Some(11.6), ..cfg(3600, true) };
        let mut m = Machine::default();
        let busy = Inputs { call: true, ..low(11.4) };
        assert!(matches!(m.step_with(t, &busy, &c), Phase::Running));
        assert_eq!(m.banner(t, &c), "The car's battery is low");
        assert!(!matches!(m.step_with(t + BATT_FOR - Duration::from_secs(1), &busy, &c), Phase::ShuttingDown(_)));
        assert_eq!(m.step_with(t + BATT_FOR, &busy, &c), Phase::ShuttingDown(Reason::Battery));
        assert_eq!(m.banner(t, &c), "The car's battery is low: shutting down to protect it");
        // A reading back above it starts the count again; with the ignition on (cranking, the alternator) it never counts.
        let mut m = Machine::default();
        m.step_with(t, &low(11.0), &c);
        m.step_with(t + Duration::from_secs(20), &low(12.2), &c);
        assert!(!matches!(m.step_with(t + Duration::from_secs(40), &low(11.0), &c), Phase::ShuttingDown(_)));
        let on = Inputs { ignition: Some(true), battery: Some(9.5), ..Default::default() };
        let mut m = Machine::default();
        for n in 0..120 {
            assert_eq!(m.step_with(t + Duration::from_secs(n), &on, &c), Phase::Running);
        }
        // No reading (no OBD adapter, the simulator's): nothing.
        let mut m = Machine::default();
        for n in 0..120 {
            assert!(!matches!(m.step_with(t + Duration::from_secs(n), &off(|_| {}), &c), Phase::ShuttingDown(Reason::Battery)));
        }
    }

    #[test]
    fn the_updaters_status_is_read_for_its_write_and_trial() {
        let head = "version 0.11.0\nbuild b1\nkind car\nfrom 0.11.0\n";
        assert_eq!(Update::of_status(&format!("{head}state installing 0.12.0 4096 1048576\nnotice 0\n")), Update::Writing(4096));
        assert_eq!(Update::of_status(&format!("{head}state trial 0.12.0\nnotice 0\n")), Update::Trial);
        assert_eq!(Update::of_status(&format!("{head}state idle\nnotice 0\n")), Update::None);
        assert_eq!(Update::of_status("state installing 1 2 3"), Update::None, "unreadable: none");
    }

    #[test]
    fn the_amplifier_requests_are_their_bytes() {
        assert_eq!((byte(Request::AmpOn), byte(Request::AmpOff)), (b'a', b'm'));
        assert_eq!(byte(Request::StartHdmi), b'h');
    }

    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn paths(name: &str) -> (Dir, Paths) {
        let d = std::env::temp_dir().join(format!("oneauto-power-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let p = Paths {
            saved: d.join("clock"),
            source: d.join("oneauto-clock"),
            sim: d.join("ignition"),
            root: d.clone(),
            pwm: d.join("pwm0"),
            request: d.join("request"),
            clean: d.join("clean-shutdown"),
            net_clock: d.join("net-clock"),
            base: d.join("clock-base"),
            wired: Default::default(),
            update: d.join("update-status"),
            hdmi: d.join("hdmi-sock"),
        };
        (Dir(d), p)
    }

    fn fifo(p: &Path) {
        rustix::fs::mknodat(rustix::fs::CWD, p, rustix::fs::FileType::Fifo, rustix::fs::Mode::from_raw_mode(0o620), 0).unwrap();
    }

    #[test]
    fn request_is_one_byte_and_never_blocks() {
        let (_d, p) = paths("request");
        assert!(request(&p.request, Request::PowerOff).is_err(), "no FIFO");
        fifo(&p.request);
        let e = request(&p.request, Request::PowerOff).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(rustix::io::Errno::NXIO.raw_os_error()), "no reader: ENXIO at once, no wait");
        // Every request root accepts, each its own byte (the features merged in 0.12 each added one: keep them distinct).
        let all = [(Request::PowerOff, b'p'), (Request::Reboot, b'r'), (Request::NewPassphrase, b'k'), (Request::StartObd, b'o'), (Request::StartNet, b'w'), (Request::StartSensors, b's'), (Request::GnssClock, b'g'), (Request::Devices, b'd'), (Request::AmpOn, b'a'), (Request::AmpOff, b'm'), (Request::SupportCopy, b'b'), (Request::StartCan, b'c'), (Request::StartMesh, b'n'), (Request::StartRadio, b'f'), (Request::RdsClock, b't'), (Request::StartBtAudio, b'u'), (Request::StartMaps, b'y'), (Request::StartMedia, b'e'), (Request::CopyTrack, b'x'), (Request::StartHdmi, b'h'), (Request::StartSpeech, b'v'), (Request::StartNav, b'q'), (Request::Parts, b'i'), (Request::PairDashcam, b'j'), (Request::ForgetDashcam, b'J'), (Request::StorageMode, b'z'), (Request::StorageModeEnd, b'l')];
        let mut bytes: Vec<u8> = all.iter().map(|a| a.1).collect();
        bytes.sort_unstable();
        bytes.dedup();
        assert_eq!(bytes.len(), all.len(), "two requests share a byte");
        for (r, byte) in all {
            let q = p.request.clone();
            let reader = std::thread::spawn(move || std::fs::read(q).unwrap());
            // The reader's open is waiting for a writer, so it counts as a reader: retry until it is there.
            let mut tries = 0;
            while request(&p.request, r).is_err() {
                tries += 1;
                assert!(tries < 200);
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(reader.join().unwrap(), [byte]);
        }
    }

    fn settings() -> Settings {
        Settings { grace_s: 0, backlight: "software".into(), brightness_day: 80, ..Default::default() }
    }

    #[test]
    fn tick_dims_and_shuts_down_cleanly() {
        let (_d, p) = paths("tick");
        let shared = PowerShared::default();
        let t = Instant::now();
        let mut pw = Power::new(p.clone(), shared.clone(), t);
        let s = Settings { grace_s: 60, ..settings() };
        assert_eq!(pw.tick(t, T0, &s), None);
        let v = shared.get();
        assert_eq!((v.dim, v.banner.as_str()), (20, ""), "day level 80: a 20% overlay");
        assert!(v.line.contains("power: ignition on (sim), running"), "{}", v.line);
        std::fs::write(&p.sim, "0\n").unwrap();
        assert_eq!(pw.tick(t + Duration::from_secs(1), T0 + 1, &s), None);
        assert_eq!(shared.get().banner, "", "the cranking debounce");
        assert_eq!(pw.tick(t + Duration::from_secs(4), T0 + 4, &s), None);
        let v = shared.get();
        assert_eq!((v.dim, v.banner.as_str(), v.stay), (80, "Ignition off: power off in 0:57 · tap to stay on 30 min", true), "dimmed to a quarter of 80");
        assert_eq!(pw.tick(t + Duration::from_secs(61), T0 + 61, &s), Some(Reason::Ignition));
        assert_eq!(pw.tick(t + Duration::from_secs(62), T0 + 62, &s), Some(Reason::Ignition), "until it is asked");
        // The shutdown: the session's audio ends, the clock is saved, root is asked (no helper here: it says so).
        let (audio, rx) = AudioSink::new();
        pw.shut_down(Reason::Ignition, t + Duration::from_secs(62), T0 + 62, Some(&audio));
        assert_eq!(rx.try_recv(), Ok(AudioMsg::Shutdown));
        assert_eq!(clock::read_saved(&p.saved), Some(T0 + 62));
        assert!(p.clean.is_file(), "the clean-shutdown marker, for the next boot's health count");
        assert_eq!(pw.tick(t + Duration::from_secs(63), T0 + 63, &s), None, "asked: wait before asking again");
        assert_eq!(pw.tick(t + Duration::from_secs(73), T0 + 73, &s), Some(Reason::Ignition), "again after RETRY");
    }

    /// O-1: Settings › System's Restart and Power off. The next tick takes the request (whatever the ignition and the
    /// "stay" setting), the banner says so, the shutdown is the clean one, and root gets 'r' or 'p'. Once begun, a
    /// shutdown isn't turned into another.
    #[test]
    fn asked_restart_and_power_off_shut_down_cleanly() {
        for (r, byte, banner) in [(Request::Reboot, b'r', "Restarting"), (Request::PowerOff, b'p', "Shutting down")] {
            let (_d, p) = paths(&format!("asked-{}", byte as char));
            fifo(&p.request);
            let shared = PowerShared::default();
            let t = Instant::now();
            let mut pw = Power::new(p.clone(), shared.clone(), t);
            let s = Settings { grace_s: 60, shutdown: "stay".into(), ..settings() };
            assert_eq!(pw.tick(t, T0, &s), None);
            shared.ask(r);
            assert_eq!(pw.tick(t + Duration::from_secs(1), T0 + 1, &s), Some(Reason::Asked(r)));
            assert_eq!(shared.get().banner, banner);
            shared.ask(if r == Request::Reboot { Request::PowerOff } else { Request::Reboot });
            assert_eq!(pw.tick(t + Duration::from_secs(2), T0 + 2, &s), Some(Reason::Asked(r)), "not turned into the other");
            let q = p.request.clone();
            let reader = std::thread::spawn(move || std::fs::read(q).unwrap());
            for _ in 0..200 {
                pw.shut_down(Reason::Asked(r), t + Duration::from_secs(2), T0 + 2, None);
                if reader.is_finished() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let got = reader.join().unwrap();
            assert!(!got.is_empty() && got.iter().all(|&b| b == byte), "{got:?}");
            assert!(p.clean.is_file() && clock::read_saved(&p.saved) == Some(T0 + 2), "the clean shutdown first");
        }
    }

    #[test]
    fn tick_saves_rarely_and_never_backwards() {
        let (_d, p) = paths("save");
        clock::write_saved(&p.saved, T0).unwrap();
        let shared = PowerShared::default();
        let t = Instant::now();
        let mut pw = Power::new(p.clone(), shared.clone(), t);
        let s = settings();
        // Before root's restore the kernel is behind the saved time: nothing is written, however long.
        pw.tick(t + clock::SAVE_EVERY, 1_000, &s);
        assert_eq!(clock::read_saved(&p.saved), Some(T0));
        assert_eq!(shared.get().clock, "--:--");
        std::fs::write(&p.source, "saved\n").unwrap();
        pw.tick(t + clock::SAVE_EVERY + Duration::from_secs(1), T0 + 100, &s);
        assert_eq!(clock::read_saved(&p.saved), Some(T0), "not due yet");
        let v = shared.get();
        assert_eq!((v.clock.as_str(), v.clock_verified), ("14:01", false));
        assert!(v.line.contains("clock: 14:01 Asia/Kolkata, unverified (saved)"), "{}", v.line);
        pw.tick(t + clock::SAVE_EVERY * 2 + Duration::from_secs(1), T0 + 700, &s);
        assert_eq!(clock::read_saved(&p.saved), Some(T0 + 700));
        // A verified source is saved at once, even behind the saved time.
        std::fs::write(&p.source, "rtc\n").unwrap();
        pw.tick(t + clock::SAVE_EVERY * 2 + Duration::from_secs(2), T0 + 500, &s);
        assert_eq!(clock::read_saved(&p.saved), Some(T0 + 500));
        let v = shared.get();
        assert!(v.clock_verified && v.line.contains("from the rtc"), "{}", v.line);
    }

    /// Root said "none": it found no usable saved time (a planted future one, past its 10-year cap, say), so the next
    /// save replaces it, though it reads as later than now.
    #[test]
    fn tick_replaces_a_saved_time_root_rejected() {
        let (_d, p) = paths("rejected");
        std::fs::write(&p.saved, "4000000000\n").unwrap();
        std::fs::write(&p.source, "none\n").unwrap();
        let t = Instant::now();
        let mut pw = Power::new(p.clone(), PowerShared::default(), t);
        pw.tick(t + clock::SAVE_EVERY, T0, &settings());
        assert_eq!(clock::read_saved(&p.saved), Some(T0));
    }

    #[test]
    fn tick_takes_the_phones_time_over_the_saved_one() {
        let (_d, p) = paths("phone");
        std::fs::write(&p.source, "saved\n").unwrap();
        let shared = PowerShared::default();
        let t = Instant::now();
        let mut pw = Power::new(p, shared.clone(), t);
        shared.offer_phone(T0 + 3600);
        pw.tick(t, T0, &settings());
        let v = shared.get();
        assert_eq!((v.clock.as_str(), v.clock_verified), ("15:00", true));
    }

    #[test]
    fn hardware_backlight_failure_falls_back_to_the_software_dim() {
        let (_d, p) = paths("fallback");
        let shared = PowerShared::default();
        let t = Instant::now();
        let mut pw = Power::new(p, shared.clone(), t);
        pw.tick(t, T0, &Settings { backlight: "pwm".into(), ..settings() });
        assert_eq!(shared.get().dim, 20, "no PWM line: the overlay does it");
    }

    /// The HDMI monitor: with the device added and DDC/CI answering, the monitor holds the brightness and the software dim
    /// draws nothing; an error puts the dim back for ten minutes; the screen goes off with the ignition only when chosen.
    #[test]
    fn the_monitor_holds_the_brightness_and_an_error_falls_back_to_the_software_dim() {
        use oneauto_screen::hdmi::{Caps, Link};
        use std::sync::Arc;
        struct Fake(Arc<Mutex<(Vec<String>, bool)>>);
        impl Link for Fake {
            fn ask(&mut self, line: &str) -> std::io::Result<String> {
                let mut g = self.0.lock().unwrap();
                g.0.push(line.into());
                if g.1 { Err(std::io::Error::other("gone")) } else if line == "caps" { Ok(Caps { ddc: true, cec: true }.line()) } else { Ok("ok".into()) }
            }
        }
        let (_d, p) = paths("hdmi");
        let shared = PowerShared::default();
        let t = Instant::now();
        let mut pw = Power::new(p, shared.clone(), t);
        let log = Arc::new(Mutex::new((Vec::new(), false)));
        pw.hdmi.2 = Box::new(Fake(log.clone()));
        let s = Settings { drive: crate::settings::DriveSettings { added: vec!["hdmi".into()], ..Default::default() }, screen: oneauto_screen::Settings { hdmi_off_with_ignition: true, ..Default::default() }, ..settings() };
        // Not added: nothing is asked, the software dim as before.
        pw.tick(t, T0, &settings());
        assert!(log.lock().unwrap().0.is_empty());
        assert_eq!(shared.get().dim, 20);
        // Added: the helper is given its three seconds, then the monitor holds 80 % and no dim is drawn.
        let t1 = t + Duration::from_secs(1);
        pw.tick(t1, T0, &s);
        assert!(log.lock().unwrap().0.is_empty(), "the helper is still starting");
        let t2 = t + Duration::from_secs(5);
        pw.tick(t2, T0, &s);
        assert_eq!(log.lock().unwrap().0, ["caps", "brightness 80"]);
        assert_eq!((shared.get().dim, shared.hdmi()), (0, Some(Caps { ddc: true, cec: true })));
        // An error: the software dim is back at once, and nothing more is asked for ten minutes.
        log.lock().unwrap().1 = true;
        let s_night = Settings { brightness_day: 60, ..s.clone() };
        pw.tick(t2 + Duration::from_secs(2), T0, &s_night);
        assert_eq!(shared.get().dim, 40, "the software dim");
        let asked = log.lock().unwrap().0.len();
        pw.tick(t2 + Duration::from_secs(400), T0, &s_night);
        assert_eq!(log.lock().unwrap().0.len(), asked, "no retry");
        assert_eq!(shared.get().dim, 40);
    }

    /// Performance: with the setting on the threads are placed at the next pass, then looked at every two seconds; off, reset.
    #[test]
    fn the_performance_setting_places_the_threads_and_off_resets_them() {
        type Calls = Vec<(i32, Vec<usize>)>;
        struct Rec(Arc<Mutex<Calls>>);
        impl crate::performance::Threads for Rec {
            fn cores(&self) -> usize {
                4
            }
            fn list(&self) -> Vec<(i32, String)> {
                vec![(1, "display".into()), (2, "power".into())]
            }
            fn set(&mut self, tid: i32, cpus: &[usize]) -> std::io::Result<()> {
                self.0.lock().unwrap().push((tid, cpus.to_vec()));
                Ok(())
            }
        }
        use std::sync::Arc;
        let (_d, p) = paths("perf");
        let t = Instant::now();
        let mut pw = Power::new(p, PowerShared::default(), t);
        let rec = Arc::new(Mutex::new(Vec::new()));
        pw.perf.1 = Box::new(Rec(rec.clone()));
        pw.tick(t, T0, &settings());
        assert!(rec.lock().unwrap().is_empty(), "off by default: no thread is touched");
        let on = Settings { performance: "dedicated".into(), ..settings() };
        pw.tick(t + Duration::from_secs(3), T0, &on);
        assert_eq!(*rec.lock().unwrap(), [(1, vec![3]), (2, vec![0, 1, 2])]);
        rec.lock().unwrap().clear();
        pw.tick(t + Duration::from_secs(4), T0, &on);
        pw.tick(t + Duration::from_secs(6), T0, &settings());
        assert_eq!(*rec.lock().unwrap(), [(1, vec![0, 1, 2, 3]), (2, vec![0, 1, 2, 3])], "off again: every core, without a restart");
    }

    /// Tier 2: nothing is read, written or shown before the first frame.
    #[test]
    fn nothing_before_the_first_frame() {
        let (_d, p) = paths("gate");
        std::fs::write(&p.source, "saved\n").unwrap();
        let (gate, shared) = (FirstCommit::new(), PowerShared::default());
        let hub = SettingsHub::new(settings(), p.saved.with_extension("toml"));
        spawn_with(gate.clone(), hub, shared.clone(), None, p, Duration::from_millis(20));
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(shared.version(), 0, "the power thread ran before the first frame");
        gate.signal();
        let t = Instant::now();
        while shared.version() == 0 {
            assert!(t.elapsed() < Duration::from_secs(2), "no tick after the first frame");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
