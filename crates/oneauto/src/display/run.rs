// SPDX-License-Identifier: GPL-3.0-or-later
//! The display thread (spec 7.2, 7.5): the session's video messages in, one atomic commit per
//! vblank out, the decoded video under the UI. `Controller` makes the decisions and is tested
//! without hardware; `run` carries them out with the real display, decoder and UI.
//!
//! A local video (R151, R154) is shown on the Video screen, paced by its own clock. While that screen is up it holds
//! the decoders and the plane: Android Auto's decoder is dropped and not made again, and its frames are not decoded;
//! the phone asking for the screen is ignored while the video plays, and honoured once it is paused. Leaving the screen
//! (the Android Auto button among the ways) pauses the video and gives everything back.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, PoisonError};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use aa_channels::{Projection, focus_native_message, focus_projected_message, key_message};
use aa_wireless::{Confirmation, Wireless, WirelessState, WirelessStatus};

use super::geometry::{LayoutMode, ProjectionLayout, Rect};
use super::{CommitError, Display};
use crate::boot::{monotonic_us, since_boot};
use crate::diagnostics::{BootTimes, DiagSources};
use crate::input::route::Router;
use crate::media::browse::{Kind, kind_of};
use crate::media::pipeline::MediaFrame;
use crate::media::player::Cmd;
use crate::outbox::Outbox;
use crate::screen::{CursorPos, FirstCommit, ScreenSize, SessionProjection};
use crate::settings::{self, SettingChange, SettingsHub};
use crate::ui::{Folder, MediaStatus, Screen, Ui, UiAction, UiInput};
use crate::vehicle::Vehicle;
use crate::video::decode::{DecodeError, DecodedFrame, Decoder};
use crate::audio::mixer::UNDERRUNS;
use crate::video::clock_pacer::ClockPacer;
use crate::video::local::{Feed, LocalVideo, LocalVideoLink};
use crate::video::pacer::{Pacer, Stats};
use crate::video::{VideoMsg, VideoRx};

/// How long until a display that did not open, or a decoder that did not start, is tried again.
const RETRY: Duration = Duration::from_secs(5);
/// In the first `BOOT` after start, a display that did not open is tried every `BOOT_RETRY`.
const BOOT: Duration = Duration::from_secs(5);
const BOOT_RETRY: Duration = Duration::from_millis(100);
/// Display errors in a row (page flips that never came, failed commits) before it is reopened.
const MAX_ERRORS: u32 = 3;
const STATS_EVERY: Duration = Duration::from_secs(60);
/// The session line's window (`Controller::period`).
const SESSION_EVERY: Duration = Duration::from_secs(30);
/// After the first, a display that does not open is logged as an error this often at most.
const ERROR_EVERY: Duration = Duration::from_secs(60);
/// A decoder that fails again this soon after a restart is dropped until `RETRY` has passed.
const RESTART_GAP: Duration = Duration::from_secs(1);
/// The longest the display thread takes the session's messages before its next commit.
const DRAIN: Duration = Duration::from_millis(8);
/// `pick_mode` takes only 60 Hz modes.
const REFRESH: Duration = Duration::from_nanos(1_000_000_000 / 60);
/// The Vehicle screen is redrawn at most this often with new values, and at least this often for their freshness.
const VEHICLE_EVERY: Duration = Duration::from_millis(250);
const VEHICLE_STALE: Duration = Duration::from_secs(1);
/// drive: the Drive page's refresh, 20 a second.
const DRIVE_EVERY: Duration = Duration::from_millis(50);
/// Tier 2 (w2-ui-shell): the shell's icons and fonts load this long after the first frame is on screen, and its
/// boot animation plays; the first frame itself is the text splash alone.
pub const SHELL_AFTER: Duration = Duration::from_millis(400);
/// N-2: Home's update line shows this long after it first comes.
const UPDATE_NOTICE: Duration = Duration::from_secs(120);

/// What a message from the session asks of the hardware, in order.
#[derive(Debug, PartialEq)]
pub enum Action {
    /// One access unit, or a codec config (pts 0), for the decoder.
    Decode(u64, Vec<u8>),
    RestartDecoder,
    /// Frames the decoder still holds would show after the next Start: make a new one.
    DropDecoder,
    ResetPacer,
    ClearVideo,
    SetScreen(Screen),
    /// pre2: Settings › Sound › Output and microphone, in Sound's place.
    AudioPage,
    /// Give the screen back to the phone: `focus_projected_message` through the outbox (R40).
    FocusProjected,
    /// Take the screen from the phone: `focus_native_message`, unless native focus is off (R50).
    FocusNative,
    /// A change from the settings page, for the hub.
    Setting(SettingChange),
    /// The Dashcam page's button, for the recorder.
    Dashcam(crate::dashcam::DashCmd),
    /// R125: the wireless handle's pairing window, and the answer to the code shown.
    PairWindow,
    ClosePairWindow,
    ConfirmPairing(Confirmation, bool),
    /// R163: a command for the player, to the media thread.
    Media(Cmd),
    /// Storage and hardware: a boot option, or USB drive mode's start and end (crate::hardware).
    Hw(crate::hardware::HwCmd),
    /// Browse's folder (source id, path from its root), read off this thread.
    List(String, PathBuf),
    /// A Vehicle screen command for the OBD-II polling thread.
    Vehicle(oneauto_obd::run::Command),
    /// drive: a Drive view's command for the Drive model.
    Drive(crate::vehicle::drive::DriveCmd),
    /// devices: the Devices page's Detect.
    Detect,
    /// vehnet: a command for the CAN process.
    Can(oneauto_can::proto::Cmd),
    /// Vehicle parts: a Bluetooth OBD scan, pair or forget.
    Parts(crate::ui::parts::PartsCmd),
    /// f-radio: a command for the radio.
    Radio(crate::radio::RadioCmd),
    /// An Android key pressed and released on the phone (the rail's voice button), through the outbox.
    PhoneKey(u32),
    /// The paired phone to connect next, and one to forget, for the wireless handle.
    ConnectPhone(String),
    ForgetPhone(String),
    UseForMusic(String, bool),
    /// w1-calls: a call's command, the car's mic muted, and the call's audio back to the handset, for the wireless handle.
    PhoneCall(aa_wireless::Command),
    CallMute(bool),
    CallToPhone,
    /// O-1: Restart or Power off, for the power thread.
    Power(crate::power::Request),
    /// N-1: a command for the network helper (Settings › Network).
    Net(oneauto_net::proto::Cmd),
    /// Start (or Cancel) on the Calibrate microphone page.
    MicCal,
    /// N-2: the Software update page's action, for the update worker.
    Update(oneauto_update::ui::Button),
    /// f-install: the camera by hand (the Camera tile, the Devices preview) on or off.
    Camera(bool),
    /// f-install: "Stay on", and the maintainer's clock confirmation (L1), for the power thread.
    StayOn,
    ConfirmClock,
    /// f-install: a new display mode kept (true) or the old one back (false).
    ModeTrial(bool),
    /// f-install: About's support bundle.
    SupportBundle,
}

/// What the display thread reads at each vblank for the session line: running totals (frames from the session, frames
/// dropped before the pacer, audio underruns) and depths now (frames waiting for the decoder, frames in the pacer).
#[derive(Clone, Copy, Debug, Default)]
pub struct Sample {
    pub received: u64,
    pub dropped: u64,
    pub queued: usize,
    pub buffered: usize,
    pub underruns: u64,
    /// B-M3: frames seen out of the decoder with their push time, the sum of their decoder delays (running totals),
    /// and the longest delay since the last sample.
    pub decoded: u64,
    pub delay_sum_us: u64,
    pub delay_max_us: u64,
}

/// B-M3: each frame's time in the decoder, from its push to the same pts out of it, for the session line. The question
/// it settles on the hardware: a stateful decoder that holds a picture until the next access unit comes makes a sparse
/// (idle-screen) stream a frame interval late.
#[derive(Default)]
struct DecodeDelay {
    /// The last pushes, oldest first: (pts, when).
    pushed: std::collections::VecDeque<(u64, Instant)>,
    decoded: u64,
    sum_us: u64,
    max_us: u64,
}

impl DecodeDelay {
    const KEPT: usize = 64;

    fn pushed(&mut self, pts: u64, at: Instant) {
        if self.pushed.len() == Self::KEPT {
            self.pushed.pop_front();
        }
        self.pushed.push_back((pts, at));
    }

    /// A frame out of the decoder: pushes before its own were dropped by it, and go.
    fn out(&mut self, pts: u64, at: Instant) {
        while let Some((p, t)) = self.pushed.pop_front() {
            if p == pts {
                let us = at.saturating_duration_since(t).as_micros() as u64;
                (self.decoded, self.sum_us, self.max_us) = (self.decoded + 1, self.sum_us.saturating_add(us), self.max_us.max(us));
                return;
            }
        }
    }
}

/// The session line's window: its start and the totals then, the pacer's counts and the deepest queues since.
struct Period {
    start: Instant,
    from: Sample,
    last_dropped: u64,
    dropped: u64,
    stats: Stats,
    queued: usize,
    buffered: usize,
    delay_max_us: u64,
}

impl Period {
    fn new(at: Instant, from: Sample) -> Self {
        Period { start: at, from, last_dropped: from.dropped, dropped: 0, stats: Stats::default(), queued: from.queued, buffered: from.buffered, delay_max_us: 0 }
    }
}

/// A local video, as the controller sees it (R154).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Local {
    Start,
    Paused(bool),
    Stop,
}

/// The display thread's decisions: the screen, which UI buffers need drawing, and the G1 and G2
/// log lines, and the session line.
pub struct Controller {
    screen: Screen,
    /// UI buffers not drawn since the screen changed: the display alternates two.
    stale: u8,
    /// drive: UI buffers to draw whole (they may hold anything), as `stale` counts them.
    blank: u8,
    /// The stream's latest codec config, for a decoder made mid-stream; None since the last Stop.
    config: Option<Vec<u8>>,
    /// The decoder was given a config or a frame since the last Stop.
    fed: bool,
    /// Display errors in a row.
    errors: u32,
    shown: bool,
    /// When the current stats minute began, and its counts.
    minute: Option<Instant>,
    stats: Stats,
    /// The running total of frames dropped before the pacer, as last seen.
    dropped: u64,
    /// When the decoder was last restarted after an error.
    restarted: Option<Instant>,
    /// A video frame failed to import since the display opened.
    frame_failed: bool,
    /// The latest Start's: the session's projection, which its video is cropped with.
    projection: Option<Projection>,
    /// The phone was given the screen back: the next config or frame shows the projection.
    resume: bool,
    period: Option<Period>,
    /// R154: a local video is open, and whether it plays.
    local: Option<bool>,
    /// The Video screen holds the decoders and the plane: Android Auto's frames are not decoded.
    hold: bool,
    /// b2-split: the projection is on the whole screen for now (the shell's Full key), until Menu or it ends.
    full: bool,
    /// f-install: the camera has the screen; the screen to show when it goes (every change meanwhile lands here).
    camera: Option<Screen>,
}

impl Default for Controller {
    fn default() -> Self {
        Self::new()
    }
}

impl Controller {
    pub fn new() -> Self {
        Self { screen: Screen::Splash, stale: 2, blank: 2, config: None, fed: false, errors: 0, shown: false, minute: None, stats: Stats::default(), dropped: 0, restarted: None, frame_failed: false, projection: None, resume: false, period: None, local: None, hold: false, full: false, camera: None }
    }

    pub fn screen(&self) -> Screen {
        self.screen
    }

    /// Decoded frames go to the pacer only while projecting; any other is left from a stopped stream.
    pub fn projecting(&self) -> bool {
        self.screen == Screen::Projection
    }

    /// R154: the Video screen has the decoders: Android Auto's is not made again meanwhile.
    pub fn holds_decoder(&self) -> bool {
        self.hold
    }

    /// What the media thread said of its local video.
    pub fn on_local(&mut self, e: Local) -> Vec<Action> {
        match e {
            // A video opens on its screen; a reopen of one already open (a track switch, a phone's 48 kHz rebuild)
            // leaves the screen as it is.
            Local::Start => {
                let reopen = self.local.replace(true).is_some();
                if reopen && self.screen != Screen::Video { Vec::new() } else { self.show(Screen::Video) }
            }
            // Played from Home's card or the bottom bar (they drive a video as music): its frames are pulled only on
            // the Video screen, so it takes the screen.
            Local::Paused(p) => {
                self.local = self.local.map(|_| !p);
                if !p && self.local.is_some() && self.screen != Screen::Video { self.show(Screen::Video) } else { Vec::new() }
            }
            Local::Stop => {
                self.local = None;
                if self.screen == Screen::Video { self.show(Screen::NowPlaying) } else { Vec::new() }
            }
        }
    }

    /// f-install: the camera shown (reverse, or by hand) or gone. It pre-empts every screen, and what was showing comes
    /// back after it. The phone is told native while the camera has the screen (its video focus, as Android Auto means
    /// it: it stops streaming) and projected after, so the projection comes back with a fresh picture, not a frozen one.
    pub fn on_camera(&mut self, on: bool) -> Vec<Action> {
        match (on, self.camera) {
            (true, None) => {
                let back = self.screen;
                let mut actions = Vec::new();
                if self.projecting() {
                    actions.extend([Action::ResetPacer, Action::FocusNative]);
                }
                actions.extend(self.show(Screen::Camera));
                self.camera = Some(back);
                actions
            }
            (false, Some(back)) => {
                self.camera = None;
                let mut actions = self.show(back);
                if back == Screen::Projection {
                    actions.push(Action::FocusProjected);
                }
                actions
            }
            _ => Vec::new(),
        }
    }

    /// b2-split: the projection is on the whole screen for now (the shell's Full key).
    pub fn full_screen(&self) -> bool {
        self.full && self.projecting()
    }

    pub fn on_msg(&mut self, msg: VideoMsg) -> Vec<Action> {
        match msg {
            // A phone connecting under a local video gets the screen when the video is left (R154), and is told so.
            VideoMsg::Start(p) if self.hold => {
                self.projection = Some(p);
                vec![Action::FocusNative]
            }
            VideoMsg::Start(p) => {
                self.projection = Some(p);
                self.show(Screen::Projection)
            }
            VideoMsg::Config(config) if self.hold => {
                self.config = Some(config); // for the decoder made once the video lets go
                Vec::new()
            }
            VideoMsg::Frame(..) if self.hold => Vec::new(),
            VideoMsg::Config(config) => {
                // A different config is a new stream; the same one again is not.
                let new_stream = self.config.replace(config.clone()).is_some_and(|old| old != config);
                self.fed = true;
                let mut actions = self.resumed();
                actions.push(Action::Decode(0, config));
                if new_stream {
                    // The restart replays cached frames with older pts, in one burst.
                    actions.extend([Action::RestartDecoder, Action::ResetPacer]);
                }
                actions
            }
            VideoMsg::Frame(pts_us, au) => {
                self.fed = true;
                let mut actions = self.resumed();
                actions.push(Action::Decode(pts_us, au));
                actions
            }
            // The session ended under a local video: the plane is the video's, so it stays.
            VideoMsg::Stop if self.screen == Screen::Video => {
                (self.config, self.restarted, self.resume) = (None, None, false);
                if std::mem::take(&mut self.fed) { vec![Action::DropDecoder] } else { Vec::new() }
            }
            VideoMsg::Stop => {
                // Pacer first: a frame in the next commit would override clear_video and stay up, frozen.
                let mut actions = vec![Action::ResetPacer, Action::ClearVideo];
                // A frame alone can become a picture: it may carry its own codec config.
                if std::mem::take(&mut self.fed) {
                    actions.push(Action::DropDecoder);
                }
                // The next session's first failure is not a storm.
                (self.config, self.restarted, self.resume) = (None, None, false);
                actions.extend(self.show(Screen::Home));
                actions
            }
            VideoMsg::Native if self.screen == Screen::Video => Vec::new(),
            // As at a Stop, but the decoder and its config stay for the way back.
            VideoMsg::Native => self.home(),
            VideoMsg::Projected if self.hold && self.local == Some(true) => {
                log::info!("the phone asked for the screen; a local video plays, so it stays (R154)");
                Vec::new()
            }
            // A paused video lets go: the phone's next frame shows the projection.
            VideoMsg::Projected if self.hold => {
                (self.hold, self.resume) = (false, true);
                Vec::new()
            }
            VideoMsg::Projected => {
                self.resume |= !self.projecting();
                Vec::new()
            }
        }
    }

    /// What the UI asked for.
    pub fn on_ui(&mut self, action: UiAction) -> Vec<Action> {
        match action {
            UiAction::OpenSettings => self.open(Screen::Settings),
            UiAction::OpenEqualiser => self.open(Screen::Equaliser),
            UiAction::OpenSpeakers => self.open(Screen::Speakers),
            UiAction::OpenApps => self.open(Screen::Apps),
            UiAction::OpenDrive => self.open(Screen::Drive),
            UiAction::OpenMap => self.open(Screen::Map),
            UiAction::OpenDiagnostics => self.open(Screen::Diagnostics),
            UiAction::OpenControls => self.open(Screen::Controls),
            UiAction::OpenDevices => self.open(Screen::Devices),
            UiAction::OpenMessages => self.open(Screen::Messages),
            UiAction::OpenAudioPage => vec![Action::AudioPage],
            UiAction::OpenAbout => self.open(Screen::About),
            UiAction::OpenMaps => self.open(Screen::Maps),
            UiAction::OpenDashcam => self.open(Screen::Dashcam),
            UiAction::Dashcam(c) => vec![Action::Dashcam(c)],
            UiAction::OpenMicCal => self.open(Screen::MicCal),
            UiAction::MicCalStart => vec![Action::MicCal],
            UiAction::OpenNavSearch => self.open(Screen::NavSearch),
            UiAction::OpenNavStops => self.open(Screen::NavStops),
            UiAction::OpenClimate => self.open(Screen::Climate),
            UiAction::Parts(c) => vec![Action::Parts(c)],
            UiAction::OpenNetwork => self.open(Screen::Network),
            UiAction::Net(c) => vec![Action::Net(c)],
            UiAction::OpenUpdate => self.open(Screen::SoftwareUpdate),
            UiAction::Update(b) => vec![Action::Update(b)],
            // b2-split: Menu from Full for now gives the layout back.
            UiAction::Home if self.full_screen() => {
                self.full = false;
                Vec::new()
            }
            UiAction::Home => self.open(Screen::Home),
            UiAction::FullScreen => {
                self.full = self.projecting();
                Vec::new()
            }
            UiAction::BackToAndroidAuto if self.projecting() => Vec::new(), // the shell's Auto key, already there
            // From a video: paused, and Home until the phone's video comes (R154).
            UiAction::BackToAndroidAuto => {
                let mut actions = if self.screen == Screen::Video { self.show(Screen::Home) } else { Vec::new() };
                self.resume = true;
                actions.push(Action::FocusProjected);
                actions
            }
            UiAction::SetSetting(c) => vec![Action::Setting(c)],
            UiAction::PairPhone => vec![Action::PairWindow],
            UiAction::CancelPairing => vec![Action::ClosePairWindow],
            UiAction::ConfirmPairing(c, yes) => vec![Action::ConfirmPairing(c, yes)],
            UiAction::OpenMedia => self.media_screen(Screen::Media),
            // A video's Now Playing is the video (`show`: from the projection too, it tells the phone itself).
            UiAction::OpenNowPlaying if self.local.is_some() => self.show(Screen::Video),
            UiAction::OpenNowPlaying => self.open(Screen::NowPlaying),
            UiAction::OpenQueue => self.open(Screen::Queue),
            UiAction::OpenPhone => self.open(Screen::Phone),
            UiAction::OpenVehicle => self.open(Screen::Vehicle),
            UiAction::OpenConnect => self.open(Screen::Connect),
            UiAction::OpenConnectWired => self.open(Screen::ConnectWired),
            UiAction::OpenConnectWireless => self.open(Screen::ConnectWireless),
            UiAction::PhoneKey(code) => vec![Action::PhoneKey(code)],
            UiAction::ConnectPhone(a) => vec![Action::ConnectPhone(a)],
            UiAction::ForgetPhone(a) => vec![Action::ForgetPhone(a)],
            UiAction::UseForMusic(a, on) => vec![Action::UseForMusic(a, on)],
            UiAction::OpenLibrary => self.media_screen(Screen::Library),
            UiAction::SaveQueue(name) => vec![Action::Media(Cmd::SaveQueue(name))],
            UiAction::PhoneCall(c) => vec![Action::PhoneCall(c)],
            UiAction::CallMute(on) => vec![Action::CallMute(on)],
            UiAction::CallToPhone => vec![Action::CallToPhone],
            UiAction::Browse(source, rel) => {
                let mut actions = vec![Action::List(source, rel)];
                actions.extend(self.open(Screen::Browse));
                actions
            }
            // Something chosen to play: Now Playing shows it.
            UiAction::Media(c) => {
                // A video shows itself once it opens (`Local::Start`).
                let video = matches!(&c, Cmd::PlayItems(items, i) if items.get(*i).and_then(|q| q.rel.file_name()).is_some_and(|n| kind_of(&n.to_string_lossy()) == Some(Kind::Video)));
                let play = !video && matches!(c, Cmd::PlayFolder { .. } | Cmd::PlayItems(..) | Cmd::Jump(_) | Cmd::PlayPlaylist(_));
                let mut actions = vec![Action::Media(c)];
                if play {
                    actions.extend(self.open(Screen::NowPlaying));
                }
                actions
            }
            // USB drive mode takes the media partition: the player stops first (root's umount refuses what is still open).
            UiAction::Hw(c @ crate::hardware::HwCmd::StorageStart) => vec![Action::Media(Cmd::Stop), Action::Hw(c)],
            UiAction::Hw(c) => vec![Action::Hw(c)],
            UiAction::Vehicle(c) => vec![Action::Vehicle(c)],
            UiAction::Drive(c) => vec![Action::Drive(c)],
            UiAction::Detect => vec![Action::Detect],
            UiAction::Can(c) => vec![Action::Can(c)],
            UiAction::OpenRadio => self.open(Screen::Radio),
            UiAction::OpenEmergency => self.open(Screen::Emergency),
            UiAction::OpenHobby => self.open(Screen::Hobby),
            UiAction::OpenRadioTools(hz) => {
                let mut actions = self.open(Screen::RadioTools);
                actions.push(Action::Radio(crate::radio::RadioCmd::View(Some(hz))));
                actions
            }
            UiAction::Radio(c) => vec![Action::Radio(c)],
            UiAction::Power(r) => vec![Action::Power(r)],
            UiAction::OpenCamera => vec![Action::Camera(true)],
            UiAction::CloseCamera => vec![Action::Camera(false)],
            UiAction::StayOn => vec![Action::StayOn],
            UiAction::ConfirmClock => vec![Action::ConfirmClock],
            UiAction::OpenTouchCal => self.open(Screen::TouchCal),
            UiAction::KeepMode => vec![Action::ModeTrial(true)],
            UiAction::RevertMode => vec![Action::ModeTrial(false)],
            UiAction::SupportBundle => vec![Action::SupportBundle],
        }
    }

    /// Home, with the video plane cleared: the pacer first, so no frame in the next commit stays up, frozen.
    /// A projection asked for before is off.
    fn home(&mut self) -> Vec<Action> {
        self.resume = false;
        let mut actions = vec![Action::ResetPacer, Action::ClearVideo];
        actions.extend(self.show(Screen::Home));
        actions
    }

    /// A page the UI asked for. Out of the projection (F2, or the shell around it, b2-split) as Home: the video
    /// cleared, and the phone told, so it stops streaming and takes the Android Auto button's projected as a change.
    fn open(&mut self, screen: Screen) -> Vec<Action> {
        if !self.projecting() {
            return self.show(screen);
        }
        self.resume = false;
        let mut actions = vec![Action::ResetPacer, Action::ClearVideo];
        actions.extend(self.show(screen));
        actions.push(Action::FocusNative);
        actions
    }

    /// Media or the library: the media thread is told first (tier 3: the library's scan starts at the first use).
    fn media_screen(&mut self, screen: Screen) -> Vec<Action> {
        let mut actions = vec![Action::Media(Cmd::Library)];
        actions.extend(self.open(screen));
        actions
    }

    /// The projection again, if the phone was given the screen back.
    fn resumed(&mut self) -> Vec<Action> {
        if std::mem::take(&mut self.resume) { self.show(Screen::Projection) } else { Vec::new() }
    }

    fn show(&mut self, screen: Screen) -> Vec<Action> {
        // f-install: under the camera a screen change waits for it to go.
        if let Some(back) = self.camera.as_mut().filter(|_| screen != Screen::Camera) {
            *back = screen;
            return Vec::new();
        }
        if self.screen == screen {
            return Vec::new();
        }
        let mut actions = Vec::new();
        // f-install: the camera's picture goes with it; the projection's was cleared when it came.
        if self.screen == Screen::Camera || screen == Screen::Camera {
            actions.push(Action::ClearVideo);
        }
        // R154: leaving a video pauses it and takes its frame off the plane; the decoders are free again.
        if self.screen == Screen::Video {
            self.hold = false;
            if self.local == Some(true) {
                actions.push(Action::Media(Cmd::Pause));
            }
            actions.push(Action::ClearVideo);
        }
        // The video holds the decoders and the plane: Android Auto's decoder goes (its config stays for later), and a
        // phone that was projecting is told it is native.
        if screen == Screen::Video {
            (self.hold, self.resume) = (true, false);
            if self.screen == Screen::Projection {
                actions.push(Action::FocusNative);
            }
            actions.extend([Action::ResetPacer, Action::ClearVideo, Action::DropDecoder]);
        }
        (self.screen, self.stale, self.full) = (screen, 2, false);
        actions.push(Action::SetScreen(screen));
        actions
    }

    pub fn projection(&self) -> Option<Projection> {
        self.projection
    }

    /// What a decoder made mid-stream must be fed first: Android Auto sends the codec config
    /// once per stream.
    pub fn config(&self) -> Option<&[u8]> {
        self.config.as_deref()
    }

    /// A UI buffer still holds an older screen: draw it before the next commit.
    pub fn ui_stale(&self) -> bool {
        self.stale > 0
    }

    /// drive: a UI buffer may hold anything (a new display's, or the order broken by a failed commit): draw it whole.
    pub fn ui_blank(&self) -> bool {
        self.blank > 0
    }

    /// drive: a commit failed after the UI was drawn into the back buffer: the swap order is broken.
    pub fn commit_failed(&mut self) {
        (self.stale, self.blank) = (2, 2);
    }

    /// The UI drew a change of its own (a pressed button, a moved focus): the other buffer needs it too.
    pub fn ui_changed(&mut self) {
        self.stale = 2;
    }

    /// A display was opened: its UI buffers are blank.
    pub fn opened(&mut self) {
        (self.stale, self.blank, self.errors, self.frame_failed) = (2, 2, 0, false);
    }

    /// A commit's page flip came; `ui` says it showed a freshly drawn UI buffer. Returns the G1
    /// line on the first flip.
    pub fn flipped(&mut self, ui: bool, since_boot: impl FnOnce() -> Option<Duration>) -> Option<String> {
        self.errors = 0;
        if ui {
            self.stale = self.stale.saturating_sub(1);
            self.blank = self.blank.saturating_sub(1);
        }
        if std::mem::replace(&mut self.shown, true) {
            return None;
        }
        Some(match since_boot() {
            Some(t) => format!("first frame on screen {:.2}s after boot", t.as_secs_f64()),
            None => "first frame on screen (uptime unknown)".to_string(),
        })
    }

    /// The decoder failed at `now`. True: restart it. False: it failed within `RESTART_GAP` of
    /// the last restart, so the stream breaks it at once; drop it and try a new one after `RETRY`.
    pub fn decoder_failed(&mut self, now: Instant) -> bool {
        if self.restarted.is_some_and(|t| now.saturating_duration_since(t) < RESTART_GAP) {
            return false;
        }
        self.restarted = Some(now);
        true
    }

    /// Every 30 s while projecting, the session line, so a slow wireless session shows how (hardware run 2): frames
    /// from the phone and shown, late (repeats) and dropped (the pacer's and before it), the deepest decoder input and
    /// pacer, and audio underruns. `s` is this vblank's pacer counts, as `count` gets them.
    pub fn period(&mut self, at: Instant, s: &Stats, now: Sample) -> Option<String> {
        if !self.projecting() {
            self.period = None;
            return None;
        }
        let p = self.period.get_or_insert_with(|| Period::new(at, now));
        (p.stats.shown, p.stats.repeats, p.stats.drops, p.stats.late) = (p.stats.shown + s.shown, p.stats.repeats + s.repeats, p.stats.drops + s.drops, p.stats.late + s.late);
        p.delay_max_us = p.delay_max_us.max(now.delay_max_us);
        // A new decoder starts its count at 0 again: counted from there, never negative (as `count`).
        p.dropped += now.dropped.saturating_sub(p.last_dropped);
        (p.last_dropped, p.queued, p.buffered) = (now.dropped, p.queued.max(now.queued), p.buffered.max(now.buffered));
        if at.saturating_duration_since(p.start) < SESSION_EVERY {
            return None;
        }
        let decoded = now.decoded.saturating_sub(p.from.decoded);
        let delay = match now.delay_sum_us.saturating_sub(p.from.delay_sum_us).checked_div(decoded) {
            Some(avg) => format!("{:.1} ms average, {:.1} ms at most", avg as f64 / 1000.0, p.delay_max_us as f64 / 1000.0),
            None => "n/a".into(),
        };
        let line = format!(
            "session: video in {}, shown {}, late {} frames ({} vblanks), dropped {}; decoder input up to {} frames, decoder delay {delay}; pacer up to {}; audio underruns {} ({} s)",
            now.received.saturating_sub(p.from.received),
            p.stats.shown,
            p.stats.late,
            p.stats.repeats,
            p.stats.drops + p.dropped,
            p.queued,
            p.buffered,
            now.underruns.saturating_sub(p.from.underruns),
            SESSION_EVERY.as_secs()
        );
        self.period = Some(Period::new(at, now));
        Some(line)
    }

    /// The display could not take a video frame: not a display error. Returns the warning to
    /// log, the first time after the display opened.
    pub fn frame_failed(&mut self, e: &str) -> Option<String> {
        let first = !std::mem::replace(&mut self.frame_failed, true);
        first.then(|| format!("display: video frame: {e}; skipping frames like it, not logged again"))
    }

    /// A commit or page flip failed. True on the third in a row: close the display and reopen it.
    pub fn display_error(&mut self) -> bool {
        self.errors += 1;
        self.errors >= MAX_ERRORS
    }

    /// Adds one vblank's pacer stats and `dropped`, the running total of frames dropped before
    /// the pacer (decoder and channel). Returns the G2 line once a minute, if video ran in it.
    pub fn count(&mut self, at: Instant, s: Stats, dropped: u64) -> Option<String> {
        self.stats.shown += s.shown;
        self.stats.repeats += s.repeats;
        self.stats.idle += s.idle;
        self.stats.late += s.late;
        self.stats.drops += s.drops + dropped.saturating_sub(self.dropped);
        self.dropped = dropped;
        let start = *self.minute.get_or_insert(at);
        if at.saturating_duration_since(start) < STATS_EVERY {
            return None;
        }
        self.minute = Some(at);
        let Stats { shown, repeats, drops, idle, late } = std::mem::take(&mut self.stats);
        // B-M3: frames, late or dropped, of the frames: a repeat is a vblank, and a sparse stream's frame spans many.
        let frames = shown + drops;
        let bad = 100.0 * (late + drops) as f64 / frames.max(1) as f64;
        (frames > 0).then(|| format!("video: shown {shown} late {late} (repeats {repeats}) drops {drops} idle {idle} ({bad:.2}% bad)"))
    }
}

/// How long until a display that did not open is tried again, `since_start` the thread began:
/// the vc4 driver can still be probing, or HDMI coming up, when the service starts at boot.
fn open_retry(since_start: Duration) -> Duration {
    if since_start < BOOT { BOOT_RETRY } else { RETRY }
}

/// True if a line throttled to once per `every`, last logged at `last`, may be logged at `now`.
pub(crate) fn once_per(every: Duration, last: &mut Option<Instant>, now: Instant) -> bool {
    if last.is_some_and(|t| now.saturating_duration_since(t) < every) {
        return false;
    }
    *last = Some(now);
    true
}

/// What the display thread's UI is linked to (R40, R41).
pub struct UiLink {
    /// Told each screen shown, and where the video is: input goes to the phone only in the
    /// projection, and only in its region.
    pub router: Router,
    /// The touches and keys the router sends the UI.
    pub input: Receiver<UiInput>,
    /// The Android Auto button's message goes to the phone through it.
    pub outbox: Outbox,
    /// Set while a session runs: Home shows the Android Auto button.
    pub session: SessionProjection,
    /// F2 tells the phone it lost the screen; false with `ONEAUTO_NATIVE_FOCUS=0`.
    pub native_focus: bool,
    /// The settings page shows it and changes it.
    pub hub: SettingsHub,
    /// The diagnostics page reads these (R44).
    pub diag: DiagSources,
    /// R125: set once ui-up is written and the wireless thread runs; empty with wireless off.
    pub wireless: Arc<OnceLock<Wireless>>,
    /// What Home's wireless line and the pairing panel show.
    pub wireless_status: WirelessStatus,
    /// R163: the media thread's end.
    pub media: MediaLink,
    /// The Vehicle screen's OBD-II telemetry; its polling starts when the screen is first shown (tier 3).
    pub vehicle: Vehicle,
    /// N-1: Wi-Fi internet (Settings › Network); nothing runs while it is off.
    pub net: crate::net::Net,
    /// N-2: the Software update page's worker (tier 3: no thread until the page first opens).
    pub update: crate::update::UpdateLink,
    /// Offline navigation's spoken directions (None: silent, tests).
    pub speech: Option<Arc<crate::speech::Voice>>,
    /// The Calibrate microphone page's capture (None: no microphone thread, tests).
    pub mic: Option<crate::audio::mic::Mic>,
}

/// The media thread's end of the UI (R163): the player's commands go to `cmds` (none until the media
/// thread runs), the media screens show `status`, and a local video comes through `video` (R151).
#[derive(Clone, Default)]
pub struct MediaLink {
    pub cmds: Option<SyncSender<Cmd>>,
    pub status: MediaStatus,
    pub video: LocalVideoLink,
    /// Who owns the music (the arbiter's, published by the media thread): the radio stops when it loses it.
    pub owner: crate::media::arbiter::MusicOwner,
}

/// A local video the display thread shows: its feed, its pacer, and what the UI shows of it.
struct LocalPlay {
    feed: Feed,
    pacer: ClockPacer<MediaFrame>,
    /// The cue on screen, its style and its fade's opacity in sixteenths.
    cue: Option<(String, crate::media::ass::CueStyle, u8)>,
    heavy: bool,
}

/// The display thread. Returns only once the session side hangs up. Each display opens in the
/// display mode setting's size, and reopens when the setting has changed and Settings is left (R39); its size is published
/// to `size`, for the next session's config. `first_commit` opens when the first frame is on screen
/// (G1: audio and input start after the splash is up). The mouse pointer is drawn where `cursor`
/// says (R22).
pub fn run(rx: VideoRx, size: ScreenSize, first_commit: FirstCommit, cursor: CursorPos, link: UiLink) {
    let open = |want| Display::open_first(want).inspect(|d| size.set(d.size().0, d.size().1));
    run_with::<Decoder>(rx, open, open_retry, first_commit, cursor, link);
}

/// Waits for the display thread to end, which it does only by panicking while the session
/// runs, then calls `exit(1)`, so systemd restarts the service with a working display.
pub fn watch(thread: JoinHandle<()>, exit: impl FnOnce(i32)) {
    let _ = thread.join();
    log::error!("display thread died; exiting so systemd restarts us");
    exit(1);
}

fn run_with<D: VideoDecoder>(
    rx: VideoRx,
    mut open: impl FnMut(Option<(u16, u16)>) -> Result<Display, String>,
    retry: impl Fn(Duration) -> Duration,
    first_commit: FirstCommit,
    cursor: CursorPos,
    link: UiLink,
) {
    let (started, mut logged) = (Instant::now(), None);
    let mut t = Thread::<D>::new(rx, first_commit, cursor, link);
    loop {
        crate::health::DISPLAY.beat(); // each open; `show` and `wait` beat on each of their passes
        let want = t.wanted_mode();
        let opened = match open(want) {
            // A mode the display lists but will not set must not leave it dark: the settings page is on it.
            Err(e) if want.is_some() => open(None).inspect(|_| log::warn!("display: the display mode setting did not open ({e}); using the display's own mode")),
            r => r,
        };
        let session = match opened {
            Ok(display) => {
                let session = t.show(display);
                t.second = None; // its card file goes with the display's
                session
            }
            Err(e) => {
                let retry = retry(started.elapsed());
                // A display still coming up at boot is not an error yet; after that, one error a minute.
                let error = retry >= RETRY && once_per(ERROR_EVERY, &mut logged, Instant::now());
                let level = if error { log::Level::Error } else { log::Level::Debug };
                log::log!(level, "display: {e}; trying again in {retry:?}");
                t.wait(retry)
            }
        };
        if !session {
            return;
        }
    }
}

/// The decoder as the display thread drives it; tests put a fake one in.
trait VideoDecoder: Sized {
    fn new() -> Result<Self, DecodeError>;
    fn push(&mut self, pts_us: u64, annexb: &[u8]) -> Result<(), DecodeError>;
    fn try_frame(&mut self) -> Option<DecodedFrame>;
    fn restart(&mut self) -> Result<(), DecodeError>;
    fn dropped(&self) -> u64;
}

impl VideoDecoder for Decoder {
    fn new() -> Result<Self, DecodeError> {
        Decoder::new()
    }
    fn push(&mut self, pts_us: u64, annexb: &[u8]) -> Result<(), DecodeError> {
        Decoder::push(self, pts_us, annexb)
    }
    fn try_frame(&mut self) -> Option<DecodedFrame> {
        Decoder::try_frame(self)
    }
    fn restart(&mut self) -> Result<(), DecodeError> {
        Decoder::restart(self)
    }
    fn dropped(&self) -> u64 {
        Decoder::dropped(self)
    }
}

struct Thread<D> {
    rx: VideoRx,
    ctl: Controller,
    pacer: Pacer<DecodedFrame>,
    decoder: Option<D>,
    /// When a decoder that did not start may be tried again.
    decoder_retry: Instant,
    first_commit: FirstCommit,
    cursor: CursorPos,
    link: UiLink,
    /// The hub's version the UI shows; `None`: the UI is to read the hub again.
    settings_seen: Option<u64>,
    /// The display mode setting the display was opened with, and whether it has changed since (R39).
    mode: String,
    reopen: bool,
    /// The diagnostics helper's snapshot version the UI shows; none: take the latest at the next pass.
    diag_seen: Option<u64>,
    /// N-2: the update model's version the UI shows, the page shown last pass, and when Home's update line first came.
    update_seen: Option<u64>,
    /// The Calibrate microphone page's capture.
    miccal: crate::ui::miccal::Cal,
    update_shown: bool,
    update_notice_since: Option<Instant>,
    /// Decoder restarts so far, for the one log line each gets (I2).
    restarts: u64,
    /// The launcher's wireless-off reason, and when it was last read (review M7: at most once a second).
    off: Option<String>,
    off_read: Option<Instant>,
    /// N-1: the last scan asked for while the Network page is up.
    net_scan: Option<Instant>,
    /// pre2: wireless Android Auto paused for a hotspot move: the phone to call back, since when, and whether it was.
    net_pause: Option<(Option<String>, Instant, bool)>,
    /// The media status version the UI shows; none: show the latest at the next pass.
    media_seen: Option<u64>,
    /// O-3: absolute volume: the phone's volume changes seen, the volume last sent it, and the settings' version read.
    bt_vol: Option<(u64, u8)>,
    bt_hub_ver: Option<u64>,
    /// L8: the volume a phone asked for, reached a step a second, and when the last step was taken.
    bt_target: Option<(i32, Instant)>,
    /// Browse's folders, read on threads of their own.
    folders: (Sender<Folder>, Receiver<Folder>),
    /// The power view's version the UI shows (its dim and banner); none: take it at the next pass.
    power_seen: Option<u64>,
    /// The telemetry version the Vehicle screen shows, and when it was drawn; none: draw it at the next pass.
    vehicle_shown: Option<(u64, Instant)>,
    /// drive: the Drive model's last refresh, and its settings as the hub last had them.
    drive_shown: Option<Instant>,
    devices_shown: Option<Instant>,
    /// Vehicle parts: when the Climate page's model was last gathered.
    climate_shown: Option<Instant>,
    /// The second screen: its thread, when it was last looked at (a connector found, settings, data), and the hardware page's last state.
    second: Option<super::second::Handle>,
    second_at: Option<Instant>,
    second_try: Option<Instant>,
    /// The wait before the next try to start the second screen (5 s, doubled after each failure up to 5 min), when its
    /// connector was last looked at while it runs, and a mirror picture still to copy (the throttle skipped its pass).
    second_gap: Duration,
    second_check: Option<Instant>,
    mirror_dirty: bool,
    primary: String,
    hw: Option<crate::hardware::Hw>,
    drive_cfg: crate::settings::DriveSettings,
    /// When the first frame was on screen, and whether the shell (tier 2) has been loaded since.
    first_flip: Option<Instant>,
    shell: bool,
    local: Option<LocalPlay>,
    /// The Android Auto layout setting, as the hub had it at the last pass.
    layout: LayoutMode,
    nav: crate::ui::Nav,
    delay: DecodeDelay,
    /// f-install: the reverse camera (tier 3: nothing made until it is first shown), and its settings as the hub had
    /// them at the last pass.
    cam: crate::camera::CameraRun,
    camera_cfg: oneauto_camera::Settings,
    /// The dashcam (tier 3): made at the first pass that wants it, and its settings as the hub had them.
    dash: crate::dashcam::DashRun,
    dash_cfg: oneauto_dashcam::Settings,
    dash_shared_at: Option<Instant>,
    dash_view_at: Option<Instant>,
    /// f-install: the battery cut-off is set (the Drive model then runs for the OBD-II battery reading), and that
    /// reading as last seen (fresh and real, never the simulator's), for the power thread.
    batt_cut: bool,
    battery: Option<f64>,
    /// f-install: a new display mode on trial (kept within oneauto_screen::KEEP_FOR, else the old one back), the next
    /// open being a revert's (no trial for it); the display setup's settings, the time zone, and night by the clock as
    /// last worked out, with when.
    trial: Option<oneauto_screen::ModeTrial>,
    reverting: bool,
    /// A display setting on trial after a restart (the update helper's file, looked at every 2 s for 3 minutes after the
    /// start): when its Keep prompt began, when it was last looked at, when the thread began, and whether it is answered.
    opt_keep: Option<Instant>,
    opt_poll: Option<Instant>,
    born: Instant,
    opt_done: bool,
    screen_cfg: oneauto_screen::Settings,
    tz: String,
    night_seen: Option<(bool, Instant)>,
    /// The last known position (the saved one, or the GNSS fix as last seen), whether the saved file was read, and when
    /// it was last looked at while night was off.
    fix: Option<(f64, f64)>,
    fix_read: bool,
    fix_at: Option<Instant>,
    /// f-install: a support bundle being made off this thread: what to say when it is done.
    support_rx: Option<Receiver<String>>,
    /// 0.12 integration: the radio owned the music at the last pass (media::arbiter::Owner::Radio).
    radio_owned: bool,
    /// M1: the car's battery from a trusted source (the OBD broker, the wired ADC), and when.
    batt_trusted: Option<(f64, Instant)>,
    /// M2: a fresh OBD speed above the reverse camera's limit.
    fast: bool,
}

impl<D: VideoDecoder> Thread<D> {
    fn new(rx: VideoRx, first_commit: FirstCommit, cursor: CursorPos, link: UiLink) -> Self {
        let (ctl, pacer, decoder_retry) = (Controller::new(), Pacer::new(REFRESH), Instant::now());
        Self { rx, ctl, pacer, decoder: None, decoder_retry, first_commit, cursor, link, settings_seen: None, mode: String::new(), reopen: false, diag_seen: None, update_seen: None, miccal: Default::default(), update_shown: false, update_notice_since: None, restarts: 0, off: None, off_read: None, net_scan: None, net_pause: None, media_seen: None, bt_vol: None, bt_hub_ver: None, bt_target: None, folders: std::sync::mpsc::channel(), power_seen: None, vehicle_shown: None, drive_shown: None, devices_shown: None, climate_shown: None, drive_cfg: Default::default(), first_flip: None, shell: false, local: None, layout: LayoutMode::default(), nav: Default::default(), delay: DecodeDelay::default(), cam: Default::default(), camera_cfg: Default::default(), dash: Default::default(), dash_cfg: Default::default(), dash_shared_at: None, dash_view_at: None, batt_cut: false, battery: None, trial: None, reverting: false, screen_cfg: Default::default(), tz: String::new(), night_seen: None, fix: None, fix_read: false, fix_at: None, support_rx: None, radio_owned: false, batt_trusted: None, fast: false, second: None, second_at: None, second_try: None, second_gap: Duration::from_secs(5), second_check: None, mirror_dirty: false, primary: String::new(), hw: None, opt_keep: None, opt_poll: None, born: Instant::now(), opt_done: false }
    }

    /// Storage and hardware: a boot option (the file, then the root update helper's `bootopts`), or USB drive mode's start
    /// and end (root's oneauto-storage-mode, through oneauto-power).
    fn hardware(&mut self, c: crate::hardware::HwCmd) {
        use crate::hardware::HwCmd;
        use crate::power::{REQUEST_PATH, Request, request};
        let asked = |r| request(std::path::Path::new(REQUEST_PATH), r).map_err(|e| format!("oneauto-power isn't taking requests: {e}"));
        let done = match &c {
            HwCmd::StorageStart => asked(Request::StorageMode),
            HwCmd::StorageEnd => asked(Request::StorageModeEnd),
            _ => crate::hardware::run_option(std::path::Path::new("/"), &c),
        };
        match done {
            Ok(()) => log::info!("hardware: {c:?} asked"),
            Err(e) => log::warn!("hardware: {c:?}: {e}"),
        }
    }

    /// The second screen, looked at about every 100 ms: its thread started when the mode is not Off and a second display is
    /// found (sysfs, every few seconds, never before the first frame), stopped when either goes; its settings, look and data
    /// handed to it, and, for the mirror, the main screen's frame just drawn.
    fn second_pass(&mut self, display: &Display, ui: &mut Option<Ui>, drawn: bool) {
        if self.primary.is_empty() {
            self.primary = display.connector_name().to_string();
        }
        let now = Instant::now();
        if self.second_at.is_some_and(|t| now.duration_since(t) < super::second::TICK) {
            self.mirror_dirty |= drawn; // the next pass copies it: the last change of the UI is never left out
            return;
        }
        let drawn = drawn || std::mem::take(&mut self.mirror_dirty);
        self.second_at = Some(now);
        let s = self.link.hub.get();
        let want = s.screen.second.mode != oneauto_screen::second::SecondMode::Off;
        if self.second.as_ref().is_some_and(|h| !h.running()) || !want {
            self.second = None; // ended (an error, the monitor unplugged) or switched off
        }
        // Unplugged while it runs: its connector is looked at every 3 s, and the thread stops when it is gone.
        if self.second.is_some() && self.second_check.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(3)) {
            self.second_check = Some(now);
            let outputs = oneauto_screen::second::outputs(std::path::Path::new("/sys/class/drm"));
            if oneauto_screen::second::second_of(&outputs, &self.primary).is_none() {
                log::info!("second screen: the monitor is gone");
                self.second = None;
            }
        }
        if want && self.second.is_none() && self.first_flip.is_some() && self.second_try.is_none_or(|t| now.duration_since(t) >= self.second_gap) {
            self.second_try = Some(now);
            let outputs = oneauto_screen::second::outputs(std::path::Path::new("/sys/class/drm"));
            if oneauto_screen::second::second_of(&outputs, &self.primary).is_some() {
                match display.second_ctx().and_then(|ctx| super::second::Handle::spawn(ctx, Default::default())) {
                    Ok(h) => (self.second, self.second_gap) = (Some(h), Duration::from_secs(5)),
                    Err(e) => {
                        self.second_gap = (self.second_gap * 2).min(Duration::from_secs(300));
                        log::warn!("second screen: {e} (next try in {:?})", self.second_gap);
                    }
                }
            }
        }
        let Some(h) = &self.second else { return };
        let mirror = s.screen.second.mode == oneauto_screen::second::SecondMode::Mirror;
        let data = ui.as_ref().map(Ui::second_data);
        let frame = (mirror && drawn).then(|| (display.ui_frame().to_vec(), display.size()));
        h.update(|sh| {
            sh.settings = s.screen.second.clone();
            sh.night = s.night;
            sh.core = s.core.clone();
            sh.scheme = s.scheme.clone();
            if let Some(d) = data {
                sh.data = d;
            }
            if frame.is_some() {
                sh.frame = frame;
            }
        });
    }

    /// b2-split: the layout the video is placed by: the setting's, or Full for now.
    fn mode(&self) -> LayoutMode {
        if self.ctl.full_screen() { LayoutMode::Full } else { self.layout }
    }

    /// The size the next display is opened with; only a change of the setting from now on reopens it.
    fn wanted_mode(&mut self) -> Option<(u16, u16)> {
        let old = std::mem::take(&mut self.mode);
        (self.mode, self.reopen) = (self.link.hub.get().display_mode, false);
        // f-install: a mode the maintainer changed is on trial until kept; the first open and a revert are not.
        if !old.is_empty() && old != self.mode && !std::mem::take(&mut self.reverting) {
            log::info!("display: mode {} on trial (keep within {:?}, else {old} again)", self.mode, oneauto_screen::KEEP_FOR);
            self.trial = Some(oneauto_screen::ModeTrial { previous: old, since: Instant::now() });
        }
        settings::wanted_mode(&self.mode)
    }

    /// f-install: the support bundle: what this thread holds (versions, the diagnostics text, the devices, the boot
    /// times, the settings, the names to redact) gathered now; the log read, the text redacted and saved, and root
    /// asked to copy it onto the boot partition, on a thread of its own.
    fn support_bundle(&mut self) {
        if self.support_rx.is_some() {
            return;
        }
        let s = self.link.hub.get();
        let meta = self.link.diag.metadata.snapshot();
        let mut known = vec![meta.phone.clone()];
        if let Some(w) = self.link.wireless.get() {
            known.extend(w.phones().into_iter().map(|p| p.name));
        }
        known.extend(s.drive.tyres.iter().filter(|t| !t.is_empty()).cloned());
        // L2 (security review 0.12.0): the saved and current networks, the maintainer's places, the mesh's messages.
        let net = self.link.net.view();
        known.extend(net.status.iter().flat_map(|st| st.nets.iter().map(|n| n.ssid.clone()).chain(st.ssid.clone())).chain(net.connecting.map(|c| c.0)).map(|b| String::from_utf8_lossy(&b).into_owned()));
        known.extend(crate::support::place_names(&crate::data::read_text(std::path::Path::new("/var/lib/oneauto/places.txt"), 64 << 10).unwrap_or_default()));
        known.extend(oneauto_mesh::app::Mesh::history_texts(std::path::Path::new(crate::ui::messages::DIR)));
        let diag = self.link.diag.latest.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let mut devices = devices_info(&self.link.vehicle, &self.drive_cfg, Instant::now());
        devices.values.retain(|v| !matches!(v.0, oneauto_sensors::chan::Chan::Lat | oneauto_sensors::chan::Chan::Lon | oneauto_sensors::chan::Chan::Alt));
        let mut i = crate::support::Inputs {
            versions: format!("{:#?}", crate::about::read(std::path::Path::new("/"))),
            health: format!("{diag:#?}"),
            devices: format!("{devices:#?}"),
            boot: diag.boot.clone(),
            settings: toml::to_string(&s).unwrap_or_default(),
            log_tail: String::new(),
            known,
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let make = move || {
            i.log_tail = crate::support::tail(std::path::Path::new(crate::logging::LOG_PATH), crate::support::LOG_TAIL);
            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
            let stamp = format!("{t}");
            let text = crate::support::collect(&i, &format!("Unix time {t}"));
            let said = match crate::support::save(std::path::Path::new(crate::support::DIR), &stamp, &text) {
                Ok(p) => {
                    let copied = crate::power::request(std::path::Path::new(crate::power::REQUEST_PATH), crate::power::Request::SupportCopy).is_ok();
                    let name = p.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
                    log::info!("support: {} saved ({} bytes)", p.display(), text.len());
                    if copied { format!("Support bundle saved: {name}, on the card's boot partition (ONEAUTO-SUPPORT)") } else { format!("Support bundle saved on the data partition: {name}") }
                }
                Err(e) => format!("The support bundle couldn't be saved: {e}"),
            };
            let _ = tx.send(said);
        };
        if std::thread::Builder::new().name("support".into()).spawn(make).is_ok() {
            self.support_rx = Some(rx);
        }
    }

    /// f-install: the trial ends: kept, or the old mode back (the display reopens at the next pass, on any screen but
    /// Settings).
    fn end_trial(&mut self, keep: bool) {
        if self.opt_keep.take().is_some() {
            self.opt_done = true;
            let line = if keep { "keep" } else { "revert" };
            let r = crate::hardware::ask_helper(&std::path::Path::new("/").join(crate::hardware::HELPER_FIFO), line);
            log::info!("hardware: display setting on trial: {line}: {r:?}");
            return;
        }
        let Some(t) = self.trial.take() else { return };
        if !keep {
            log::info!("display: mode {} not kept; {} again", self.mode, t.previous);
            self.reverting = true;
            self.link.hub.apply(SettingChange::DisplayMode(t.previous));
        }
    }

    /// A new display mode is opened once the user leaves Settings, not at each step: each reopen
    /// is an HDMI resync, and the page would lose its keyboard focus.
    fn reopen_now(&self) -> bool {
        self.reopen && self.ctl.screen() != Screen::Settings
    }

    /// Runs `display` until it fails (true: reopen it) or the session side hangs up (false).
    fn show(&mut self, mut display: Display) -> bool {
        let ((w, h), screen, shell) = (display.size(), self.ctl.screen(), self.shell);
        let modes = display.modes().to_vec();
        let mut ui = guarded(|| {
            let mut ui = Ui::new(w, h);
            ui.set_controls(self.link.router.controls().clone()); // O-14: Settings › Vehicle › Controls' store
            ui.add_map_layer(Box::new(self.link.vehicle.radio().clone())); // f-radio + f-maps: aircraft and vessels on the map
            if let Some(v) = &self.link.speech {
                ui.set_speaker(v.clone()); // offline navigation's prompts
            }
            ui.set_modes(&modes);
            ui.set_screen(screen);
            if shell {
                ui.load_shell(false); // a display reopened after boot: no splash, no animation again
            }
            ui
        });
        self.settings_seen = None; // a new UI: it reads the hub at the next pass
        self.diag_seen = None;
        self.update_seen = None;
        self.media_seen = None;
        self.power_seen = None;
        self.link.diag.video.lock().unwrap_or_else(PoisonError::into_inner).mode = format!("{w}x{h}@{}", display.refresh());
        self.ctl.opened();
        self.pacer.reset(); // frames from before the display went down are stale
        // A commit waiting for its page flip, and whether it flips a freshly drawn UI buffer.
        let mut pending = None;
        let mut cursor = None; // a new display shows none
        let (whole, mut published) = (Rect { x: 0, y: 0, w, h }, None); // the region the router has
        let ended = 'main: loop {
            crate::health::DISPLAY.beat(); // once a refresh
            if !self.drain(Some(&mut display), &mut ui) {
                break 'main false;
            }
            if self.reopen_now() {
                log::info!("display: display mode {} asked for; reopening", self.link.hub.get().display_mode);
                break 'main true;
            }
            while let Some(frame) = self.decoder.as_mut().and_then(D::try_frame) {
                self.delay.out(frame.pts_us, Instant::now());
                if self.ctl.projecting() {
                    self.pacer.push(frame.pts_us, frame, Instant::now());
                }
            }
            let video = self.ctl.screen() == Screen::Video;
            let camera = self.ctl.screen() == Screen::Camera;
            display.set_local(video || camera);
            if video {
                self.pull_local();
            }
            if pending.is_none() {
                let frame = match (video, camera) {
                    (true, _) => self.local_frame(&mut display, &mut ui),
                    (_, true) => self.camera_frame(&mut display),
                    _ => self.pacer.on_vblank(Instant::now()),
                };
                let (stale, blank) = (self.ctl.ui_stale(), self.ctl.ui_blank());
                let drawn = draw(&mut ui, display.ui_buffer(), stale, blank);
                self.second_pass(&display, &mut ui, drawn);
                if drawn && !stale {
                    self.ctl.ui_changed();
                }
                display.set_projection(self.ctl.projection());
                let mode = self.mode();
                display.set_region(ProjectionLayout::with_nav(self.nav, mode, (w, h)).region); // mid-session too: the HVS rescales
                let region = display.region(); // the whole screen if the driver rejected the layout's
                if published != Some(region) {
                    let layout = (region != whole).then_some(ProjectionLayout { mode, region });
                    self.link.router.set_region(layout.map(|l| l.region)); // input follows the video
                    if let Some(u) = ui.as_mut() {
                        u.set_layout(layout); // and the shell draws around it (b2-split)
                    }
                    published = Some(region);
                }
                let pos = self.cursor.get();
                if pos != cursor {
                    display.set_cursor(pos); // rides in this commit: no extra commit, no UI redraw
                    cursor = pos;
                }
                let mut result = display.commit(frame, drawn);
                if let Err(CommitError::Frame(e)) = &result {
                    // Nothing was committed: the same commit without the frame.
                    self.ctl.frame_failed(e).into_iter().for_each(|line| log::warn!("{line}"));
                    result = display.commit(None, drawn);
                }
                if let Err(e) = result {
                    log::warn!("display: {e}");
                    if drawn {
                        self.ctl.commit_failed(); // that back buffer is drawn again, so the swap order is broken
                    }
                    if self.ctl.display_error() {
                        break 'main true;
                    }
                    std::thread::sleep(REFRESH); // no page flip to wait for
                    continue;
                }
                pending = Some(drawn);
            }
            match display.wait_vblank() {
                Ok(at) => self.flipped(at, pending.take() == Some(true)),
                // The commit stays pending: wait for its flip again.
                Err(e) => {
                    log::warn!("display: {e}");
                    if self.ctl.display_error() {
                        break 'main true;
                    }
                }
            }
        };
        // The second screen's thread holds a dup of the card's file: it ends (joined) before this display is torn down.
        self.second = None;
        ended
    }

    /// A commit's page flip came at `at`; `drawn` says it showed a freshly drawn UI buffer.
    fn flipped(&mut self, at: Instant, drawn: bool) {
        let dropped = self.decoder.as_ref().map_or(0, D::dropped) + self.rx.dropped();
        let first = self.ctl.flipped(drawn, since_boot);
        if first.is_some() {
            self.first_flip = Some(Instant::now());
            self.first_commit.signal();
            BootTimes::mark(&self.link.diag.boot.first_frame);
        }
        let mut stats = self.pacer.take_stats();
        if let Some(l) = &mut self.local {
            let s = l.pacer.take_stats();
            (stats.shown, stats.repeats, stats.drops, stats.idle, stats.late) = (stats.shown + s.shown, stats.repeats + s.repeats, stats.drops + s.drops, stats.idle + s.idle, stats.late + s.late);
        }
        let sample = Sample {
            received: self.rx.received(),
            dropped,
            queued: self.rx.queued(),
            buffered: self.pacer.depth(),
            underruns: UNDERRUNS.load(Ordering::Relaxed),
            decoded: self.delay.decoded,
            delay_sum_us: self.delay.sum_us,
            delay_max_us: std::mem::take(&mut self.delay.max_us),
        };
        let period = self.ctl.period(at, &stats, sample);
        let g2 = self.ctl.count(at, stats, dropped);
        // The Performance setting rides on the line, so a run with it off and one with it on compare in the log.
        let g2 = g2.map(|l| format!("{l}, performance {}", self.link.hub.get().performance));
        if let Some(line) = &g2 {
            self.link.diag.video.lock().unwrap_or_else(PoisonError::into_inner).last_minute = line.trim_start_matches("video: ").to_string();
        }
        [first, g2, period].into_iter().flatten().for_each(|line| log::info!("{line}"));
        self.decoder(); // started once the splash is up, not when the first config comes
    }

    /// With no display, takes the session's video for `time`: decoded, so the picture is right
    /// when a display opens mid-stream, but not shown. False once the session side hangs up.
    fn wait(&mut self, time: Duration) -> bool {
        self.decoder();
        self.local_msgs(None, &mut None);
        let until = Instant::now() + time;
        loop {
            crate::health::DISPLAY.beat(); // each message, and the timeout (`RETRY` at most) ends the wait
            let msg = self.rx.recv_timeout(until.saturating_duration_since(Instant::now()));
            self.ui_input(None, &mut None); // no UI: dropped, not replayed into the next display's
            match msg {
                Ok(msg) => self.apply(msg, None, &mut None),
                Err(RecvTimeoutError::Timeout) => return true,
                Err(RecvTimeoutError::Disconnected) => return false,
            }
            while self.decoder.as_mut().and_then(D::try_frame).is_some() {}
        }
    }

    /// Takes the session's waiting messages for up to `DRAIN`, so a slow one (a decoder rebuild)
    /// cannot freeze the screen; the next vblank takes the rest. False once the session side hangs up.
    fn drain(&mut self, mut display: Option<&mut Display>, ui: &mut Option<Ui>) -> bool {
        self.local_msgs(display.as_deref_mut(), ui);
        self.ui_input(display.as_deref_mut(), ui);
        let until = Instant::now() + DRAIN;
        while Instant::now() < until {
            match self.rx.try_recv() {
                Ok(msg) => self.apply(msg, display.as_deref_mut(), ui),
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Disconnected) => return false,
            }
        }
        true
    }

    /// The routed touches and keys into the UI, and what they ask for done. Without a UI they are dropped.
    fn ui_input(&mut self, display: Option<&mut Display>, ui: &mut Option<Ui>) {
        if self.settings_seen != Some(self.link.hub.version()) {
            self.settings_to_ui(ui); // changed elsewhere: a volume key
        }
        let Some(u) = ui else {
            while self.link.input.try_recv().is_ok() {}
            self.link.router.set_knob(false);
            return;
        };
        // Tier 2: the shell, once the first frame has been up SHELL_AFTER (G1: nothing of it before).
        if !self.shell && self.first_flip.is_some_and(|t| t.elapsed() >= SHELL_AFTER) {
            self.shell = true;
            let t = Instant::now();
            u.load_shell(true);
            log::info!("ui: shell loaded in {} µs (icons, Race fonts); boot animation", t.elapsed().as_micros());
        }
        u.set_phone(self.link.session.get().is_some()); // a no-op unless it changed
        // The power thread's dim and banner (tier 2), taken only when its view changed.
        let power = self.link.diag.power.version();
        if self.power_seen != Some(power) {
            self.power_seen = Some(power);
            let v = self.link.diag.power.get();
            u.set_power(v.dim, &v.banner);
            u.set_stay_offer(v.stay);
            u.set_clock_verified(v.clock_verified);
        }
        // The shell's status: each a no-op unless it changed, and none drawn during the projection (no shell there).
        u.tick(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64));
        let meta = self.link.diag.metadata.snapshot();
        u.set_metadata(&meta.nav, &meta.media);
        u.set_phone_name(&meta.phone);
        u.set_phone_link(meta.wireless);
        // N-1: a wireless session has the radio first (docs/design/network-design.md N1); the Network page and the status
        // bar's internet icon; a scan every 15 s while the page is up (the helper scans by itself only to find a
        // network it was told to join).
        self.link.net.session(self.link.session.get().is_some() && meta.wireless);
        // pre2 (the maintainer's ruling, the router's channel wins): a network that needs the hotspot on its channel while
        // wireless Android Auto runs ends the session first (the phone is asked), and the phone is called back once
        // the move is done; each step said on the Network page and as a notice.
        {
            use crate::net::{PauseDo, pause_step};
            use oneauto_net::proto::{Fail, Phase};
            let st = self.link.net.view().status;
            let needs = st.as_ref().is_some_and(|s| s.phase == Phase::Waiting && s.why == Some(oneauto_net::policy::Why::Session));
            let settled = st.as_ref().is_some_and(|s| matches!(s.phase, Phase::Address | Phase::Online | Phase::WrongKey | Phase::NotFound) || (s.phase == Phase::Failed && s.fail != Some(Fail::Address)));
            let session = self.link.session.get().is_some() && meta.wireless;
            let pausing = self.net_pause.as_ref().map(|(_, at, called)| (at.elapsed(), *called));
            match pause_step(pausing, needs, session, settled) {
                PauseDo::End => {
                    let phone = self.link.wireless.get().and_then(|w| w.phones().into_iter().find(|p| p.aa)).map(|p| p.address);
                    let _ = self.link.outbox.send(aa_session::session::shutdown_request());
                    self.net_pause = Some((phone, Instant::now(), false));
                    self.link.net.set_step(Some("Pausing wireless Android Auto…"));
                    u.say("Pausing wireless Android Auto to connect to Wi-Fi…", false);
                }
                PauseDo::Call => {
                    if let Some((phone, _, called)) = self.net_pause.as_mut() {
                        *called = true;
                        if let (Some(w), Some(a)) = (self.link.wireless.get(), phone.as_deref()) {
                            w.connect_now(a);
                        }
                    }
                    self.link.net.set_step(None);
                    u.say("Reconnecting your phone…", false);
                }
                PauseDo::Back => {
                    self.net_pause = None;
                    u.say("Wireless Android Auto is back", false);
                }
                PauseDo::GiveUp => {
                    self.net_pause = None;
                    self.link.net.set_step(None);
                    u.say("Your phone didn't reconnect: connect it from the Phone page", true);
                }
                // The session has ended: the helper's own steps (moving, connecting, an address) say the rest.
                PauseDo::Nothing if self.net_pause.as_ref().is_some_and(|p| !p.2) && !session => self.link.net.set_step(None),
                PauseDo::Nothing => {}
            }
        }
        u.set_net(&self.link.net.view());
        self.dashcam_ui(u);
        if self.ctl.screen() == Screen::Network && self.net_scan.is_none_or(|t| t.elapsed() >= Duration::from_secs(15)) {
            self.net_scan = Some(Instant::now());
            self.link.net.send(oneauto_net::proto::Cmd::Scan);
        } else if self.ctl.screen() != Screen::Network {
            self.net_scan = None;
        }
        u.set_aa_art(meta.art.as_ref());
        u.set_phone_battery(meta.battery);
        u.set_audio_line(&crate::audio::out::status_line()); // "DSP" in place of "bit-perfect" while the DSP stage runs
        // devices: Settings › Vehicle › Devices' model, twice a second while it is shown.
        if u.devices_wanted() && self.devices_shown.is_none_or(|t| t.elapsed() >= Duration::from_millis(500)) {
            self.devices_shown = Some(Instant::now());
            let mut info = devices_info(&self.link.vehicle, &self.drive_cfg, Instant::now());
            info.display = self.link.diag.video.lock().unwrap_or_else(PoisonError::into_inner).mode.clone(); // f-install
            info.mesh = u.mesh_detected();
            info.sun = self.sun_today();
            info.hdmi = self.link.diag.power.hdmi();
            crate::hardware::settle(std::path::Path::new("/")); // a refused or undone choice leaves the file
            let mut hw = crate::hardware::read(std::path::Path::new("/"), self.hw.as_ref());
            hw.primary.clone_from(&self.primary);
            hw.second_running = self.second.as_ref().is_some_and(|h| h.running());
            self.hw = Some(hw.clone());
            info.hw = hw;
            // f-radio: the radio's health readout and simulator, on the RTL-SDR's panel.
            let radio = self.link.vehicle.radio();
            (info.radio_sim, info.radio_noise) = (radio.settings().sim, radio.view().noise);
            info.radio_link = radio.view().link;
            info.parts = parts_info(&self.link.vehicle);
            u.set_devices(info);
        }
        // Vehicle parts: a Bluetooth adapter just paired is remembered; the Climate page's light gathering; the ring's inputs.
        if let Some((addr, name)) = self.link.vehicle.bt().take_paired() {
            self.link.hub.apply(crate::settings::SettingChange::Parts(crate::parts::PartsChange::RememberObd(addr, name)));
        }
        if u.climate_wanted() && self.climate_shown.is_none_or(|t| t.elapsed() >= Duration::from_millis(500)) {
            self.climate_shown = Some(Instant::now());
            let mut info = crate::ui::devices::Info::default();
            if self.link.vehicle.drive_started() {
                let d = self.link.vehicle.drive().lock().unwrap_or_else(PoisonError::into_inner);
                let now = Instant::now();
                info.values = oneauto_sensors::chan::CHANS.iter().filter(|c| matches!(c.0, oneauto_sensors::chan::Chan::ClimTemp | oneauto_sensors::chan::Chan::ClimFan | oneauto_sensors::chan::Chan::ClimMode | oneauto_sensors::chan::Chan::ClimAc | oneauto_sensors::chan::Chan::ClimRecirc | oneauto_sensors::chan::Chan::ClimDefrost)).filter_map(|c| d.store.state(c.0, now).fresh().map(|x| (c.0, x))).collect();
            }
            info.can = self.link.vehicle.can().snapshot();
            u.set_climate(&info);
        }
        if u.cards_wanted() {
            u.set_cards(crate::audio::out::cards()); // pre2: Settings › Sound › Output and microphone, while it is open
        }
        if u.about_wanted() {
            u.set_about(&crate::about::read(std::path::Path::new("/"))); // O-18: when About opens (tier 3)
        }
        let cert = self.link.diag.cert.load(Ordering::Relaxed);
        u.set_cert_missing(cert == crate::diagnostics::CERT_BAD);
        u.set_cert_mismatch(cert == crate::diagnostics::CERT_MISMATCH);
        // The diagnostics helper thread reads the sources, only while the page is shown; this just takes its latest text.
        let shown = self.ctl.screen() == Screen::Diagnostics;
        self.link.diag.active.store(shown, Ordering::Relaxed);
        let version = self.link.diag.version.load(Ordering::Relaxed);
        if shown && version != 0 && self.diag_seen != Some(version) {
            self.diag_seen = Some(version);
            let mut diag = self.link.diag.latest.lock().unwrap_or_else(PoisonError::into_inner).clone();
            diag.sensors = crate::vehicle::drive::sensor_lines(self.link.vehicle.drive_started().then(|| self.link.vehicle.drive()));
            u.set_diag(&diag);
        }
        // The Calibrate microphone page: the capture's periods in, its model out, the result saved; leaving the page cancels.
        if self.ctl.screen() == Screen::MicCal {
            if let Some(text) = self.miccal.poll(Instant::now(), crate::audio::mic::missing()) {
                self.link.hub.apply(SettingChange::CallMicEq(text));
            }
            u.set_miccal(&self.miccal.page(&self.link.hub.get().call_mic_eq));
        } else if self.miccal.recording() {
            self.miccal.cancel();
        }
        // N-2: the Software update page's model, while it is shown (the worker reads root's status file twice a second);
        // Home's line for an update's outcome or one found, for two minutes after it is first seen.
        let on_update = self.ctl.screen() == Screen::SoftwareUpdate;
        if on_update != self.update_shown {
            self.update_shown = on_update;
            let s = self.link.hub.get();
            self.link.update.shown(on_update, &s.update_url, s.update_check_online);
        }
        let (version, model) = self.link.update.model();
        if self.update_seen != Some(version) {
            self.update_seen = Some(version);
            if on_update {
                u.set_update(&model.page());
            }
            let line = model.home_line();
            if line.is_some() && self.update_notice_since.is_none() {
                self.update_notice_since = Some(Instant::now());
            }
            u.set_update_notice(line.filter(|_| self.update_notice_since.is_some_and(|t| t.elapsed() < UPDATE_NOTICE)));
        }
        if on_update && self.link.vehicle.running() {
            // A fresh OBD-II speed above walking pace from a real adapter; the simulator's demo drive never counts (design D9).
            let moving = self.link.vehicle.shared().read(|t| {
                let r = t.get(oneauto_obd::pid::Ch::Speed);
                t.source != oneauto_obd::telemetry::Source::Simulated
                    && r.value.is_some_and(|v| v > 3.0)
                    && r.at.is_some_and(|at| at.elapsed() < Duration::from_secs(5))
            });
            self.link.update.set_moving(moving);
        }
        // New values at most every VEHICLE_EVERY, and a redraw every VEHICLE_STALE for their freshness: on the Vehicle
        // and Drive pages, and on Home (its Vehicle card) once the polling runs; Home never starts it (tier 3).
        let telemetry = match self.ctl.screen() {
            Screen::Vehicle | Screen::Drive => true,
            Screen::Home => self.link.vehicle.running(),
            _ => false,
        };
        if telemetry {
            let version = self.link.vehicle.shared().version();
            if self.vehicle_shown.is_none_or(|(v, at)| at.elapsed() >= VEHICLE_STALE || v != version && at.elapsed() >= VEHICLE_EVERY) {
                self.vehicle_shown = Some((version, Instant::now()));
                self.link.vehicle.shared().read(|t| u.set_vehicle(t, Instant::now()));
            }
        }
        // f-mesh (tier 3, once the Messages page has been opened): the radio polled, a new message for the strip.
        let mesh_strip = if u.messages_wanted() {
            let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let fix = self.link.vehicle.drive().lock().unwrap_or_else(PoisonError::into_inner).fix(Instant::now());
            u.messages_tick(Instant::now(), unix, fix)
        } else {
            None
        };
        // drive (tier 3): the Drive model once a Drive view, the demo or the sensors use it: 20 Hz on the Drive page,
        // 4 Hz elsewhere for the alerts. A finished IMU calibration is saved; the takeover leaves the projection.
        let on_drive = self.ctl.screen() == Screen::Drive;
        // f-maps: the Map page uses the Drive model's position (the GNSS receiver or the demo), so it starts it too, and a
        // route being followed (offline navigation) keeps it going on every page.
        let on_map = self.ctl.screen() == Screen::Map;
        if (on_drive || on_map || self.drive_cfg.demo || self.batt_cut || self.link.vehicle.drive_started() || u.messages_wanted() || u.navigating()) && self.drive_shown.is_none_or(|at| at.elapsed() >= if on_drive { DRIVE_EVERY } else { VEHICLE_EVERY }) {
            let now = Instant::now();
            self.drive_shown = Some(now);
            let vehicle = &self.link.vehicle;
            let mut d = vehicle.drive().lock().unwrap_or_else(PoisonError::into_inner);
            if vehicle.running() {
                vehicle.shared().read(|t| d.obd(t, now));
            }
            let mut alerts = d.tick(now, &self.drive_cfg);
            // f-install: the car's battery for the power machine's cut-off: a real reading only. M1 (security review
            // 0.12.0): a source OneAuto can't vouch for (a CAN mapping, a sensor-bus node) may only bring the cut-off
            // nearer: the lower of it and the last trusted reading (the OBD broker's, the wired ADC's; 2 minutes old
            // at most), never higher, so a spoofed healthy voltage can't hide a low battery.
            use oneauto_sensors::chan::{Chan, Src, State};
            let latest = match d.store.state(Chan::BattV, now) {
                State::Fresh(x) if !matches!(x.src, Src::Sim | Src::Demo) => Some(x),
                _ => None,
            };
            let trusted = |x: &oneauto_sensors::chan::Sample| matches!(x.src, Src::Obd | Src::Adc);
            if let Some(x) = latest.filter(trusted) {
                self.batt_trusted = Some((x.v, now));
            }
            // M2: moving forward (a fresh OBD speed: the broker's own, not a node's or a CAN mapping's), reverse takes
            // no screen.
            self.fast = matches!(d.store.state(Chan::SpeedKph, now), State::Fresh(x) if x.src == Src::Obd && x.v > crate::camera::MAX_KPH);
            let good = self.batt_trusted.filter(|t| now.saturating_duration_since(t.1) < Duration::from_secs(120)).map(|t| t.0);
            let other = latest.filter(|x| !trusted(x)).map(|x| x.v);
            self.battery = match (good, other) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            // f-mesh: a new message takes the strip when no caution has it.
            if alerts.2.is_none()
                && let Some((title, text)) = &mesh_strip
            {
                alerts.2 = Some(crate::vehicle::drive::Shown { alert: crate::vehicle::drive::Alert::Message, tier: 1, critical: false, title: title.clone(), text: text.clone(), note: "Messages".into() });
            }
            u.set_drive(&d, &alerts, now);
            // Vehicle parts: the ring's inputs (it shows only if its setting is on).
            let (night, call, speeding) = u.ring_state();
            crate::parts::runtime().ring.set(oneauto_ctl::ring::Inputs { ignition: vehicle.ignition().load(std::sync::atomic::Ordering::Relaxed) != 1, night, speeding, call, alert: alerts.0.is_some() || alerts.1.is_some() });
            u.set_map_fix(crate::ui::map::Fix::read(&d.store, now));
            // devices: the lights input, for night brightness when the maintainer asked for it.
            u.lights(d.store.state(oneauto_sensors::chan::Chan::Lights, now).fresh().map(|v| (v > 0.5) == self.drive_cfg.inputs_high));
            let mount = d.mount_done.take();
            drop(d);
            if let Some(m) = mount {
                self.link.hub.apply(SettingChange::Drive(crate::settings::DriveChange::ImuMount(m)));
            }
        }
        while let Ok(ev) = self.link.input.try_recv() {
            u.input(ev);
        }
        if on_map {
            u.map_tick(); // f-maps: the tiles decoded since, and the picture made again if anything moved
        }
        // f-radio + f-maps: the radio's aircraft and ship decoders run while the Map page shows their layers, if the radio
        // already runs (for the tyres or the Radio page): opening the map never starts it.
        let radio = self.link.vehicle.radio();
        // A decoder the image hasn't (a build without readsb or AIS-catcher) is never asked for: the dongle
        // stays the tyres', and the layer stays empty.
        let has = |bin: &str| std::path::Path::new(bin).exists();
        let (aircraft, ships) = if on_map && radio.started() { let m = u.map(); (!m.hidden[0] && has(oneauto_radio::arbiter::ADSB), !m.hidden[1] && has(oneauto_radio::arbiter::AIS)) } else { (false, false) };
        radio.layers(aircraft, ships);
        u.controls_tick(Instant::now()); // the Video screen's controls hide after their 4 s
        // After the taps, which were made on the frame drawn before this state (review I1).
        let state = self.link.wireless_status.get();
        // The launcher's reason for leaving wireless AA off (R127's dev client, no AP, bluetoothd gone): a small read on
        // tmpfs, only on the pages that show it and in the states it can explain.
        let explains = matches!(self.ctl.screen(), Screen::Home | Screen::Settings)
            && matches!(state, WirelessState::Unavailable | WirelessState::Ready | WirelessState::NoAdapter);
        if explains && self.off_read.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
            (self.off, self.off_read) = (crate::boot::wireless_off(std::path::Path::new(crate::boot::WIRELESS_OFF)), Some(Instant::now()));
        }
        u.set_wireless(&state, if explains { self.off.as_deref() } else { None });
        // The paired phones, for the Phone page's list and Home's offer of a nearby one (BlueZ read at most every 2 s).
        if matches!(self.ctl.screen(), Screen::Phone | Screen::Home)
            && let Some(w) = self.link.wireless.get()
        {
            u.set_paired(&w.phones());
        }
        // w1-calls: the phone's call, on every screen: a ringing call's panel shows over the projection too, and its
        // taps are the UI's.
        let mut call = false;
        if let Some(w) = self.link.wireless.get() {
            u.set_mic_missing(crate::audio::mic::missing()); // O-17: a call with no mic says so
            let phone = w.phone();
            call = crate::phone::call_card(&phone) || crate::phone::incoming_panel(&phone);
            u.set_call(&phone);
            let w = w.clone(); // its own handle: bt_volume borrows the display thread mutably
            self.bt_volume(&w);
        }
        // f-install: what holds the power past the grace period (a call, the OBD-II log), and the battery.
        let recording = self.link.vehicle.running() && self.link.vehicle.shared().read(|t| matches!(t.logging, oneauto_obd::telemetry::Logging::On(_)));
        self.link.diag.power.set_busy(call, recording || self.dash.closing(), self.battery); // the dashcam finishing its file holds the power too
        // f-radio: the radio's state for its page, the media tiles and the bar; a call is a gap for it (§5).
        let radio = self.link.vehicle.radio();
        // One owner of the music (media::arbiter): another source took it from the radio: the radio stops, its
        // station kept for its Play.
        let owner = self.link.media.owner.get();
        if self.radio_owned && owner != crate::media::arbiter::Owner::Radio && radio.is_source() {
            radio.command(crate::radio::RadioCmd::Stop);
        }
        self.radio_owned = owner == crate::media::arbiter::Owner::Radio;
        if radio.started() {
            radio.set_call(u.in_call());
            u.set_radio(&radio.view(), &radio.settings(), radio.desired().source, radio.playing());
        }
        self.link.router.set_panel(u.touch_panel());
        let version = self.link.media.status.version();
        if self.media_seen != Some(version) {
            self.media_seen = Some(version);
            u.set_media(&self.link.media.status.get());
        }
        while let Ok(folder) = self.folders.1.try_recv() {
            u.set_folder(folder);
        }
        // f-install: the support bundle's outcome, said once it is done.
        if let Some(said) = self.support_rx.as_ref().and_then(|r| r.try_recv().ok()) {
            self.support_rx = None;
            u.say(&said, said.starts_with("The support"));
        }
        // f-install: the display's setup: the calibration page's touches raw; a mode on trial (and its end); night by the
        // clock twice a minute, switched on its edges only (as the lights input does), so the maintainer's own switch holds.
        crate::input::touch::calibrating(self.ctl.screen() == Screen::TouchCal);
        let mut left = self.trial.as_ref().and_then(|t| t.left(Instant::now()));
        if self.trial.is_some() && left.is_none() {
            self.end_trial(false);
        }
        // A display setting the unit restarted into on trial: Keep within 15 s, else the helper puts the old one back
        // (and a screen too dark to see it can't answer: the helper's own limit does the same).
        if !self.opt_done && self.opt_keep.is_none() && self.born.elapsed() < Duration::from_secs(180) && self.opt_poll.is_none_or(|t| t.elapsed() >= Duration::from_secs(2)) {
            self.opt_poll = Some(Instant::now());
            if crate::hardware::settle(std::path::Path::new("/")) {
                self.opt_keep = Some(Instant::now());
            }
        }
        if let Some(t) = self.opt_keep {
            let gone = t.elapsed().as_secs();
            if gone >= oneauto_update::bootopts::KEEP_SECS {
                self.end_trial(false);
            } else {
                left = Some(oneauto_update::bootopts::KEEP_SECS - gone);
            }
        }
        u.set_mode_trial(left);
        use oneauto_screen::NightBy;
        if self.screen_cfg.night_by != NightBy::Off && self.night_seen.is_none_or(|(_, at)| at.elapsed() >= Duration::from_secs(30)) {
            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
            if let Some(z) = crate::clock::zone(&self.tz).filter(|_| crate::clock::PLAUSIBLE.contains(&t)) {
                let off = crate::clock::offset(&z, t);
                let minute = ((t + i64::from(off)).rem_euclid(86_400) / 60) as u32;
                // By sun: the last known position's; no position, or no sunset there today, the fixed hours.
                let sun = (self.screen_cfg.night_by == NightBy::Sun).then(|| self.last_fix()).flatten().and_then(|(la, lo)| oneauto_screen::night_by_sun(t, off, la, lo));
                let night = sun.unwrap_or_else(|| oneauto_screen::night_by_clock(minute, self.screen_cfg.night_from_h, self.screen_cfg.night_to_h));
                if self.night_seen.is_some_and(|(n, _)| n != night) || self.night_seen.is_none() && self.link.hub.get().night != night {
                    self.link.hub.apply(SettingChange::Night(night));
                }
                self.night_seen = Some((night, Instant::now()));
            }
        } else if self.screen_cfg.night_by == NightBy::Off {
            self.night_seen = None;
            if self.fix_at.is_none_or(|at| at.elapsed() >= Duration::from_secs(30)) {
                self.fix_at = Some(Instant::now());
                self.last_fix(); // the position is kept up for the day night is switched to By sun
            }
        }
        // f-install: the reverse camera, at every pass (reverse to picture within 200 ms): it takes the screen first.
        let now = Instant::now();
        if self.shell && self.camera_cfg.added() {
            self.cam.warm_up(&self.camera_cfg, self.dash_wants_camera()); // once, after the first frame: the first reverse only starts the stream
        }
        self.dashcam_pass(now);
        let why = self.cam.tick(self.link.vehicle.reverse(), self.fast, &self.camera_cfg, now);
        let mut actions = self.ctl.on_camera(why.is_some());
        if self.ctl.screen() == Screen::Camera {
            let title = if why == Some(oneauto_camera::Why::Reverse) { "Reverse" } else { "Camera" };
            u.set_camera(title, &self.cam.note(&self.camera_cfg, now), &oneauto_camera::guides(&self.camera_cfg));
        }
        actions.extend(u.take_actions().into_iter().flat_map(|a| self.ctl.on_ui(a)));
        self.act(actions, display, ui);
        // b2-split: the knob's keys go to the shell around the projection while it has the knob (input::keys).
        self.link.router.set_knob(ui.as_ref().is_some_and(Ui::holds_knob));
    }

    /// O-3: absolute volume both ways while a phone is connected for Bluetooth music: the phone's volume keys move
    /// (L8: a rise a bounded step a second, and never past `PHONE_VOL_CAP`: a louder level needs a local key)
    /// OneAuto's volume, and OneAuto's (the knob, the keys, Sound) goes to the phone so its slider follows. The car's
    /// volume is sent first: it is the master when a phone connects.
    fn bt_volume(&mut self, w: &aa_wireless::Wireless) {
        let Some(m) = w.music() else {
            (self.bt_vol, self.bt_hub_ver) = (None, None);
            return;
        };
        let hub = &self.link.hub;
        if let (Some((seen, _)), Some(pct)) = (self.bt_vol, m.volume)
            && seen != m.volume_seq
        {
            log::info!("music: the phone set the volume to {pct} %");
            // L8 (security review 0.12.0): reached a step a second (phone_volume_step), not in one.
            self.bt_target = Some((i32::from(pct), Instant::now().checked_sub(Duration::from_secs(1)).unwrap_or_else(Instant::now)));
            self.bt_vol = Some((m.volume_seq, pct));
        }
        if let Some((target, at)) = self.bt_target
            && at.elapsed() >= Duration::from_secs(1)
        {
            let now = hub.get().volume.min(100) as i32;
            let step = phone_volume_step(now, target);
            if step != 0 {
                hub.apply(SettingChange::VolumeStep(step));
            }
            self.bt_target = (step != 0 && now + step != target.min(PHONE_VOL_CAP.max(now))).then_some((target, Instant::now()));
            self.bt_hub_ver = Some(hub.version());
            let ours = hub.get().volume.min(100) as u8;
            self.bt_vol = Some((m.volume_seq, ours));
            return;
        }
        let version = hub.version();
        if self.bt_hub_ver == Some(version) {
            return;
        }
        self.bt_hub_ver = Some(version);
        let ours = hub.get().volume.min(100) as u8;
        if self.bt_vol.map(|(_, sent)| sent) != Some(ours) {
            w.music_volume(ours);
        }
        self.bt_vol = Some((m.volume_seq, ours));
    }

    /// The media thread's word on its local video (R151, R154).
    fn local_msgs(&mut self, mut display: Option<&mut Display>, ui: &mut Option<Ui>) {
        for m in self.link.media.video.take() {
            let event = match m {
                LocalVideo::Start(feed) => {
                    self.local = Some(LocalPlay { feed, pacer: ClockPacer::new(), cue: None, heavy: false });
                    if let Some(u) = ui {
                        u.set_subtitle(None);
                        u.set_too_heavy(false);
                    }
                    Local::Start
                }
                LocalVideo::Paused(p) => Local::Paused(p),
                LocalVideo::Flush => {
                    self.local.iter_mut().for_each(|l| l.pacer.reset());
                    continue;
                }
                LocalVideo::Cues(c) => {
                    self.local.iter_mut().for_each(|l| l.feed.cues = c.clone());
                    continue;
                }
                LocalVideo::Stop => {
                    self.local = None;
                    if let Some(u) = ui {
                        u.set_subtitle(None);
                    }
                    Local::Stop
                }
            };
            let actions = self.ctl.on_local(event);
            self.act(actions, display.as_deref_mut(), ui);
        }
    }

    /// The local video's decoded frames into its pacer while it has room, and its embedded cues.
    fn pull_local(&mut self) {
        let Some(l) = self.local.as_mut() else { return };
        while l.pacer.wants() {
            let Some(f) = l.feed.frames.frame() else { break };
            l.pacer.push(f.pts_us(), f);
        }
        while let Some(c) = l.feed.frames.cue() {
            l.feed.cues.push(c);
        }
    }

    /// The local video's frame for this vblank: a dmabuf to commit, or a software frame copied into the display's
    /// ring (committed with no frame). The cue and the banner follow the clock.
    fn local_frame(&mut self, display: &mut Display, ui: &mut Option<Ui>) -> Option<DecodedFrame> {
        let l = self.local.as_mut()?;
        let clock = l.feed.clock.get();
        let now = clock.and_then(|us| l.feed.cues.styled_at(us / 1000).map(|(c, st)| (c, st, (st.opacity(c, us / 1000) * 16.0).round() as u8)));
        // Compared by reference every vblank; the text and the style are copied only when the cue changed.
        let same = match (&now, &l.cue) {
            (Some((c, st, q)), Some((t, s, p))) => c.text == *t && **st == *s && q == p,
            (None, None) => true,
            _ => false,
        };
        if !same {
            let cue = now.map(|(c, st, q)| (c.text.clone(), st.clone(), q));
            ui.iter_mut().for_each(|u| match &cue {
                Some((t, st, q)) => u.set_subtitle_styled(t, st, f32::from(*q) / 16.0),
                None => u.set_subtitle(None),
            });
            l.cue = cue;
        }
        if l.pacer.too_heavy() && !std::mem::replace(&mut l.heavy, true) {
            log::warn!("video: more than 10 % of frames dropped over 5 s; this video is too heavy for the Pi");
            ui.iter_mut().for_each(|u| u.set_too_heavy(true));
        }
        match l.pacer.on_vblank(clock)? {
            MediaFrame::Dmabuf(f) => Some(f),
            MediaFrame::Raw(r) => {
                if let Err(e) = display.raw_frame(&r) {
                    self.ctl.frame_failed(&e).into_iter().for_each(|line| log::warn!("{line}"));
                }
                None
            }
        }
    }

    /// A Dashcam page button: the dashcam's worker does it; the answer comes with a later pass (`dashcam_ui`).
    fn dashcam_cmd(&mut self, c: &crate::dashcam::DashCmd) {
        self.dash.apply(c.clone(), &self.dash_cfg);
        self.dash_view_at = None; // the page reads the drive again at once
    }

    /// The Dashcam's share of each UI pass: the status bar's dot and the incident strip, the buttons' answers, and the
    /// page's model (the drive's folder is read once a second by the worker, and only while the page shows).
    fn dashcam_ui(&mut self, u: &mut Ui) {
        let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let (rec, incident) = self.dash.flags(unix);
        u.set_dashcam_flags(rec, incident);
        for r in self.dash.replies() {
            match r {
                Ok(t) => u.say(&t, false),
                Err(e) => u.say(&e, true),
            }
        }
        if u.dashcam_wanted() && self.dash_view_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
            self.dash_view_at = Some(Instant::now());
            if let Some(v) = self.dash.view(&self.dash_cfg, unix) {
                u.set_dashcam(v);
            }
        }
    }

    /// Whether the dashcam is (to be) recording from the reverse camera's own camera: then the reverse view reads the
    /// recording's frames, and the reverse capture must not hold the device.
    fn dash_wants_camera(&self) -> bool {
        let sys = std::path::Path::new("/sys");
        let (a, b) = (oneauto_camera::resolve(&self.dash_cfg.camera, sys), oneauto_camera::resolve(&self.camera_cfg.device, sys));
        self.dash_cfg.enabled && !a.is_empty() && a == b
    }

    /// The dashcam, at every pass: wanted while it is enabled, the shell is up (after the first frame) and the power
    /// machine has not dimmed the screen (ignition on); at the ignition's end recording is finished within a deadline,
    /// well before the power goes (the power machine holds the power while the file is being finished). The reverse view
    /// reads the recording's frames when it is the same camera.
    fn dashcam_pass(&mut self, now: Instant) {
        let want = self.dash_cfg.enabled && self.shell && self.link.diag.power.get().dim == 0;
        if !want && !self.dash.recording() && !self.dash_cfg.enabled {
            self.cam.shared = false;
            return;
        }
        if !want && self.dash.recording() {
            self.dash.stop(crate::dashcam::SHUTDOWN_LIMIT);
        }
        let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let (mut t, mut accel) = (oneauto_dashcam::recorder::Telemetry::default(), Vec::new());
        if self.link.vehicle.drive_started() {
            use oneauto_sensors::chan::Chan;
            let mut d = self.link.vehicle.drive().lock().unwrap_or_else(PoisonError::into_inner);
            let fresh = |c| d.store.state(c, now).fresh();
            t.pos = fresh(Chan::Lat).zip(fresh(Chan::Lon));
            t.kph = fresh(Chan::SpeedKph).or(fresh(Chan::PosSpeed));
            accel = d.take_accel();
        }
        self.dash.tick(&self.dash_cfg, want, now, unix, &t, &accel);
        if self.dash_shared_at.is_none_or(|a| now.saturating_duration_since(a) >= Duration::from_secs(1)) {
            self.dash_shared_at = Some(now);
            let same = self.dash_wants_camera();
            self.cam.shared = self.dash.recording() && same;
            // The dashcam opens this camera: a reverse capture kept warm (READY holds the device) lets go of it.
            if want && same && self.cam.release_for_dashcam() {
                log::info!("camera: the warm reverse capture is released: the dashcam records from the same camera");
            }
        }
    }

    /// Start (or, while it records, Cancel) on the Calibrate microphone page.
    fn mic_start(&mut self) {
        if self.miccal.recording() {
            self.miccal.cancel();
            return;
        }
        let Some(mic) = self.link.mic.clone() else { return };
        let back = mic.clone();
        self.miccal.start(Instant::now(), move |tx| mic.raw(Some(tx)), move || {
            back.raw(None);
        });
    }

    /// f-install: the camera's newest frame, copied into the display's ring as a software-decoded video's is (committed
    /// with no dmabuf frame).
    fn camera_frame(&mut self, display: &mut Display) -> Option<DecodedFrame> {
        let f = if self.cam.shared { self.dash.frame() } else { self.cam.frame() }?;
        let raw = crate::media::pipeline::RawFrame { pts_us: f.pts_us, w: f.w, h: f.h, par: (1, 1), sample: f.sample };
        if let Err(e) = display.raw_frame(&raw) {
            self.ctl.frame_failed(&e).into_iter().for_each(|line| log::warn!("{line}"));
        }
        None
    }

    /// The settings page's values from the hub (R39): bench too, which has no version.
    fn settings_to_ui(&mut self, ui: &mut Option<Ui>) {
        let hub = &self.link.hub;
        let s = hub.get();
        self.settings_seen = Some(hub.version());
        self.drive_cfg = s.drive.clone();
        self.camera_cfg = s.camera.clone();
        self.dash_cfg = s.dashcam.clone();
        self.dash.set_mic(&s.mic);
        self.dash.set_flip(s.camera.mirror, s.camera.flip);
        // f-install: the touch calibration into the input layer; night by the clock's settings.
        crate::input::touch::set_calibration(oneauto_screen::Cal::from_vec(&s.screen.touch_cal));
        (self.screen_cfg, self.tz) = (s.screen.clone(), s.time_zone.clone());
        self.batt_cut = s.low_battery_dv > 0;
        self.link.vehicle.drive_settings(&s.drive);
        self.link.vehicle.can_settings(&s.can, &s.drive); // vehnet
        self.link.vehicle.parts_settings(&s.parts); // vehicle parts
        if s.vehicle_connect_at_start {
            self.link.vehicle.open(); // devices: the OBD-II adapter added: its polling starts now (after ui-up), once
        }
        self.reopen = s.display_mode != self.mode;
        self.layout = s.aa_layout;
        self.nav = crate::ui::Nav::of(&s.core);
        if let Some(u) = ui {
            u.set_settings(&s, hub.bench());
            if let Some(w) = self.link.wireless.get() {
                w.after_cable(s.after_unplug != "reconnect");
            }
            u.set_muted(hub.muted());
        }
        self.link.vehicle.radio().set_muted(hub.muted()); // f-radio: the mute is a gap for the radio (§5)
    }

    fn apply(&mut self, msg: VideoMsg, display: Option<&mut Display>, ui: &mut Option<Ui>) {
        let actions = self.ctl.on_msg(msg);
        self.act(actions, display, ui);
    }

    fn act(&mut self, actions: Vec<Action>, mut display: Option<&mut Display>, ui: &mut Option<Ui>) {
        for action in actions {
            match action {
                Action::Decode(pts_us, au) => {
                    self.delay.pushed(pts_us, Instant::now());
                    let Some(decoder) = self.decoder() else { continue };
                    let Err(e) = decoder.push(pts_us, &au) else { continue };
                    crate::health::DECODER_RESTARTS.fetch_add(1, Ordering::Relaxed); // a restart, or a new decoder
                    let now = Instant::now();
                    if self.ctl.decoder_failed(now) {
                        self.restart_decoder(log::Level::Warn, &e);
                        self.pacer.reset();
                    } else {
                        log::error!("decoder: {e}, again within {RESTART_GAP:?} of a restart; trying a new one in {RETRY:?}");
                        (self.decoder, self.decoder_retry) = (None, now + RETRY);
                    }
                }
                Action::RestartDecoder => self.restart_decoder(log::Level::Info, &"new codec config"),
                Action::DropDecoder => (self.decoder, self.decoder_retry) = (None, Instant::now()), // a new one at the next vblank
                Action::ResetPacer => self.pacer.reset(),
                Action::ClearVideo => {
                    if let Some(Err(e)) = display.as_mut().map(|d| d.clear_video()) {
                        log::warn!("display: {e}");
                    }
                }
                Action::AudioPage => ui.iter_mut().for_each(Ui::open_audio_page),
                Action::SetScreen(screen) => {
                    self.link.router.set_screen(screen);
                    (self.diag_seen, self.vehicle_shown) = (None, None);
                    if screen == Screen::Settings {
                        self.settings_to_ui(ui);
                    }
                    if matches!(screen, Screen::Vehicle | Screen::Drive) {
                        self.link.vehicle.open(); // tier 3: the polling starts the first time, and only after ui-up
                    }
                    if screen == Screen::Drive {
                        self.link.vehicle.open_drive(); // drive: and root starts the sensor process, once
                    }
                    if screen == Screen::Devices {
                        self.link.vehicle.start_sensors(); // devices: their states (tier 3), once
                    }
                    if matches!(screen, Screen::Radio | Screen::RadioTools | Screen::Emergency | Screen::Hobby) {
                        self.link.vehicle.radio().start(); // f-radio: root starts the radio process, once (tier 3)
                    }
                    if screen != Screen::RadioTools && self.link.vehicle.radio().started() {
                        self.link.vehicle.radio().command(crate::radio::RadioCmd::View(None)); // the spectrum closed
                    }
                    if let Some(ui) = ui {
                        ui.set_screen(screen);
                    }
                }
                Action::FocusProjected => {
                    if !self.link.outbox.send(focus_projected_message()) {
                        log::warn!("Android Auto button: no session took the projected focus");
                    }
                }
                Action::FocusNative if self.link.native_focus => {
                    if !self.link.outbox.send(focus_native_message()) {
                        log::warn!("home: no session took the native focus");
                    }
                }
                Action::FocusNative => {}
                Action::PhoneKey(code) => {
                    let at = monotonic_us();
                    if !(self.link.outbox.send(key_message(at, code, true)) && self.link.outbox.send(key_message(at, code, false))) {
                        log::info!("key {code}: no session to send it to");
                    }
                }
                Action::PairWindow => match self.link.wireless.get() {
                    Some(w) => w.pair_window(),
                    None => log::info!("Pair phone: wireless isn't running"),
                },
                Action::ClosePairWindow => {
                    if let Some(w) = self.link.wireless.get() {
                        w.close_pair_window();
                    }
                }
                Action::UseForMusic(a, on) => match self.link.wireless.get() {
                    Some(w) => w.use_for_music(&a, on),
                    None => log::info!("Use for music: wireless isn't running"),
                },
                Action::ConnectPhone(a) => match self.link.wireless.get() {
                    Some(w) => w.connect_now(&a),
                    None => log::info!("Connect: wireless isn't running"),
                },
                Action::PhoneCall(c) => match self.link.wireless.get() {
                    Some(w) => w.call(c),
                    None => log::info!("phone: wireless isn't running"),
                },
                Action::CallMute(on) => {
                    if let Some(w) = self.link.wireless.get() {
                        w.mute(on);
                    }
                }
                Action::Power(r) => {
                    log::info!("power: {r:?} asked from Settings");
                    self.link.diag.power.ask(r);
                }
                Action::CallToPhone => {
                    if let Some(w) = self.link.wireless.get() {
                        w.audio_to_phone();
                    }
                }
                Action::ForgetPhone(a) => {
                    match self.link.wireless.get() {
                        Some(w) => w.forget(&a),
                        None => log::info!("Forget phone: wireless isn't running"),
                    }
                    // Security audit M1: the forgotten phone's hotspot password goes too (a new one at the next start).
                    let asked = crate::power::request(std::path::Path::new(crate::power::REQUEST_PATH), crate::power::Request::NewPassphrase);
                    match asked {
                        Ok(()) => log::info!("Forget phone: a new hotspot password at the next start"),
                        Err(e) => log::warn!("Forget phone: no new hotspot password ({e})"),
                    }
                }
                Action::ConfirmPairing(c, yes) => match self.link.wireless.get() {
                    Some(w) => w.confirm(&c, yes),
                    None => log::info!("pairing answer: wireless isn't running"),
                },
                // f-radio: while the radio is the source, the player's keys are its own; something chosen to play
                // locally stops it first (both use the mixer's one local stream).
                Action::Media(c) if self.link.vehicle.radio().is_source() && crate::radio::RadioCmd::from_media(&c).is_some() => {
                    if let Some(r) = crate::radio::RadioCmd::from_media(&c) {
                        self.link.vehicle.radio().command(r);
                    }
                }
                Action::Media(c) => match &self.link.media.cmds {
                    Some(tx) if matches!(c, Cmd::PlayFolder { .. } | Cmd::PlayItems(..) | Cmd::PlayPlaylist(_) | Cmd::Jump(_)) && self.link.vehicle.radio().is_source() => {
                        self.link.vehicle.radio().command(crate::radio::RadioCmd::Stop);
                        if tx.try_send(c).is_err() {
                            log::warn!("media: the media thread took no command");
                        }
                    }
                    // Never blocks the display: the media thread's queue full means it is stuck.
                    Some(tx) => {
                        if tx.try_send(c).is_err() {
                            log::warn!("media: the media thread took no command");
                        }
                    }
                    None => log::info!("media: the media thread isn't running"),
                },
                Action::List(source, rel) => {
                    if let Some(u) = ui.as_mut() {
                        u.browse(&source, &rel);
                    }
                    let found = self.link.media.status.get().sources.into_iter().find(|s| s.id == source);
                    let tx = self.folders.0.clone();
                    let read = move || {
                        let folder = match found {
                            Some(s) => Folder::read(&s, &rel),
                            None => Folder { source, rel, error: Some("not mounted".into()), ..Default::default() },
                        };
                        let _ = tx.send(folder);
                    };
                    if let Err(e) = std::thread::Builder::new().name("browse".into()).spawn(read) {
                        log::warn!("browse: {e}");
                    }
                }
                Action::Vehicle(c) => self.link.vehicle.send(c),
                Action::Drive(c) => self.link.vehicle.drive().lock().unwrap_or_else(PoisonError::into_inner).cmd(c, Instant::now(), &self.drive_cfg),
                Action::Detect => {
                    self.link.vehicle.detect();
                    self.link.diag.power.hdmi_detect(); // the display helper looks at the monitor again
                }
                Action::Can(c) => self.link.vehicle.can().cmd(c),
                Action::Parts(c) => {
                    use crate::ui::parts::PartsCmd as P;
                    let (bt, remembered) = (self.link.vehicle.bt(), self.link.hub.get().parts.obd_bt);
                    match c {
                        P::BtScan => bt.scan(None),
                        P::BtPair(a) => bt.pair(&a, None),
                        P::BtForget => {
                            bt.forget(&remembered, None);
                            self.link.hub.apply(crate::settings::SettingChange::Parts(crate::parts::PartsChange::ForgetObd));
                        }
                        P::Learn(_) | P::LearnCancel => {}
                    }
                }
                Action::Radio(c) => {
                    let radio = self.link.vehicle.radio();
                    // The radio takes the music (media::arbiter's newest source): local music pauses where it was,
                    // Bluetooth's pauses on the phone, Android Auto's phone is told.
                    if c.plays()
                        && let Some(tx) = &self.link.media.cmds
                    {
                        let _ = tx.try_send(Cmd::Radio);
                    }
                    radio.command(c);
                }
                Action::Net(c) => self.link.net.send(c),
                Action::Dashcam(c) => self.dashcam_cmd(&c),
                Action::Update(b) => self.link.update.press(b),
                Action::MicCal => self.mic_start(),
                Action::Camera(on) => self.cam.manual(on),
                Action::StayOn => self.link.diag.power.stay_on(),
                Action::Hw(c) => self.hardware(c),
                Action::ConfirmClock => self.link.diag.power.confirm_clock(),
                Action::ModeTrial(keep) => self.end_trial(keep),
                Action::SupportBundle => self.support_bundle(),
                Action::Setting(c) => {
                    // R126: off powers the adapter off at once (on, too, if it runs); the AP follows at the next boot.
                    if let (SettingChange::Wireless(on), Some(w)) = (&c, self.link.wireless.get()) {
                        w.power(*on);
                    }
                    // N-1: Wi-Fi internet follows its switch at once (if this boot loaded the Wi-Fi modules), and the
                    // client the country.
                    match &c {
                        SettingChange::WifiInternet(on) => self.link.net.set_on(*on),
                        SettingChange::Country(code) if crate::settings::valid_country(code) => self.link.net.send(oneauto_net::proto::Cmd::Country(code.clone())),
                        _ => {}
                    }
                    // w1-dsp: a slider's drag and a knob's turns come many a second: saved once they pause (the
                    // value is in memory at once). The rest: its file write blocks this pass; only a settings page is up.
                    if matches!(c, SettingChange::Dsp(oneauto_dsp::Cmd::Set(..) | oneauto_dsp::Cmd::Step(..))) {
                        self.link.hub.apply_deferred(c);
                    } else {
                        self.link.hub.apply(c);
                    }
                    self.settings_to_ui(ui);
                }
            }
        }
    }

    /// The decoder, started now if there is none and the last try was `RETRY` ago.
    fn decoder(&mut self) -> Option<&mut D> {
        if self.decoder.is_none() && !self.ctl.holds_decoder() && Instant::now() >= self.decoder_retry {
            match D::new() {
                Ok(mut decoder) => {
                    if let Some(Err(e)) = self.ctl.config().map(|config| decoder.push(0, config)) {
                        log::warn!("video decoder: {e}");
                    }
                    self.decoder = Some(decoder);
                }
                Err(e) => {
                    log::error!("video decoder: {e}; trying again in {RETRY:?}");
                    self.decoder_retry = Instant::now() + RETRY;
                }
            }
        }
        self.decoder.as_mut()
    }

    /// One line per restart, with its reason: the caps dump is logged only when the caps change (I2).
    fn restart_decoder(&mut self, level: log::Level, why: &dyn std::fmt::Display) {
        self.restarts += 1;
        log::log!(level, "decoder restart #{}: {why}", self.restarts);
        if let Some(Err(e)) = self.decoder.as_mut().map(D::restart) {
            log::error!("video decoder restart: {e}; starting a new one");
            (self.decoder, self.decoder_retry) = (None, Instant::now());
        }
    }
}

/// Draws the UI into `buf`: always if `stale`, otherwise only if Slint has a change to show; only the regions changed
/// in the last two frames (the other buffer's and this one's: Slint's swapped buffers), or the whole frame if `blank`.
/// False if nothing was drawn. Without a working UI the buffer is made fully transparent, so the video still shows.
fn draw(ui: &mut Option<Ui>, buf: &mut [u8], stale: bool, blank: bool) -> bool {
    match ui {
        Some(u) => {
            if let Some(drawn) = guarded(|| {
                if blank {
                    u.redraw();
                } else if stale {
                    u.refresh(); // the other buffer needs this frame's changes too
                }
                u.render_into(buf)
            }) {
                return drawn;
            }
            // Not dropped: a UI that panicked mid-render could panic again in its Drop.
            std::mem::forget(ui.take());
        }
        None if !stale => return false,
        None => {}
    }
    buf.fill(0);
    true
}

/// Slint panics on the first render when there is no system font; the UI then stays blank.
fn guarded<T>(f: impl FnOnce() -> T) -> Option<T> {
    catch_unwind(AssertUnwindSafe(f)).inspect_err(|_| log::error!("UI render failed, no font? install fonts-dejavu-core")).ok()
}

/// L8 (security review 0.12.0): a paired phone raises OneAuto's volume at most this much a second, and never past
/// `PHONE_VOL_CAP` (a louder level takes a local key); a fall is taken at once.
pub const PHONE_VOL_STEP: i32 = 10;
pub const PHONE_VOL_CAP: i32 = 75;

/// The volume step towards a phone's `target` from `now` (percent): a fall whole, a rise bounded.
pub fn phone_volume_step(now: i32, target: i32) -> i32 {
    let target = target.min(PHONE_VOL_CAP.max(now));
    (target - now).min(PHONE_VOL_STEP)
}

// Merge-safe: the items after this module (FIX_PATH, Thread's impl, devices_info) stay where they were.
#[allow(clippy::items_after_test_module)]
#[cfg(test)]
mod tests {
    /// L8 (security review 0.12.0): a phone can't blast the car: a rise of 10 points a second at most, never past 75 %;
    /// a fall at once; a level the maintainer set above the cap stays.
    #[test]
    fn a_phones_volume_rises_slowly_and_capped() {
        use super::phone_volume_step as step;
        assert_eq!(step(20, 100), 10);
        assert_eq!(step(70, 100), 5, "never past 75 %");
        assert_eq!(step(75, 100), 0);
        assert_eq!(step(60, 10), -50, "a fall at once");
        assert_eq!(step(90, 100), 0, "above the cap by the maintainer's key: stays, no rise");
        assert_eq!(step(90, 80), -10);
    }

    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    use aa_channels::PointerAction::Down;
    use aa_channels::{CH_VIDEO, projection};
    use aa_proto::ids::MSG_VIDEO_FOCUS_INDICATION;

    use super::Action::*;
    use super::*;
    use crate::input::Gesture;
    use crate::input::route::Route;
    use crate::outbox::OutboxRx;
    use crate::settings::{SettingChange, Settings};
    use crate::ui::{UiInput, UiKey};
    use crate::video::{FRAME_ROOM, PipelineSink, VideoSink};

    /// A display thread's links with a session running: the router it sets, the session's end of
    /// the outbox, and a touchscreen's route.
    struct Links {
        link: Option<UiLink>,
        router: Router,
        phone: OutboxRx,
        touch: Route,
    }

    fn links() -> Links {
        let (router, input) = Router::new();
        let (outbox, session, size) = (Outbox::new(), SessionProjection::new(), ScreenSize::new());
        let phone = outbox.open();
        session.set(Some(projection(1920, 1080)));
        size.set(1920, 1080);
        let touch = Route::new(outbox.clone(), size, session.clone(), router.clone());
        let path = std::env::temp_dir().join(format!("oneauto-run-{}-{}.toml", std::process::id(), HUBS.fetch_add(1, SeqCst)));
        let hub = SettingsHub::new(Settings::default(), path);
        Links { link: Some(UiLink { router: router.clone(), input, outbox, session, native_focus: true, hub, diag: DiagSources::new(Default::default(), Default::default(), std::env::temp_dir()), wireless: Default::default(), wireless_status: Default::default(), media: Default::default(), vehicle: crate::vehicle::Vehicle::new(Default::default()), net: Default::default(), update: Default::default(), speech: None, mic: None }), router, phone, touch }
    }

    /// Each test's hub saves to its own file.
    static HUBS: AtomicUsize = AtomicUsize::new(0);

    fn thread(l: &mut Links) -> (PipelineSink, Thread<Slow>) {
        let (sink, rx) = PipelineSink::new();
        (sink, Thread::new(rx, FirstCommit::new(), CursorPos::new(), l.link.take().unwrap()))
    }

    fn screens(actions: &[Action]) -> Vec<Screen> {
        actions.iter().filter_map(|a| if let SetScreen(s) = a { Some(*s) } else { None }).collect()
    }

    fn no_boot() -> Option<Duration> {
        None
    }

    fn start() -> VideoMsg {
        VideoMsg::Start(aa_channels::projection(1920, 1080))
    }

    #[test]
    fn screen_flow_splash_home_projection_home() {
        let mut c = Controller::new();
        assert_eq!(c.screen(), Screen::Splash);
        // main sends Stop once the first round of looking for a phone is over.
        assert_eq!(screens(&c.on_msg(VideoMsg::Stop)), [Screen::Home]);
        assert_eq!(c.on_msg(start()), [SetScreen(Screen::Projection)]);
        assert!(c.projecting());
        assert_eq!(screens(&c.on_msg(VideoMsg::Config(vec![7]))), []);
        assert_eq!(screens(&c.on_msg(VideoMsg::Frame(1, vec![1]))), []);
        assert_eq!(screens(&c.on_msg(VideoMsg::Stop)), [Screen::Home]);
        assert!(!c.projecting());
        assert_eq!(screens(&c.on_msg(VideoMsg::Stop)), [], "run_m1's closing Stop changes nothing");
        assert_eq!(c.screen(), Screen::Home);
    }

    /// R40, R41: the phone takes the screen back. The video plane is cleared, pacer first as at a
    /// Stop, so no frame stays frozen behind Home; the decoder is kept for the way back; touches go
    /// to the UI and never to the phone.
    #[test]
    fn native_focus_shows_home_and_routes_input_to_ui() {
        let mut c = Controller::new();
        c.on_msg(start());
        c.on_msg(VideoMsg::Config(vec![7]));
        c.on_msg(VideoMsg::Frame(5, vec![1]));
        assert_eq!(c.on_msg(VideoMsg::Native), [ResetPacer, ClearVideo, SetScreen(Screen::Home)]);
        assert!(!c.projecting(), "frames the decoder still holds must not reach the pacer");
        assert_eq!(c.on_msg(VideoMsg::Frame(6, vec![1])), [Decode(6, vec![1])], "a frame alone does not bring the video back");
        assert_eq!(c.config(), Some(&[7][..]), "the stream's config is kept");

        let mut l = links();
        let (mut sink, mut t) = thread(&mut l);
        sink.start(&projection(1920, 1080));
        assert!(t.drain(None, &mut None));
        assert!(l.router.to_phone());
        sink.native();
        assert!(t.drain(None, &mut None));
        assert!(!l.router.to_phone(), "the display thread routes input away from the phone");
        l.touch.send(&Gesture { pointers: vec![(100, 200, 0)], action: Down, action_index: 0 });
        assert_eq!(t.link.input.try_recv(), Ok(UiInput::Pointer { x: 100, y: 200, down: true }));
        assert!(l.phone.try_recv().is_none(), "the touch reached the phone");
    }

    /// R40: the Android Auto button gives the phone the screen back with an unrequested projected
    /// indication, `08 01 10 01` (m1-protocol 5.16: field 1 mode 1, field 2 unrequested true); the
    /// video comes back with the next thing the phone sends.
    #[test]
    fn back_to_android_auto_sends_projected() {
        let mut c = Controller::new();
        c.on_msg(start());
        c.on_msg(VideoMsg::Native);
        assert_eq!(c.on_ui(UiAction::BackToAndroidAuto), [FocusProjected]);
        assert_eq!(c.screen(), Screen::Home, "until the phone sends video");
        assert_eq!(c.on_msg(VideoMsg::Frame(7, vec![1])), [SetScreen(Screen::Projection), Decode(7, vec![1])]);
        assert_eq!(c.on_msg(VideoMsg::Frame(8, vec![1])), [Decode(8, vec![1])]);
        c.on_msg(VideoMsg::Native);
        c.on_ui(UiAction::BackToAndroidAuto);
        assert_eq!(c.on_msg(VideoMsg::Config(vec![7])), [SetScreen(Screen::Projection), Decode(0, vec![7])], "a config too");

        let mut l = links();
        let (_sink, mut t) = thread(&mut l);
        t.act(vec![FocusProjected], None, &mut None);
        let m = l.phone.try_recv().expect("nothing in the outbox");
        assert_eq!((m.channel, m.encrypted, m.id(), m.payload()), (CH_VIDEO, true, Some(MSG_VIDEO_FOCUS_INDICATION), &[0x08, 1, 0x10, 1][..]));
    }

    /// R39: display mode steps on Settings reopen nothing (each reopen is an HDMI resync); leaving
    /// the page reopens the display once, in the last mode. No other setting reopens it.
    #[test]
    fn mode_change_reopens_once_on_leaving_settings() {
        let mut l = links();
        let (_sink, mut t) = thread(&mut l);
        assert_eq!(t.wanted_mode(), None, "auto");
        let home = t.ctl.on_msg(VideoMsg::Stop);
        t.act(home, None, &mut None);
        let settings = t.ctl.on_ui(UiAction::OpenSettings);
        t.act(settings, None, &mut None);
        t.ui_input(None, &mut None);
        assert!(!t.reopen_now(), "the mode it opened with");
        for mode in ["1920x1080", "1280x720", "1024x600"] {
            t.act(vec![Setting(SettingChange::DisplayMode(mode.into()))], None, &mut None);
            t.ui_input(None, &mut None);
            assert!(!t.reopen_now(), "a step to {mode} on Settings");
        }
        let home = t.ctl.on_ui(UiAction::Home);
        t.act(home, None, &mut None);
        t.ui_input(None, &mut None);
        assert!(t.reopen_now(), "leaving Settings");
        assert_eq!(t.wanted_mode(), Some((1024, 600)), "what the next open asks for: the last step");
        t.ui_input(None, &mut None);
        assert!(!t.reopen_now(), "once");
        t.link.hub.apply(SettingChange::VolumeStep(-5));
        t.ui_input(None, &mut None);
        assert!(!t.reopen_now(), "a volume change");
    }

    /// f-install: a mode the maintainer changed is on trial: kept, it stays; not kept in time (or Go back), the old one is
    /// set again, and that reopen is no trial of its own.
    #[test]
    fn a_new_display_mode_is_kept_or_goes_back() {
        let mut l = links();
        let (_sink, mut t) = thread(&mut l);
        assert_eq!(t.wanted_mode(), None);
        assert!(t.trial.is_none(), "the first open is no trial");
        t.link.hub.apply(SettingChange::DisplayMode("1024x600".into()));
        assert_eq!(t.wanted_mode(), Some((1024, 600)));
        assert_eq!(t.trial.as_ref().map(|x| x.previous.as_str()), Some("auto"));
        t.act(vec![ModeTrial(false)], None, &mut None);
        assert_eq!(t.link.hub.get().display_mode, "auto", "gone back");
        assert_eq!(t.wanted_mode(), None);
        assert!(t.trial.is_none(), "the revert's reopen is no trial");
        t.link.hub.apply(SettingChange::DisplayMode("1280x720".into()));
        t.wanted_mode();
        t.act(vec![ModeTrial(true)], None, &mut None);
        assert!(t.trial.is_none() && t.link.hub.get().display_mode == "1280x720", "kept");
        assert_eq!(t.ctl.on_ui(UiAction::KeepMode), [ModeTrial(true)]);
        assert_eq!(t.ctl.on_ui(UiAction::RevertMode), [ModeTrial(false)]);
    }

    /// The Android Auto layout is read from the hub at each pass: a change on the settings page, or
    /// one made elsewhere, reaches the display mid-session, with no reopen, no screen change and no
    /// message to the phone (the stream is only rescaled; the phone's margins follow at the next connection).
    #[test]
    fn layout_change_applies_mid_session() {
        let mut l = links();
        let (mut sink, mut t) = thread(&mut l);
        t.wanted_mode(); // as a display opens
        sink.start(&projection(1920, 1080));
        assert!(t.drain(None, &mut None));
        assert_eq!((t.layout, t.ctl.screen()), (LayoutMode::Shell, Screen::Projection), "the default");
        t.act(vec![Setting(SettingChange::AaLayout(LayoutMode::Split))], None, &mut None);
        assert_eq!((t.layout, t.ctl.screen(), t.reopen_now()), (LayoutMode::Split, Screen::Projection, false));
        t.link.hub.apply(SettingChange::AaLayout(LayoutMode::Strip));
        assert!(t.drain(None, &mut None));
        assert_eq!(t.layout, LayoutMode::Strip);
        assert!(l.phone.try_recv().is_none(), "the phone is told nothing");
    }

    /// b2-split: after each pass of the UI's input the router learns whether the side beside the projection has the
    /// knob, so the keyboard's next arrow, Enter or Back goes there (input::keys) or to the phone.
    #[test]
    fn the_router_follows_the_knob() {
        let mut l = links();
        let (mut sink, mut t) = thread(&mut l);
        let mut ui = Some(Ui::new(800, 480));
        ui.as_mut().unwrap().load_shell(false);
        sink.start(&projection(1920, 1080));
        assert!(t.drain(None, &mut ui));
        ui.as_mut().unwrap().set_layout(Some(ProjectionLayout::new(LayoutMode::Split, (800, 480))));
        assert!(!l.router.knob());
        l.router.send_ui(UiInput::Key(UiKey::Menu));
        assert!(t.drain(None, &mut ui));
        assert_eq!((l.router.knob(), t.ctl.screen()), (true, Screen::Projection), "Menu gave the side the knob");
        l.router.send_ui(UiInput::Key(UiKey::Back));
        assert!(t.drain(None, &mut ui));
        assert!(!l.router.knob(), "Back gave it back");
        l.router.send_ui(UiInput::Key(UiKey::Menu));
        l.router.send_ui(UiInput::Key(UiKey::Menu));
        assert!(t.drain(None, &mut ui));
        assert_eq!((l.router.knob(), t.ctl.screen()), (false, Screen::Home), "Menu from the side: Home");
    }

    /// R41, R50: F2 (the keyboard's Menu, `UiKey::Menu`: Task 7 maps the key) leaves the projection
    /// for Home and tells the phone, unrequested native `08 02 10 01`, so it stops streaming and takes
    /// the Android Auto button's projected as a change; from Home, F2 goes back to Android Auto.
    #[test]
    fn f2_toggles_home_from_projection() {
        let mut l = links();
        let (mut sink, mut t) = thread(&mut l);
        let mut ui = Some(Ui::new(320, 240));
        sink.start(&projection(1920, 1080));
        sink.frame(1, &[1]);
        assert!(t.drain(None, &mut ui));
        assert_eq!(t.ctl.screen(), Screen::Projection);
        assert!(l.router.to_phone());
        l.router.send_ui(UiInput::Key(UiKey::Menu));
        assert!(t.drain(None, &mut ui));
        assert_eq!(t.ctl.screen(), Screen::Home);
        assert!(!l.router.to_phone());
        let m = l.phone.try_recv().expect("the phone was not told");
        assert_eq!((m.channel, m.id(), m.payload()), (CH_VIDEO, Some(MSG_VIDEO_FOCUS_INDICATION), &[0x08, 2, 0x10, 1][..]));
        assert!(l.phone.try_recv().is_none());
        l.router.send_ui(UiInput::Key(UiKey::Menu));
        assert!(t.drain(None, &mut ui));
        assert_eq!(l.phone.try_recv().map(|m| m.payload().to_vec()), Some(vec![0x08, 1, 0x10, 1]));
        sink.frame(2, &[1]);
        assert!(t.drain(None, &mut ui));
        assert_eq!(t.ctl.screen(), Screen::Projection);
        assert!(l.router.to_phone());

        // ONEAUTO_NATIVE_FOCUS=0: F2 still goes home, and the phone is told nothing (M1's focus).
        let mut l = links();
        l.link.as_mut().unwrap().native_focus = false;
        let (mut sink, mut t) = thread(&mut l);
        sink.start(&projection(1920, 1080));
        assert!(t.drain(None, &mut ui));
        l.router.send_ui(UiInput::Key(UiKey::Menu));
        assert!(t.drain(None, &mut ui));
        assert_eq!(t.ctl.screen(), Screen::Home);
        assert!(l.phone.try_recv().is_none());
    }

    /// R50: the phone asking for projected (it may on its own, reason 4, user selection) while Home is
    /// shown brings the projection back with its next frame; while projecting it changes nothing.
    #[test]
    fn phone_projected_request_brings_the_projection_back() {
        let mut c = Controller::new();
        c.on_msg(start());
        assert_eq!(c.on_msg(VideoMsg::Projected), []);
        c.on_ui(UiAction::Home);
        assert_eq!(c.on_msg(VideoMsg::Frame(1, vec![1])), [Decode(1, vec![1])], "a request while projecting is not kept");
        assert_eq!(c.on_msg(VideoMsg::Projected), []);
        assert_eq!(c.screen(), Screen::Home, "until the phone sends video");
        assert_eq!(c.on_msg(VideoMsg::Frame(2, vec![1])), [SetScreen(Screen::Projection), Decode(2, vec![1])]);
    }

    /// R50: the phone taking the screen again after the Android Auto button: Home stays.
    #[test]
    fn native_again_after_the_button_stays_home() {
        let mut c = Controller::new();
        c.on_msg(start());
        c.on_msg(VideoMsg::Native);
        c.on_ui(UiAction::BackToAndroidAuto);
        assert_eq!(c.on_msg(VideoMsg::Native), [ResetPacer, ClearVideo], "already Home");
        assert_eq!(c.on_msg(VideoMsg::Frame(1, vec![1])), [Decode(1, vec![1])]);
        assert_eq!(c.screen(), Screen::Home);
    }

    /// R50: with no display there is no UI; touches meanwhile are dropped, not replayed into the
    /// next display's UI, where a whole tap could press a button.
    #[test]
    fn no_display_drops_ui_input() {
        let mut l = links();
        let (_sink, mut t) = thread(&mut l);
        for down in [true, false] {
            l.router.send_ui(UiInput::Pointer { x: 10, y: 10, down });
        }
        assert!(t.wait(Duration::from_millis(1)));
        assert!(t.link.input.try_recv().is_err(), "left for the next UI");
    }

    /// Settings and Diagnostics come from Home and go back to it; Home from the projection clears the
    /// video like a Stop and tells the phone.
    #[test]
    fn ui_actions_move_between_screens() {
        let mut c = Controller::new();
        c.on_msg(VideoMsg::Stop);
        assert_eq!(c.on_ui(UiAction::OpenSettings), [SetScreen(Screen::Settings)]);
        assert_eq!(c.on_ui(UiAction::OpenDiagnostics), [SetScreen(Screen::Diagnostics)]);
        assert_eq!(c.on_ui(UiAction::Home), [SetScreen(Screen::Home)]);
        assert_eq!(c.on_ui(UiAction::Home), []);
        c.on_msg(start());
        assert_eq!(c.on_ui(UiAction::Home), [ResetPacer, ClearVideo, SetScreen(Screen::Home), FocusNative]);
        assert_eq!(c.on_msg(VideoMsg::Frame(1, vec![1])), [Decode(1, vec![1])], "frames in flight: stay home");
    }

    /// b2-split: the shell around the projection (Shell, Split, Strip) opens pages from it: each leaves the projection as
    /// Home does, the video cleared and the phone told. The rail's Auto key there asks nothing of the phone again.
    #[test]
    fn a_page_opened_from_the_projection_leaves_it_as_home_does() {
        let leave = |screen| vec![ResetPacer, ClearVideo, SetScreen(screen), FocusNative];
        for (ask, screen) in [(UiAction::OpenApps, Screen::Apps), (UiAction::OpenSettings, Screen::Settings), (UiAction::OpenMedia, Screen::Media), (UiAction::OpenPhone, Screen::Phone), (UiAction::OpenVehicle, Screen::Vehicle), (UiAction::OpenDiagnostics, Screen::Diagnostics), (UiAction::OpenNowPlaying, Screen::NowPlaying), (UiAction::OpenEqualiser, Screen::Equaliser), (UiAction::OpenSpeakers, Screen::Speakers)] {
            let mut c = Controller::new();
            c.on_msg(start());
            let told = (screen == Screen::Media).then_some(Media(Cmd::Library)); // tier 3: the library's scan
            assert_eq!(c.on_ui(ask.clone()), told.into_iter().chain(leave(screen)).collect::<Vec<_>>(), "{ask:?}");
            assert_eq!(c.on_msg(VideoMsg::Frame(1, vec![1])), [Decode(1, vec![1])], "{ask:?}: frames in flight: stay there");
        }
        let mut c = Controller::new();
        c.on_msg(start());
        assert_eq!(c.on_ui(UiAction::BackToAndroidAuto), [], "already there");
        assert_eq!(c.on_ui(UiAction::Home), leave(Screen::Home));
        assert_eq!(c.on_ui(UiAction::BackToAndroidAuto), [FocusProjected], "from Home, as before");
    }

    /// b2-split: Full for now (the shell's Full key): the projection on the whole screen, the layout setting unchanged;
    /// Menu (Home) from it gives the layout back instead of leaving; the next projection starts in the layout again.
    /// Nothing is asked of the phone. Off the projection the key does nothing.
    #[test]
    fn full_screen_for_now_and_back() {
        let mut c = Controller::new();
        c.on_msg(VideoMsg::Stop);
        assert_eq!((c.on_ui(UiAction::FullScreen), c.full_screen()), (vec![], false), "not projecting");
        c.on_msg(start());
        assert_eq!((c.on_ui(UiAction::FullScreen), c.full_screen()), (vec![], true));
        assert_eq!((c.on_ui(UiAction::Home), c.full_screen(), c.screen()), (vec![], false, Screen::Projection), "Menu: the layout again");
        assert_eq!(c.on_ui(UiAction::Home), [ResetPacer, ClearVideo, SetScreen(Screen::Home), FocusNative], "Menu again: Home");
        c.on_msg(start());
        c.on_ui(UiAction::FullScreen);
        c.on_msg(VideoMsg::Stop);
        c.on_msg(start());
        assert!(!c.full_screen(), "a new projection: the layout");
    }

    /// The mode the display thread places the video by: the setting's, or Full for now.
    #[test]
    fn the_video_follows_the_setting_or_full_for_now() {
        let mut l = links();
        let (_sink, mut t) = thread(&mut l);
        t.wanted_mode();
        assert_eq!(t.mode(), LayoutMode::Shell, "the default");
        t.ctl.on_msg(start());
        t.ctl.on_ui(UiAction::FullScreen);
        assert_eq!(t.mode(), LayoutMode::Full);
        t.ctl.on_ui(UiAction::Home);
        assert_eq!(t.mode(), LayoutMode::Shell);
    }

    /// R163: the media screens' moves; something chosen to play shows Now Playing.
    #[test]
    fn media_actions_move_between_screens() {
        let mut c = Controller::new();
        c.on_msg(VideoMsg::Stop);
        assert_eq!(c.on_ui(UiAction::OpenMedia), [Media(Cmd::Library), SetScreen(Screen::Media)], "the media thread told: the library's scan starts at first use");
        assert_eq!(c.on_ui(UiAction::Browse("usb-1".into(), "A".into())), [List("usb-1".into(), "A".into()), SetScreen(Screen::Browse)]);
        assert_eq!(c.on_ui(UiAction::Browse("usb-1".into(), "".into())), [List("usb-1".into(), "".into())], "already on Browse");
        let play = Cmd::PlayFolder { source: "usb-1".into(), dir: "A".into(), start: None };
        assert_eq!(c.on_ui(UiAction::Media(play.clone())), [Media(play), SetScreen(Screen::NowPlaying)]);
        assert_eq!(c.on_ui(UiAction::Media(Cmd::Toggle)), [Media(Cmd::Toggle)]);
        assert_eq!(c.on_ui(UiAction::OpenQueue), [SetScreen(Screen::Queue)]);
        assert_eq!(c.on_ui(UiAction::Media(Cmd::Jump(2))), [Media(Cmd::Jump(2)), SetScreen(Screen::NowPlaying)]);
        assert_eq!(c.on_ui(UiAction::OpenNowPlaying), []);
        assert_eq!(c.on_ui(UiAction::SaveQueue("Road".into())), [Media(Cmd::SaveQueue("Road".into()))], "saved by the media thread");
        assert_eq!(c.on_ui(UiAction::OpenLibrary), [Media(Cmd::Library), SetScreen(Screen::Library)]);
        assert_eq!(c.on_ui(UiAction::OpenLibrary), [Media(Cmd::Library)]);
        let road = Cmd::PlayPlaylist("Road".into());
        assert_eq!(c.on_ui(UiAction::Media(road.clone())), [Media(road), SetScreen(Screen::NowPlaying)], "a playlist plays: Now Playing");
        assert_eq!(c.on_ui(UiAction::OpenNowPlaying), []);
        assert_eq!(c.on_ui(UiAction::Home), [SetScreen(Screen::Home)]);
    }

    /// R152, R154: a local video takes the screen, the decoders and the plane. Android Auto's decoder is dropped and not
    /// made again while the Video screen is up, the phone's frames are not decoded (its config is kept), and a phone
    /// that was projecting is told it is native. Leaving the video pauses it and gives the decoder back.
    #[test]
    fn local_video_drops_aa_decoder() {
        let mut c = Controller::new();
        c.on_msg(start());
        c.on_msg(VideoMsg::Config(vec![7]));
        c.on_msg(VideoMsg::Frame(1, vec![1]));
        assert_eq!(c.on_local(Local::Start), [FocusNative, ResetPacer, ClearVideo, DropDecoder, SetScreen(Screen::Video)]);
        assert!(c.holds_decoder());
        assert_eq!(c.on_msg(VideoMsg::Frame(2, vec![1])), [], "not decoded under the video");
        assert_eq!(c.on_msg(VideoMsg::Config(vec![8])), []);
        assert_eq!(c.config(), Some(&[8][..]), "kept for the decoder made later");
        assert_eq!(c.on_msg(start()), [FocusNative], "a new session under the video: told it is native, the video stays");
        assert_eq!(c.on_msg(VideoMsg::Stop), [DropDecoder], "a session's end leaves the video's plane alone");
        assert_eq!(c.screen(), Screen::Video);
        assert_eq!(c.on_ui(UiAction::OpenSettings), [Media(Cmd::Pause), ClearVideo, SetScreen(Screen::Settings)]);
        assert!(!c.holds_decoder());
        assert_eq!(c.on_ui(UiAction::OpenNowPlaying), [ResetPacer, ClearVideo, DropDecoder, SetScreen(Screen::Video)], "a video's Now Playing is the video");
        assert_eq!(c.on_local(Local::Stop), [ClearVideo, SetScreen(Screen::NowPlaying)], "closed: Now Playing, nothing to pause");

        let mut l = links();
        let (_sink, mut t) = thread(&mut l);
        assert!(t.decoder().is_some());
        let a = t.ctl.on_local(Local::Start);
        t.act(a, None, &mut None);
        assert!(t.decoder().is_none(), "dropped, and not made again under the video");
        let a = t.ctl.on_ui(UiAction::Home);
        assert!(a.contains(&Media(Cmd::Pause)), "{a:?}");
        t.act(a, None, &mut None);
        assert!(t.decoder().is_some(), "made again once the video is left");
    }

    /// Tier 3: until the media thread sends a local video, the display thread holds nothing of one: no feed, no
    /// pacer, no hold on the decoder; Android Auto's paths are as before.
    #[test]
    fn local_video_idle_until_started() {
        let mut l = links();
        let video = l.link.as_ref().unwrap().media.video.clone();
        let (mut sink, mut t) = thread(&mut l);
        sink.start(&projection(1920, 1080));
        sink.frame(1, &[1]);
        for _ in 0..3 {
            assert!(t.drain(None, &mut None));
        }
        assert!(t.local.is_none() && !t.ctl.holds_decoder());
        assert_eq!(t.ctl.screen(), Screen::Projection);
        assert!(t.decoder().is_some(), "Android Auto's decoder as before");
        video.send(LocalVideo::Paused(true));
        video.send(LocalVideo::Flush);
        video.send(LocalVideo::Stop);
        assert!(t.drain(None, &mut None));
        assert_eq!(t.ctl.screen(), Screen::Projection, "a stray message with no video changes nothing");
        assert!(t.local.is_none());
    }

    /// Software frames, pts 0, 40, 80… ms, and one embedded cue: a stand-in for the pipeline's `VideoOut`.
    struct FakeFrames(u64, Option<crate::media::subs::Cue>);

    impl crate::video::local::LocalFrames for FakeFrames {
        fn frame(&mut self) -> Option<MediaFrame> {
            gstreamer::init().unwrap();
            let caps = gstreamer_video::VideoInfo::builder(gstreamer_video::VideoFormat::I420, 64, 48).build().unwrap().to_caps().unwrap();
            let sample = gstreamer::Sample::builder().buffer(&gstreamer::Buffer::with_size(64 * 48 * 3 / 2).unwrap()).caps(&caps).build();
            self.0 += 1;
            Some(MediaFrame::Raw(crate::media::pipeline::RawFrame { pts_us: (self.0 - 1) * 40_000, w: 64, h: 48, par: (1, 1), sample }))
        }
        fn cue(&mut self) -> Option<crate::media::subs::Cue> {
            self.1.take()
        }
    }

    /// R151: a local video's feed reaches the display thread: the Video screen, the frames into its pacer as far as it
    /// has room, the embedded cues into the feed's; a seek's Flush empties the pacer, and Stop ends it all.
    #[test]
    fn local_feed_fills_the_pacer_and_cues() {
        let mut l = links();
        let video = l.link.as_ref().unwrap().media.video.clone();
        let (_sink, mut t) = thread(&mut l);
        let cue = crate::media::subs::Cue { start_ms: 0, end_ms: 1_000, text: "<i>Hi</i>".into() };
        let clock = crate::video::local::VideoClock::Wall(Default::default());
        video.send(LocalVideo::Start(Feed { frames: Box::new(FakeFrames(0, Some(cue))), clock, cues: Default::default() }));
        assert!(t.drain(None, &mut None));
        assert_eq!(t.ctl.screen(), Screen::Video);
        t.pull_local();
        let local = t.local.as_mut().unwrap();
        assert!(!local.pacer.wants(), "pulled until the pacer was full");
        assert_eq!(local.feed.cues.at(500), Some("Hi"), "the embedded cue, its markup gone");
        assert_eq!(local.pacer.on_vblank(Some(45_000)).map(|f| f.pts_us()), Some(40_000));
        video.send(LocalVideo::Flush);
        assert!(t.drain(None, &mut None));
        assert!(t.local.as_ref().unwrap().pacer.wants(), "emptied by the flush");
        video.send(LocalVideo::Stop);
        assert!(t.drain(None, &mut None));
        assert!(t.local.is_none());
        assert_eq!(t.ctl.screen(), Screen::NowPlaying);
    }

    /// R154: the phone asking for the screen is ignored, with a log line, while a local video plays, and honoured once
    /// it is paused: the paused video lets go, and the phone's next frame shows the projection.
    #[test]
    fn phone_projection_ignored_while_video_plays() {
        let mut c = Controller::new();
        c.on_msg(start());
        c.on_ui(UiAction::Home);
        c.on_local(Local::Start);
        assert_eq!(c.on_msg(VideoMsg::Projected), [], "ignored");
        assert_eq!(c.on_msg(VideoMsg::Frame(1, vec![1])), []);
        assert_eq!(c.on_msg(VideoMsg::Native), []);
        assert_eq!(c.screen(), Screen::Video);
        assert!(c.holds_decoder());
        c.on_local(Local::Paused(true));
        assert_eq!(c.on_msg(VideoMsg::Projected), []);
        assert!(!c.holds_decoder(), "a paused video lets go");
        assert_eq!(c.on_msg(VideoMsg::Frame(2, vec![1])), [ClearVideo, SetScreen(Screen::Projection), Decode(2, vec![1])], "nothing to pause");
        // Played again before the phone came: ignored again.
        let mut c = Controller::new();
        c.on_local(Local::Start);
        c.on_local(Local::Paused(true));
        c.on_local(Local::Paused(false));
        assert_eq!(c.on_msg(VideoMsg::Projected), []);
        assert!(c.holds_decoder());
    }

    /// f-install: reverse pre-empts the projection: the phone is told native while the camera has the screen, every
    /// change meanwhile waits for it, and the projection comes back with the phone told projected (a fresh picture).
    #[test]
    fn the_camera_pre_empts_the_projection_and_gives_it_back() {
        let mut c = Controller::new();
        c.on_msg(start());
        assert_eq!(c.on_camera(true), [ResetPacer, FocusNative, ClearVideo, SetScreen(Screen::Camera)]);
        assert!(!c.projecting(), "the phone's frames are decoded, not shown");
        assert_eq!(c.on_camera(true), [], "already up");
        // A page asked for, the session ending and coming back: all wait for the camera.
        assert_eq!(screens(&c.on_ui(UiAction::OpenSettings)), []);
        assert_eq!(screens(&c.on_msg(VideoMsg::Stop)), []);
        assert_eq!(screens(&c.on_msg(start())), []);
        assert_eq!(c.screen(), Screen::Camera);
        assert_eq!(c.on_camera(false), [ClearVideo, SetScreen(Screen::Projection), FocusProjected]);
        // From a page: the page comes back, nothing told to the phone.
        c.on_ui(UiAction::OpenSettings);
        assert_eq!(c.on_camera(true), [ClearVideo, SetScreen(Screen::Camera)]);
        assert_eq!(c.on_camera(false), [ClearVideo, SetScreen(Screen::Settings)]);
    }

    /// f-install: a playing video under the camera is paused, and its screen comes back (paused) after it.
    #[test]
    fn the_camera_pauses_a_video_and_gives_its_screen_back() {
        let mut c = Controller::new();
        c.on_local(Local::Start);
        let a = c.on_camera(true);
        assert!(a.contains(&Media(Cmd::Pause)) && a.ends_with(&[SetScreen(Screen::Camera)]), "{a:?}");
        assert!(!c.holds_decoder());
        let a = c.on_camera(false);
        assert!(a.ends_with(&[DropDecoder, SetScreen(Screen::Video)]), "{a:?}");
        assert!(c.holds_decoder());
        // The manual camera's Back.
        assert_eq!(c.on_ui(UiAction::OpenCamera), [Camera(true)]);
        assert_eq!(c.on_ui(UiAction::CloseCamera), [Camera(false)]);
    }

    /// Home's card and the bottom bar drive a video as they drive music (int's controls). Its frames are pulled only
    /// on the Video screen, so a video played from elsewhere (play, or the next one) takes the screen; a reopen while
    /// paused (a phone's 48 kHz rebuild) leaves the screen as it is.
    #[test]
    fn a_video_played_from_elsewhere_takes_the_screen() {
        let mut c = Controller::new();
        c.on_local(Local::Start);
        assert_eq!(c.on_ui(UiAction::Home), [Media(Cmd::Pause), ClearVideo, SetScreen(Screen::Home)]);
        c.on_local(Local::Paused(true));
        assert_eq!(c.on_local(Local::Start), [], "reopened paused: Home stays");
        assert_eq!(c.on_local(Local::Paused(true)), []);
        assert_eq!(c.on_local(Local::Paused(false)), [ResetPacer, ClearVideo, DropDecoder, SetScreen(Screen::Video)], "played from the bar");
        assert_eq!(c.on_local(Local::Paused(false)), [], "already shown");
        // The next video from the bar, while one is paused under Home: shown once it plays.
        c.on_ui(UiAction::Home);
        c.on_local(Local::Paused(true));
        assert_eq!(c.on_local(Local::Start), []);
        assert_eq!(c.on_local(Local::Paused(false)), [ResetPacer, ClearVideo, DropDecoder, SetScreen(Screen::Video)]);
        // b2-split: played from the side beside the projection (any layout), it takes the whole screen from the phone,
        // and Full for now ends with it.
        c.on_ui(UiAction::Home);
        c.on_local(Local::Paused(true));
        c.on_msg(start());
        c.on_msg(VideoMsg::Frame(1, vec![1]));
        assert!(c.projecting());
        c.on_ui(UiAction::FullScreen);
        assert!(c.full_screen());
        assert_eq!(c.on_local(Local::Paused(false)), [FocusNative, ResetPacer, ClearVideo, DropDecoder, SetScreen(Screen::Video)]);
        assert!(!c.full_screen() && c.holds_decoder());
    }

    /// R154: the Android Auto button on a video pauses it and goes Home until the phone's video comes; music (no
    /// local video) is not paused by it.
    #[test]
    fn aa_button_pauses_video() {
        let mut c = Controller::new();
        c.on_msg(start());
        c.on_local(Local::Start);
        assert_eq!(c.on_ui(UiAction::BackToAndroidAuto), [Media(Cmd::Pause), ClearVideo, SetScreen(Screen::Home), FocusProjected]);
        assert!(!c.holds_decoder());
        assert_eq!(c.on_msg(VideoMsg::Frame(3, vec![1])), [SetScreen(Screen::Projection), Decode(3, vec![1])], "the phone's video comes back");
        let mut c = Controller::new();
        c.on_msg(start());
        c.on_ui(UiAction::Home);
        assert_eq!(c.on_ui(UiAction::BackToAndroidAuto), [FocusProjected], "local music plays on under Android Auto");
        // A video chosen in Browse shows once it opens, not Now Playing first.
        let clip = crate::media::queue::QItem { source: "usb-1".into(), rel: "Films/clip.mkv".into() };
        assert_eq!(c.on_ui(UiAction::Media(Cmd::PlayItems(vec![clip.clone()], 0))), [Media(Cmd::PlayItems(vec![clip], 0))]);
    }

    /// The player's commands go to the media thread without the display ever waiting; Browse's folder is read
    /// on a thread of its own.
    #[test]
    fn media_link_carries_commands_and_folders() {
        let mut l = links();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let dir = std::env::temp_dir().join(format!("oneauto-run-browse-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Album")).unwrap();
        std::fs::write(dir.join("Album/01.flac"), b"").unwrap();
        let link = l.link.as_mut().unwrap();
        link.media.cmds = Some(tx);
        let stick = crate::media::sources::Source { id: "usb-1".into(), root: dir, name: "Stick".into(), bytes: 0, removable: true };
        link.media.status.update(|v| v.sources = vec![stick]);
        let (_sink, mut t) = thread(&mut l);
        let mut ui = Some(Ui::new(800, 480));
        t.act(vec![Media(Cmd::Next), Media(Cmd::Prev)], None, &mut ui);
        assert_eq!(rx.try_recv(), Ok(Cmd::Next));
        assert!(rx.try_recv().is_err(), "the second was dropped: the queue was full");
        t.act(vec![List("usb-1".into(), "Album".into())], None, &mut ui);
        let folder = t.folders.1.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!((folder.items.len(), folder.error), (1, None));
        t.act(vec![List("usb-9".into(), "".into())], None, &mut ui);
        assert_eq!(t.folders.1.recv_timeout(Duration::from_secs(5)).unwrap().error.as_deref(), Some("not mounted"));
    }

    /// R39: the display thread applies the settings page's changes to the hub, and the page follows
    /// the hub: a change made elsewhere (a volume key) is drawn at the next pass, an unchanged hub draws nothing.
    #[test]
    fn settings_page_follows_the_hub() {
        let mut l = links();
        let (_sink, mut t) = thread(&mut l);
        let (mut ui, mut buf) = (Some(Ui::new(800, 480)), vec![0u8; 800 * 480 * 4]);
        ui.as_mut().unwrap().load_shell(false);
        t.act(vec![SetScreen(Screen::Settings)], None, &mut ui);
        assert!(t.drain(None, &mut ui));
        assert!(draw(&mut ui, &mut buf, false, false));
        assert!(t.drain(None, &mut ui));
        assert!(!draw(&mut ui, &mut buf, false, false), "nothing changed");
        assert_eq!(Controller::new().on_ui(UiAction::SetSetting(SettingChange::DpiStep(10))), [Setting(SettingChange::DpiStep(10))]);
        // R125: the pairing buttons go to the wireless handle; none yet (no ui-up) is not a panic.
        let c = aa_wireless::Confirmation { device: "/org/bluez/hci0/dev_A".into(), code: 4821 };
        assert_eq!(Controller::new().on_ui(UiAction::PairPhone), [PairWindow]);
        assert_eq!(Controller::new().on_ui(UiAction::CancelPairing), [ClosePairWindow], "the panel's Cancel");
        assert_eq!(Controller::new().on_ui(UiAction::ForgetPhone("A".into())), [ForgetPhone("A".into())]);
        let mut ctl = Controller::new();
        assert_eq!(ctl.on_ui(UiAction::OpenVehicle), [SetScreen(Screen::Vehicle)]);
        assert_eq!(ctl.on_ui(UiAction::OpenVehicle), [], "already there");
        let clear = oneauto_obd::run::Command::ClearCodes;
        assert_eq!(ctl.on_ui(UiAction::Vehicle(clear)), [Action::Vehicle(clear)]);
        assert_eq!(ctl.on_ui(UiAction::Home), [SetScreen(Screen::Home)]);
        assert_eq!(Controller::new().on_ui(UiAction::ConfirmPairing(c.clone(), false)), [ConfirmPairing(c.clone(), false)]);
        t.act(vec![PairWindow, ClosePairWindow, ConnectPhone("A".into()), ForgetPhone("A".into()), ConfirmPairing(c, true), Setting(SettingChange::Wireless(false))], None, &mut ui);
        assert!(!t.link.hub.get().wireless);
        // R114: Settings opens on Display, so a row of it (day/night) shows the redraw; DPI and bench are in others.
        t.act(vec![Setting(SettingChange::DpiStep(10)), Setting(SettingChange::Bench(true)), Setting(SettingChange::Night(true))], None, &mut ui);
        assert_eq!((t.link.hub.get().dpi, t.link.hub.bench()), (170, true));
        assert!(draw(&mut ui, &mut buf, false, false), "the new values");
        t.link.hub.apply(SettingChange::BrightnessStep { night: false, by: -5 }); // a change made elsewhere
        assert!(t.drain(None, &mut ui));
        assert!(draw(&mut ui, &mut buf, false, false), "a change from outside the page");
        assert!(t.drain(None, &mut ui));
        assert!(!draw(&mut ui, &mut buf, false, false));
    }

    /// The UI draws a change of its own (the Android Auto button showing) unasked, and nothing when
    /// nothing changed; the controller then has the other buffer drawn too.
    #[test]
    fn ui_draws_its_own_changes_only() {
        let (mut ui, mut buf) = (Some(Ui::new(64, 48)), vec![0u8; 64 * 48 * 4]);
        ui.as_mut().unwrap().load_shell(false);
        ui.as_mut().unwrap().set_screen(Screen::Home);
        assert!(draw(&mut ui, &mut buf, true, false));
        assert!(!draw(&mut ui, &mut buf, false, false));
        ui.as_mut().unwrap().set_phone(true);
        assert!(draw(&mut ui, &mut buf, false, false));
        assert!(!draw(&mut ui, &mut buf, false, false));
        assert!(!draw(&mut None, &mut buf, false, false), "no UI, nothing new");
        let mut c = Controller::new();
        c.opened();
        c.flipped(true, no_boot);
        c.flipped(true, no_boot);
        c.ui_changed();
        assert!(c.ui_stale());
    }

    /// A frame in the commit after `clear_video` overrides it and stays on screen, frozen.
    #[test]
    fn stop_resets_pacer_before_clear_video() {
        let mut c = Controller::new();
        c.on_msg(start());
        assert_eq!(c.on_msg(VideoMsg::Stop), [ResetPacer, ClearVideo, SetScreen(Screen::Home)]);
        assert!(!c.projecting(), "frames the decoder still holds must not reach the pacer");
    }

    #[test]
    fn stop_drops_the_decoder() {
        let mut c = Controller::new();
        c.on_msg(start());
        c.on_msg(VideoMsg::Config(vec![7]));
        c.on_msg(VideoMsg::Frame(5, vec![1]));
        assert_eq!(c.on_msg(VideoMsg::Stop), [ResetPacer, ClearVideo, DropDecoder, SetScreen(Screen::Home)]);
        assert_eq!(c.on_msg(VideoMsg::Stop), [ResetPacer, ClearVideo], "run_m1's closing Stop: nothing was decoded since");
    }

    #[test]
    fn stop_after_frames_without_config_drops_the_decoder() {
        let mut c = Controller::new();
        c.on_msg(start());
        c.on_msg(VideoMsg::Frame(5, vec![1]));
        assert!(c.on_msg(VideoMsg::Stop).contains(&DropDecoder));
    }

    #[test]
    fn new_config_restarts_decoder_and_resets_pacer() {
        let mut c = Controller::new();
        c.on_msg(start());
        assert_eq!(c.on_msg(VideoMsg::Config(vec![7])), [Decode(0, vec![7])], "a stream's first config");
        assert_eq!(c.on_msg(VideoMsg::Frame(5, vec![1])), [Decode(5, vec![1])]);
        assert_eq!(c.on_msg(VideoMsg::Config(vec![8])), [Decode(0, vec![8]), RestartDecoder, ResetPacer]);
        assert_eq!(c.on_msg(VideoMsg::Config(vec![9])), [Decode(0, vec![9]), RestartDecoder, ResetPacer]);
        c.on_msg(VideoMsg::Stop);
        c.on_msg(start());
        assert_eq!(c.on_msg(VideoMsg::Config(vec![7])), [Decode(0, vec![7])], "the next session's first config");
    }

    /// The phone repeats its codec config: the same bytes are the same stream, and a restart
    /// would replay frames already shown.
    #[test]
    fn identical_config_keeps_the_decoder() {
        let mut c = Controller::new();
        c.on_msg(start());
        c.on_msg(VideoMsg::Config(vec![7]));
        c.on_msg(VideoMsg::Frame(5, vec![1]));
        assert_eq!(c.on_msg(VideoMsg::Config(vec![7])), [Decode(0, vec![7])]);
        assert_eq!(c.on_msg(VideoMsg::Config(vec![8])), [Decode(0, vec![8]), RestartDecoder, ResetPacer]);
        assert_eq!(c.on_msg(VideoMsg::Config(vec![8])), [Decode(0, vec![8])]);
    }

    /// The display alternates two UI buffers: both are drawn after a change, only on flips that
    /// showed a freshly drawn one.
    #[test]
    fn ui_change_renders_both_buffers() {
        let mut c = Controller::new();
        c.opened(); // a new display: both buffers blank
        for _ in 0..2 {
            assert!(c.ui_stale());
            c.flipped(true, no_boot);
        }
        assert!(!c.ui_stale());
        c.flipped(false, no_boot);
        assert!(!c.ui_stale());
        c.on_msg(start());
        assert!(c.ui_stale());
        c.flipped(false, no_boot); // the draw failed: nothing new was flipped
        assert!(c.ui_stale());
        c.flipped(true, no_boot);
        assert!(c.ui_stale(), "the other buffer still has the splash");
        c.flipped(true, no_boot);
        assert!(!c.ui_stale());
        // A change after only one buffer was drawn needs both again.
        c.on_msg(VideoMsg::Stop);
        c.flipped(true, no_boot);
        c.on_msg(start());
        c.flipped(true, no_boot);
        assert!(c.ui_stale());
        c.flipped(true, no_boot);
        assert!(!c.ui_stale());
        c.opened(); // a reopened display has new, blank buffers
        assert!(c.ui_stale());
    }

    /// drive: the UI draws only what changed (Slint's swapped buffers), so a buffer that may hold anything (a new
    /// display's, or after a failed commit, which breaks the strict alternation) is drawn whole, twice.
    #[test]
    fn blank_buffers_are_drawn_whole() {
        let mut c = Controller::new();
        assert!(c.ui_blank(), "at start");
        c.opened();
        for _ in 0..2 {
            assert!(c.ui_blank());
            c.flipped(true, no_boot);
        }
        assert!(!c.ui_blank());
        c.on_msg(start());
        assert!(c.ui_stale() && !c.ui_blank(), "a change: only what changed");
        c.commit_failed();
        assert!(c.ui_blank() && c.ui_stale());
        c.flipped(false, no_boot);
        assert!(c.ui_blank(), "no new UI buffer shown yet");
    }

    #[test]
    fn stats_line_once_per_minute() {
        let mut c = Controller::new();
        let t0 = Instant::now();
        let at = |secs: f64| t0 + Duration::from_secs_f64(secs);
        let s = |shown, repeats, drops| Stats { shown, repeats, drops, idle: 0, late: repeats.min(1) };
        assert_eq!(c.count(at(0.0), s(0, 0, 0), 0), None, "the first minute starts at the first vblank");
        assert_eq!(c.count(at(30.0), s(1000, 2, 1), 5), None);
        let static_screen = Stats { idle: 400, ..s(0, 0, 0) };
        assert_eq!(c.count(at(40.0), static_screen, 5), None);
        assert_eq!(c.count(at(59.9), s(2000, 0, 0), 5), None);
        // Drops count the pacer's, plus those before it (the decoder's and the channel's, as running
        // totals). Idle vblanks are no frames: they are not in the percentage. B-M3: late is in frames (one frame
        // that cost two vblanks here), and the percentage is late and dropped frames of the frames.
        let line = "video: shown 3593 late 1 (repeats 2) drops 8 idle 400 (0.25% bad)";
        assert_eq!(c.count(at(60.0), s(593, 0, 0), 7), Some(line.to_string()));
        assert_eq!(c.count(at(90.0), s(0, 0, 0), 7), None);
        assert_eq!(c.count(at(120.0), s(0, 0, 0), 7), None, "no video in that minute: no line");
        // A new decoder starts its count at 0: the running total goes down, not negative.
        assert_eq!(c.count(at(150.0), s(10, 0, 0), 2), None);
        assert_eq!(c.count(at(180.0), s(0, 0, 0), 3), Some("video: shown 10 late 0 (repeats 0) drops 1 idle 0 (9.09% bad)".to_string()));
    }

    /// Hardware run 2: wireless was "working but slow", with nothing in the log to say how. Every 30 s while projecting:
    /// frames in and shown, late and dropped ones, how deep the decoder's input and the pacer got, and audio underruns.
    #[test]
    fn session_line_every_30s_while_projecting() {
        let mut c = Controller::new();
        let t0 = Instant::now();
        let at = |secs: f64| t0 + Duration::from_secs_f64(secs);
        let s = |shown, repeats, drops| Stats { shown, repeats, drops, idle: 0, late: repeats.min(2) };
        let sample = |received, dropped, queued, buffered, underruns| Sample { received, dropped, queued, buffered, underruns, ..Sample::default() };
        assert_eq!(c.period(at(0.0), &s(5, 0, 0), sample(100, 4, 0, 1, 7)), None, "not projecting: no line");
        c.on_msg(start());
        assert_eq!(c.period(at(1.0), &s(1, 0, 0), sample(100, 4, 0, 1, 7)), None, "the window starts here");
        assert_eq!(c.period(at(10.0), &s(900, 20, 1), sample(1000, 6, 5, 3, 9)), None);
        assert_eq!(c.period(at(30.9), &s(870, 10, 0), sample(1900, 6, 1, 2, 9)), None);
        // B-M3: late in frames of the frames in (each of these windows had two), the vblanks they cost beside it; the
        // decoder's delay from push to output, its average and its longest.
        let delay = |decoded, delay_sum_us, delay_max_us| Sample { decoded, delay_sum_us, delay_max_us, ..sample(1910, 6, 0, 2, 10) };
        let line = "session: video in 1810, shown 1771, late 4 frames (30 vblanks), dropped 3; decoder input up to 5 frames, decoder delay 12.5 ms average, 40.0 ms at most; pacer up to 3; audio underruns 3 (30 s)";
        assert_eq!(c.period(at(31.0), &s(0, 0, 0), delay(1000, 12_500_000, 40_000)), Some(line.to_string()));
        // A new decoder's dropped count starts at 0 again: counted from there, never negative.
        assert_eq!(c.period(at(45.0), &s(10, 0, 0), sample(1920, 1, 0, 1, 10)), None);
        let line = "session: video in 20, shown 10, late 0 frames (0 vblanks), dropped 1; decoder input up to 0 frames, decoder delay n/a; pacer up to 2; audio underruns 0 (30 s)";
        assert_eq!(c.period(at(61.0), &s(0, 0, 0), sample(1930, 2, 0, 1, 10)), Some(line.to_string()));
        c.on_msg(VideoMsg::Stop);
        assert_eq!(c.period(at(100.0), &s(0, 0, 0), sample(1930, 2, 0, 1, 10)), None, "projection over: no line");
    }

    #[test]
    fn first_frame_log_once() {
        let mut c = Controller::new();
        c.opened();
        let line = c.flipped(true, || Some(Duration::from_millis(2346)));
        assert_eq!(line.as_deref(), Some("first frame on screen 2.35s after boot"));
        assert_eq!(c.flipped(true, || -> Option<Duration> { panic!("asked again") }), None);
        c.opened();
        assert_eq!(c.flipped(true, || -> Option<Duration> { panic!("asked after a reopen") }), None);
        let mut c = Controller::new();
        assert_eq!(c.flipped(true, no_boot).as_deref(), Some("first frame on screen (uptime unknown)"));
    }

    /// No display: the thread tries again every `retry` and keeps taking the session's video, so
    /// the session neither blocks nor loses frames to a full channel.
    #[test]
    fn display_open_failure_retries_and_session_continues() {
        let (mut sink, rx) = PipelineSink::new();
        let opens = Arc::new(AtomicUsize::new(0));
        let tries = opens.clone();
        let thread = std::thread::spawn(move || {
            let no_display = move |_| Err(format!("no display connected (try {})", tries.fetch_add(1, SeqCst) + 1));
            run_with::<Decoder>(rx, no_display, |_| Duration::from_millis(20), FirstCommit::new(), CursorPos::new(), links().link.unwrap())
        });
        let wait_for = |n| {
            let start = Instant::now();
            while opens.load(SeqCst) < n {
                assert!(start.elapsed() < Duration::from_secs(10), "{} tries", opens.load(SeqCst));
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        wait_for(2); // past the first try's decoder start, which loads GStreamer
        let start = Instant::now();
        sink.start(&aa_channels::projection(1920, 1080));
        sink.config(&[0, 0, 0, 1, 0x67]);
        for pts in 0..300 {
            sink.frame(pts * 16_667, &[0, 0, 0, 1, 0x65]);
            std::thread::sleep(Duration::from_millis(1));
        }
        sink.stop();
        assert!(start.elapsed() < Duration::from_secs(3), "the session was held up: {:?}", start.elapsed());
        let tried = opens.load(SeqCst);
        wait_for(tried + 2);
        assert_eq!(sink.dropped(), 0, "the channel backed up");
        drop(sink);
        thread.join().unwrap(); // and it returns once the session side hangs up
    }

    /// R39: a display mode setting the display will not open with must not leave the screen dark,
    /// since the settings page to change it is on that screen: each try falls back to its own mode.
    #[test]
    fn mode_that_does_not_open_falls_back_to_the_displays_own() {
        let (sink, rx) = PipelineSink::new();
        let link = links().link.unwrap();
        link.hub.apply(SettingChange::DisplayMode("1280x720".into()));
        let wants = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = wants.clone();
        let thread = std::thread::spawn(move || {
            let open = move |want| {
                seen.lock().unwrap().push(want);
                Err("modeset failed".to_string())
            };
            run_with::<Slow>(rx, open, |_| Duration::from_millis(1), FirstCommit::new(), CursorPos::new(), link)
        });
        let start = Instant::now();
        while wants.lock().unwrap().len() < 4 {
            assert!(start.elapsed() < Duration::from_secs(5), "{:?}", wants.lock().unwrap());
            std::thread::sleep(Duration::from_millis(1));
        }
        drop(sink);
        thread.join().unwrap();
        assert_eq!(wants.lock().unwrap()[..4], [Some((1280, 720)), None, Some((1280, 720)), None]);
    }

    /// vc4 can probe after the service starts: retry fast through boot, then slowly.
    /// With no display, the open is retried every 5 s; the error is logged once a minute.
    #[test]
    fn no_display_error_is_logged_once_a_minute() {
        let (t0, mut last) = (Instant::now(), None);
        let logged: Vec<u64> = (0..30).map(|i| i * 5).filter(|&s| once_per(Duration::from_secs(60), &mut last, t0 + Duration::from_secs(s))).collect();
        assert_eq!(logged, [0, 60, 120]);
    }

    #[test]
    fn display_open_retries_fast_at_boot() {
        let ms = Duration::from_millis;
        assert_eq!(open_retry(ms(0)), ms(100));
        assert_eq!(open_retry(ms(4_999)), ms(100));
        assert_eq!(open_retry(ms(5_000)), RETRY);
        assert_eq!(open_retry(ms(3_600_000)), RETRY);
    }

    /// AA sends the codec config once per stream: a decoder made mid-stream needs it again.
    #[test]
    fn rebuilt_decoder_gets_the_last_config() {
        let mut c = Controller::new();
        assert_eq!(c.config(), None);
        c.on_msg(start());
        c.on_msg(VideoMsg::Config(vec![7]));
        c.on_msg(VideoMsg::Frame(1, vec![1]));
        assert_eq!(c.config(), Some(&[7][..]));
        c.on_msg(VideoMsg::Config(vec![8]));
        assert_eq!(c.config(), Some(&[8][..]), "the latest");
        c.on_msg(VideoMsg::Stop);
        assert_eq!(c.config(), None, "the next stream brings its own");
    }

    /// A panicking display thread must not leave the session projecting into a dead channel.
    #[test]
    fn display_thread_panic_exits_the_process() {
        let thread = std::thread::spawn(|| panic!("a display thread bug"));
        let mut code = None;
        watch(thread, |c| code = Some(c));
        assert_eq!(code, Some(1));
    }

    /// A frame the display cannot import (a bad dmabuf, an odd modifier) is that frame's problem:
    /// the commit is retried without it, and reopening the display would not help.
    #[test]
    fn frame_errors_never_reopen_the_display() {
        let mut c = Controller::new();
        c.opened();
        assert!(!c.display_error());
        let e = "PRIME import: Invalid argument (os error 22)";
        assert!(c.frame_failed(e).is_some_and(|line| line.contains(e)), "the first is logged");
        for _ in 0..100 {
            assert_eq!(c.frame_failed(e), None, "and only the first");
        }
        assert!(!c.display_error(), "frame errors do not count toward a reopen");
        assert!(c.display_error(), "the third display error in a row");
        c.opened();
        assert!(c.frame_failed(e).is_some(), "logged again on a reopened display");
    }

    #[test]
    fn three_vblank_timeouts_reopen_the_display() {
        let mut c = Controller::new();
        assert!(!c.display_error());
        assert!(!c.display_error());
        c.flipped(false, no_boot); // a flip in between: the count starts again
        assert!(!c.display_error());
        assert!(!c.display_error());
        assert!(c.display_error(), "the third in a row");
        c.opened();
        assert!(!c.display_error(), "a reopened display starts afresh");
    }

    #[test]
    fn decoder_failures_restart_at_most_once_a_second() {
        let mut c = Controller::new();
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        assert!(c.decoder_failed(at(0)), "the first failure restarts");
        assert!(!c.decoder_failed(at(16)), "failing again at once: drop it");
        assert!(!c.decoder_failed(at(999)));
        assert!(c.decoder_failed(at(1000)), "a second after the last restart");
        assert!(c.decoder_failed(at(5000)), "a new decoder, after RETRY");
        assert!(!c.decoder_failed(at(5500)));
    }

    #[test]
    fn stop_clears_the_restart_stamp() {
        let mut c = Controller::new();
        let t0 = Instant::now();
        assert!(c.decoder_failed(t0));
        c.on_msg(VideoMsg::Stop);
        assert!(c.decoder_failed(t0 + Duration::from_millis(500)), "a new session's first failure restarts");
    }

    /// The display thread's rule in fake time: a decoder that fails every push restarts, or is
    /// dropped for `RETRY` when it fails within `RESTART_GAP` of its last restart.
    #[test]
    fn restart_storm_is_spaced_one_second_apart() {
        let mut c = Controller::new();
        let t0 = Instant::now();
        let (mut restarts, mut retry) = (Vec::new(), t0);
        for now in (0..12 * 60).map(|k| t0 + REFRESH * k) {
            if now < retry {
                continue; // no decoder to push to
            }
            if c.decoder_failed(now) {
                restarts.push(now);
            } else {
                retry = now + RETRY;
            }
        }
        let spaced = restarts.windows(2).all(|w| w[1] - w[0] >= RESTART_GAP);
        assert!(restarts.len() >= 2 && spaced, "restarts at {:?}", restarts.iter().map(|t| *t - t0).collect::<Vec<_>>());
    }

    /// A decoder that fails every push, as one fed a stream it cannot decode does. Its restarts
    /// take 30 ms, about a v4l2 pipeline rebuild, and are recorded.
    struct Failing;
    static RESTARTS: std::sync::Mutex<Vec<Instant>> = std::sync::Mutex::new(Vec::new());

    impl VideoDecoder for Failing {
        fn new() -> Result<Self, DecodeError> {
            Ok(Failing)
        }
        fn push(&mut self, _: u64, _: &[u8]) -> Result<(), DecodeError> {
            Err(DecodeError::Gst("bus error".into()))
        }
        fn try_frame(&mut self) -> Option<DecodedFrame> {
            None
        }
        fn restart(&mut self) -> Result<(), DecodeError> {
            std::thread::sleep(Duration::from_millis(30));
            RESTARTS.lock().unwrap().push(Instant::now());
            Ok(())
        }
        fn dropped(&self) -> u64 {
            0
        }
    }

    /// The display thread with a decoder that fails every push: no restart storm, and a Stop
    /// behind a channel full of frames is still taken at the next vblank.
    #[test]
    fn decoder_failing_every_push_restarts_at_most_once_a_second_and_stop_gets_through() {
        let (mut sink, rx) = PipelineSink::new();
        let mut t = Thread::<Failing>::new(rx, FirstCommit::new(), CursorPos::new(), links().link.unwrap());
        let au = [0, 0, 0, 1, 0x65];
        sink.start(&aa_channels::projection(1920, 1080));
        sink.config(&[0, 0, 0, 1, 0x67]);
        let counted = crate::health::DECODER_RESTARTS.load(Ordering::Relaxed);
        let start = Instant::now();
        for pts in (0..).step_by(16_667) {
            if start.elapsed() > Duration::from_millis(1500) {
                break;
            }
            sink.frame(pts, &au); // the phone's 60 fps
            assert!(t.drain(None, &mut None));
            t.decoder(); // as each vblank does
            std::thread::sleep(REFRESH);
        }
        let restarts = RESTARTS.lock().unwrap().clone();
        let spaced = restarts.windows(2).all(|w| w[1] - w[0] >= Duration::from_secs(1));
        assert!(!restarts.is_empty() && spaced, "{} restarts in 1.5 s", restarts.len());
        // Each failure is a health count: the restarts, and the drops within RESTART_GAP of one.
        assert!(crate::health::DECODER_RESTARTS.load(Ordering::Relaxed) >= counted + restarts.len() as u64);
        for pts in 0..FRAME_ROOM as u64 {
            sink.frame(pts, &au);
        }
        sink.stop();
        let vblank = Instant::now();
        assert!(t.drain(None, &mut None));
        assert_eq!(t.ctl.screen(), Screen::Home, "Stop not taken in one drain");
        assert!(vblank.elapsed() < REFRESH, "the drain took {:?}", vblank.elapsed());
    }

    /// A decoder whose every push takes 2 ms.
    struct Slow;

    impl VideoDecoder for Slow {
        fn new() -> Result<Self, DecodeError> {
            Ok(Slow)
        }
        fn push(&mut self, _: u64, _: &[u8]) -> Result<(), DecodeError> {
            std::thread::sleep(Duration::from_millis(2));
            Ok(())
        }
        fn try_frame(&mut self) -> Option<DecodedFrame> {
            None
        }
        fn restart(&mut self) -> Result<(), DecodeError> {
            Ok(())
        }
        fn dropped(&self) -> u64 {
            0
        }
    }

    /// O-1: Settings › System's Restart and Power off go to the power thread (it shuts down cleanly, then asks root).
    #[test]
    fn restart_and_power_off_go_to_the_power_thread() {
        use crate::power::Request;
        let mut c = Controller::new();
        assert_eq!(c.on_ui(UiAction::Power(Request::Reboot)), [Power(Request::Reboot)]);
        let mut l = links();
        let (_sink, mut t) = thread(&mut l);
        let power = t.link.diag.power.clone();
        t.act(vec![Power(Request::PowerOff)], None, &mut None);
        assert!(power.take_ask() == Some(Request::PowerOff));
    }

    /// w2-ui-shell: the new pages are screens like the rest; the voice key is the Assistant key, down and up.
    #[test]
    fn shell_pages_and_the_voice_key() {
        let mut c = Controller::new();
        c.on_msg(VideoMsg::Stop);
        for (a, s) in [(UiAction::OpenPhone, Screen::Phone), (UiAction::OpenVehicle, Screen::Vehicle), (UiAction::OpenConnect, Screen::Connect), (UiAction::OpenConnectWired, Screen::ConnectWired), (UiAction::OpenConnectWireless, Screen::ConnectWireless)] {
            assert_eq!(c.on_ui(a), [SetScreen(s)]);
        }
        assert_eq!(c.on_ui(UiAction::PhoneKey(crate::ui::KEY_ASSISTANT)), [PhoneKey(84)]);
        let mut l = links();
        let (_sink, mut t) = thread(&mut l);
        t.act(vec![PhoneKey(84)], None, &mut None);
        let key = |m: aa_session::message::Message| {
            use prost::Message as _;
            let k = aa_proto::pb::InputReport::decode(m.payload()).unwrap().key_event.unwrap().keys[0];
            (m.channel, k.keycode, k.down)
        };
        let ch = aa_channels::CH_INPUT;
        assert_eq!([key(l.phone.try_recv().unwrap()), key(l.phone.try_recv().unwrap())], [(ch, 84, true), (ch, 84, false)]);
    }

    /// Tier 2 (w2-ui-shell): the shell (icons, the Race fonts, the boot animation) loads only SHELL_AFTER the first
    /// frame is on screen; a display reopened later gets it at once, without the animation.
    #[test]
    fn shell_loads_after_the_first_frame() {
        let mut l = links();
        let (_sink, mut t) = thread(&mut l);
        let mut ui = Some(Ui::new(320, 240));
        let loaded = |ui: &Option<Ui>| ui.as_ref().unwrap().shell_loaded();
        t.ui_input(None, &mut ui);
        assert!(!loaded(&ui), "before the first frame");
        t.flipped(Instant::now(), true);
        t.ui_input(None, &mut ui);
        assert!(!loaded(&ui), "the first frame is only just up");
        std::thread::sleep(SHELL_AFTER);
        t.ui_input(None, &mut ui);
        assert!(loaded(&ui) && !ui.as_ref().unwrap().shell_ready(), "loaded, the boot animation playing");
        assert!(t.shell, "and a display opened later loads it without the animation");
    }

    /// G1: audio and input wait for the first flip, and are let go by it.
    #[test]
    fn first_flip_opens_the_first_commit_gate() {
        let (_sink, rx) = PipelineSink::new();
        let gate = FirstCommit::new();
        let mut t = Thread::<Slow>::new(rx, gate.clone(), CursorPos::new(), links().link.unwrap());
        assert!(!gate.wait(Duration::ZERO), "open before any flip");
        t.flipped(Instant::now(), true);
        assert!(gate.wait(Duration::ZERO), "still shut after the first flip");
        t.flipped(Instant::now(), false);
        assert!(gate.wait(Duration::ZERO), "later flips leave it open");
    }

    #[test]
    fn drain_stops_after_its_budget() {
        let (mut sink, rx) = PipelineSink::new();
        let mut t = Thread::<Slow>::new(rx, FirstCommit::new(), CursorPos::new(), links().link.unwrap());
        sink.start(&aa_channels::projection(1920, 1080));
        for pts in 0..FRAME_ROOM as u64 {
            sink.frame(pts, &[0, 0, 0, 1, 0x65]);
        }
        let start = Instant::now();
        assert!(t.drain(None, &mut None));
        assert!(start.elapsed() < DRAIN + Duration::from_millis(50), "the drain took {:?}", start.elapsed());
        assert!(t.rx.try_recv().is_ok(), "the rest waits for the next vblank");
    }
}

/// Where the last known GNSS position is kept ("12.9716 77.5946"), for night by the sun.
const FIX_PATH: &str = "/var/lib/oneauto/lastfix";

impl<D> Thread<D> {
    /// The last known position: a fresh GNSS fix (saved when it has moved 0.1° or more, about 11 km, so the card is
    /// written a few times a day at most), else the one saved before.
    fn last_fix(&mut self) -> Option<(f64, f64)> {
        let path = std::path::Path::new(FIX_PATH);
        if !std::mem::replace(&mut self.fix_read, true) {
            self.fix = crate::data::read_text(path, 64).ok().and_then(|t| oneauto_screen::parse_fix(&t));
        }
        let live = self.link.vehicle.drive_started().then(|| self.link.vehicle.drive().lock().unwrap_or_else(PoisonError::into_inner).fix(Instant::now())).flatten();
        if let Some((la, lo)) = live.filter(|(la, lo)| self.fix.is_none_or(|(a, b)| (la - a).abs() >= 0.1 || (lo - b).abs() >= 0.1)) {
            self.fix = Some((la, lo));
            if let Err(e) = crate::data::write_atomic(path, format!("{la:.4} {lo:.4}\n").as_bytes()) {
                log::warn!("night: cannot save the position: {e}");
            }
        }
        self.fix
    }

    /// Today's sunrise and sunset, local minutes, at the last known position (Settings › Devices › Display and touch).
    fn sun_today(&mut self) -> Option<(u32, u32)> {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        let off = crate::clock::offset(&crate::clock::zone(&self.tz).filter(|_| crate::clock::PLAUSIBLE.contains(&t))?, t);
        let (la, lo) = self.last_fix()?;
        oneauto_screen::sun_local(la, lo, (t + i64::from(off)).div_euclid(86_400), off)
    }
}

/// devices: what the Devices page shows, from the Drive model, the OBD-II telemetry and root's clock word (the sound
/// cards and the knobs are the UI's own).
/// Vehicle parts: what the Devices page says about them, from the runtime's shared state.
fn parts_info(v: &crate::vehicle::Vehicle) -> crate::ui::parts::Info {
    let rt = crate::parts::runtime();
    let mut bt = v.bt().view();
    let car_silent = v.running() && v.shared().read(|t| t.status == oneauto_obd::telemetry::Status::NoCar);
    bt.status = crate::ui::parts::with_car(bt.status.take(), car_silent);
    crate::ui::parts::Info { bt, ble: v.ble().view(), fan: rt.fan.get(), knob: rt.knob(), ring: rt.ring(), pins: crate::parts::Pins::parse(&crate::data::read_text(std::path::Path::new(crate::parts::PARTS_FILE), 256).unwrap_or_default()), learn: None }
}

fn devices_info(v: &crate::vehicle::Vehicle, s: &crate::settings::DriveSettings, now: Instant) -> crate::ui::devices::Info {
    use oneauto_sensors::chan::CHANS;
    let mut i = crate::ui::devices::Info::default();
    if v.drive_started() {
        let d = v.drive().lock().unwrap_or_else(PoisonError::into_inner);
        i.sensors = d.loops.clone();
        i.found = d.found.clone();
        i.detect_done = d.detect_done;
        i.link = d.link.clone();
        i.values = CHANS.iter().filter_map(|c| d.store.state(c.0, now).fresh().map(|x| (c.0, x))).collect();
        i.volts = d.volts.map(|x| x.filter(|(_, at)| now.saturating_duration_since(*at) < Duration::from_secs(5)).map(|(v, _)| v));
        i.probes = d.probes.iter().map(|p| (p.0.clone(), p.1)).collect();
        i.heard = d.heard.iter().map(|h| (h.id.clone(), h.kpa, h.temp_c, now.saturating_duration_since(h.at).as_secs())).collect();
        i.cal = crate::ui::drive::cal_text(&d, s);
        i.gears = (d.gears_learnt.clusters(), d.gears_learnt.proposal()); // vehnet 7
        i.axis = d.axis_name().into();
    }
    i.ports = oneauto_obd::broker::usb_ports(std::path::Path::new("/dev"));
    if v.running() {
        v.shared().read(|t| {
            i.obd = crate::ui::vehicle::status_line(t);
            i.obd_live = t.status == oneauto_obd::telemetry::Status::Live;
            let all = oneauto_obd::pid::CHANNELS.iter().filter(|c| c.pid.is_some());
            i.obd_supported = (all.clone().filter(|c| t.get(c.ch).supported == Some(true)).count(), all.count());
            i.trip_fuel_l = t.trip.fuel_l;
        });
    }
    i.clock = crate::data::read_text(std::path::Path::new("/run/oneauto-clock"), 16).map(|s| s.trim().to_string()).unwrap_or_default();
    i.cameras = oneauto_camera::capture_devices(std::path::Path::new("/sys")).into_iter().map(|d| (d.path, d.name)).collect();
    i.csi = oneauto_camera::csi_present(std::path::Path::new("/sys"));
    i.dash_drive = oneauto_dashcam::store::Drive::root(&oneauto_dashcam::store::UsbDrive::real()).is_some();
    i.can = v.can().snapshot(); // vehnet
    i
}
