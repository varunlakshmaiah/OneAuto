// SPDX-License-Identifier: GPL-3.0-or-later
//! The UI (spec 7.5): `ui/app.slint`, drawn by Slint's software renderer straight into the
//! display's UI buffer, the overlay plane above the video (ruling R13).
//!
//! Load tiers (w2-ui-shell): `Ui::new` is tier 0, the text splash and nothing else. The shell (its icons, the
//! Race fonts, the boot animation) is tier 2: `Ui::load_shell`, which the display thread calls after the first
//! frame; until then every screen but the projection shows the splash.
//!
//! R114 (the maintainer's approved design): the rail (Home, Auto, Media, Phone, one pinnable slot, Apps, Voice), one app
//! registry (`apps`) behind the Apps page, Home's cards and the pinned slot, Settings by category, a knob focus on
//! every screen, the Drive page, and the reserved status slots, map-class page and overlay layer. A theme changes the
//! look, never the layout.
//!
//! b2-split: the projection inside the shell by default (`set_layout`: the rail and the status bar around the video,
//! the rail's Auto key Full for now), or the side beside it in Split and Strip: the clock, the next turn and what is
//! playing, with play/pause, next, Home and Full. Tier 2, with the shell; nothing of it in Full.

pub mod apps;
pub mod devices;
pub mod hardware;
pub mod vehnet;
pub mod drive;
mod focus;
mod shell;
pub mod sound;
pub mod theme;

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType, TargetPixel};
use slint::platform::{Platform, PlatformError, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, Model, ModelRc, VecModel};

use aa_channels::{MediaUpdate, NavUpdate};
use aa_wireless::{Command as CallCommand, Confirmation, Phone, PhoneState, WirelessState};
use oneauto_obd::run::Command;
use oneauto_obd::telemetry::{Logging, Source as ObdSource, Telemetry};

use crate::diagnostics::Diag;
use crate::media::art::{Job, NOW_PX};
use crate::media::browse::{Item, Kind, display_name, list};
use crate::media::library::Library;
use crate::media::player::Cmd;
use crate::media::queue::{QItem, Repeat};
use crate::media::sources::Source;
use crate::display::geometry::{LayoutMode, ProjectionLayout, Rect, beside};
use crate::input::controls::LongPress;
use crate::input::keys::ACTIONS;
use focus::Dir;
use crate::settings::{COUNTRIES, DriveChange, SHUTDOWNS, SettingChange, Settings, TIERS};
use crate::vehicle::drive::DriveCmd;
use oneauto_dsp::{Cmd as DspCmd, Field};

mod app {
    slint::include_modules!();
    include!(concat!(env!("OUT_DIR"), "/icons.rs"));
}
pub mod keyboard;
mod library;
pub mod messages;
// f-maps: the Map page.
pub mod map;
mod maps;
// Apps › Dashcam.
pub mod dashcam;
pub mod miccal;
// Offline navigation: search, route preview and guidance (tier 3).
pub mod navigate;
pub mod network;
pub mod camera;
pub mod screen;
pub mod second;
// f-radio: the Radio page.
pub mod radio;
// f-radio hobby modes: APRS, radiosondes, satellite passes, DRM.
pub mod hobby;
pub mod vehicle;
pub mod climate;
pub mod parts;

use app::{AppTile, ButtonId, DspChoice, DspCol, DspSlider, HomeCard, Icons, KeyCap, Live, MediaRow, MediaTile, RecentRow, SettingRow, StatusSlot, Theme};
use keyboard::{Key, Keyboard, Layout};
use library::{Arts, Go, LibRows, Place, held};
pub use app::PageKind;
pub use shell::{AaMedia, Links, Metrics, Nav, NavView, WallClock, aa_media, audio_out_label, clock_text, content_rect, distance_text, fonts_registered, links, maneuver_icon, metrics, nav_view, page_rect, page_rect_nav, turn_icon, wall_clock, wireless_step};

/// How long the boot animation runs (R114: at most 0.8 s, and any input ends it), and how often it draws a new
/// frame (about 30 a second).
pub const BOOT_MS: u64 = 800;
const BOOT_FRAME_MS: u64 = 33;
/// The Assistant key, for the rail's voice button (Android's KEYCODE_SEARCH, R42's mapping of the keyboard's).
pub const KEY_ASSISTANT: u32 = 84;
/// R114: a press on the status bar's clock this long opens Settings.
pub const LONG_PRESS: std::time::Duration = std::time::Duration::from_millis(600);
/// `Splash`, `Projection` (transparent, so the video shows through), `Video` (transparent too, full screen: local
/// video, R163), or a page of the shell: `Home`, `Settings`, `Diagnostics`, `Vehicle`, `Phone`, the connect flow, or a
/// media screen (R163; `Library`, Task 23).
pub use app::Screen;

/// A touch, mouse or key for the UI (R41), in display pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum UiInput {
    Pointer { x: i32, y: i32, down: bool },
    Move { x: i32, y: i32 },
    Key(UiKey),
    /// A held arrow's autorepeat: it moves the focus, and never steps a setting (R51).
    Repeat(UiKey),
    /// f-maps: two fingers on the Map page, their distance apart (None: one lifted), for its pinch zoom.
    Pinch(Option<f32>),
    /// Security review 0.12.0: a key from a device whose process OneAuto doesn't trust (the canbox, through the CAN
    /// process): as `Key`, except that Enter never presses anything on a page that gates security (`gates_security`).
    Untrusted(UiKey),
    /// Vehicle parts: a turn of the second knob that is not a scroll or a volume step: the page it is on decides (the map
    /// zooms, the radio seeks, Climate sets the temperature); any other page ignores it.
    Dial(Dial, i32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dial {
    Zoom,
    Tune,
    Temperature,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum UiKey {
    Up,
    Down,
    Left,
    Right,
    Enter,
    Back,
    /// F2 or the keyboard's Menu key: toggles the home from any screen (R41).
    Menu,
    /// O-14: a rotary encoder's turn: the next or previous control in reading order (the arrows go by place).
    Next,
    Prev,
    /// O-14: OneAuto's Home, from any screen.
    Home,
    /// O-15: a phone key of a remote or steering-wheel adapter: answers a ringing call; ends or rejects one.
    Answer,
    HangUp,
}

/// What the user asked of the UI, for the display thread.
#[derive(Debug, Clone, PartialEq)]
pub enum UiAction {
    OpenSettings,
    /// w1-dsp: Settings › Sound's DSP pages.
    OpenEqualiser,
    OpenSpeakers,
    /// pre2: Settings › Sound › Output and microphone (`Ui::open_audio_page`).
    OpenAudioPage,
    /// R114: the Apps page, and the Drive page (from Vehicle).
    OpenApps,
    OpenDrive,
    /// f-maps: the Map page.
    OpenMap,
    OpenDiagnostics,
    /// Give the screen back to the phone.
    BackToAndroidAuto,
    Home,
    /// A change on the settings page, for the display thread to apply to the hub.
    SetSetting(SettingChange),
    /// R125: open the 120 s pairing window.
    PairPhone,
    /// R125: the user's answer to the code shown, with the request it was shown for.
    ConfirmPairing(Confirmation, bool),
    /// Close the pairing window now: the panel's Cancel, Back, or leaving the page it shows on.
    CancelPairing,
    /// R163: the Media screen, the sources and the storage helper's notes.
    OpenMedia,
    /// Browse a source's folder: the source's id, and the folder's path from its root.
    Browse(String, PathBuf),
    OpenNowPlaying,
    OpenQueue,
    /// Task 23: the library's screen (its tabs, an artist, an album, search), where it was left.
    OpenLibrary,
    /// R161: save the queue as the playlist of this name (typed on the on-screen keyboard), on the data partition.
    SaveQueue(String),
    /// A command for the player, through the media thread.
    Media(Cmd),
    /// Storage and hardware: a boot option, or USB drive mode's start and end (ui::hardware, crate::hardware).
    Hw(crate::hardware::HwCmd),
    /// w2-ui-shell: the phone and vehicle pages, and Android Auto's connect flow: the choice, then a way's steps.
    OpenPhone,
    OpenVehicle,
    OpenConnect,
    OpenConnectWired,
    OpenConnectWireless,
    /// An Android key for the phone, pressed and released (the voice button's Assistant key).
    PhoneKey(u32),
    /// b2-split: the projection on the whole screen for now (the shell's Full key), until Menu or the projection ends.
    FullScreen,
    /// O-1: Settings › System's Restart or Power off, confirmed: the power thread shuts down cleanly, then asks root.
    Power(crate::power::Request),
    /// O-14: Settings › Vehicle › Controls.
    OpenControls,
    /// devices: Settings › Vehicle › Devices, and Detect (the sensor process probes every device once).
    OpenDevices,
    Detect,
    /// vehnet: a command for the CAN process (the sniffer, a mark, a capture, an announce request).
    Can(oneauto_can::proto::Cmd),
    /// f-mesh: the Messages page.
    OpenMessages,
    /// O-18: Settings › System › About.
    OpenAbout,
    /// Settings › Connections › Maps.
    OpenMaps,
    /// Apps › Dashcam, and its buttons (Save incident now, Protect, Delete) for the display thread's recorder.
    OpenDashcam,
    Dashcam(crate::dashcam::DashCmd),
    /// Settings › Sound › Phone calls › Calibrate microphone, and its Start / Cancel (the display thread owns the capture).
    OpenMicCal,
    MicCalStart,
    /// Offline navigation: the search page (the Map page's Navigate key).
    OpenNavSearch,
    /// Offline navigation: the list of the route's stops.
    OpenNavStops,
    /// Vehicle parts: the Climate page, and a Bluetooth OBD scan, pair or forget (the display thread runs it).
    OpenClimate,
    Parts(parts::PartsCmd),
    /// N-1: Settings › Phone and wireless › Network, and a command for the network helper (oneauto::net).
    OpenNetwork,
    Net(oneauto_net::proto::Cmd),
    /// N-2: the Software update page (About's "Check for update"), and its action pressed.
    OpenUpdate,
    Update(oneauto_update::ui::Button),
    /// The paired phone (by address) to connect next, and one to forget (its bond removed).
    ConnectPhone(String),
    ForgetPhone(String),
    /// O-3: "Use for music" for the paired device (by address), on or off.
    UseForMusic(String, bool),
    /// A Vehicle page command for the polling thread; ClearCodes only after its confirming second press.
    Vehicle(Command),
    /// drive: a Drive view's command for the Drive model (Mark here, Acknowledge, the test alert, the IMU).
    Drive(crate::vehicle::drive::DriveCmd),
    /// w1-calls: answer, hang up, dial, a tone or the recents, for the phone's hands-free link (`Wireless::call`); the
    /// car's mic muted or not (`Wireless::mute`); the call's audio back to the handset (`Wireless::audio_to_phone`).
    PhoneCall(CallCommand),
    CallMute(bool),
    CallToPhone,
    /// f-install: the camera's picture by hand (the Camera tile, the Devices preview), and Back from it.
    OpenCamera,
    CloseCamera,
    /// f-install: "Stay on" (the power banner tapped during the grace period, or the Devices row).
    StayOn,
    /// f-install (L1): the maintainer confirms the clock (Devices › Clock module).
    ConfirmClock,
    /// f-install: the touch calibration's page (Devices › Display and touch); a new display mode kept, or the old back.
    OpenTouchCal,
    KeepMode,
    RevertMode,
    /// f-install: About's "Save a support bundle".
    SupportBundle,
    /// f-radio: Media › Radio, its tools (the spectrum at this centre, the calibration), and a command for the radio
    /// (crate::radio).
    OpenRadio,
    OpenRadioTools(u32),
    OpenEmergency,
    /// f-radio hobby modes: Radio tools' Hobby page.
    OpenHobby,
    Radio(crate::radio::RadioCmd),
}

/// What the media screens show (R163), from the media thread through `MediaStatus`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaView {
    /// `media::sources::sources`, and `notes`.
    pub sources: Vec<Source>,
    pub notes: Vec<String>,
    /// The track loaded, playing or paused; none while stopped.
    pub now: Option<NowPlaying>,
    /// The queue in play order (`Cmd::Jump` takes an index into it), and the current entry's index.
    pub queue: Vec<QItem>,
    pub current: usize,
    /// R148: the bad-file list, marked "!" in Browse and the queue.
    pub bad: Vec<QItem>,
    /// The video loaded, if the track is one (Task 20).
    pub video: Option<VideoView>,
    /// R115: the file just skipped and why ("old.wmv: format not supported: WMV video"), for a few seconds.
    pub error: Option<String>,
    /// Task 23: the mounted sources' library, once the media thread's scan thread has built it (after each scan, from
    /// the first use of the media screens). Shared, never copied: equal only to itself.
    pub library: Option<Arc<Library>>,
    /// R161: the saved playlists' names, in natural order.
    pub playlists: Vec<String>,
    /// R157: where videos were left part-way, the newest last (O-11: a source's page offers the last to continue).
    pub videos: Vec<crate::media::resume::VideoPos>,
    /// g-batch: the files played, the newest last (a source's "Recently played").
    pub recent: Vec<QItem>,
    /// O-3: a phone connected for Bluetooth music: its name and the tile's line.
    pub bluetooth: Option<(String, String)>,
}

/// What the Video screen's buttons show and cycle through, from the media thread.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VideoView {
    /// The audio tracks' labels (`pipeline::track_label`), and the one playing.
    pub tracks: Vec<String>,
    pub track: usize,
    /// The subtitles on offer, in `Cmd::Subtitle`'s numbering (embedded, then files), and the one shown.
    pub subs: Vec<String>,
    pub sub: Option<usize>,
    /// R157: the video resumed; "Start over" shows (`Player::start_over`).
    pub start_over: bool,
}

/// The Video screen's controls hide this long after the last touch.
pub const CONTROLS_FOR: Duration = Duration::from_secs(4);
/// O-21: the volume overlay goes this long after the last change; O-17: a notice about the sound's card, this long.
pub const VOLUME_FOR: Duration = Duration::from_millis(1500);
pub const NOTICE_FOR: Duration = Duration::from_secs(4);

/// The Subtitles button's next choice: off, each track in turn, then off again.
pub fn next_subtitle(now: Option<usize>, count: usize) -> Option<usize> {
    match now {
        None if count > 0 => Some(0),
        Some(i) if i + 1 < count => Some(i + 1),
        _ => None,
    }
}

/// The track on Now Playing. With no tags, the media thread puts the file's name in `title`.
#[derive(Clone, Debug, PartialEq)]
pub struct NowPlaying {
    pub title: String,
    pub artist: String,
    pub album: String,
    /// `format_line`'s text.
    pub format: String,
    pub position_ms: u64,
    /// 0 while unknown.
    pub duration_ms: u64,
    pub paused: bool,
    pub shuffle: bool,
    pub repeat: Repeat,
    /// Album art (Phase 3).
    pub art: Option<Art>,
}

/// An RGBA8 picture, `width` x `height`, rows of `width * 4` bytes (Task 24's).
pub use crate::media::art::Art;

/// Browse's folder: `media::browse::list`'s items, or why it could not be read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Folder {
    pub source: String,
    pub rel: PathBuf,
    pub items: Vec<Item>,
    pub error: Option<String>,
}

impl Folder {
    /// Lists `rel` in `source`: file system work, for a thread of its own (a USB drive can stall for seconds).
    pub fn read(source: &Source, rel: &Path) -> Folder {
        let (items, error) = match list(source, rel) {
            Ok(items) => (items, None),
            Err(e) => (Vec::new(), Some(e.to_string())),
        };
        Folder { source: source.id.clone(), rel: rel.to_path_buf(), items, error }
    }
}

/// The media thread's `MediaView` for the display thread, which shows it when the version has changed.
#[derive(Clone, Default)]
pub struct MediaStatus(Arc<Mutex<(u64, MediaView)>>);

impl MediaStatus {
    /// Changes the view and bumps the version.
    pub fn update(&self, f: impl FnOnce(&mut MediaView)) {
        let mut g = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        f(&mut g.1);
        g.0 += 1;
    }

    pub fn version(&self) -> u64 {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).0
    }

    pub fn get(&self) -> MediaView {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).1.clone()
    }
}

/// R163's format line: "FLAC · 24-bit · 96 kHz · bit-perfect", "AAC · 48 kHz (phone connected)", or
/// "MP3 · 44.1 kHz → 48 kHz resampled" when the device refuses the file's rate. `bits` 0 (lossy formats) is left out.
pub fn format_line(codec: &str, bits: u32, native_rate: u32, out_rate: u32, phone: bool) -> String {
    let khz = |rate: u32| format!("{} kHz", f64::from(rate) / 1000.0);
    let bits = if bits > 0 { format!(" · {bits}-bit") } else { String::new() };
    let rate = if phone {
        format!("{} (phone connected)", khz(out_rate))
    } else if native_rate == out_rate {
        format!("{} · bit-perfect", khz(out_rate))
    } else {
        format!("{} → {} resampled", khz(native_rate), khz(out_rate))
    };
    format!("{codec}{bits} · {rate}")
}

/// A time as "m:ss", or "h:mm:ss" from an hour.
fn clock(secs: u64) -> String {
    match secs {
        3600.. => format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60),
        _ => format!("{}:{:02}", secs / 60, secs % 60),
    }
}

/// A volume's size as the Mac's Finder gives it (decimal units); nothing when unknown.
fn size_text(bytes: u64) -> String {
    match bytes {
        0 => String::new(),
        1_000_000_000.. => format!("{:.1} GB", bytes as f64 / 1e9),
        _ => format!("{} MB", bytes.div_ceil(1_000_000)),
    }
}

/// The wall clock now in the settings' zone, for an arrival time (None until the clock is plausible: no wrong time).
fn clock_now(s: &Settings) -> Option<navigate::Clock> {
    let epoch = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64;
    let offset = crate::clock::zone(&s.time_zone).map_or(0, |z| crate::clock::offset(&z, epoch));
    wall_clock(epoch, offset).map(|_| navigate::Clock { epoch, offset })
}

/// The UI. Slint objects are not `Send`, so create it on the thread that renders it.
pub struct Ui {
    app: app::App,
    window: Rc<MinimalSoftwareWindow>,
    /// drive: the next frame is drawn whole (`redraw`), not only where it changed.
    full: bool,
    actions: Rc<RefCell<Vec<UiAction>>>,
    /// What the settings page shows: the hub's values, and the display's modes.
    view: Rc<RefCell<View>>,
    /// Taps on buttons, rows and keys, done once Slint has dispatched the event: some change the UI itself.
    taps: Rc<RefCell<Vec<Tap>>>,
    /// The library list shown, and what it was made from, so it is made again only when that changes.
    lib_rows: Option<Rc<LibRows>>,
    lib_made: Option<(usize, Place, Option<String>, Vec<Source>)>,
    /// O-11: what each source holds (artists, albums, songs, videos) for its tiles, for the library at that address.
    held: (usize, std::collections::HashMap<String, [usize; 4]>),
    /// Album art, fetched off this thread (Task 24); Now Playing's picture's job, while it has one.
    arts: Rc<RefCell<Arts>>,
    np_job: Option<Job>,
    /// O-14: the keys learnt per device and the long press (input::controls), from the display thread.
    controls: Option<crate::input::controls::Controls>,
    /// f-mesh: the Messages page's model, made when the page is first opened (tier 3).
    msgs: Option<messages::Page>,
    /// Settings › Connections › Maps: the packs and their check, made at the first visit (tier 3).
    maps: Option<maps::Page>,
    /// f-maps: the Map page's touch events (MapData's callbacks), done after Slint dispatched them and each frame.
    map_in: Rc<RefCell<Vec<map::Ev>>>,
    /// f-mesh + f-maps: the mesh's nodes as the Map page's Mesh layer, given to the map at the first poll.
    mesh_layer: Option<oneauto_maps::layers::Shared>,
}

/// A tap Slint reported: a button, a list's row, or a key of the on-screen keyboard.
enum Tap {
    Button(ButtonId),
    Row(usize),
    Key(usize),
}

#[derive(Default)]
struct View {
    /// f-radio: the Radio page, and what it shows of the radio.
    radio: radio::Page,
    /// f-radio hobby modes: the Hobby page, and when it was last redrawn (its ages and sky plot move with the time).
    hobby: hobby::Page,
    hobby_at: Option<Instant>,
    settings: Settings,
    bench: bool,
    /// The display's 60 Hz sizes, as "WIDTHxHEIGHT".
    modes: Vec<String>,
    /// The pairing window is open (R125), and the request whose code is on screen.
    pairing: bool,
    shown: Option<Confirmation>,
    /// The request on the last frame drawn, and when it first was: the only one Confirm and Cancel answer.
    drawn: Option<(Confirmation, std::time::Instant)>,
    /// T7 M6: Pair phone was tapped on this visit to Settings, and the panel says why the window can't open yet.
    pair_tapped: bool,
    noted: bool,
    screen: Screen,
    media: MediaView,
    /// Browse's folder, and whether its items are still being read.
    folder: Option<Folder>,
    loading: bool,
    /// R114: Settings' category shown (an index into `GROUPS`); when the clock was pressed (a long press opens
    /// Settings); the vehicle's Home card (note, good, value, line) and status slot; the overlay layer is up.
    category: usize,
    clock_down: Option<std::time::Instant>,
    vehicle_card: Option<(String, bool, String, String)>,
    vehicle_slot: Option<(&'static str, bool)>,
    overlay: bool,
    /// f-install: a new display mode's seconds left to keep it (0: no trial), and the calibration page's taps.
    mode_left: u64,
    touch_cal: oneauto_screen::Calibrating,
    /// The Vehicle screen's trouble codes panel is open, Clear codes was pressed once (and when), and the CSV log is on.
    codes_open: bool,
    clear_armed: Option<std::time::Instant>,
    /// O-1: Restart or Power off pressed once, and when: the second press within CLEAR_WINDOW asks the power thread.
    power_armed: Option<(ButtonId, std::time::Instant)>,
    logging: bool,
    /// w2-ui-shell: a session runs, and the phone's name from its service discovery (empty: not said); the mute
    /// key's state; Android Auto's media and the next-turn card.
    phone: bool,
    phone_name: String,
    /// The session's link is TCP (wireless Android Auto): `Metadata`'s, from the link itself.
    over_air: bool,
    muted: bool,
    aa: AaMedia,
    /// The phone's album art as last drawn; its battery (raw level, critical) from the session.
    aa_art: Option<Arc<Art>>,
    battery: Option<(u32, bool)>,
    nav: NavView,
    /// The wireless side's last state, and the shell's: not loaded, booting since, or shown.
    wireless: WirelessState,
    /// The paired phones (newest first), and the row whose Forget is asking.
    paired: Vec<Phone>,
    forget_armed: Option<usize>,
    shell: ShellState,
    /// The last minute drawn on the clock, the theme it was drawn in, and the audio line it came from.
    minute: Option<(i64, crate::units::Units)>,
    audio: (String, String),
    /// The icons by name, once the shell is loaded.
    icons: std::collections::HashMap<&'static str, slint::Image>,
    /// The Video screen's controls show until then; the touch that showed them is going on (its moves and lift go
    /// nowhere).
    controls_until: Option<Instant>,
    swallowed: bool,
    /// b2-split: how the projection's video sits on screen; none in Full.
    layout: Option<LayoutMode>,
    /// w1-dsp: the slider the knob holds (pushed) and its value when pushed, which Back puts back; the DSP stage runs
    /// (the audio line says "DSP"), so Now Playing says so for "bit-perfect".
    held: Option<(Field, f64)>,
    dsp: bool,
    /// fx-dsp: the Equaliser's advanced view is up, on band `eq_band` (the band last touched, too); a DSP page's panel.
    eq_detail: bool,
    eq_band: usize,
    dsp_panel: Option<sound::Panel>,
    /// fx-dsp: OneAuto's DSP is unavailable, and the one line why (an external DSP output forces it off; seam(that
    /// output's task) sets it with `Ui::set_dsp_unavailable`): Sound shows it and Loudness so, and neither steps.
    dsp_unavailable: Option<String>,
    /// pre2: Settings › Sound › Output and microphone is open in Sound's place; the sound cards it lists, and when they
    /// were last read (the display thread reads them again every second while it is open, never otherwise).
    audio_page: bool,
    /// Settings: a group's page is open (else its home), its section shown (`category` is the group), that section
    /// opened at 800×480 (`narrow`: one pane at a time), the choice sheet's setting, and Restart's or Power off's
    /// confirm sheet.
    group_open: bool,
    section: usize,
    section_open: bool,
    narrow: bool,
    sheet: Option<ButtonId>,
    confirm: Option<ButtonId>,
    /// drive: the Drive page's view (ui::drive::VIEWS); the tyre sensors heard (for the corners' keys); the takeover
    /// is up (it has the knob).
    drive_view: usize,
    /// f-maps: the Map page's state (tier 3: its files and tile thread opened when it first shows).
    map: map::Map,
    /// Offline navigation: the guide (search, route, guidance), Android Auto's own turn card (it outranks the guide's),
    /// what was last shown of them and the rows on the Search page.
    guide: navigate::Guide,
    nav_aa: NavView,
    nav_own: bool,
    nav_seen: Option<(u64, crate::units::Units, bool, Screen)>,
    nav_phase: navigate::Phase,
    nav_rows: usize,
    /// An installed map pack has roads to navigate with (looked for when Home opens); tests may set it.
    nav_ready: bool,
    nav_ready_set: bool,
    heard: Vec<String>,
    take_on: bool,
    cards: Vec<crate::audio::out::Card>,
    cards_at: Option<Instant>,
    /// The settings and volume the curve was last drawn for: it is drawn again only when they change.
    eq_drawn: RefCell<Option<(oneauto_dsp::DspSettings, u32)>>,
    /// b2-split, O-14: where the projection's video is (Shell, Split, Strip): an arrow toward it gives the phone the knob.
    region: Option<Rect>,
    /// O-14: a number of Settings or the seek bar the knob pushed: the arrows and a turn change it until a push or Back.
    held_setting: Option<ButtonId>,
    /// O-14: the last input was a key (the focus shows and is kept on screen), not a touch; the stop focused when a
    /// touch hid the focus, for the next key; the list row focused last, where its rows are looked for.
    key_mode: bool,
    last_focus: Option<Stop>,
    last_row: usize,
    /// O-14: Settings › Vehicle › Controls: the device chosen there (else the one a key came from last), its rows, and
    /// the controls' version they show.
    controls_device: Option<String>,
    controls_rows: usize,
    controls_shown: Option<(u64, Option<crate::input::keys::Action>)>,
    /// The library's places, the one shown last: a source's page, a way in, then what was tapped from it (Task 23,
    /// O-11); and the source they are in (None: every source).
    lib: Vec<Place>,
    scope: Option<String>,
    /// The on-screen keyboard, while it is up, and what it types for.
    typing: Option<(Typing, Keyboard)>,
    /// Browse or Library: where Now Playing's Back goes.
    last_list: Option<Screen>,
    /// R161: the saved playlist shown asks whether to delete it.
    delete_armed: bool,
    /// w1-calls: the phone's call as the wireless side last said; the keypad's number and the call's clock; the Phone
    /// page's tab (0 paired phones, 1 keypad, 2 recents) and recents list (hfp::MISSED, RECEIVED, DIALLED); the keypad
    /// sending tones in a call; local music or video paused for the call (played again after it).
    call: PhoneState,
    call_screen: crate::phone::PhoneScreen,
    phone_tab: usize,
    recents_list: usize,
    tones: bool,
    paused_for_call: bool,
    /// O-21: the volume and mute last seen (a change shows the volume overlay until `volume_until`); O-17: the card the
    /// sound played on last (`None` before the first; empty while there is none), the notice's end, and no mic opened
    /// when one was last wanted.
    volume_seen: Option<(u32, bool)>,
    volume_until: Option<Instant>,
    card: Option<String>,
    notice_until: Option<Instant>,
    mic_missing: bool,
    /// O-20: Settings › Vehicle › Controls' Reset all was pressed once, and when.
    controls_reset_armed: Option<Instant>,
    /// O-18: About's details since it last opened (read then, never at boot).
    about: Option<crate::about::About>,
    /// N-1: Wi-Fi internet as the network helper last said, and the panel over the Network page.
    net: crate::net::NetView,
    net_panel: Option<network::Panel>,
    /// Apps › Dashcam: what the display thread last gave it (read while the page shows), the clip tapped, and whether
    /// Delete is asking; whether the dashcam records now and flags an incident (the status bar's dot, the strip).
    dash: Option<crate::dashcam::View>,
    dash_sel: Option<String>,
    dash_ask: bool,
    dash_flags: (bool, bool),
    /// The cameras the dashcam's choice lists: the USB capture devices (path, name) and whether a CSI camera is on the
    /// ribbon, read from sysfs when Settings or Devices opens.
    cameras: Vec<(String, String)>,
    csi: bool,
    /// N-2: the Software update page's action now (none while something runs), and Home's update line this boot.
    update_button: Option<oneauto_update::ui::Button>,
    update_notice: Option<String>,
    /// devices: Settings › Vehicle › Devices' place (the list, the wizard or a panel), what the display thread last
    /// gave it, and its rows' taps; the lights input's last state, for night brightness.
    devices_mode: devices::Mode,
    devices_info: devices::Info,
    devices_go: Vec<devices::Go>,
    /// Vehicle parts: the Climate page's model, a BLE tyre sensor's wheel being learnt, the Climate profiles found.
    climate: climate::Model,
    learn: Option<parts::Learn>,
    profiles: Vec<String>,
    /// f-mesh: the Messages page's row count, whether it has its top button, the unread messages (the Apps tile).
    msg_rows: usize,
    msg_action: bool,
    mesh_unread: usize,
    lights_seen: Option<bool>,
}

/// w1-calls: the keypad's keys and the character each sends.
const KEYS: [(ButtonId, char); 12] = [
    (ButtonId::Key1, '1'),
    (ButtonId::Key2, '2'),
    (ButtonId::Key3, '3'),
    (ButtonId::Key4, '4'),
    (ButtonId::Key5, '5'),
    (ButtonId::Key6, '6'),
    (ButtonId::Key7, '7'),
    (ButtonId::Key8, '8'),
    (ButtonId::Key9, '9'),
    (ButtonId::KeyStar, '*'),
    (ButtonId::Key0, '0'),
    (ButtonId::KeyHash, '#'),
];
/// The Phone page's tabs and the recents' lists, in their order on screen.
const TABS: [ButtonId; 3] = [ButtonId::TabPhones, ButtonId::TabKeypad, ButtonId::TabRecents];
const LISTS: [ButtonId; 3] = [ButtonId::RecMissed, ButtonId::RecReceived, ButtonId::RecDialled];
/// The recent calls shown: the newest of the list (no scrolling).
pub const RECENT_ROWS: usize = 3;

/// The incoming-call panel's place on a `w` x `h` screen (w1-calls): centred above the foot, over whatever shows. The
/// display thread routes taps on it to the UI while the phone projects.
pub fn incoming_rect(w: u32, h: u32) -> Rect {
    let u = h as f32 / 480.0;
    let (pw, ph) = ((w as f32 - 16.0 * u).min(600.0 * u), (168.0 * u).max(160.0));
    Rect { x: ((w as f32 - pw) / 2.0).round() as i32, y: (h as f32 - ph - 16.0 * u).max(0.0).round() as i32, w: pw.round() as u32, h: ph.round() as u32 }
}

/// A call is ringing: its panel is up (not under a reverse camera's overlay).
fn ringing(v: &View) -> bool {
    !v.overlay && crate::phone::incoming_panel(&v.call)
}

/// O-15: a call rings here, or is dialled, ringing at the other end or running: Hang up has one to end.
fn rings_or_runs(v: &View) -> bool {
    crate::phone::incoming_panel(&v.call) || on_call(v)
}

/// The Phone page's call card shows: a call dialled, ringing at the other end, or running.
fn on_call(v: &View) -> bool {
    crate::phone::call_card(&v.call)
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum ShellState {
    #[default]
    Off,
    Booting(std::time::Instant),
    Ready,
}

/// What the on-screen keyboard is typing.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Typing {
    Search,
    PlaylistName,
    /// fx-dsp: a new user preset's name, or the shown one's new name.
    PresetName,
    PresetRename,
    /// N-1: a Wi-Fi passphrase (a secret: dots until Show), and a hidden network's name.
    Passphrase,
    NetName,
    /// f-mesh: a message to send, or the radio's new name (messages::Page::compose says which).
    MeshText,
    /// f-radio: a radio preset's name.
    RadioName,
    /// Offline navigation: a place, an address or coordinates.
    Place,
}

/// The longest text the keyboard takes.
const TYPED: usize = 256;

/// Where the Climate profiles (`*.profile`) are, beside the DBC files; oneauto-canup copies them to root's directory.
pub const CLIMATE_DIR: &str = "/var/lib/oneauto/dbc";

/// One settings section: its title and its rows.
pub type Section = (&'static str, &'static [ButtonId]);
/// One settings group: its tile's button, its title and its sections.
pub type Group = (ButtonId, &'static str, &'static [Section]);
/// Settings' groups (the 2026-12 redesign): each a tile on Settings' home, its sections, and each section's rows top
/// to bottom; every setting once. Phones also lists the paired phones (list rows, three a phone, after its own).
/// At 800×480 a section's rows fit without scrolling: none takes more than the page's height under its Back.
pub const GROUPS: [Group; 7] = [
    (ButtonId::CatDisplay, "Display & Home", &[
        ("Brightness & night", &[ButtonId::Night, ButtonId::BrightDay, ButtonId::BrightNight]),
        ("Theme", &[ButtonId::Theme, ButtonId::Scheme]),
        ("Screen", &[ButtonId::Pinned, ButtonId::DisplayMode, ButtonId::TouchCal]),
        ("Units", &[ButtonId::UnitPreset, ButtonId::UnitSpeed, ButtonId::UnitDistance, ButtonId::UnitTemperature]),
        ("More units", &[ButtonId::UnitPressure, ButtonId::UnitEconomy, ButtonId::UnitAltitude, ButtonId::UnitCoords]),
        ("Advanced", &[ButtonId::Backlight, ButtonId::HdmiOff]),
    ]),
    (ButtonId::CatSound, "Sound", &[
        ("Volume", &[ButtonId::Volume, ButtonId::VolStart, ButtonId::VolMax]),
        ("Output and microphone", &[ButtonId::OutCard, ButtonId::MicCard, ButtonId::OutProfile]),
        ("Sound processing", &[ButtonId::Dsp, ButtonId::Equaliser, ButtonId::Speakers, ButtonId::Loudness]),
        ("Music sources", &[ButtonId::Sources]),
        ("Phone calls", &[ButtonId::CallCleanup, ButtonId::MicCalPage]),
        ("Spoken directions", &[ButtonId::SpeechVoice, ButtonId::SpeechVolume]),
    ]),
    (ButtonId::CatPhone, "Phone & Android Auto", &[
        ("Phones", &[ButtonId::PairPhone]),
        ("Wireless", &[ButtonId::Wireless, ButtonId::AfterUnplug]),
        ("Android Auto display", &[ButtonId::Tier, ButtonId::Dpi, ButtonId::AaLayout]),
    ]),
    (ButtonId::CatConnections, "Connections", &[
        ("Wi-Fi internet", &[ButtonId::NetSwitch, ButtonId::Network, ButtonId::Country]),
        ("Hotspot", &[ButtonId::Hotspot]),
        ("Mesh radio", &[ButtonId::MeshShare, ButtonId::Messages]),
        ("Offline maps", &[ButtonId::MapsPage, ButtonId::SpeedAlert, ButtonId::MapLabels, ButtonId::SpeechLanguage]),
        ("Bluetooth", &[ButtonId::BtObd, ButtonId::BleTpms]),
        ("Hobby radio", &[ButtonId::AprsRegion, ButtonId::SondeFreq, ButtonId::TleFile, ButtonId::DrmSwitch]),
    ]),
    (ButtonId::CatVehicle, "Vehicle", &[
        ("Devices and sensors", &[ButtonId::Devices, ButtonId::DriveSensors, ButtonId::ClimateProfile, ButtonId::Controls]),
        ("Drive displays", &[ButtonId::DriveDemo, ButtonId::TestAlert]),
        ("Drive alerts", &[ButtonId::AlertCoolant, ButtonId::AlertBattery, ButtonId::AlertTyre]),
        ("Cameras", &[ButtonId::Camera, ButtonId::DashcamPage, ButtonId::DashEnabled, ButtonId::DashCamera]),
        ("Dashcam recording", &[ButtonId::DashSegment, ButtonId::DashCap, ButtonId::DashG, ButtonId::DashAudio]),
        ("Knob and ring", &[ButtonId::Knob2, ButtonId::KnobMap, ButtonId::RingSwitch, ButtonId::RingBright]),
    ]),
    (ButtonId::CatPower, "Power", &[
        ("After the ignition", &[ButtonId::Grace, ButtonId::Shutdown, ButtonId::Bench]),
        ("Restart or power off", &[ButtonId::Restart, ButtonId::PowerOff, ButtonId::PowerButton]),
        ("Cooling fan", &[ButtonId::FanSwitch, ButtonId::FanOff, ButtonId::FanFull]),
    ]),
    (ButtonId::CatSystem, "System", &[
        ("Software update", &[ButtonId::SoftwareUpdate]),
        ("Date and time", &[ButtonId::TimeZone, ButtonId::UnitTime, ButtonId::UnitDate]),
        ("Performance", &[ButtonId::Performance]),
        ("Diagnostics", &[ButtonId::Diagnostics]),
        ("About", &[ButtonId::About, ButtonId::SupportBundle]),
    ]),
];

/// A group's sections' stops, the first six.
const SECTS: [ButtonId; 6] = [ButtonId::Sect0, ButtonId::Sect1, ButtonId::Sect2, ButtonId::Sect3, ButtonId::Sect4, ButtonId::Sect5];

/// Settings › Display & Home › Units: each unit's row and its field in `units::FIELDS`, and the row's name.
const UNIT_ROWS: [(ButtonId, &str); 9] = [
    (ButtonId::UnitSpeed, "Speed"),
    (ButtonId::UnitDistance, "Distance"),
    (ButtonId::UnitTemperature, "Temperature"),
    (ButtonId::UnitPressure, "Pressure"),
    (ButtonId::UnitEconomy, "Fuel economy"),
    (ButtonId::UnitTime, "Clock"),
    (ButtonId::UnitDate, "Date"),
    (ButtonId::UnitAltitude, "Altitude"),
    (ButtonId::UnitCoords, "Coordinates"),
];

/// The index in `units::FIELDS` of a Units row.
fn unit_field(b: ButtonId) -> Option<usize> {
    UNIT_ROWS.iter().position(|r| r.0 == b)
}

/// Settings' home: its quick toggles.
const QUICK: [ButtonId; 5] = [ButtonId::Night, ButtonId::Wireless, ButtonId::NetSwitch, ButtonId::Dsp, ButtonId::Bench];

/// The grace period's preset chips, in seconds.
const GRACES: [u32; 7] = [0, 30, 60, 120, 300, 900, 1800];

/// Settings' controls (SettingRow.kind in types.slint).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ctl {
    Link = 0,
    Switch = 1,
    Segmented = 2,
    Slider = 3,
    Chips = 4,
    Sheet = 5,
    Cores = 6,
    Schemes = 7,
    Danger = 8,
}

/// The control a setting has: a switch for on or off, segments for two or three choices, a slider for a number, chips
/// for the grace period, a sheet for a longer list, the theme's pickers; else a link to its page or an action.
pub fn kind(b: ButtonId) -> Ctl {
    match b {
        ButtonId::Wireless | ButtonId::NetSwitch | ButtonId::Dsp | ButtonId::Bench | ButtonId::DriveDemo | ButtonId::OutProfile | ButtonId::HdmiOff | ButtonId::CallCleanup | ButtonId::SpeechVoice | ButtonId::SpeedAlert | ButtonId::BleTpms | ButtonId::FanSwitch | ButtonId::Knob2 | ButtonId::RingSwitch | ButtonId::DashEnabled | ButtonId::DashAudio | ButtonId::DrmSwitch => Ctl::Switch,
        ButtonId::Night | ButtonId::AfterUnplug | ButtonId::Shutdown | ButtonId::MeshShare | ButtonId::UnitPreset | ButtonId::Performance => Ctl::Segmented,
        b if unit_field(b).is_some() => Ctl::Sheet,
        ButtonId::Volume | ButtonId::VolStart | ButtonId::VolMax | ButtonId::BrightDay | ButtonId::BrightNight | ButtonId::Loudness | ButtonId::SpeechVolume | ButtonId::AlertCoolant | ButtonId::AlertBattery | ButtonId::AlertTyre | ButtonId::FanOff | ButtonId::FanFull | ButtonId::RingBright => Ctl::Slider,
        ButtonId::Grace => Ctl::Chips,
        ButtonId::DisplayMode | ButtonId::Tier | ButtonId::Dpi | ButtonId::AaLayout | ButtonId::TimeZone | ButtonId::OutCard | ButtonId::MicCard | ButtonId::Pinned | ButtonId::Backlight | ButtonId::PowerButton | ButtonId::Hotspot | ButtonId::Country | ButtonId::KnobMap | ButtonId::ClimateProfile | ButtonId::DashCamera | ButtonId::DashSegment | ButtonId::DashCap | ButtonId::DashG | ButtonId::AprsRegion | ButtonId::SondeFreq | ButtonId::TleFile => Ctl::Sheet,
        ButtonId::Theme => Ctl::Cores,
        ButtonId::Scheme => Ctl::Schemes,
        ButtonId::Restart | ButtonId::PowerOff => Ctl::Danger,
        _ => Ctl::Link,
    }
}

/// The header's name for a power button pin (docs/user/pi4-pin-plan.md).
fn button_pin(p: u8) -> String {
    format!("GPIO {p} (pin {})", match p { 5 => 29, 19 => 35, _ => 40 })
}

/// The group Settings shows (its home's last one too), and the rows of its section shown.
fn group(v: &View) -> &'static (ButtonId, &'static str, &'static [(&'static str, &'static [ButtonId])]) {
    &GROUPS[v.category.min(GROUPS.len() - 1)]
}

fn page_rows(v: &View) -> &'static [ButtonId] {
    let sections = group(v).2;
    sections[v.section.min(sections.len() - 1)].1
}

/// A group's page shows its section's rows: beside the sections, or at 800×480 once one is opened.
fn rows_shown(v: &View) -> bool {
    v.group_open && (!v.narrow || v.section_open)
}

/// The Phones section is shown: the paired phones' cards follow its rows.
fn phones_shown(v: &View) -> bool {
    rows_shown(v) && page_rows(v) == [ButtonId::PairPhone]
}

/// pre2: the output has the External DSP profile (the audio line says so, or the chosen card has it).
fn external(v: &View) -> bool {
    let s = &v.settings;
    v.audio.0.ends_with(crate::audio::out::TO_EXTERNAL) || s.audio_out.strip_prefix("card:").is_some_and(|id| s.external_dsp.iter().any(|c| c == id))
}

/// Why OneAuto's DSP is unavailable: the seam's reason, or the External DSP profile.
fn dsp_off(v: &View) -> Option<&str> {
    v.dsp_unavailable.as_deref().or(external(v).then_some("Off with the External DSP profile: the amplifier does all the processing"))
}

/// The card the sound plays on now, by name, from the audio line.
fn playing_card(v: &View) -> Option<&str> {
    v.audio.0.strip_prefix("audio: ").and_then(|r| r.split(" (").next()).filter(|n| !n.is_empty())
}

/// The group a button is the tile of, if it is one.
fn category_of(b: ButtonId) -> Option<usize> {
    GROUPS.iter().position(|g| g.0 == b)
}

/// The section a button is the stop of, in the group shown.
fn section_of(v: &View, b: ButtonId) -> Option<usize> {
    SECTS.iter().position(|&x| x == b).filter(|&i| i < group(v).2.len())
}

/// The dashcam's camera choices: its id as the setting keeps it, its name and its note. Automatic first, then the CSI
/// camera (noted when none is on the ribbon), each USB camera, the test pattern, and the setting's own if it is none of
/// these (a camera unplugged since).
fn dash_cameras(v: &View) -> Vec<(String, String, String)> {
    use oneauto_camera::{AUTO, CSI, TEST};
    let mut list = vec![
        (AUTO.to_string(), "Automatic".to_string(), "the CSI camera if there is one, else the first USB camera".to_string()),
        (CSI.to_string(), "CSI camera".to_string(), if v.csi { "Raspberry Pi camera on the ribbon cable: found".into() } else { "Raspberry Pi camera on the ribbon cable: none found (see the dashcam guide)".into() }),
    ];
    list.extend(v.cameras.iter().map(|(p, n)| (p.clone(), n.clone(), p.clone())));
    list.push((TEST.to_string(), "Test pattern".to_string(), "the simulator".to_string()));
    let now = &v.settings.dashcam.camera;
    if !list.iter().any(|c| c.0 == *now) {
        list.push((now.clone(), now.clone(), "not plugged in".into()));
    }
    list
}

type Choices = (Vec<(String, String)>, Option<usize>);
/// A setting's choices as its control or its sheet lists them (name and note) and the one now, in the order `change`
/// steps through them: a choice picked is `change` by the steps between.
fn choices(v: &View, b: ButtonId) -> Option<Choices> {
    let s = &v.settings;
    let of = |list: &[&str], now: &str, name: &dyn Fn(&str) -> (String, String)| (list.iter().map(|x| name(x)).collect(), list.iter().position(|x| *x == now));
    let plain = |x: &str| (x.to_string(), String::new());
    let named = |pairs: &'static [(&'static str, &'static str, &'static str)]| move |x: &str| pairs.iter().find(|p| p.0 == x).map_or((x.to_string(), String::new()), |p| (p.1.to_string(), p.2.to_string()));
    Some(match b {
        ButtonId::DisplayMode => {
            let modes: Vec<&str> = std::iter::once("auto").chain(v.modes.iter().map(String::as_str)).collect();
            of(&modes, &s.display_mode, &|m| if m == "auto" { ("Automatic".into(), "The screen's own best mode".into()) } else { (m.replace('x', " × "), "60 Hz".into()) })
        }
        ButtonId::Tier => of(&TIERS, &s.video_tier, &named(&[("auto", "Automatic", "Recommended"), ("480p", "480p", "Smallest, for slow links"), ("720p", "720p", "Sharp on screens up to 7 inches"), ("1080p", "1080p", "Sharpest; needs a 1080p screen")])),
        ButtonId::Dpi => {
            let dpis: Vec<String> = (120..=240).step_by(10).map(|d: u32| d.to_string()).collect();
            of(&dpis.iter().map(String::as_str).collect::<Vec<_>>(), &s.dpi.to_string(), &plain)
        }
        ButtonId::AaLayout => {
            // LayoutMode::ALL's order: Shell, Full, Split, Strip.
            let names = [("In the main UI", "Inside OneAuto's rail and status bar"), ("Full screen", "The whole screen"), ("Split", "A side panel at the right"), ("Strip", "A strip along the foot")];
            (names.iter().map(|n| (n.0.to_string(), n.1.to_string())).collect(), LayoutMode::ALL.iter().position(|&m| m == s.aa_layout))
        }
        // The city, its region under it.
        ButtonId::TimeZone => of(&crate::clock::ZONES.map(|z| z.0), &s.time_zone, &|z| z.split_once('/').map_or((z.to_string(), String::new()), |(r, c)| (c.replace('_', " "), r.to_string()))),
        ButtonId::OutCard | ButtonId::MicCard => {
            let mic = b == ButtonId::MicCard;
            let now = if mic { &s.mic } else { &s.audio_out };
            let list = sound::role_choices(&v.cards, now, mic);
            let name = |c: &str| match c.strip_prefix("card:") {
                None => ("Automatic".to_string(), String::new()),
                Some(id) => v.cards.iter().find(|k| k.id == id).map_or((id.to_string(), "not plugged in".into()), |k| (k.name.clone(), id.to_string())),
            };
            of(&list.iter().map(String::as_str).collect::<Vec<_>>(), now, &name)
        }
        ButtonId::Pinned => {
            let pins: Vec<&apps::AppInfo> = apps::listed(v.phone, &v.wireless).into_iter().filter(|a| a.pinnable).collect();
            (pins.iter().map(|a| (a.name.to_string(), String::new())).collect(), pins.iter().position(|a| a.id == s.pinned))
        }
        ButtonId::Backlight => of(&crate::power::backlight::OUTPUTS, &s.backlight, &named(&[("software", "Software dim", "Black over the picture"), ("pwm", "PWM on GPIO 18", "Needs a backlight wired to GPIO 18")])),
        ButtonId::MapLabels => of(&crate::settings::LABEL_LANGUAGE, &s.map.label_language, &named(&[("auto", "Automatic", "The local script where the map can draw it, else English"), ("local", "Local names", "Kannada, Hindi, Tamil, Telugu or Bengali where the map has them"), ("english", "English", "English names where the map has them")])),
        ButtonId::SpeechLanguage => of(&crate::settings::SPEECH_LANGUAGE, &s.speech.language, &named(&[("en", "English", "Turn left, in 500 metres"), ("hi", "Hindi", "हिन्दी"), ("kn", "Kannada", "ಕನ್ನಡ"), ("ta", "Tamil", "தமிழ்"), ("te", "Telugu", "తెలుగు")])),
        ButtonId::PowerButton => {
            let pins = s.drive.button_choices();
            (pins.iter().map(|&p| if p == 0 { ("Off".to_string(), String::new()) } else { (button_pin(p), "momentary switch to GND".to_string()) }).collect(), pins.iter().position(|&p| p == s.drive.pin_button))
        }
        ButtonId::Hotspot => of(&crate::settings::HOTSPOT_PASSWORD, &s.hotspot_password, &named(&[("forget", "New after Forget", "Paired phones get the new one by themselves"), ("start", "New at every start", "A forgotten phone can never join again")])),
        ButtonId::Country => of(&COUNTRIES, &s.wifi_country, &plain),
        ButtonId::KnobMap => {
            let names: Vec<&str> = crate::parts::KNOB_MAPS.iter().map(|m| m.0).collect();
            (crate::parts::KNOB_MAPS.iter().map(|m| (m.1.to_string(), m.2.to_string())).collect(), names.iter().position(|n| *n == s.parts.knob_map))
        }
        ButtonId::ClimateProfile => {
            let list: Vec<&str> = std::iter::once("").chain(v.profiles.iter().map(String::as_str)).collect();
            of(&list, &s.parts.climate, &|x| if x.is_empty() { ("None".to_string(), "no Climate page".to_string()) } else { (x.to_string(), "a profile in dbc/ on the data partition".to_string()) })
        }
        ButtonId::AprsRegion | ButtonId::SondeFreq | ButtonId::TleFile => return hobby::setting_choices(b, s, &v.hobby.files),
        ButtonId::Night => of(&crate::settings::NIGHT_MODES, &s.night_mode, &named(&[("auto", "Auto", "follows the lights"), ("day", "Day", "always light"), ("night", "Night", "always dark")])),
        ButtonId::AfterUnplug => of(&crate::settings::AFTER_UNPLUG, &s.after_unplug, &named(&[("wait", "Wait for Connect", ""), ("reconnect", "Reconnect wirelessly", "")])),
        ButtonId::Shutdown => of(&SHUTDOWNS, &s.shutdown, &named(&[("poweroff", "Power off", ""), ("stay", "Stay on, dimmed", "")])),
        ButtonId::MeshShare => of(&crate::settings::MESH_SHARE, &s.mesh_share, &named(&[("off", "Off", ""), ("request", "When asked", ""), ("periodic", "Every few minutes", "")])),
        ButtonId::Performance => of(&crate::performance::MODES, &s.performance, &named(&[("off", "Off", "The scheduler decides"), ("dedicated", "Dedicated core", "Video and audio get core 3")])),
        ButtonId::UnitPreset => of(&crate::units::PRESET_KEYS, &s.units.preset, &|k| (crate::units::label("preset", k).0.to_string(), String::new())),
        b if let Some(i) = unit_field(b) => {
            let (field, keys) = crate::units::FIELDS[i];
            of(keys, s.units().keys()[i], &|k| {
                let (name, note) = crate::units::label(field, k);
                (name.to_string(), note.to_string())
            })
        }
        ButtonId::DashCamera => {
            let list = dash_cameras(v);
            (list.iter().map(|c| (c.1.clone(), c.2.clone())).collect(), list.iter().position(|c| c.0 == s.dashcam.camera))
        }
        ButtonId::DashSegment => (oneauto_dashcam::SEGMENTS.iter().map(|&x| (dashcam::span(x), String::new())).collect(), oneauto_dashcam::SEGMENTS.iter().position(|&x| x == s.dashcam.segment_s)),
        ButtonId::DashCap => (oneauto_dashcam::CAPS.iter().map(|&x| (format!("{x} GB"), String::new())).collect(), oneauto_dashcam::CAPS.iter().position(|&x| x == s.dashcam.cap_gb)),
        ButtonId::DashG => {
            let (lo, hi) = oneauto_dashcam::INCIDENT;
            let note = |t: u32| if t == lo { "most sensitive: even a hard kerb or pothole" } else if t == hi { "least sensitive: only a serious crash" } else if t == 25 { "default" } else { "" };
            ((lo..=hi).step_by(5).map(|t| (format!("{:.1} G", f64::from(t) / 10.0), note(t).to_string())).collect(), s.dashcam.incident_tenths.checked_sub(lo).filter(|d| d % 5 == 0).map(|d| (d / 5) as usize))
        }
        ButtonId::Grace => (GRACES.iter().map(|g| (format!("{}:{:02}", g / 60, g % 60), String::new())).collect(), GRACES.iter().position(|&g| g == s.grace_s)),
        ButtonId::Theme => (theme::CORES.iter().map(|c| (c.0.to_string(), c.1.to_string())).collect(), crate::settings::CORES.iter().position(|&c| c == s.core)),
        ButtonId::Scheme => (theme::SCHEMES.iter().map(|c| (c.name.to_string(), if c.light { "light, for sun" } else { "dark" }.to_string())).collect(), crate::settings::SCHEMES.iter().position(|&c| c == s.scheme)),
        _ => return None,
    })
}

/// The change a step `by` (-1 or 1) of setting `b` asks for, from what the page shows.
fn change(v: &View, b: ButtonId, by: i32) -> Option<SettingChange> {
    let s = &v.settings;
    // A value not offered (a mode this display lacks) counts as "auto", the first.
    let next = |options: &[&str], now: &str| {
        let i = options.iter().position(|&o| o == now).unwrap_or(0) as i32;
        options[(i + by).rem_euclid(options.len() as i32) as usize].to_string()
    };
    Some(match b {
        ButtonId::DisplayMode => {
            let modes: Vec<&str> = std::iter::once("auto").chain(v.modes.iter().map(String::as_str)).collect();
            SettingChange::DisplayMode(next(&modes, &s.display_mode))
        }
        ButtonId::Tier => SettingChange::Tier(next(&TIERS, &s.video_tier)),
        // pre2: each role steps through automatic and the cards that can do it; the profile is the chosen card's.
        ButtonId::OutCard | ButtonId::MicCard => {
            let mic = b == ButtonId::MicCard;
            let choices = sound::role_choices(&v.cards, if mic { &s.mic } else { &s.audio_out }, mic);
            let choice = next(&choices.iter().map(String::as_str).collect::<Vec<_>>(), if mic { &s.mic } else { &s.audio_out });
            if mic { SettingChange::Mic(choice) } else { SettingChange::AudioOut(choice) }
        }
        ButtonId::OutProfile => {
            let id = s.audio_out.strip_prefix("card:")?;
            SettingChange::ExternalDsp(id.into(), !s.external_dsp.iter().any(|c| c == id))
        }
        ButtonId::VolStart => SettingChange::VolumeStartStep(5 * by),
        ButtonId::VolMax => SettingChange::VolumeMaxStep(5 * by),
        ButtonId::Dpi => SettingChange::DpiStep(10 * by),
        ButtonId::Volume => SettingChange::VolumeStep(5 * by),
        ButtonId::Night => SettingChange::NightMode(next(&crate::settings::NIGHT_MODES, &s.night_mode)),
        ButtonId::Bench => SettingChange::Bench(!v.bench),
        ButtonId::HdmiOff => SettingChange::Screen(oneauto_screen::Change::HdmiOffWithIgnition(!s.screen.hdmi_off_with_ignition)),
        ButtonId::Wireless => SettingChange::Wireless(!s.wireless),
        ButtonId::Country => SettingChange::Country(next(&COUNTRIES, &s.wifi_country)),
        ButtonId::NetSwitch => SettingChange::WifiInternet(!s.wifi_internet),
        ButtonId::CallCleanup => SettingChange::CallCleanup(!s.call_cleanup),
        ButtonId::SpeechVoice => SettingChange::SpeechVoice(!s.speech.voice),
        ButtonId::SpeedAlert => SettingChange::SpeedAlert(!s.navigation.speed_alert),
        b @ (ButtonId::BleTpms | ButtonId::FanSwitch | ButtonId::FanOff | ButtonId::FanFull | ButtonId::Knob2 | ButtonId::KnobMap | ButtonId::RingSwitch | ButtonId::RingBright | ButtonId::ClimateProfile) => return parts::change(b, s, by, &v.profiles),
        ButtonId::SpeechVolume => SettingChange::SpeechVolumeStep(5 * by),
        ButtonId::Theme => SettingChange::Core(next(&crate::settings::CORES, &s.core)),
        ButtonId::Scheme => SettingChange::Scheme(next(&crate::settings::SCHEMES, &s.scheme)),
        ButtonId::MeshShare => SettingChange::MeshShare(next(&crate::settings::MESH_SHARE, &s.mesh_share)),
        ButtonId::AprsRegion | ButtonId::SondeFreq | ButtonId::TleFile | ButtonId::DrmSwitch => return hobby::setting_step(b, s, &v.hobby.files, by),
        ButtonId::Performance => SettingChange::Performance(next(&crate::performance::MODES, &s.performance)),
        ButtonId::UnitPreset => SettingChange::UnitPreset(next(&crate::units::PRESET_KEYS, &s.units.preset)),
        b if let Some(i) = unit_field(b) => SettingChange::Unit(crate::units::FIELDS[i].0, next(crate::units::FIELDS[i].1, s.units().keys()[i])),
        ButtonId::BrightDay => SettingChange::BrightnessStep { night: false, by: 5 * by },
        ButtonId::BrightNight => SettingChange::BrightnessStep { night: true, by: 5 * by },
        ButtonId::Backlight => SettingChange::Backlight(next(&crate::power::backlight::OUTPUTS, &s.backlight)),
        ButtonId::DashEnabled => SettingChange::Dashcam(oneauto_dashcam::Change::Enabled(!s.dashcam.enabled)),
        ButtonId::DashAudio => SettingChange::Dashcam(oneauto_dashcam::Change::Audio(!s.dashcam.audio)),
        ButtonId::DashCamera => {
            let ids: Vec<String> = dash_cameras(v).into_iter().map(|c| c.0).collect();
            let i = ids.iter().position(|c| *c == s.dashcam.camera).unwrap_or(0) as i32;
            SettingChange::Dashcam(oneauto_dashcam::Change::Camera(ids[(i + by).rem_euclid(ids.len() as i32) as usize].clone()))
        }
        ButtonId::DashSegment => SettingChange::Dashcam(oneauto_dashcam::Change::SegmentStep(by)),
        ButtonId::DashCap => SettingChange::Dashcam(oneauto_dashcam::Change::CapStep(by)),
        ButtonId::DashG => SettingChange::Dashcam(oneauto_dashcam::Change::IncidentStep(by)),
        ButtonId::Grace => SettingChange::GraceStep(30 * by),
        ButtonId::PowerButton => SettingChange::Drive(DriveChange::PinStep(5, by)),
        ButtonId::Shutdown => SettingChange::Shutdown(next(&SHUTDOWNS, &s.shutdown)),
        ButtonId::AfterUnplug => SettingChange::AfterUnplug(next(&crate::settings::AFTER_UNPLUG, &s.after_unplug)),
        ButtonId::Hotspot => SettingChange::HotspotPassword(next(&crate::settings::HOTSPOT_PASSWORD, &s.hotspot_password)),
        ButtonId::MapLabels => SettingChange::MapLabelLanguage(next(&crate::settings::LABEL_LANGUAGE, &s.map.label_language)),
        ButtonId::SpeechLanguage => SettingChange::SpeechLanguage(next(&crate::settings::SPEECH_LANGUAGE, &s.speech.language)),
        ButtonId::TimeZone => SettingChange::TimeZone(next(&crate::clock::ZONES.map(|z| z.0), &s.time_zone)),
        ButtonId::ConnectAtStart => SettingChange::VehicleConnectAtStart(!s.vehicle_connect_at_start),
        ButtonId::DriveDemo => SettingChange::Drive(DriveChange::Demo(!s.drive.demo)),
        ButtonId::AlertCoolant => SettingChange::Drive(DriveChange::CoolantStep(s.units().temp_step(s.drive.coolant_c as i32, by))),
        ButtonId::AlertBattery => SettingChange::Drive(DriveChange::BatteryStep(by)),
        ButtonId::AlertTyre => SettingChange::Drive(DriveChange::TyreStep(s.units().press_step(s.drive.tyre_low_kpa as i32, by))),
        ButtonId::AaLayout => {
            let i = LayoutMode::ALL.iter().position(|&m| m == s.aa_layout).unwrap_or(0) as i32;
            SettingChange::AaLayout(LayoutMode::ALL[(i + by).rem_euclid(LayoutMode::ALL.len() as i32) as usize])
        }
        ButtonId::Dsp | ButtonId::Loudness if dsp_off(v).is_some() => return None,
        ButtonId::Dsp => SettingChange::Dsp(DspCmd::On(!s.dsp.on)),
        ButtonId::Loudness if !s.dsp.on => return None,
        ButtonId::Loudness => SettingChange::Dsp(sound::loudness_step(&s.dsp, by)),
        ButtonId::Preset => SettingChange::Dsp(DspCmd::Preset(sound::next_preset(&s.dsp, by))),
        ButtonId::EqType => return sound::next_kind(&s.dsp, v.eq_band, by).map(SettingChange::Dsp),
        ButtonId::Pinned => {
            let ids: Vec<&str> = apps::listed(v.phone, &v.wireless).iter().filter(|a| a.pinnable).map(|a| a.id).collect();
            SettingChange::Pinned(next(&ids, &s.pinned))
        }
        _ => return None,
    })
}

/// A drive alert's slider let go at `f` (0 to 1 along its range): the value there, on the step grid of the stored unit
/// (1 C, 0.1 V, 5 kPa), as an absolute value (the view lags the hub, so a step from the view's value could be wrong). The
/// tap steps are unchanged.
pub fn alert_slide(b: ButtonId, f: f32) -> Option<DriveChange> {
    use crate::settings::{BATTERY_LOW_DV, COOLANT_C, TYRE_LOW_KPA};
    let at = |(lo, hi): (u32, u32), grid: u32| {
        let raw = lo as f32 + f.clamp(0.0, 1.0) * (hi - lo) as f32;
        ((raw / grid as f32).round() as u32 * grid).clamp(lo, hi)
    };
    Some(match b {
        ButtonId::AlertCoolant => DriveChange::CoolantTo(at(COOLANT_C, 1)),
        ButtonId::AlertBattery => DriveChange::BatteryTo(at(BATTERY_LOW_DV, 1)),
        ButtonId::AlertTyre => DriveChange::TyreTo(at(TYRE_LOW_KPA, 5)),
        _ => return None,
    })
}

/// The change a Settings slider dragged to `f` (0 to 1 along its track, the value in percent) asks for, in steps of 5 %
/// from the start of the range; brightness follows the finger, a volume applies when it is let go (`last`). `asked` is
/// the value last asked for in this drag: the view lags the hub, so a drag's next step starts from it, not from the view.
fn slide_change(v: &View, b: ButtonId, f: f32, last: bool, asked: &std::cell::Cell<Option<(ButtonId, u32)>>) -> Option<SettingChange> {
    let s = &v.settings;
    if let Some(c) = alert_slide(b, f).filter(|_| last) {
        return Some(SettingChange::Drive(c));
    }
    let target = ((f.clamp(0.0, 1.0) * 20.0).round() * 5.0) as i32;
    let now = |shown: u32| asked.get().filter(|a| a.0 == b).map_or(shown, |a| a.1) as i32;
    let (c, from): (fn(i32) -> SettingChange, i32) = match b {
        ButtonId::BrightDay => (|by| SettingChange::BrightnessStep { night: false, by }, now(s.brightness_day)),
        ButtonId::BrightNight => (|by| SettingChange::BrightnessStep { night: true, by }, now(s.brightness_night)),
        ButtonId::Volume if last => (SettingChange::VolumeStep, now(s.volume)),
        ButtonId::VolStart if last => (SettingChange::VolumeStartStep, now(s.volume_start)),
        ButtonId::VolMax if last => (SettingChange::VolumeMaxStep, now(s.volume_max)),
        ButtonId::SpeechVolume if last => (SettingChange::SpeechVolumeStep, now(s.speech.volume)),
        _ => return None,
    };
    asked.set((!last).then_some((b, target.clamp(crate::power::backlight::MIN_LEVEL as i32, 100) as u32)));
    (target != from).then(|| c(target - from))
}

/// pre2: Settings › Sound › Output and microphone, shown (its cards read again).
fn open_audio(v: &mut View) {
    v.category = category_of(ButtonId::CatSound).unwrap_or(0);
    v.section = GROUPS[v.category].2.iter().position(|s| s.1.contains(&ButtonId::OutCard)).unwrap_or(0);
    (v.group_open, v.section_open, v.audio_page, v.cards_at) = (true, true, true, None);
}

/// Choice `k` of setting `b` picked (a segment, a chip, a core, a scheme, a sheet's line): the change that gets there.
fn pick(v: &View, b: ButtonId, k: usize) -> Option<SettingChange> {
    if b == ButtonId::Grace {
        return GRACES.get(k).map(|&g| SettingChange::GraceStep(g as i32 - v.settings.grace_s as i32));
    }
    let (list, now) = choices(v, b)?;
    (k < list.len()).then(|| change(v, b, k as i32 - now.unwrap_or(0) as i32)).flatten()
}

/// One settings row as the page shows it: its name and value, the note on when a change takes effect, whether it is
/// a number (minus and plus) and whether it opens a page.
fn setting_row(v: &View, id: ButtonId) -> SettingRow {
    let reconnect = "applies when the phone reconnects"; // R39
    let restart = "applies after restart"; // R126: the AP is set up at boot
    let row = |text: String, note: &str, numeric| SettingRow { id, text: text.into(), note: note.into(), numeric, ..Default::default() };
    let link = |text: &str, note: &str| SettingRow { link: true, ..row(text.into(), note, false) };
    let s = &v.settings;
    let on = |b: bool| if b { "on" } else { "off" };
    match id {
        ButtonId::DisplayMode => row(format!("Display: {}", s.display_mode), "applies when you leave this page", false),
        ButtonId::Tier => row(format!("Video: {}", s.video_tier), reconnect, false),
        ButtonId::Dpi => row(format!("DPI: {}", s.dpi), reconnect, true),
        // pre2: the External DSP profile's limits, where the volume is set.
        ButtonId::Volume if !s.external_dsp.is_empty() => row(format!("Volume: {}", s.volume), &format!("External DSP: at most {} %, {} % at each start", s.volume_max, s.volume_start.min(s.volume_max)), true),
        ButtonId::Volume => row(format!("Volume: {}", s.volume), "", true),
        ButtonId::Night => row(format!("Night mode: {}", s.night_mode), "darker colours and the night brightness", false),
        ButtonId::Bench => row(format!("Bench mode: {}", on(v.bench)), "resets at boot", false),
        ButtonId::HdmiOff => row(format!("Turn the screen off with the ignition: {}", on(s.screen.hdmi_off_with_ignition)), "an HDMI monitor with DDC/CI or CEC, added under Devices", false),
        // The cards are read only while its page is open: the card playing, else the choice.
        ButtonId::AudioOut => {
            let out = match (playing_card(v), s.audio_out.strip_prefix("card:")) {
                (Some(n), _) => format!("now on {n}"),
                (None, Some(id)) => format!("chosen: {id}"),
                (None, None) => "automatic".into(),
            };
            link("Output and microphone", &format!("Output {out} · profile, volume limits, microphone"))
        }
        ButtonId::OutCard | ButtonId::MicCard => {
            let mic = id == ButtonId::MicCard;
            let (text, note) = sound::role_row(&v.cards, if mic { &s.mic } else { &s.audio_out }, mic, if mic { None } else { playing_card(v) });
            row(text, &note, false)
        }
        ButtonId::OutProfile => match s.audio_out.strip_prefix("card:") {
            Some(id) if s.external_dsp.iter().any(|c| c == id) => row("Profile: External DSP".into(), "48 kHz to the amplifier, OneAuto's DSP off, the volume limits below", false),
            Some(_) => row("Profile: This unit's DAC".into(), "Bit-perfect where the card takes the music's rate", false),
            None => SettingRow { disabled: true, ..row("Profile: This unit's DAC".into(), "Choose an output card above to set its profile", false) },
        },
        ButtonId::VolStart => row(format!("Volume at start-up: {} %", s.volume_start), "External DSP: set at each start, never above the highest", true),
        ButtonId::VolMax => row(format!("Highest volume: {} %", s.volume_max), "External DSP: the volume stops here", true),
        ButtonId::Wireless => row(format!("Wireless: {}", on(s.wireless)), restart, false),
        ButtonId::Country => row(format!("Wi-Fi country: {}", s.wifi_country), "the hotspot's after restart", false),
        // N-1: the Network page's link and its switch.
        ButtonId::Network => {
            let (line, _) = network::line(&v.net);
            link("Network", if s.wifi_internet { &line } else { "Wi-Fi internet: off" })
        }
        ButtonId::NetSwitch => row(format!("Wi-Fi internet: {}", on(s.wifi_internet)), "", false),
        ButtonId::CallCleanup => row(format!("Call clean-up: {}", on(s.call_cleanup)), "echo and noise removed from your voice on calls", false),
        ButtonId::SpeechVoice => row(format!("Voice prompts: {}", on(s.speech.voice)), "offline turn-by-turn directions, spoken over the music", false),
        ButtonId::SpeedAlert => row(format!("Speed limit alert: {}", on(s.navigation.speed_alert)), "says the limit once when you go over it", false),
        b if let Some((text, note, linkish)) = parts::settings_text(b, s) => match b {
            ButtonId::BtObd => link(&text, note),
            ButtonId::FanOff | ButtonId::FanFull | ButtonId::RingBright => row(text, note, true),
            _ => {
                let _ = linkish;
                row(text, note, false)
            }
        },
        ButtonId::SpeechVolume => row(format!("Voice volume: {} %", s.speech.volume), "", true),
        ButtonId::Theme => row(format!("Layout: {}", theme::CORES[theme::index(&crate::settings::CORES, &s.core)].0), "the shape of every screen", false),
        ButtonId::Scheme => row(format!("Colours: {}", theme::SCHEMES[theme::index(&crate::settings::SCHEMES, &s.scheme)].name), "any colour scheme works with any layout", false),
        ButtonId::TouchCal => link("Touch calibration", "four crosses to touch, for a screen that misreads"),
        ButtonId::Camera => link("Reverse camera", "its picture now; set it up under Devices"),
        ButtonId::DashcamPage => link("Dashcam", "clips, free space, Save incident now"),
        ButtonId::DashEnabled => row(format!("Record with the ignition: {}", on(s.dashcam.enabled)), "needs a USB drive or SSD named OneAutoCam", false),
        ButtonId::DashCamera => row(format!("Dashcam camera: {}", dash_cameras(v).iter().find(|c| c.0 == s.dashcam.camera).map_or(s.dashcam.camera.clone(), |c| c.1.clone())), "", false),
        ButtonId::DashSegment => row(format!("Clip length: {}", dashcam::span(s.dashcam.segment_s)), "a power cut costs about the last second", false),
        ButtonId::DashCap => row(format!("Storage cap: {} GB", s.dashcam.cap_gb), "the oldest unprotected clips go first", false),
        ButtonId::DashG => row(format!("Incident sensitivity: {:.1} G", s.dashcam.incident_g()), "an impact over this protects the clip", false),
        ButtonId::DashAudio => row(format!("Record sound: {}", on(s.dashcam.audio)), "off by default: the microphone chosen under Sound; check the law where you drive", false),
        ButtonId::MeshShare => row(format!("Share my position: {}", s.mesh_share), "with the mesh radio's other units", false),
        ButtonId::Messages => link("Messages", "the off-grid mesh messenger"),
        ButtonId::AprsRegion | ButtonId::SondeFreq | ButtonId::TleFile | ButtonId::DrmSwitch => {
            let (text, note) = hobby::setting_text(id, s);
            row(text, &note, false)
        }
        ButtonId::MapsPage => link("Maps", "installed map packs, check their files"),
        ButtonId::MicCalPage => link("Calibrate microphone", "tap and talk for 8 seconds: evens out a dull or boomy microphone on calls"),
        ButtonId::MapLabels => row(format!("Map label language: {}", match s.map.label_language.as_str() { "local" => "local", "english" => "English", _ => "automatic" }), "the names the map's labels show; applies to new tiles", false),
        ButtonId::SpeechLanguage => row(format!("Spoken directions language: {}", match s.speech.language.as_str() { "hi" => "Hindi", "kn" => "Kannada", "ta" => "Tamil", "te" => "Telugu", _ => "English" }), "the language of the voice prompts; the screen stays in English", false),
        ButtonId::SoftwareUpdate => link("Software update", v.update_notice.as_deref().unwrap_or("check for and install a new version")),
        ButtonId::SupportBundle => link("Save a support bundle", "logs and versions to the card, for a bug report"),
        ButtonId::BrightDay => row(format!("Brightness by day: {} %", s.brightness_day), "", true),
        ButtonId::BrightNight => row(format!("Brightness by night: {} %", s.brightness_night), "", true),
        // The output the brightness goes to (power::backlight): the power thread opens the new one at its next tick.
        ButtonId::Backlight => row(
            format!("Backlight: {}", if s.backlight == "pwm" { "PWM on GPIO 18" } else { "software dim" }),
            "PWM needs a backlight on GPIO 18",
            false,
        ),
        ButtonId::Grace => row(format!("Grace period: {}:{:02}", s.grace_s / 60, s.grace_s % 60), "from ignition off to the end", true),
        ButtonId::Shutdown => row(format!("At its end: {}", if s.shutdown == "stay" { "stay on, dimmed" } else { "power off" }), "low voltage always powers off", false),
        ButtonId::PowerButton => row(
            format!("Power button: {}", if s.drive.pin_button == 0 { "off".to_string() } else { button_pin(s.drive.pin_button) }),
            "tap: screen off or on; hold 2 s: power off; wiring in docs/user/power-button-wiring.md",
            false,
        ),
        ButtonId::TimeZone => row(format!("Time zone: {}", s.time_zone), "", false),
        ButtonId::ConnectAtStart => row(format!("Connect at start: {}", on(s.vehicle_connect_at_start)), "OBD-II from boot, not when Vehicle opens", false),
        ButtonId::Pinned => row(format!("Pinned app: {}", apps::pinned(&s.pinned, v.phone, &v.wireless).name), "the rail's fifth key", false),
        // At once, the stream scaled; the phone lays out for the region from its next connection (settings::session_config).
        ButtonId::AaLayout => {
            let name = match s.aa_layout {
                LayoutMode::Shell => "in the main UI",
                LayoutMode::Full => "full screen",
                LayoutMode::Split => "split",
                LayoutMode::Strip => "strip",
            };
            row(format!("Android Auto layout: {name}"), "the phone fits it when it reconnects", false)
        }
        ButtonId::PairPhone => link("Pair phone", "for wireless Android Auto"),
        ButtonId::Phones => link("Paired phones", "choose or forget a phone"),
        ButtonId::AfterUnplug => row(
            format!("After unplugging: {}", if s.after_unplug == "reconnect" { "reconnect wirelessly" } else { "wait for Connect" }),
            "the cable's phone, until you connect it",
            false,
        ),
        // Security audit M1: whether a forgotten phone could still join the car's hotspot, until the next start.
        ButtonId::Hotspot if s.hotspot_password == "start" => row("Hotspot password: new at every start".into(), restart, false),
        ButtonId::Hotspot => row("Hotspot password: new after Forget".into(), "paired phones get the new one by themselves", false),
        ButtonId::Sources => link("Music sources", "the card and USB drives"),
        // fx-dsp: forced off by the output: dimmed, with the reason.
        ButtonId::Dsp | ButtonId::Loudness if let Some(why) = dsp_off(v) => {
            let text = if id == ButtonId::Dsp { "Sound processing: unavailable".into() } else { sound::loudness_label(&s.dsp) };
            SettingRow { disabled: true, ..row(text, why, false) }
        }
        // w1-dsp: the consequence, as the maintainer asked: off is the bit-perfect path, and nothing of the DSP exists.
        ButtonId::Dsp => {
            let note = if s.dsp.on { "On: equaliser, speakers and loudness apply; not bit-perfect" } else { "Off keeps the output bit-perfect" };
            row(format!("Sound processing: {}", on(s.dsp.on)), note, false)
        }
        ButtonId::Equaliser => link("Equaliser", &format!("preset: {}", s.dsp.preset_label())),
        ButtonId::Speakers => link("Speakers", "level, distance, high-pass and low-pass"),
        // O-9: only with the DSP on; its value is the reference level, the volume where the system plays normally.
        ButtonId::Loudness if !s.dsp.on => SettingRow { disabled: true, ..row(sound::loudness_label(&s.dsp), "needs sound processing on", false) },
        ButtonId::Loudness => row(sound::loudness_label(&s.dsp), sound::loudness_note(&s.dsp), false),
        ButtonId::Preset => row(format!("Preset: {}", s.dsp.preset_label()), if s.dsp.on { "" } else { "Sound processing is off" }, false),
        ButtonId::Diagnostics => link("Diagnostics", "health, logs and versions"),
        ButtonId::Controls => link("Controls", "keys, remotes, knobs and the steering wheel's buttons"),
        ButtonId::DriveDisplays => link("Drive displays", "demo drive, alerts, sensors and tyres"),
        ButtonId::Devices => link("Devices", "detect and add the OBD adapter, sensors, clock, inputs and knob"),
        ButtonId::DriveDemo => row(format!("Demo drive: {}", on(s.drive.demo)), "a synthetic drive in place of the car and the sensors", false),
        ButtonId::Performance => row(format!("Performance: {}", if s.performance == "dedicated" { "dedicated core" } else { "off" }), "video and audio on core 3, the rest on the others; takes effect at once", false),
        ButtonId::UnitPreset => row(format!("Units: {}", crate::units::label("preset", &s.units.preset).0), &s.units().preview(), false),
        b if let Some(i) = unit_field(b) => row(format!("{}: {}", UNIT_ROWS[i].1, crate::units::label(crate::units::FIELDS[i].0, s.units().keys()[i]).0), "", false),
        ButtonId::AlertCoolant => row(format!("Coolant alert: {}", s.units().fmt_temp(s.drive.coolant_c as f64)), &format!("the takeover from {} more", s.units().fmt_temp_delta(7.0)), true),
        ButtonId::AlertBattery => row(format!("Battery alert: below {:.1} V", s.drive.battery_low_dv as f64 / 10.0), "", true),
        ButtonId::AlertTyre => row(format!("Tyre alert: below {}", s.units().fmt_press(s.drive.tyre_low_kpa as f64)), "a puncture below 70 % of it", true),
        ButtonId::TestAlert => link("Test alert", "the strip, the block and the takeover, once"),
        ButtonId::DriveSensors => link("Sensors and tyres", "IMU calibration, tyre sensors, each sensor's state"),
        ButtonId::About => link("About", "version, hardware, licence and updates"),
        ButtonId::Restart | ButtonId::PowerOff => {
            let (name, verb) = if id == ButtonId::Restart { ("Restart", "restart") } else { ("Power off", "power off") };
            match v.power_armed {
                Some((b, at)) if b == id && at.elapsed() < CLEAR_WINDOW => link(&format!("Press again to {verb}"), "anything else keeps it running"),
                _ if id == ButtonId::Restart => link(name, "the Pi starts again; Android Auto reconnects"),
                _ => link(name, "a clean shutdown; the Pi waits for power again"),
            }
        }
        _ => row(String::new(), "", false),
    }
}


/// A row as Settings draws it: `setting_row`'s "name: value" in two, its control, a switch's state, a slider's fill
/// (none: minus and plus alone), and a sheet's choice now by its name.
fn control(v: &View, id: ButtonId) -> SettingRow {
    let r = setting_row(v, id);
    let (k, s) = (kind(id), &v.settings);
    let (name, value) = match r.text.split_once(": ") {
        Some((n, x)) if k != Ctl::Link => (n.to_string(), x.to_string()),
        _ => (r.text.to_string(), String::new()),
    };
    let (name, on) = match id {
        ButtonId::Wireless => ("Wireless Android Auto".into(), s.wireless),
        ButtonId::NetSwitch => ("Wi-Fi internet".into(), s.wifi_internet),
        ButtonId::CallCleanup => ("Call clean-up".into(), s.call_cleanup),
        ButtonId::SpeechVoice => ("Voice prompts".into(), s.speech.voice),
        ButtonId::SpeedAlert => ("Speed limit alert".into(), s.navigation.speed_alert),
        ButtonId::BleTpms => ("Bluetooth tyre sensors".into(), s.parts.ble_tpms),
        ButtonId::FanSwitch => ("Fan".into(), s.parts.fan),
        ButtonId::Knob2 => ("Second knob".into(), s.parts.knob2),
        ButtonId::RingSwitch => ("LED ring".into(), s.parts.ring),
        ButtonId::DrmSwitch => ("DRM".into(), s.drm),
        ButtonId::Dsp => (name, s.dsp.on && dsp_off(v).is_none()),
        ButtonId::Bench => (name, v.bench),
        ButtonId::DriveDemo => (name, s.drive.demo),
        ButtonId::DashEnabled => (name, s.dashcam.enabled),
        ButtonId::DashAudio => (name, s.dashcam.audio),
        ButtonId::HdmiOff => ("Screen off with the ignition".into(), s.screen.hdmi_off_with_ignition),
        ButtonId::OutProfile => ("External DSP profile".into(), s.audio_out.strip_prefix("card:").is_some_and(|id| s.external_dsp.iter().any(|c| c == id))),
        _ => (name, false),
    };
    let along = |x: u32, (lo, hi): (u32, u32)| x.saturating_sub(lo) as f32 / (hi - lo).max(1) as f32;
    let level = match id {
        ButtonId::Volume => s.volume as f32 / 100.0,
        ButtonId::VolStart => s.volume_start as f32 / 100.0,
        ButtonId::VolMax => s.volume_max as f32 / 100.0,
        ButtonId::SpeechVolume => s.speech.volume as f32 / 100.0,
        ButtonId::BrightDay => s.brightness_day as f32 / 100.0,
        ButtonId::BrightNight => s.brightness_night as f32 / 100.0,
        ButtonId::AlertCoolant => along(s.drive.coolant_c, crate::settings::COOLANT_C),
        ButtonId::AlertBattery => along(s.drive.battery_low_dv, crate::settings::BATTERY_LOW_DV),
        ButtonId::AlertTyre => along(s.drive.tyre_low_kpa, crate::settings::TYRE_LOW_KPA),
        _ => return SettingRow { text: name.into(), value: sheet_value(v, id, value).into(), kind: k as i32, on, level: -1.0, ..r },
    };
    SettingRow { text: name.into(), value: value.into(), kind: k as i32, on, level, ..r }
}

/// A sheet's row shows its choice now by the sheet's name for it.
fn sheet_value(v: &View, id: ButtonId, value: String) -> String {
    match choices(v, id) {
        Some((list, Some(i))) if kind(id) == Ctl::Sheet => list[i].0.clone(),
        _ => value,
    }
}

/// Settings' stops: the confirm sheet's or the choice sheet's alone; home's update line, quick toggles and tiles;
/// a group's Back, its sections and the section's rows (at 800×480 the pane shown's).
fn settings_controls(v: &View) -> Vec<ButtonId> {
    if v.confirm.is_some() {
        return vec![ButtonId::ConfirmNo, ButtonId::ConfirmYes];
    }
    if v.sheet.is_some() {
        return vec![ButtonId::SheetClose];
    }
    if !v.group_open {
        let banner = v.update_notice.is_some().then_some(ButtonId::SoftwareUpdate);
        return banner.into_iter().chain(QUICK).chain(GROUPS.iter().map(|g| g.0)).collect();
    }
    let sects = SECTS.iter().take(group(v).2.len()).copied().filter(|_| !v.narrow || !v.section_open);
    let rows = page_rows(v).iter().copied().filter(|_| rows_shown(v));
    std::iter::once(ButtonId::Back).chain(sects).chain(rows).collect()
}

/// What Settings shows (`sync_view`), each list set only when it changed.
fn sync_settings(app: &app::App, v: &View) {
    fn list<T: Clone + PartialEq + 'static>(now: ModelRc<T>, new: Vec<T>, set: impl Fn(ModelRc<T>)) {
        if !now.iter().eq(new.iter().cloned()) {
            set(ModelRc::new(VecModel::from(new)));
        }
    }
    let s = &v.settings;
    let on = |b: bool| if b { "on" } else { "off" };
    let tile = |id, name: &str, note: String, flag: &str, lit| app::SettingTile { id, name: name.into(), note: note.into(), flag: flag.into(), on: lit };
    let quick = QUICK.iter().map(|&b| match b {
        ButtonId::Night => tile(b, "Night mode", match s.night_mode.as_str() {
            "auto" => format!("Auto · {} now", if s.night { "night" } else { "day" }),
            "night" => "Night".into(),
            _ => "Day".into(),
        }, "", s.night_mode != "day"),
        ButtonId::Wireless => tile(b, "Wireless AA", if s.wireless { "On" } else { "Off" }.into(), "", s.wireless),
        ButtonId::NetSwitch => tile(b, "Wi-Fi internet", if s.wifi_internet { network::line(&v.net).0 } else { "Off".into() }, "", s.wifi_internet),
        ButtonId::Dsp => tile(b, "Sound processing", if dsp_off(v).is_some() { "Unavailable".into() } else if s.dsp.on { "On".into() } else { "Off · bit-perfect".into() }, "", s.dsp.on && dsp_off(v).is_none()),
        _ => tile(b, "Bench mode", if v.bench { "On" } else { "Off" }.into(), "", v.bench),
    });
    list(app.get_setting_quick(), quick.collect(), |m| app.set_setting_quick(m));
    let look = (theme::CORES[theme::index(&crate::settings::CORES, &s.core)].0, theme::SCHEMES[theme::index(&crate::settings::SCHEMES, &s.scheme)].name);
    let phone = if v.phone && !v.phone_name.is_empty() { format!("{} · connected", v.phone_name) } else if v.paired.is_empty() { "No phone paired".into() } else { format!("{} paired", v.paired.len()) };
    let notes = [
        format!("Brightness {} % · Night: {}\nTheme: {} · {}", s.brightness_day, s.night_mode, look.0, look.1),
        format!("Volume {} · {}\nProcessing {}", s.volume, audio_out_label(&v.audio.0, &s.audio_out), on(s.dsp.on)),
        format!("{phone}\nWireless {} · video {}", on(s.wireless), s.video_tier),
        format!("Wi-Fi internet {}\nMesh radio: sharing {}", on(s.wifi_internet), s.mesh_share),
        format!("Demo drive {}\nCoolant alert at {}", on(s.drive.demo), s.units().fmt_temp(s.drive.coolant_c as f64)),
        format!("Grace period {}:{:02}, then {}\nBench mode {}", s.grace_s / 60, s.grace_s % 60, if s.shutdown == "stay" { "stay on" } else { "power off" }, on(v.bench)),
        format!("OneAuto {}\nTime zone: {}", env!("CARGO_PKG_VERSION"), s.time_zone),
    ];
    let tiles = GROUPS.iter().zip(notes).map(|(g, n)| tile(g.0, g.1, n, if g.0 == ButtonId::CatSystem && v.update_notice.is_some() { "Update" } else { "" }, false));
    list(app.get_setting_tiles(), tiles.collect(), |m| app.set_setting_tiles(m));
    let banner = v.update_notice.clone().unwrap_or_default();
    if app.get_setting_banner() != banner.as_str() {
        app.set_setting_banner(banner.into());
    }
    app.set_setting_open(v.group_open);
    app.set_setting_narrow(v.narrow);
    app.set_setting_section_open(v.section_open);
    if app.get_setting_title() != group(v).1 {
        app.set_setting_title(group(v).1.into());
    }
    // A section's line: its rows' values (a switch's name and state).
    let summary = |rows: &[ButtonId]| {
        let parts: Vec<String> = rows.iter().map(|&b| control(v, b)).filter_map(|r| match r.kind {
            1 => Some(format!("{} {}", r.text, on(r.on))),
            _ if r.value.is_empty() => None,
            _ => Some(r.value.to_string()),
        }).collect();
        if parts.is_empty() { rows.iter().map(|&b| control(v, b).text.to_string()).collect::<Vec<_>>().join(" · ") } else { parts.join(" · ") }
    };
    let sections = group(v).2.iter().zip(SECTS).map(|((name, rows), id)| tile(id, name, summary(rows), "", false));
    list(app.get_setting_sections(), sections.collect(), |m| app.set_setting_sections(m));
    app.set_setting_section(SECTS[v.section.min(SECTS.len() - 1)]);
    let rows: Vec<SettingRow> = if rows_shown(v) { page_rows(v).iter().map(|&b| control(v, b)).collect() } else { Vec::new() };
    let opt = |id, (i, (text, note)): (usize, (String, String)), now: Option<usize>, n: usize| {
        let c = theme::SCHEMES.get(i).filter(|_| id == ButtonId::Scheme).map_or([0; 4], |sc| [sc.c[0], sc.c[1], sc.c[9], sc.c[5]]).map(theme::rgb);
        app::SettingOpt { id, text: text.into(), note: note.into(), on: now == Some(i), i: i as i32, n: n as i32, ground: c[0], panel: c[1], accent: c[2], ink: c[3] }
    };
    let opts: Vec<app::SettingOpt> = rows
        .iter()
        .filter(|r| matches!(r.kind, 2 | 4 | 6 | 7))
        .filter_map(|r| choices(v, r.id).map(|(l, now)| (r.id, l, now)))
        .flat_map(|(id, l, now)| {
            let n = l.len();
            l.into_iter().enumerate().map(move |x| opt(id, x, now, n)).collect::<Vec<_>>()
        })
        .collect();
    list(app.get_settings(), rows, |m| app.set_settings(m));
    list(app.get_setting_opts(), opts, |m| app.set_setting_opts(m));
    list(app.get_setting_paired(), if phones_shown(v) { paired_rows(v) } else { Vec::new() }, |m| app.set_setting_paired(m));
    // The choice sheet and the confirm sheet.
    let sheet = v.sheet.and_then(|b| choices(v, b).map(|(l, now)| (b, l, now)));
    app.set_sheet_shown(sheet.is_some());
    let (title, note, sheet_opts) = match sheet {
        Some((b, l, now)) => {
            let r = setting_row(v, b);
            let n = l.len();
            (control(v, b).text.to_string(), r.note.to_string(), l.into_iter().enumerate().map(|x| opt(b, x, now, n)).collect())
        }
        None => (String::new(), String::new(), Vec::new()),
    };
    if app.get_sheet_title() != title.as_str() || app.get_sheet_note() != note.as_str() {
        app.set_sheet_title(title.into());
        app.set_sheet_note(note.into());
    }
    list(app.get_sheet_opts(), sheet_opts, |m| app.set_sheet_opts(m));
    let (title, text, yes) = match v.confirm {
        Some(ButtonId::Restart) => ("Restart OneAuto?", "The Pi starts again; Android Auto reconnects by itself.", "Restart"),
        Some(_) => ("Power off OneAuto?", "The screen goes dark and the phone disconnects. Turn the ignition off and on again to start it.", "Power off"),
        None => ("", "", ""),
    };
    if app.get_confirm_title() != title {
        app.set_confirm_title(title.into());
        app.set_confirm_text(text.into());
        app.set_confirm_yes(yes.into());
    }
}

/// Confirm counts only this long after its code is first drawn: a tap meant for what was there before is not a yes.
pub const CONFIRM_GUARD: std::time::Duration = std::time::Duration::from_millis(500);

/// Home's wireless status line (R125). `off` is the launcher's reason for leaving wireless AA off this boot (its
/// wireless-off file: the dev Wi-Fi client, R127; no 5 GHz AP; the Bluetooth service stopped).
pub fn wireless_line(state: &WirelessState, off: Option<&str>) -> String {
    match (state, off) {
        (WirelessState::Pairing { secs_left, .. }, _) => format!("Wireless: pairing ({secs_left} s)"),
        (WirelessState::Connecting(stage), _) => format!("Wireless: connecting ({stage})"),
        (WirelessState::Projecting, _) => "Wireless: connected".into(),
        (_, Some(why)) => format!("Wireless AA: off ({why})"),
        (WirelessState::Off, None) => "Wireless: off".into(),
        (WirelessState::NoAdapter, None) => "Wireless: no Bluetooth adapter".into(),
        (WirelessState::Unavailable, None) => "Wireless: starting Bluetooth…".into(),
        (WirelessState::Ready, None) => "Wireless: ready".into(),
        (WirelessState::Failed(why), None) => format!("Wireless: failed ({why})"),
    }
}

/// T7 M6: what a tap on Pair phone says when the window can't open: the reason Home's line gives too, or that
/// Bluetooth is still starting. Empty when it can (BlueZ is up), so the window shows instead.
pub fn pair_note(state: &WirelessState, off: Option<&str>, wireless_on: bool) -> String {
    let why = match (state, off) {
        (WirelessState::Off, _) if !wireless_on => "wireless is off in Settings",
        (WirelessState::Off, _) => "wireless starts after a restart",
        (WirelessState::NoAdapter, _) => "no Bluetooth adapter",
        (WirelessState::Unavailable, Some(why)) => why,
        (WirelessState::Unavailable, None) => return "Starting Bluetooth…".into(),
        _ => return String::new(),
    };
    format!("Bluetooth isn't available: {why}")
}

/// The numeric comparison code as the phone shows it: six digits, leading zeros kept.
pub fn pair_code(code: u32) -> String {
    format!("{code:06}")
}

/// A click or Enter on `b`; Pair phone remembers it was asked (T7 M6), so a window that can't open says why.
fn press(view: &RefCell<View>, b: ButtonId) -> Option<UiAction> {
    if b == ButtonId::PairPhone {
        view.borrow_mut().pair_tapped = true;
    }
    action(&mut view.borrow_mut(), b)
}

/// Clear codes clears on its second press: not within CLEAR_GUARD of the first (a bounce, a double tap), and not after
/// CLEAR_WINDOW (the question is gone from the screen by then).
pub const CLEAR_GUARD: std::time::Duration = std::time::Duration::from_millis(500);
pub const CLEAR_WINDOW: std::time::Duration = std::time::Duration::from_secs(5);

fn clear_codes(v: &mut View) -> Option<UiAction> {
    clear_confirmed(v).then_some(UiAction::Vehicle(Command::ClearCodes))
}

/// The same two presses for Drag runs' Clear results. True on the confirming one.
fn clear_confirmed(v: &mut View) -> bool {
    match v.clear_armed.map(|at| at.elapsed()) {
        Some(e) if e < CLEAR_GUARD => false,
        Some(e) if e < CLEAR_WINDOW => {
            v.clear_armed = None;
            true
        }
        _ => {
            v.clear_armed = Some(std::time::Instant::now());
            false
        }
    }
}

/// O-1: Restart and Power off ask on their first press, as Clear codes does: the second press of the same row, after
/// CLEAR_GUARD and within CLEAR_WINDOW, asks the power thread.
fn power_ask(v: &mut View, b: ButtonId) -> Option<UiAction> {
    match v.power_armed.filter(|&(armed, _)| armed == b).map(|(_, at)| at.elapsed()) {
        Some(e) if e < CLEAR_GUARD => None,
        Some(e) if e < CLEAR_WINDOW => {
            v.power_armed = None;
            Some(UiAction::Power(if b == ButtonId::Restart { crate::power::Request::Reboot } else { crate::power::Request::PowerOff }))
        }
        _ => {
            v.power_armed = Some((b, std::time::Instant::now()));
            None
        }
    }
}

/// What a click or a key may have changed in the view, on screen: the codes panel and Clear codes' second press,
/// and Settings' category and rows (set only where they changed).
/// The Phone page shows this many paired phones (the newest). shortcut: no scrolling list, a fourth phone and later
/// are reached by connecting the others less recently; a list that scrolls if owners pair more.
pub const PAIRED_ROWS: usize = 3;

/// A paired phone's status line and its row's first button, from what the wireless side says of it and whether a
/// session runs (and over the air): Android Auto running (and how), a Connect's progress or failure, Bluetooth only.
pub fn paired_state(p: &Phone, session: bool, over_air: bool) -> (String, &'static str) {
    if p.aa && session {
        return (format!("Android Auto · {}", if over_air { "wireless" } else { "USB" }), "Open");
    }
    let status = match () {
        _ if !p.progress.is_empty() => p.progress.clone(),
        // O-3: the maintainer's tablet, without Android Auto, plays music.
        _ if p.no_aa && p.connected && p.music => aa_wireless::NO_AA.replacen("for calls", "for calls and music", 1),
        _ if p.no_aa && p.connected => aa_wireless::NO_AA.into(),
        _ if p.no_aa => "Not connected · calls only".into(),
        _ if p.connected && p.music => "Bluetooth connected · calls and music".into(),
        _ if p.connected => "Bluetooth connected".into(),
        _ => "Not connected".into(),
    };
    (status, "Connect")
}

/// The Phone page's rows: each paired phone's name, status and buttons (Forget's question on the row asking).
fn paired_rows(v: &View) -> Vec<app::PairedPhone> {
    v.paired
        .iter()
        .take(PAIRED_ROWS)
        .enumerate()
        .map(|(i, p)| {
            let (status, action) = paired_state(p, v.phone, v.over_air);
            let armed = v.forget_armed == Some(i);
            let (status, ok) = if armed { ("Forget this phone?".to_string(), false) } else { (status.clone(), !status.starts_with("Couldn't")) };
            let music = if p.music_off { "Music off" } else { "Music on" };
            app::PairedPhone { name: p.name.as_str().into(), status: status.into(), ok, action: if armed { "Forget" } else { action }.into(), armed, music: music.into() }
        })
        .collect()
}

/// Home's offer (round 2): a paired phone on Bluetooth while nothing projects; not a device without Android Auto.
fn nearby(v: &View) -> Option<&Phone> {
    v.paired.iter().find(|p| p.connected && !p.no_aa).filter(|_| !v.phone)
}

/// fb3: what Forget's question adds during a cable session: the bond goes, the session on the cable doesn't.
pub const FORGET_UNDER_CABLE: &str = "This removes wireless and calls for this phone. The cable session continues.";

/// Under the list: what Forget does during a cable session while it asks, else the reason a Connect failed, in full
/// (the row has room for its start only).
fn paired_note(v: &View) -> String {
    if v.forget_armed.is_some() && v.phone && !v.over_air {
        return FORGET_UNDER_CABLE.into();
    }
    let failed = v.paired.iter().find_map(|p| p.progress.strip_prefix("Couldn't connect: ").map(|why| format!("{}: {why}", p.name)));
    let calls_only = || v.paired.iter().find(|p| p.no_aa && p.connected && p.progress.is_empty()).map(|p| format!("{}: {}.", p.name, aa_wireless::NO_AA));
    failed.or_else(calls_only).unwrap_or_default()
}

/// A paired phone row's button, by stop (3 a row: Connect or Open, Music, then Forget; while Forget asks: Forget,
/// Music, Keep).
fn phone_row(v: &mut View, r: usize) -> Option<UiAction> {
    let i = r / 3;
    let p = v.paired.get(i).filter(|_| i < PAIRED_ROWS)?.clone();
    let asking = v.forget_armed.take() == Some(i);
    match (r % 3, asking) {
        (0, true) => Some(UiAction::ForgetPhone(p.address)),
        (0, false) if paired_state(&p, v.phone, v.over_air).1 == "Open" => Some(UiAction::BackToAndroidAuto),
        (0, false) => Some(UiAction::ConnectPhone(p.address)),
        (1, _) => Some(UiAction::UseForMusic(p.address, p.music_off)),
        (_, true) => None, // Keep
        (_, false) => {
            v.forget_armed = Some(i);
            None
        }
    }
}

fn sync_view(app: &app::App, v: &View) {
    sync_call(app, v);
    if v.screen == Screen::Radio {
        radio::sync(app, &v.radio);
    }
    if v.screen == Screen::RadioTools {
        radio::sync_tools(app, &v.radio);
    }
    if v.screen == Screen::Emergency {
        radio::sync_emergency(app, &v.radio);
    }
    if v.screen == Screen::Hobby {
        hobby::sync(app, &v.hobby, &hobby::In { settings: &v.settings, view: &v.radio.view, source: v.radio.source, last: v.radio.settings.last, now: Instant::now() });
    }
    // drive: a view switch shows at once; its values follow with the next set_drive.
    let dd = app.global::<app::DriveData>();
    if dd.get_view() != v.drive_view as i32 {
        dd.set_view(v.drive_view as i32);
        dd.set_title(format!("Drive · {}", drive::VIEWS[v.drive_view]).into());
    }
    let paired = paired_rows(v);
    if !app.get_paired().iter().eq(paired.iter().cloned()) {
        app.set_paired(ModelRc::new(VecModel::from(paired)));
    }
    let note = paired_note(v);
    if app.get_paired_note() != note.as_str() {
        app.set_paired_note(note.into());
    }
    // Home's offer: the phone's name, its button (a Connect's progress while it runs), and its line (why it failed).
    let (name, pill, line) = match nearby(v) {
        Some(p) => (
            p.name.clone(),
            if p.progress.starts_with("Connecting") { p.progress.clone() } else { format!("Connect {} wirelessly", p.name) },
            if p.progress.starts_with("Couldn't") { p.progress.clone() } else { "On Bluetooth now. Android Auto starts over the car's Wi-Fi.".into() },
        ),
        None => Default::default(),
    };
    if app.get_nearby() != name.as_str() || app.get_nearby_pill() != pill.as_str() || app.get_nearby_line() != line.as_str() {
        app.set_nearby(name.into());
        app.set_nearby_pill(pill.into());
        app.set_nearby_line(line.into());
    }
    app.set_codes_open(v.codes_open);
    app.set_clear_armed(v.clear_armed.is_some());
    sync_net(app, v);
    sync_settings(app, v);
    // w1-dsp: the DSP page shown's sliders (none on any other) and the Equaliser's preset row; fx-dsp: its advanced
    // view's band and type rows, the response curve and its peak, and a DSP page's panel.
    let d = &v.settings.dsp;
    let band = v.eq_detail.then_some(v.eq_band.min(oneauto_dsp::BANDS - 1));
    let sliders: Vec<DspSlider> = sound::fields(v.screen, band)
        .into_iter()
        .map(|f| DspSlider { caption: sound::caption(f, band.is_some()).into(), value: f.show(d.get(f)).into(), pos: sound::pos(f, d.get(f)), held: v.held.is_some_and(|(h, _)| h == f) })
        .collect();
    put_rows(app.get_dsp_sliders(), sliders, |m| app.set_dsp_sliders(m));
    let preset = setting_row(v, ButtonId::Preset);
    if app.get_dsp_preset() != preset {
        app.set_dsp_preset(preset);
    }
    app.set_dsp_on(d.on);
    if v.screen == Screen::Equaliser {
        let b = v.eq_band.min(oneauto_dsp::BANDS - 1);
        let (kind, choice) = sound::kind_text(d, b);
        let note = if choice { "" } else { "shelf: outer bands" };
        app.set_dsp_band(SettingRow { id: ButtonId::EqBand, text: sound::band_text(d, b).into(), ..Default::default() });
        app.set_dsp_kind(SettingRow { id: ButtonId::EqType, text: kind.into(), note: note.into(), disabled: !choice, ..Default::default() });
        app.set_dsp_detail(v.eq_detail);
        app.set_dsp_mark(if v.eq_detail { sound::across(d.bands[b].freq) } else { -1.0 });
        let key = Some((d.clone(), v.settings.volume));
        if *v.eq_drawn.borrow() != key {
            let cols = sound::curve(d, v.settings.volume).into_iter().map(|(lo, hi, fill)| DspCol { lo, hi, fill }).collect();
            put_rows(app.get_dsp_curve(), cols, |m| app.set_dsp_curve(m));
            let (peak, clip) = sound::peak_line(d);
            app.set_dsp_peak(peak.into());
            app.set_dsp_clip(clip);
            *v.eq_drawn.borrow_mut() = key;
        }
    }
    let (title, choices) = v.dsp_panel.map(|p| sound::choices(v.screen, p, d)).unwrap_or_default();
    app.set_dsp_panel_title(title.into());
    let choices = choices.into_iter().map(|(id, label, note)| DspChoice { id, label: label.into(), note: note.into() }).collect();
    put_rows(app.get_dsp_choices(), choices, |m| app.set_dsp_choices(m));
}

/// O-7: `rows` into `model` in place when it has as many, else a new model through `set`: a new model makes Slint's
/// repeater drop every instance, so a slider a finger drags would go with it.
fn put_rows<T: Clone + PartialEq + 'static>(model: ModelRc<T>, rows: Vec<T>, set: impl FnOnce(ModelRc<T>)) {
    match model.as_any().downcast_ref::<VecModel<T>>() {
        Some(m) if m.row_count() == rows.len() => {
            rows.into_iter().enumerate().filter(|(i, r)| m.row_data(*i).as_ref() != Some(r)).for_each(|(i, r)| m.set_row_data(i, r));
        }
        _ => set(ModelRc::new(VecModel::from(rows))),
    }
}

/// N-1: the Network page from the view (ui/network.rs), each property set only when it changed; the status bar's
/// internet icon.
fn sync_net(app: &app::App, v: &View) {
    app.global::<Live>().set_internet(network::icon(&v.net));
    if v.screen != Screen::Network {
        return;
    }
    let (sw, country) = (setting_row(v, ButtonId::NetSwitch), setting_row(v, ButtonId::Country));
    if app.get_net_switch() != sw {
        app.set_net_switch(sw);
    }
    if app.get_net_country() != country {
        app.set_net_country(country);
    }
    let (line, warn) = network::line(&v.net);
    if app.get_net_line() != line.as_str() {
        app.set_net_line(line.into());
    }
    app.set_net_warn(warn);
    app.set_net_restart(network::needs_restart(&v.net) && v.net_panel.is_none());
    let restart = setting_row(v, ButtonId::Restart).text;
    if app.get_net_restart_label() != restart {
        app.set_net_restart_label(restart);
    }
    put_rows(app.get_net_rows(), network::rows(&v.net), |m| app.set_net_rows(m));
    let empty = if v.net.on && v.net.status.is_some() { "No networks found yet" } else { "" };
    if app.get_net_empty() != empty {
        app.set_net_empty(empty.into());
    }
    let kind = match &v.net_panel {
        None => 0,
        Some(network::Panel::Name | network::Panel::Join { .. }) => 1,
        Some(network::Panel::Saved(_)) => 2,
        Some(network::Panel::Kind(_)) => 3,
    };
    app.set_net_panel(kind);
    if let Some(p) = &v.net_panel {
        let (title, mut note) = network::panel_text(&v.net, p);
        // A passphrase being typed: what it still needs, under the title.
        if let (network::Panel::Join { .. }, Some((Typing::Passphrase, k))) = (p, &v.typing) {
            note = network::pass_hint(p, k.text()).into();
        }
        if app.get_net_title() != title.as_str() || app.get_net_note() != note.as_str() {
            app.set_net_title(title.into());
            app.set_net_note(note.into());
        }
        app.set_net_can_connect(matches!(p, network::Panel::Saved(ssid) if network::can_connect(&v.net, ssid)));
    }
}

/// w1-calls: the call's panels from the view: the incoming panel, the Phone page's call card or keypad (its number,
/// tones in a call), its tab and the recents shown. Each property is set only when it changed.
fn sync_call(app: &app::App, v: &View) {
    let incoming = ringing(v);
    let card = on_call(v);
    if app.get_call_incoming() != incoming {
        app.set_call_incoming(incoming);
    }
    if app.get_call_shown() != card {
        app.set_call_shown(card);
    }
    let tones = card && v.tones;
    if app.get_call_tones() != tones {
        app.set_call_tones(tones);
    }
    let (muted, in_car) = (v.call.muted, v.call.audio);
    if app.get_call_muted() != muted || app.get_call_in_car() != in_car {
        app.set_call_muted(muted);
        app.set_call_in_car(in_car);
    }
    let tab = v.phone_tab as i32;
    if app.get_phone_tab() != tab {
        app.set_phone_tab(tab);
    }
    // In a call the keys send tones: a number typed before it isn't the call's.
    let digits = if card { "" } else { v.call_screen.digits() };
    if app.get_dial_digits() != digits {
        app.set_dial_digits(digits.into());
    }
    let list = v.recents_list as i32;
    if app.get_recents_list() != list {
        app.set_recents_list(list);
    }
    let rows = recent_rows(v);
    if !app.get_recents().iter().eq(rows.iter().cloned()) {
        app.set_recents(ModelRc::new(VecModel::from(rows)));
    }
    let note = recents_note(&v.call);
    if app.get_recents_note() != note {
        app.set_recents_note(note.into());
    }
}

/// The maintainer's O-6: what the Phone page's recents say when the list shown is empty: why the phone's own history isn't
/// there (`History`, as its last fetch found), and that the car lists its own calls.
pub fn recents_note(call: &PhoneState) -> &'static str {
    use aa_wireless::History;
    match call.history {
        _ if !call.connected => "Recent calls come from a phone connected for calls.",
        History::NotShared => "The phone hasn't shared its call history. On the phone, open Bluetooth, then OneAuto's settings, and allow contacts and call history. Calls made in the car show here.",
        History::NoAnswer => "The phone may be asking whether to share its call history: allow it on the phone, then open Recents again.",
        History::NotOffered => "This phone doesn't share its call history over Bluetooth. Calls made in the car show here.",
        History::Unknown | History::Shared => "No calls in this list.",
    }
}

/// The phone's battery as shown: "82%" for a raw level of 0 to 100, nothing otherwise (round 2: the unit isn't
/// confirmed, the raw value is in the log).
pub fn battery_text(battery: Option<(u32, bool)>) -> String {
    battery.filter(|&(l, _)| l <= 100).map_or(String::new(), |(l, _)| format!("{l}%"))
}

/// The session's phone's battery as shown, and whether it is low (bug audit L4, the maintainer's O-5): its hands-free
/// link's indicator while it has one (battchg 0 to 5: 20 % steps, marked "~"), else message 23's; nothing without a
/// session.
fn phone_battery(v: &View) -> (String, bool) {
    if !v.phone {
        return (String::new(), false);
    }
    match hands_free(v).and_then(|p| p.battery) {
        Some(b) => (format!("~{}%", u32::from(b.min(5)) * 20), b == 0),
        None => (battery_text(v.battery), v.battery.is_some_and(|(_, critical)| critical)),
    }
}

/// The paired phone whose hands-free indicators Home's Phone card shows (bug audit H3): the one running Android Auto
/// (a wireless session), else the one on Bluetooth with the session's phone's name (a cable session: its Bluetooth
/// name may be its make and model), else one on Bluetooth that isn't a device without Android Auto (never the tablet).
fn hands_free(v: &View) -> Option<&Phone> {
    let named = |p: &&Phone| p.connected && !v.phone_name.is_empty() && p.name == v.phone_name;
    v.paired.iter().find(|p| p.aa).or_else(|| v.paired.iter().find(named)).or_else(|| v.paired.iter().find(|p| p.connected && !p.no_aa))
}

/// A call as Home's Phone card had it in one line ("Incoming call · Alice", "Calling Alice", "In a call · Alice ·
/// 2:13"): `set_call` redraws the card when it changes.
fn call_line(v: &View) -> Option<String> {
    use crate::phone::View as Call;
    match v.call_screen.peek(&v.call) {
        Call::Incoming { who } => Some(format!("Incoming call · {who}")),
        Call::Outgoing { who, ringing } => Some(format!("{} {who}", if ringing { "Ringing" } else { "Calling" })),
        Call::InCall { who, time, .. } => Some(format!("In a call · {who} · {time}")),
        Call::NoPhone | Call::Idle => None,
    }
}

/// f-mesh: the Messages page's model, its position setting (and g-batch 7: the ports' roles) from the store (`make`:
/// the page's own or the Map's).
fn msgs_page(make: fn() -> messages::Page, s: &Settings) -> messages::Page {
    let mut p = make();
    (p.share, p.roles) = (messages::share_of(&s.mesh_share), s.drive.serial.clone());
    p
}

/// R114: Home's bottom row from the registry: each listed app's small card, its text from the view. O-19: compact
/// cards, an icon, a headline value, one line of state, and the essentials (the phone's battery and signal).
fn home_cards(v: &View, wireless_line: &str) -> Vec<HomeCard> {
    let icon = |name: &str| v.icons.get(name).cloned().unwrap_or_default();
    apps::small_cards(v.phone, &v.wireless)
        .iter()
        .map(|a| match a.id {
            "phone" => {
                use crate::phone::View as Call;
                let link = if links(v.phone, v.over_air, &v.wireless).link == "USB" { "USB" } else { "Wi-Fi" };
                let (battery, low) = phone_battery(v);
                // w1-calls: the call itself while one rings, is dialled or runs: who, and its state or time. Else the
                // phone and its link; the research (G): the hands-free link's call state when it has one.
                let (value, line, glyph) = match v.call_screen.peek(&v.call) {
                    Call::Incoming { who } => (who, "Incoming call".to_string(), "call"),
                    Call::Outgoing { who, ringing } => (who, if ringing { "Ringing" } else { "Calling" }.to_string(), "call"),
                    Call::InCall { who, time, .. } => (who, format!("In call · {time}"), "call"),
                    Call::NoPhone | Call::Idle => {
                        let name = if !v.phone { "No phone" } else if v.phone_name.is_empty() { "Android phone" } else { v.phone_name.as_str() };
                        let hfp = hands_free(v).map(|p| p.call.as_str()).filter(|c| !c.is_empty());
                        (name.to_string(), hfp.unwrap_or(if v.phone { link } else { wireless_line }).to_string(), "phone")
                    }
                };
                HomeCard {
                    id: a.open,
                    title: "PHONE".into(),
                    note: battery.into(),
                    ok: !low,
                    value: value.into(),
                    line: line.into(),
                    bars: hands_free(v).and_then(|p| p.signal).map_or(-1, |s| i32::from(s.min(5))),
                    icon: icon(glyph),
                }
            }
            "vehicle" => {
                let (note, ok, value, line) = v.vehicle_card.clone().unwrap_or_else(vehicle::card_off);
                HomeCard { id: a.open, title: "VEHICLE".into(), note: note.into(), ok, value: value.into(), line: line.into(), bars: -1, icon: icon("vehicle") }
            }
            _ => HomeCard { id: a.open, title: a.name.to_uppercase().into(), bars: -1, icon: icon(a.icon), ..Default::default() },
        })
        // g-batch: unread mesh messages take a free place in the row while there are any; a tap opens Messages.
        .chain((v.mesh_unread > 0).then(|| {
            let n = v.mesh_unread;
            HomeCard { id: ButtonId::Messages, title: "MESSAGES".into(), value: format!("{n} unread").into(), line: "Mesh".into(), ok: true, bars: -1, icon: icon("wireless"), ..Default::default() }
        }))
        .take(apps::SMALL_CARDS)
        .collect()
}

fn action(v: &mut View, b: ButtonId) -> Option<UiAction> {
    // Review I1: the code on screen, not one set since the last frame; a yes only once it has been up CONFIRM_GUARD.
    let answer = |yes: bool| v.drawn.as_ref().filter(|(_, at)| !yes || at.elapsed() >= CONFIRM_GUARD).map(|(c, _)| UiAction::ConfirmPairing(c.clone(), yes));
    match b {
        ButtonId::PairPhone => Some(UiAction::PairPhone),
        ButtonId::PairConfirm => answer(true),
        ButtonId::PairCancel => answer(false),
        ButtonId::PairClose => Some(UiAction::CancelPairing),
        ButtonId::AndroidAuto => Some(UiAction::BackToAndroidAuto),
        ButtonId::Settings => Some(UiAction::OpenSettings),
        ButtonId::RailApps => Some(UiAction::OpenApps),
        // R114: the pinned slot opens its app's page, as its tile does.
        ButtonId::RailPinned => action(v, apps::pinned(&v.settings.pinned, v.phone, &v.wireless).open),
        ButtonId::Drive => Some(UiAction::OpenDrive),
        ButtonId::OpenClimate => Some(UiAction::OpenClimate),
        b if climate::key(b).is_some() => climate::press(&v.climate, b),
        ButtonId::Camera => Some(UiAction::OpenCamera),
        ButtonId::DashcamPage => Some(UiAction::OpenDashcam),
        ButtonId::ModeKeep => Some(UiAction::KeepMode),
        ButtonId::SupportBundle => Some(UiAction::SupportBundle),
        ButtonId::ModeRevert => Some(UiAction::RevertMode),
        // f-maps: the Map app, and its page's keys.
        ButtonId::Map => Some(UiAction::OpenMap),
        // Offline navigation: the Map page's Navigate key, the preview's Start and Cancel, guidance's End, the arrival's
        // Done, the link to Maps, and a saved place's Go to.
        ButtonId::NavGo => Some(UiAction::OpenNavSearch),
        ButtonId::NavStart => {
            v.guide.start(Instant::now());
            None
        }
        ButtonId::NavCancel | ButtonId::NavStop | ButtonId::NavDone => {
            v.guide.cancel();
            None
        }
        ButtonId::NavMaps => Some(UiAction::OpenMaps),
        // Several stops: Add stop opens the search for the next one; Stops the list; Remove drops one; Skip stop, while
        // guiding, the next.
        ButtonId::NavAdd => v.guide.begin_add().then_some(UiAction::OpenNavSearch),
        ButtonId::NavStops => Some(UiAction::OpenNavStops),
        ButtonId::NavRm0 | ButtonId::NavRm1 | ButtonId::NavRm2 | ButtonId::NavRm3 | ButtonId::NavRm4 => {
            let i = [ButtonId::NavRm0, ButtonId::NavRm1, ButtonId::NavRm2, ButtonId::NavRm3, ButtonId::NavRm4].iter().position(|r| *r == b).unwrap_or(0);
            v.guide.remove_stop(i);
            None
        }
        ButtonId::NavSkip => {
            v.guide.skip_stop();
            None
        }
        ButtonId::NavHere => {
            if let Some(p) = v.map.picked_place() {
                v.guide.choose(navigate::Dest { name: p.name, pos: crate::nav::LatLon::new(p.lat, p.lon) });
                v.map.sel = None;
            }
            None
        }
        b if v.screen == Screen::Map && v.map.button(b) => None,
        // O-10: the Music app, like the rail's Media key, opens Media: the sources, Now Playing a tap away there.
        ButtonId::Music | ButtonId::Sources | ButtonId::RailMedia => Some(UiAction::OpenMedia),
        // Settings: a group's tile opens its page on its first section; a section shows its rows (at 800×480 in
        // place of the list); a sheet's row opens its sheet; Restart and Power off ask on the confirm sheet.
        b if category_of(b).is_some() => {
            (v.category, v.group_open, v.section, v.section_open, v.audio_page) = (category_of(b).unwrap_or(0), true, 0, false, false);
            None
        }
        b if v.screen == Screen::Settings && section_of(v, b).is_some() => {
            (v.section, v.section_open) = (section_of(v, b).unwrap_or(0), true);
            // pre2: the cards are read while Output and microphone shows.
            v.audio_page = page_rows(v).contains(&ButtonId::OutCard);
            v.cards_at = None;
            None
        }
        b if v.screen == Screen::Settings && kind(b) == Ctl::Sheet && choices(v, b).is_some() => {
            v.sheet = Some(b);
            None
        }
        ButtonId::SheetClose => v.sheet.take().and(None),
        ButtonId::Restart | ButtonId::PowerOff if v.screen == Screen::Settings => {
            v.confirm = Some(b);
            None
        }
        ButtonId::ConfirmNo => v.confirm.take().and(None),
        ButtonId::ConfirmYes => v.confirm.take().map(|b| UiAction::Power(if b == ButtonId::Restart { crate::power::Request::Reboot } else { crate::power::Request::PowerOff })),
        ButtonId::TouchCal => Some(UiAction::OpenTouchCal),
        // Back closes a sheet, then the section (800×480), then the group, then Settings.
        ButtonId::Back if v.screen == Screen::Settings && (v.sheet.is_some() || v.confirm.is_some()) => {
            (v.sheet, v.confirm) = (None, None);
            None
        }
        // The pairing panel's Back still leaves Settings (its note goes with the visit).
        ButtonId::Back if v.screen == Screen::Settings && v.group_open && !panel(v) => {
            if v.narrow && v.section_open {
                v.section_open = false;
            } else {
                v.group_open = false;
            }
            v.audio_page = false;
            None
        }
        ButtonId::DrivePrev | ButtonId::DriveNext => {
            let n = drive::VIEWS.len();
            v.drive_view = (v.drive_view + if b == ButtonId::DriveNext { 1 } else { n - 1 }) % n;
            v.clear_armed = None;
            None
        }
        ButtonId::DriveSensors => {
            v.drive_view = drive::SENSORS_VIEW;
            Some(UiAction::OpenDrive)
        }
        ButtonId::LapMark => Some(UiAction::Drive(DriveCmd::MarkLap)),
        ButtonId::DragArm => Some(UiAction::Drive(DriveCmd::DragArm)),
        ButtonId::DragClear => clear_confirmed(v).then_some(UiAction::Drive(DriveCmd::DragClear)),
        ButtonId::AlertAck => Some(UiAction::Drive(DriveCmd::Ack)),
        ButtonId::TestAlert => Some(UiAction::Drive(DriveCmd::TestAlert)),
        ButtonId::ImuCal => Some(UiAction::Drive(DriveCmd::Calibrate)),
        ButtonId::ImuAxis => Some(UiAction::Drive(DriveCmd::Axis)),
        // devices: Settings › Vehicle's row, and the Drive Sensors view's key.
        ButtonId::Devices => Some(UiAction::OpenDevices),
        ButtonId::Messages => Some(UiAction::OpenMessages),
        ButtonId::TyreFl | ButtonId::TyreFr | ButtonId::TyreRl | ButtonId::TyreRr => {
            let c = [ButtonId::TyreFl, ButtonId::TyreFr, ButtonId::TyreRl, ButtonId::TyreRr].iter().position(|&x| x == b).unwrap_or(0);
            let cur = v.settings.drive.tyres.get(c).cloned().unwrap_or_default();
            Some(UiAction::SetSetting(SettingChange::Drive(DriveChange::Tyre(c, drive::next_tyre(&cur, &v.heard)))))
        }
        // pre2: Sound's Output and microphone page, in Sound's place; Back closes it.
        ButtonId::AudioOut => Some(UiAction::OpenAudioPage),
        ButtonId::Diagnostics => Some(UiAction::OpenDiagnostics),
        ButtonId::About => Some(UiAction::OpenAbout),
        ButtonId::MapsPage => Some(UiAction::OpenMaps),
        ButtonId::MicCalPage => Some(UiAction::OpenMicCal),
        ButtonId::MicCalStart => Some(UiAction::MicCalStart),
        ButtonId::MicCalReset => Some(UiAction::SetSetting(SettingChange::CallMicEq(String::new()))),
        ButtonId::Equaliser => Some(UiAction::OpenEqualiser),
        ButtonId::Speakers => Some(UiAction::OpenSpeakers),
        ButtonId::DeletePreset => {
            v.dsp_panel = None;
            sound::user_preset(&v.settings.dsp).map(|n| UiAction::SetSetting(SettingChange::Dsp(DspCmd::DeletePreset(n.into()))))
        }
        // fx-dsp: the DSP pages' panels, the Equaliser's advanced view and its band; Back closes what is open first.
        ButtonId::EqPresets | ButtonId::DspReset => {
            v.dsp_panel = Some(if b == ButtonId::EqPresets { sound::Panel::Presets } else { sound::Panel::Reset });
            None
        }
        ButtonId::PanelCancel => v.dsp_panel.take().and(None),
        b if sound::reset_of(b).is_some() => {
            v.dsp_panel = None;
            sound::reset_of(b).map(|r| UiAction::SetSetting(SettingChange::Dsp(DspCmd::Reset(r))))
        }
        ButtonId::EqAdvanced => {
            (v.eq_detail, v.held) = (true, None);
            None
        }
        ButtonId::EqPrev | ButtonId::EqNext | ButtonId::EqBand => {
            let by = if b == ButtonId::EqPrev { oneauto_dsp::BANDS - 1 } else { 1 };
            v.eq_band = (v.eq_band + by) % oneauto_dsp::BANDS;
            None
        }
        ButtonId::EqZero => Some(UiAction::SetSetting(SettingChange::Dsp(DspCmd::Set(Field::Gain(v.eq_band), 0.0)))),
        ButtonId::Back if v.dsp_panel.is_some() => v.dsp_panel.take().and(None),
        ButtonId::Back if v.eq_detail && v.screen == Screen::Equaliser => {
            (v.eq_detail, v.held) = (false, None);
            None
        }
        ButtonId::Back => Some(back(v)),
        // Home's and Drive's Now Playing card: the local player's track it shows opens Now Playing; otherwise Media, where
        // the phone's music is a source (O-10: never the projection by itself).
        ButtonId::Media | ButtonId::NowPlaying if v.radio.source.is_some() => Some(UiAction::OpenRadio),
        ButtonId::OpenEmergency => Some(UiAction::OpenEmergency),
        ButtonId::RadioHobby => Some(UiAction::OpenHobby),
        b if v.screen == Screen::Hobby && hobby_button(b) => {
            let i = hobby::In { settings: &v.settings, view: &v.radio.view, source: v.radio.source, last: v.radio.settings.last, now: Instant::now() };
            v.hobby.press(b, &i)
        }
        b if v.screen == Screen::Emergency && (radio_button(b) || matches!(b, ButtonId::EmerScan | ButtonId::EmerSquelch | ButtonId::EmerPrev | ButtonId::EmerNext | ButtonId::EmerSave | ButtonId::EmerAgree | ButtonId::EmerCancel)) => v.radio.emergency_press(b),
        b if radio_button(b) => v.radio.press(b),
        ButtonId::Media if media_target(v) == 1 => Some(UiAction::OpenNowPlaying),
        ButtonId::Media => Some(UiAction::OpenMedia),
        ButtonId::RailHome => Some(UiAction::Home),
        ButtonId::RailAuto if v.screen == Screen::Projection => Some(UiAction::FullScreen), // b2-split: Auto is Full there
        ButtonId::RailAuto | ButtonId::Connect if v.phone => Some(UiAction::BackToAndroidAuto),
        ButtonId::RailAuto | ButtonId::Connect => Some(UiAction::OpenConnect),
        ButtonId::ConnectWired => Some(UiAction::OpenConnectWired),
        ButtonId::ConnectWireless => Some(UiAction::OpenConnectWireless),
        ButtonId::Phone | ButtonId::RailPhone | ButtonId::Phones => Some(UiAction::OpenPhone),
        ButtonId::ConnectNearby => nearby(v).map(|p| UiAction::ConnectPhone(p.address.clone())),
        ButtonId::Vehicle => Some(UiAction::OpenVehicle),
        ButtonId::Voice => Some(UiAction::PhoneKey(KEY_ASSISTANT)),
        ButtonId::VolDown => Some(UiAction::SetSetting(SettingChange::VolumeStep(-5))),
        ButtonId::VolUp => Some(UiAction::SetSetting(SettingChange::VolumeStep(5))),
        ButtonId::DayNight => Some(UiAction::SetSetting(SettingChange::NightMode(if v.settings.night { "day" } else { "night" }.into()))),
        ButtonId::Mute => Some(UiAction::SetSetting(SettingChange::Mute(!v.muted))),
        ButtonId::NowPlaying => Some(UiAction::OpenNowPlaying),
        ButtonId::Queue => Some(UiAction::OpenQueue),
        ButtonId::Library => Some(UiAction::OpenLibrary),
        ButtonId::PlayAll => loaded(v).map(|f| UiAction::Media(Cmd::PlayFolder { source: f.source.clone(), dir: f.rel.clone(), start: None })),
        ButtonId::Shuffle => Some(UiAction::Media(Cmd::Shuffle(!v.media.now.as_ref().is_some_and(|n| n.shuffle)))),
        // b2-split: the side's play/pause and next drive what Home's card would (`media_key`), the phone's music when
        // nothing is known yet: it is the one projecting.
        ButtonId::PlayPause | ButtonId::Next if v.screen == Screen::Projection => {
            let i = if b == ButtonId::PlayPause { 1 } else { 2 };
            media_key(v, i).or(Some(UiAction::PhoneKey([88, 85, 87][i])))
        }
        ButtonId::AaFull => Some(UiAction::FullScreen),
        ButtonId::Prev => Some(UiAction::Media(Cmd::Prev)),
        ButtonId::PlayPause => Some(UiAction::Media(Cmd::Toggle)),
        ButtonId::Next => Some(UiAction::Media(Cmd::Next)),
        ButtonId::SeekBack => Some(UiAction::Media(Cmd::SeekBy(-10_000))),
        ButtonId::SeekForward => Some(UiAction::Media(Cmd::SeekBy(10_000))),
        ButtonId::StartOver => Some(UiAction::Media(Cmd::Seek(0))),
        ButtonId::AudioTrack => v.media.video.as_ref().filter(|x| x.tracks.len() > 1).map(|x| UiAction::Media(Cmd::AudioTrack((x.track + 1) % x.tracks.len()))),
        ButtonId::Subtitles => v.media.video.as_ref().filter(|x| !x.subs.is_empty()).map(|x| UiAction::Media(Cmd::Subtitle(next_subtitle(x.sub, x.subs.len())))),
        ButtonId::CardPrev | ButtonId::BarPrev => media_key(v, 0),
        ButtonId::CardPlay | ButtonId::BarPlay => media_key(v, 1),
        ButtonId::CardNext | ButtonId::BarNext => media_key(v, 2),
        ButtonId::Repeat => {
            let next = match v.media.now.as_ref().map(|n| n.repeat) {
                Some(Repeat::Off) | None => Repeat::All,
                Some(Repeat::All) => Repeat::One,
                Some(Repeat::One) => Repeat::Off,
            };
            Some(UiAction::Media(Cmd::Repeat(next)))
        }
        ButtonId::Codes => {
            v.codes_open = true;
            Some(UiAction::Vehicle(Command::ReadCodes))
        }
        ButtonId::CodesBack => {
            (v.codes_open, v.clear_armed) = (false, None);
            None
        }
        ButtonId::ReadCodes => Some(UiAction::Vehicle(Command::ReadCodes)),
        ButtonId::ClearCodes => clear_codes(v),
        ButtonId::Restart | ButtonId::PowerOff => power_ask(v, b),
        ButtonId::Controls => Some(UiAction::OpenControls),
        ButtonId::Network => Some(UiAction::OpenNetwork),
        ButtonId::SoftwareUpdate => Some(UiAction::OpenUpdate),
        ButtonId::UpdateAction => v.update_button.map(UiAction::Update),
        ButtonId::UpdateAuto => Some(UiAction::SetSetting(SettingChange::UpdateCheckOnline(!v.settings.update_check_online))),
        ButtonId::Log => Some(UiAction::Vehicle(Command::Log(!v.logging))),
        ButtonId::ResetTrip => Some(UiAction::Vehicle(Command::ResetTrip)),
        ButtonId::CallAnswer => Some(UiAction::PhoneCall(CallCommand::Answer)),
        ButtonId::CallReject | ButtonId::CallEnd => Some(UiAction::PhoneCall(CallCommand::HangUp)),
        ButtonId::CallMute => Some(UiAction::CallMute(!v.call.muted)),
        ButtonId::CallToPhone => Some(UiAction::CallToPhone),
        ButtonId::CallKeypad => {
            v.tones = !v.tones;
            None
        }
        ButtonId::CallDial => v.call_screen.dial().map(UiAction::PhoneCall),
        ButtonId::KeyDel => {
            v.call_screen.backspace();
            None
        }
        b if KEYS.iter().any(|k| k.0 == b) => {
            let c = KEYS.iter().find(|k| k.0 == b).map_or('0', |k| k.1);
            let call = v.call.clone();
            v.call_screen.key(c, &call).map(UiAction::PhoneCall)
        }
        b if TABS.contains(&b) => {
            v.phone_tab = TABS.iter().position(|&t| t == b).unwrap_or(0);
            // Recents come from the phone on demand, never at the link (tier 3, RB4).
            (b == ButtonId::TabRecents && v.call.connected).then_some(UiAction::PhoneCall(CallCommand::FetchRecents))
        }
        b if LISTS.contains(&b) => {
            v.recents_list = LISTS.iter().position(|&t| t == b).unwrap_or(0);
            None
        }
        _ => None,
    }
}

/// The recent calls shown: the newest of the list chosen, the phone's name else the number, the number under a name.
fn recent_rows(v: &View) -> Vec<RecentRow> {
    let list = v.call.recents.get(v.recents_list).map_or(&[][..], Vec::as_slice);
    list.iter()
        .take(RECENT_ROWS)
        .map(|r| match &r.name {
            Some(name) => RecentRow { name: name.as_str().into(), number: r.number.as_str().into() },
            None => RecentRow { name: r.number.as_str().into(), number: Default::default() },
        })
        .collect()
}

/// A tap on recent call `i`: dial it.
fn recent_action(v: &View, i: usize) -> Option<UiAction> {
    let r = v.call.recents.get(v.recents_list)?.get(i).filter(|_| i < RECENT_ROWS)?;
    crate::phone::redial(r).map(UiAction::PhoneCall)
}

/// Back goes up: a folder in Browse, to the folder (or the library) from Now Playing, to Now Playing from the queue,
/// to Media from the library's tabs (its own places go back in the UI), to the connect flow's choice from a way, to
/// Vehicle from Drive, to Apps from Settings and Diagnostics (R114), otherwise Home.
fn back(v: &View) -> UiAction {
    match (v.screen, &v.folder) {
        (Screen::Browse, Some(f)) if f.rel.parent().is_some() => UiAction::Browse(f.source.clone(), f.rel.parent().unwrap_or(Path::new("")).to_path_buf()),
        (Screen::Browse | Screen::Library, _) => UiAction::OpenMedia,
        (Screen::NowPlaying | Screen::Video, _) if v.last_list == Some(Screen::Library) => UiAction::OpenLibrary,
        // A clip played from the Dashcam page: Back goes there.
        (Screen::NowPlaying | Screen::Video, _) if v.last_list == Some(Screen::Dashcam) => UiAction::OpenDashcam,
        (Screen::NowPlaying | Screen::Video, Some(f)) => UiAction::Browse(f.source.clone(), f.rel.clone()),
        (Screen::NowPlaying | Screen::Video, None) => UiAction::OpenMedia,
        (Screen::Queue, _) => UiAction::OpenNowPlaying,
        (Screen::ConnectWired | Screen::ConnectWireless, _) => UiAction::OpenConnect,
        (Screen::Drive | Screen::Climate, _) => UiAction::OpenVehicle,
        (Screen::Settings | Screen::Diagnostics | Screen::Messages, _) => UiAction::OpenApps,
        (Screen::Equaliser | Screen::Speakers | Screen::Controls | Screen::Devices | Screen::About | Screen::Network | Screen::Maps | Screen::MicCal, _) => UiAction::OpenSettings,
        (Screen::Dashcam, _) => UiAction::OpenApps,
        // N-2: About's Check for update opens the Software update page; Back goes there again.
        (Screen::SoftwareUpdate, _) => UiAction::OpenAbout,
        (Screen::Camera, _) => UiAction::CloseCamera,
        (Screen::TouchCal, _) => UiAction::OpenDevices,
        (Screen::Radio, _) => UiAction::OpenMedia,
        (Screen::RadioTools, _) => UiAction::OpenRadio,
        (Screen::Hobby, _) => UiAction::OpenRadioTools(v.radio.tuned().hz().unwrap_or(98_300_000)),
        (Screen::Emergency, _) => UiAction::OpenApps,
        (Screen::NavSearch | Screen::NavStops, _) => UiAction::OpenMap,
        _ => UiAction::Home,
    }
}

/// Browse's folder once its items are in.
fn loaded(v: &View) -> Option<&Folder> {
    v.folder.as_ref().filter(|_| !v.loading)
}

/// What Browse lists: folders, music and videos (playlists come in Phase 4).
fn shown(f: &Folder) -> impl Iterator<Item = &Item> {
    f.items.iter().filter(|i| matches!(i.kind, Kind::Folder | Kind::Audio | Kind::Video))
}

/// A tap (or Enter) on row `i` of the list on screen.
fn row_action(v: &View, i: usize) -> Option<UiAction> {
    match v.screen {
        Screen::Browse => {
            let f = loaded(v)?;
            let item = shown(f).nth(i)?;
            Some(match item.kind {
                Kind::Folder => UiAction::Browse(f.source.clone(), item.rel.clone()),
                // A video plays the folder's videos from it, in order (the next episode follows).
                Kind::Video => {
                    let videos: Vec<&Item> = f.items.iter().filter(|i| i.kind == Kind::Video).collect();
                    let at = videos.iter().position(|i| i.rel == item.rel).unwrap_or(0);
                    let queue = videos.iter().map(|i| QItem { source: f.source.clone(), rel: i.rel.clone() }).collect();
                    UiAction::Media(Cmd::PlayItems(queue, at))
                }
                _ => UiAction::Media(Cmd::PlayFolder { source: f.source.clone(), dir: f.rel.clone(), start: Some(item.rel.clone()) }),
            })
        }
        Screen::Queue => (i < v.media.queue.len()).then_some(UiAction::Media(Cmd::Jump(i))),
        _ => None,
    }
}

/// g-batch: the Folders view's covers (a folder's cover.jpg and the like, a file's embedded picture or its folder's),
/// one art job a row, for the first `COVERS` rows.
/// shortcut: the first 24 rows only: the art cache in RAM holds 32 and Browse's rows are made all at once, so more would
/// evict and fetch again for ever; a lazy row model as the library's (`LibRows`) would lift it.
const COVERS: usize = 24;

fn folder_covers(v: &View) -> Vec<crate::media::art::Job> {
    let Some(f) = loaded(v).filter(|_| v.screen == Screen::Browse) else { return Vec::new() };
    let Some(root) = v.media.sources.iter().find(|s| s.id == f.source).map(|s| s.root.clone()) else { return Vec::new() };
    shown(f).take(COVERS).map(|i| crate::media::art::Job { source: f.source.clone(), root: root.clone(), rel: i.rel.clone(), px: crate::media::art::ROW_PX }).collect()
}

/// The list on screen: its title, rows, the text it shows without rows, and the row to show first.
fn media_rows(v: &View) -> (String, Vec<MediaRow>, &'static str, usize) {
    let bad: HashSet<(&str, &Path)> = v.media.bad.iter().map(|b| (b.source.as_str(), b.rel.as_path())).collect();
    let row = |text: String, note: String| MediaRow { text: text.into(), note: note.into(), ..Default::default() };
    match v.screen {
        // O-11: tiles (`media_tiles`); the text is for when there are none.
        Screen::Media => ("Media".into(), Vec::new(), "No music yet. Copy music into the card's ONEAUTO drive on your Mac, or plug in a USB drive.", 0),
        Screen::Browse => {
            let Some(f) = &v.folder else { return (String::new(), Vec::new(), "", 0) };
            let title = match f.rel.file_name() {
                Some(name) => display_name(name),
                None => v.media.sources.iter().find(|s| s.id == f.source).map_or_else(|| f.source.clone(), |s| s.name.clone()),
            };
            let note = |k: Kind| if k == Kind::Video { "Video".to_string() } else { String::new() };
            let rows = shown(f).map(|i| MediaRow { folder: i.kind == Kind::Folder, bad: bad.contains(&(f.source.as_str(), i.rel.as_path())), ..row(i.name.clone(), note(i.kind)) });
            let empty = match (v.loading, &f.error) {
                (true, _) => "Loading",
                (false, Some(_)) => "This folder can't be read. Was the drive taken out?",
                (false, None) => "Nothing to play in this folder.",
            };
            (title, rows.collect(), empty, 0)
        }
        Screen::Queue => {
            let rows = v.media.queue.iter().enumerate().map(|(i, q)| {
                let name = q.rel.file_name().map(display_name).unwrap_or_default();
                MediaRow { current: i == v.media.current, bad: bad.contains(&(q.source.as_str(), q.rel.as_path())), ..row(name, String::new()) }
            });
            // The current entry third from the top, with the two before it above.
            ("Queue".into(), rows.collect(), "The queue is empty.", v.media.current.saturating_sub(2))
        }
        _ => (String::new(), Vec::new(), "", 0),
    }
}

/// R161's places in the library, made here from the media thread's list: the saved playlists; one playlist's Play and
/// Delete; or, once Delete is pressed, its question (Delete it, Keep). Their title, rows and the text with none.
fn playlist_rows(v: &View, place: &Place) -> Option<(String, Vec<MediaRow>, &'static str)> {
    let row = |text: &str| MediaRow { text: text.into(), ..Default::default() };
    match place {
        Place::Playlists => {
            let rows = v.media.playlists.iter().map(|n| MediaRow { folder: true, ..row(n) }).collect();
            Some(("Playlists".into(), rows, "No saved playlists yet. Save the queue (Queue › Save) to make one."))
        }
        Place::Playlist(name) if v.delete_armed => Some((format!("Delete “{name}”?"), vec![MediaRow { bad: true, ..row("Delete it") }, row("Keep")], "")),
        Place::Playlist(name) => Some((name.clone(), vec![row("Play"), row("Delete")], "")),
        // g-batch: the source's files played, newest first, by their tagged title where the library has one.
        Place::Recent => {
            let rows = recent(v).map(|q| {
                let name = v.media.library.as_ref().and_then(|l| l.title_of(q)).map_or_else(|| q.rel.file_name().map(display_name).unwrap_or_default(), str::to_string);
                MediaRow { note: if crate::media::player::is_video(q) { "Video".into() } else { "".into() }, ..row(&name) }
            });
            Some(("Recently played".into(), rows.collect(), "Nothing played here yet."))
        }
        _ => None,
    }
}

/// g-batch: the files the source in scope played, newest first.
fn recent(v: &View) -> impl Iterator<Item = &QItem> {
    v.media.recent.iter().rev().filter(|q| v.scope.as_deref().is_none_or(|s| q.source == s))
}

/// What a tile of Media home or of a source's page does (O-11).
#[derive(Clone, Debug, PartialEq)]
enum TileGo {
    Actions(Vec<UiAction>),
    /// The source's own page.
    Source(String),
    Place(Place),
    Nothing,
}

/// The library is on a source's own page (O-11): the tiles, not a list.
fn is_hub(v: &View) -> bool {
    v.screen == Screen::Library && matches!(v.lib.last(), None | Some(Place::Home))
}

/// Media home and a source's page show tiles.
fn tiled(v: &View) -> bool {
    v.screen == Screen::Media || is_hub(v)
}

/// A count as a tile says it: "1 song", "412 songs".
fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// f-radio hobby modes: the Hobby page's own buttons.
fn hobby_button(b: ButtonId) -> bool {
    hobby::TABS.iter().any(|t| t.0 == b) || matches!(b, ButtonId::HobbyListen | ButtonId::HobbyDown | ButtonId::HobbyUp)
}

/// f-radio: the Radio page's own buttons.
fn radio_button(b: ButtonId) -> bool {
    matches!(
        b,
        ButtonId::RadioBand | ButtonId::RadioScan | ButtonId::RadioSeekDown | ButtonId::RadioPlay | ButtonId::RadioSeekUp | ButtonId::RadioSave | ButtonId::RadioList | ButtonId::RadioEdit | ButtonId::RadioUp | ButtonId::RadioDown | ButtonId::RadioDelete | ButtonId::RadioDone
            | ButtonId::RadioRewind | ButtonId::RadioLive | ButtonId::RadioRecord
            | ButtonId::RadioTools | ButtonId::SpecDown | ButtonId::SpecUp | ButtonId::SpecTune | ButtonId::RadioCal | ButtonId::RadioCalSave
    )
}

/// O-11: Media home's tiles: Android Auto's media while a phone projects, then each source (what it holds, what plays
/// from it), then the storage helper's notes (not targets). `held`: a source's artists, albums, songs and videos, once
/// the library has it.
fn media_tiles(v: &View, held: &std::collections::HashMap<String, [usize; 4]>) -> Vec<(MediaTile, TileGo)> {
    let icon = |name: &str| v.icons.get(name).cloned().unwrap_or_default();
    let mut tiles = Vec::new();
    if v.phone {
        let a = &v.aa;
        let playing = match (a.title.as_str(), a.playing, a.paused) {
            ("", ..) => "Choose music in Android Auto".to_string(),
            (t, true, _) => format!("Playing: {t}"),
            (t, _, true) => format!("Paused: {t}"),
            (t, ..) => t.to_string(),
        };
        let line = if a.app.is_empty() { "Your phone's music".to_string() } else { format!("Your phone's music in {}", a.app) };
        let tile = MediaTile { icon: icon("tile-auto"), title: "Android Auto".into(), line: line.into(), playing: playing.into(), on: a.playing, ..Default::default() };
        tiles.push((tile, TileGo::Actions(vec![UiAction::BackToAndroidAuto])));
    }
    // O-3: Bluetooth music, one more source: its tile plays it (AVRCP's play) and opens Now Playing.
    if let Some((name, line)) = &v.media.bluetooth {
        let on = v.media.now.as_ref().is_some_and(|n| n.format.starts_with("Bluetooth") && !n.paused);
        let tile = MediaTile { icon: icon("bluetooth-l"), title: format!("Bluetooth: {name}").into(), line: "Music from the phone over Bluetooth".into(), playing: line.as_str().into(), on, ..Default::default() };
        tiles.push((tile, TileGo::Actions(vec![UiAction::Media(Cmd::Bluetooth), UiAction::OpenNowPlaying])));
    }
    // f-radio: the radio, a source like the others, as the strip over them: what it plays, or how to start.
    let (name, text, _) = v.radio.now();
    let r = &v.radio;
    let line = match (r.source.is_some(), r.playing) {
        (true, true) => format!("Playing: {name}{}", if text.is_empty() { String::new() } else { format!(" · {text}") }),
        (true, false) => format!("Paused: {name}"),
        _ => "FM, AM and shortwave".to_string(),
    };
    let tile = MediaTile { icon: icon("tile-radio"), title: "Radio".into(), line: line.into(), on: r.playing && r.source.is_some(), strip: true, ..Default::default() };
    tiles.insert(0, (tile, TileGo::Actions(vec![UiAction::OpenRadio])));
    let current = v.media.queue.get(v.media.current);
    for s in &v.media.sources {
        let size = size_text(s.bytes);
        let line = match held.get(&s.id) {
            Some(h) if h[2] + h[3] > 0 => {
                let parts = [(h[2], "song", "songs"), (h[1], "album", "albums"), (h[3], "video", "videos")];
                parts.iter().filter(|p| p.0 > 0).map(|&(n, one, many)| count(n, one, many)).collect::<Vec<_>>().join(" · ")
            }
            Some(_) => ["No music found", &size].iter().filter(|t| !t.is_empty()).copied().collect::<Vec<_>>().join(" · "),
            None => [&size, "Reading the drive"].iter().filter(|t| !t.is_empty()).copied().collect::<Vec<_>>().join(" · "),
        };
        let now = v.media.now.as_ref().filter(|_| current.is_some_and(|q| q.source == s.id));
        let playing = now.map(|n| format!("{}: {}", if n.paused { "Paused" } else { "Playing" }, n.title)).unwrap_or_default();
        let kind = if s.removable { "tile-usb" } else { "tile-card" };
        let tile = MediaTile { icon: icon(kind), title: s.name.as_str().into(), line: line.into(), playing: playing.into(), on: now.is_some_and(|n| !n.paused), ..Default::default() };
        tiles.push((tile, TileGo::Source(s.id.clone())));
    }
    for n in &v.media.notes {
        let tile = MediaTile { icon: icon("tile-warn"), title: "Drive not used".into(), line: n.as_str().into(), warn: true, ..Default::default() };
        tiles.push((tile, TileGo::Nothing));
    }
    tiles
}

/// O-11: a source's page: Continue first (the queue stopped or paused on a file of this source; the last video left
/// part-way on it), then the library's ways in with what each holds (`held`, once the library has the source), then
/// Folders.
fn hub_tiles(v: &View, held: Option<[usize; 4]>) -> Vec<(MediaTile, TileGo)> {
    let icon = |name: &str| v.icons.get(name).cloned().unwrap_or_default();
    let scope = v.scope.as_deref();
    let ours = |q: &QItem| scope.is_none_or(|s| q.source == s);
    let name = |q: &QItem| q.rel.file_name().map(display_name).unwrap_or_default();
    let strip = |line: String, go| (MediaTile { icon: icon("play"), title: "Continue".into(), line: line.into(), strip: true, ..Default::default() }, go);
    let mut tiles = Vec::new();
    let current = v.media.queue.get(v.media.current).filter(|q| ours(q));
    if let Some(q) = current.filter(|_| v.media.now.as_ref().is_none_or(|n| n.paused)) {
        let tagged = v.media.library.as_ref().and_then(|l| l.title_of(q)).map(str::to_string);
        let title = v.media.now.as_ref().map(|n| n.title.clone()).or(tagged).unwrap_or_else(|| name(q));
        // A video shows itself once it opens; music goes to Now Playing.
        let open = (!crate::media::player::is_video(q)).then_some(UiAction::OpenNowPlaying);
        tiles.push(strip(title, TileGo::Actions([Some(UiAction::Media(Cmd::Play)), open].into_iter().flatten().collect())));
    }
    if let Some(p) = v.media.videos.iter().rev().find(|p| ours(&p.item) && Some(&p.item) != current) {
        let play = UiAction::Media(Cmd::PlayItems(vec![p.item.clone()], 0)); // from where it was left (R157)
        tiles.push(strip(format!("{} · {}", name(&p.item), clock(p.ms / 1000)), TileGo::Actions(vec![play])));
    }
    let n = |i: usize, one: &str, many: &str| held.map_or_else(|| "Reading the drive".to_string(), |h| count(h[i], one, many));
    let folders = scope.map_or(TileGo::Nothing, |s| TileGo::Actions(vec![UiAction::Browse(s.to_string(), PathBuf::new())]));
    let ways = [
        ("tile-artist", "Artists", n(0, "artist", "artists"), TileGo::Place(Place::Artists)),
        ("tile-album", "Albums", n(1, "album", "albums"), TileGo::Place(Place::Albums)),
        ("tile-song", "Songs", n(2, "song", "songs"), TileGo::Place(Place::Songs)),
        ("tile-video", "Videos", n(3, "video", "videos"), TileGo::Place(Place::Videos)),
        ("tile-playlist", "Playlists", count(v.media.playlists.len(), "saved", "saved"), TileGo::Place(Place::Playlists)),
        ("tile-folder", "Folders", "The drive's own folders".to_string(), folders),
    ];
    tiles.extend(ways.into_iter().map(|(i, title, line, go)| (MediaTile { icon: icon(i), title: title.into(), line: line.into(), ..Default::default() }, go)));
    // g-batch: what this source played last, once it has played something.
    let played = v.media.recent.iter().filter(|q| ours(q)).count();
    if played > 0 {
        tiles.push((MediaTile { icon: icon("play"), title: "Recently played".into(), line: count(played, "file", "files").into(), ..Default::default() }, TileGo::Place(Place::Recent)));
    }
    tiles
}

/// Where the pairing panel shows (R125): over the shell's pages while a code waits, so it is seen wherever the
/// driver is; and over the pages that open the window (Settings, Phone, the wireless steps) while it is `open`, or
/// while it says why it could not open (T7 M6).
fn pair_panel(screen: Screen, open: bool, request: bool) -> bool {
    let page = !matches!(screen, Screen::Splash | Screen::Projection);
    page && (request || (open && matches!(screen, Screen::Settings | Screen::Phone | Screen::ConnectWireless)))
}

/// The pages whose Select confirms something security rests on, which an untrusted device's Enter never presses: the
/// pairing panel (and the pages that open it), the software update's install, About's licence notices, and Devices'
/// Detect and Add.
fn gates_security(v: &View) -> bool {
    pair_panel(v.screen, v.pairing || v.noted, v.shown.is_some())
        || matches!(v.screen, Screen::Phone | Screen::ConnectWireless | Screen::SoftwareUpdate | Screen::About | Screen::Devices)
}

/// One stop of the knob's line: a button, or a row of the list on screen.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Stop {
    Button(ButtonId),
    Row(usize),
}

/// Whether a panel covers the page: the pairing panel, or the Vehicle page's trouble codes. Its controls are then the
/// page's whole share of the line (no list row under it); the rail and the bottom bar stay.
fn panel(v: &View) -> bool {
    pair_panel(v.screen, v.pairing || v.noted, v.shown.is_some()) || (v.screen == Screen::Vehicle && v.codes_open) || (v.screen == Screen::Network && v.net_panel.is_some()) || (v.screen == Screen::Dashcam && v.dash_ask)
}

/// The Dashcam page's stops: Back, Save incident now while recording, and Play, Protect and Delete once a clip is tapped
/// (the clips follow as rows); the delete question has only its two answers.
fn dash_controls(v: &View) -> Vec<ButtonId> {
    if v.dash_ask {
        return vec![ButtonId::DashDelYes, ButtonId::DashDelNo];
    }
    let rec = v.dash.as_ref().is_some_and(|d| d.state == oneauto_dashcam::recorder::State::Recording);
    let sel = dash_selected(v).is_some();
    [Some(ButtonId::Back), rec.then_some(ButtonId::DashIncident), v.dash.as_ref().is_some_and(|d| dashcam::drive_action(d).is_some()).then_some(ButtonId::DashDrive), sel.then_some(ButtonId::DashPlay), sel.then_some(ButtonId::DashProtect), sel.then_some(ButtonId::DashDelete)].into_iter().flatten().collect()
}

/// The media source id of the dashcam's drive (oneauto-storage mounts it at /run/media/dashcam: the folder's name), so a
/// clip plays through the player as any file of a source does.
const DASH_SOURCE: &str = crate::media::sources::DASHCAM;

/// The clip tapped, if it is still on the drive.
fn dash_selected(v: &View) -> Option<&oneauto_dashcam::store::Clip> {
    let stem = v.dash_sel.as_deref()?;
    v.dash.as_ref()?.clips.iter().find(|c| c.stem == stem)
}

/// The page's own controls, top to bottom and left to right; the list's rows follow them.
fn controls(v: &View, phone: bool) -> Vec<ButtonId> {
    // O-11: the media screens' chip (what plays, and from where), while there is music to drive.
    let chip = (media_target(v) != 0).then_some(ButtonId::NowPlaying);
    let request = v.shown.is_some();
    if pair_panel(v.screen, v.pairing || v.noted, request) {
        return match (request, v.pairing) {
            (true, _) => vec![ButtonId::PairConfirm, ButtonId::PairCancel],
            (false, true) => vec![ButtonId::PairClose],
            (false, false) => vec![ButtonId::Back],
        };
    }
    let drive = if phone { ButtonId::AndroidAuto } else { ButtonId::Connect };
    match v.screen {
        Screen::Home => {
            let drive = if nearby(v).is_some() { ButtonId::ConnectNearby } else { drive };
            let controls = if media_target(v) != 0 { &[ButtonId::CardPrev, ButtonId::CardPlay, ButtonId::CardNext][..] } else { &[] };
            let go = (v.nav_ready && !v.nav.active).then_some(ButtonId::NavGo);
            [drive].into_iter().chain(go).chain([ButtonId::Media]).chain(controls.iter().copied()).chain(apps::small_cards(phone, &v.wireless).iter().map(|a| a.open)).collect()
        }
        Screen::Apps => apps::listed(phone, &v.wireless).iter().map(|a| a.open).collect(),
        Screen::Settings => settings_controls(v),
        Screen::Vehicle if v.codes_open => vec![ButtonId::ReadCodes, ButtonId::ClearCodes, ButtonId::CodesBack],
        Screen::Vehicle => [ButtonId::Drive, ButtonId::Codes, ButtonId::Log, ButtonId::ResetTrip].into_iter().chain(v.climate.available().then_some(ButtonId::OpenClimate)).collect(),
        Screen::Climate => vec![ButtonId::Back, ButtonId::ClimTempDown, ButtonId::ClimTempUp, ButtonId::ClimFanDown, ButtonId::ClimFanUp, ButtonId::ClimMode, ButtonId::ClimAc, ButtonId::ClimRecirc, ButtonId::ClimDefrost],
        Screen::Drive => drive::controls(v.drive_view),
        Screen::Map => {
            let mode = match v.guide.phase() {
                navigate::Phase::Idle => 0,
                navigate::Phase::Guiding => 2,
                _ => 1,
            };
            v.map.controls(mode, &v.guide.controls())
        }
        Screen::NavSearch => [ButtonId::Back, ButtonId::Entry].into_iter().chain(CHIP_IDS).collect(),
        Screen::NavStops => {
            let n = v.guide.stops().len();
            [ButtonId::Back].into_iter().chain((n < navigate::MAX_STOPS).then_some(ButtonId::NavAdd)).chain(NAV_RM.into_iter().take(n)).collect()
        }
        // w1-calls: Connect and Pair phone, the tab's own (paired rows and recents are rows, after these), then the
        // tabs; or the call card's while a call is dialled, rings or runs.
        Screen::Phone if on_call(v) && v.tones => [drive, ButtonId::PairPhone, ButtonId::CallKeypad].into_iter().chain(KEYS.map(|k| k.0)).chain([ButtonId::CallEnd]).collect(),
        Screen::Phone if on_call(v) => {
            let to_phone = v.call.audio.then_some(ButtonId::CallToPhone);
            [Some(drive), Some(ButtonId::PairPhone), Some(ButtonId::CallMute), Some(ButtonId::CallKeypad), to_phone, Some(ButtonId::CallEnd)].into_iter().flatten().collect()
        }
        Screen::Phone => {
            let tab: &[ButtonId] = match v.phone_tab {
                1 => &[ButtonId::Key1, ButtonId::Key2, ButtonId::Key3, ButtonId::KeyDel, ButtonId::Key4, ButtonId::Key5, ButtonId::Key6, ButtonId::CallDial, ButtonId::Key7, ButtonId::Key8, ButtonId::Key9, ButtonId::KeyStar, ButtonId::Key0, ButtonId::KeyHash],
                2 => &LISTS,
                _ => &[],
            };
            [drive, ButtonId::PairPhone].iter().chain(tab).copied().collect()
        }
        Screen::Connect => vec![ButtonId::ConnectWireless, ButtonId::ConnectWired],
        Screen::ConnectWired => vec![ButtonId::Back],
        Screen::ConnectWireless => vec![ButtonId::PairPhone, ButtonId::Back],
        Screen::Diagnostics | Screen::Controls | Screen::Camera | Screen::TouchCal => vec![ButtonId::Back],
        Screen::Devices => [Some(ButtonId::Back), (!devices::page(v.devices_mode, &v.devices_info, &v.settings, Instant::now()).2.is_empty()).then_some(ButtonId::DevAction)].into_iter().flatten().collect(),
        Screen::About => vec![ButtonId::Back, ButtonId::SupportBundle, ButtonId::SoftwareUpdate],
        Screen::Maps => vec![ButtonId::Back, ButtonId::CheckMaps],
        Screen::Dashcam => dash_controls(v),
        Screen::MicCal => vec![ButtonId::Back, ButtonId::MicCalStart, ButtonId::MicCalReset],
        Screen::Messages => [Some(ButtonId::Back), v.msg_action.then_some(ButtonId::DevAction)].into_iter().flatten().collect(),
        Screen::Radio => v.radio.controls(),
        Screen::RadioTools => v.radio.tools_controls(),
        Screen::Emergency => v.radio.emergency_controls(),
        Screen::Hobby => v.hobby.controls(),
        // N-1: a panel's buttons alone; else Back, the switch, the country, and Restart when the switch needs it.
        Screen::Network => match &v.net_panel {
            Some(network::Panel::Saved(ssid)) => [network::can_connect(&v.net, ssid).then_some(ButtonId::NetConnect), Some(ButtonId::NetForget), Some(ButtonId::NetCancel)].into_iter().flatten().collect(),
            Some(network::Panel::Kind(_)) => vec![ButtonId::NetOpen, ButtonId::NetWpa2, ButtonId::NetCancel],
            Some(_) => vec![ButtonId::NetCancel],
            None => [Some(ButtonId::Back), Some(ButtonId::NetSwitch), Some(ButtonId::Country), network::needs_restart(&v.net).then_some(ButtonId::Restart)].into_iter().flatten().collect(),
        },
        Screen::SoftwareUpdate => [Some(ButtonId::Back), v.update_button.map(|_| ButtonId::UpdateAction), Some(ButtonId::UpdateAuto)].into_iter().flatten().collect(),
        // The sliders follow as the line's rows; a panel has the knob to itself (fx-dsp).
        Screen::Equaliser | Screen::Speakers if v.dsp_panel.is_some() => {
            v.dsp_panel.map(|p| sound::choices(v.screen, p, &v.settings.dsp).1.into_iter().map(|c| c.0).collect()).unwrap_or_default()
        }
        Screen::Speakers => vec![ButtonId::Back, ButtonId::DspReset],
        Screen::Equaliser if v.eq_detail => {
            let kind = sound::kind_text(&v.settings.dsp, v.eq_band).1.then_some(ButtonId::EqType);
            [Some(ButtonId::Back), Some(ButtonId::EqBand), kind, Some(ButtonId::EqZero), Some(ButtonId::DspReset)].into_iter().flatten().collect()
        }
        Screen::Equaliser => vec![ButtonId::Back, ButtonId::Preset, ButtonId::EqPresets, ButtonId::DspReset, ButtonId::EqAdvanced],
        // O-11: the header left to right: Back, the page's own (the search field, Play all, Save), the chip; the tiles
        // or the rows follow.
        Screen::Queue => [Some(ButtonId::Back), (!v.media.queue.is_empty()).then_some(ButtonId::Save), chip].into_iter().flatten().collect(),
        Screen::Media => [Some(ButtonId::Back), chip].into_iter().flatten().collect(),
        Screen::Library => [Some(ButtonId::Back), Some(ButtonId::Entry), chip].into_iter().flatten().collect(),
        Screen::Browse => [Some(ButtonId::Back), can_play_all(v).then_some(ButtonId::PlayAll), chip].into_iter().flatten().collect(),
        Screen::NowPlaying => {
            let seek = v.media.now.as_ref().is_some_and(|n| n.duration_ms > 0).then_some(ButtonId::Seek);
            [Some(ButtonId::Back), Some(ButtonId::Queue), seek].into_iter().flatten().chain([ButtonId::Shuffle, ButtonId::Prev, ButtonId::PlayPause, ButtonId::Next, ButtonId::Repeat]).collect()
        }
        Screen::Video => {
            let start_over = v.media.video.as_ref().is_some_and(|x| x.start_over).then_some(ButtonId::StartOver);
            let shown = v.controls_until.is_some();
            // O-13: the seek bar a stop too (Left and Right seek ten seconds), between the top row and the foot's.
            let seek = (shown && v.media.now.as_ref().is_some_and(|n| n.duration_ms > 0)).then_some(ButtonId::Seek);
            let bar = [ButtonId::Prev, ButtonId::SeekBack, ButtonId::PlayPause, ButtonId::SeekForward, ButtonId::Next, ButtonId::AudioTrack, ButtonId::Subtitles];
            let head = [shown.then_some(ButtonId::Back), start_over, (shown && phone).then_some(ButtonId::AndroidAuto), seek];
            head.into_iter().flatten().chain(bar.into_iter().filter(|_| shown)).collect()
        }
        _ => Vec::new(),
    }
}

/// Offline navigation: the Search page's category chips, in `navigate::CHIPS`' order.
const NAV_RM: [ButtonId; 5] = [ButtonId::NavRm0, ButtonId::NavRm1, ButtonId::NavRm2, ButtonId::NavRm3, ButtonId::NavRm4];
const CHIP_IDS: [ButtonId; 6] = [ButtonId::NavFuel, ButtonId::NavCharging, ButtonId::NavParking, ButtonId::NavFood, ButtonId::NavHospital, ButtonId::NavAtm];

/// The rail's keys, top to bottom, then the bottom bar's on a page that has it.
const RAIL: [ButtonId; 7] = [ButtonId::RailHome, ButtonId::RailAuto, ButtonId::RailMedia, ButtonId::RailPhone, ButtonId::RailPinned, ButtonId::RailApps, ButtonId::Voice];
const BAR: [ButtonId; 4] = [ButtonId::VolDown, ButtonId::VolUp, ButtonId::DayNight, ButtonId::Mute];
/// b2-split: the side's keys beside the projection, its knob line: play/pause and next, Home, Full.
const SIDE: [ButtonId; 4] = [ButtonId::PlayPause, ButtonId::Next, ButtonId::RailHome, ButtonId::AaFull];
/// The bottom bar with music to drive: its controls between the volume and day/night.
const BAR_MEDIA: [ButtonId; 7] = [ButtonId::VolDown, ButtonId::VolUp, ButtonId::BarPrev, ButtonId::BarPlay, ButtonId::BarNext, ButtonId::DayNight, ButtonId::Mute];

/// Whose music Home's Now Playing card shows and the controls drive: 1 the local player's (unless it is paused while
/// the phone plays), 2 the phone's while it plays or is paused, 0 none.
fn media_target(v: &View) -> i32 {
    let phone = v.phone && (v.aa.playing || v.aa.paused);
    match &v.media.now {
        // f-radio: the radio, as the local player's (it paused local music to play).
        _ if v.radio.source.is_some() => 1,
        Some(n) if !n.paused || !(v.phone && v.aa.playing) => 1,
        _ if phone => 2,
        _ => 0,
    }
}

/// Previous (0), play/pause (1) or next (2) on Home's card or the bottom bar: the local player's command, or the
/// phone's media key (88, 85, 87: the keys the input channel binds).
fn media_key(v: &View, i: usize) -> Option<UiAction> {
    if v.radio.source.is_some() {
        return Some(UiAction::Radio([crate::radio::RadioCmd::Prev, crate::radio::RadioCmd::Toggle, crate::radio::RadioCmd::Next][i.min(2)].clone()));
    }
    match media_target(v) {
        1 => Some(UiAction::Media(match i {
            0 => Cmd::Prev,
            1 => Cmd::Toggle,
            _ => Cmd::Next,
        })),
        2 => Some(UiAction::PhoneKey([88, 85, 87][i.min(2)])),
        _ => None,
    }
}

/// R114: how a page sits in the shell. Apps and Settings are tall (no bottom bar, as the mock-ups draw them); no page
/// is map-class yet (a map will be).
pub fn page_kind(s: Screen) -> PageKind {
    match s {
        // b2-split: the projection inside the shell takes the bottom bar's height too (800x480 is short).
        Screen::Apps | Screen::Settings | Screen::Equaliser | Screen::Speakers | Screen::Controls | Screen::Devices | Screen::Messages | Screen::About | Screen::Maps | Screen::MicCal | Screen::Dashcam | Screen::NavSearch | Screen::NavStops | Screen::Climate | Screen::Network | Screen::SoftwareUpdate | Screen::Projection => PageKind::Tall,
        Screen::Map => PageKind::Map,
        _ => PageKind::Normal,
    }
}

/// R114: the knob's line on a screen: the page's controls (a panel's alone while one covers the page), the list's
/// `rows`, then the rail and (on a normal page) the bottom bar: every target on screen, once. The splash, the
/// projection in Full and the overlay have none; the projection inside the shell has the rail's, in Split and Strip
/// the side's (b2-split). The Video screen (full screen, no shell) keeps its line to itself.
fn focus_line(v: &View, phone: bool, rows: usize) -> Vec<Stop> {
    match v.screen {
        _ if v.overlay => return Vec::new(),
        // drive: the takeover covers every screen and has the knob until it is acknowledged.
        _ if v.take_on && v.shell == ShellState::Ready => return vec![Stop::Button(ButtonId::AlertAck)],
        // f-install: a new display mode on trial has the knob until it is kept or goes back.
        _ if v.mode_left > 0 => return vec![Stop::Button(ButtonId::ModeKeep), Stop::Button(ButtonId::ModeRevert)],
        // w1-calls: a call ringing has the knob, on every screen, until it is answered or ends.
        _ if ringing(v) && v.shell == ShellState::Ready => return vec![Stop::Button(ButtonId::CallAnswer), Stop::Button(ButtonId::CallReject)],
        Screen::Projection if v.shell == ShellState::Ready && v.layout == Some(LayoutMode::Shell) => return RAIL.map(Stop::Button).to_vec(),
        Screen::Projection if v.shell == ShellState::Ready && v.layout.is_some() => return SIDE.map(Stop::Button).to_vec(),
        Screen::Splash | Screen::Projection => return Vec::new(),
        _ => {}
    }
    let tabs: &[ButtonId] = if v.screen == Screen::Phone && !on_call(v) && !panel(v) { &TABS } else { &[] };
    let page = controls(v, phone).into_iter().map(Stop::Button).chain((0..rows).map(Stop::Row)).chain(tabs.iter().copied().map(Stop::Button));
    // Settings' sheets cover the screen and keep the knob until they close.
    let sheet = v.screen == Screen::Settings && (v.sheet.is_some() || v.confirm.is_some()) && !panel(v);
    if sheet || matches!(v.screen, Screen::Video | Screen::Camera | Screen::TouchCal) {
        return page.collect();
    }
    let bar: &[ButtonId] = match page_kind(v.screen) {
        PageKind::Normal if media_target(v) != 0 => &BAR_MEDIA,
        PageKind::Normal => &BAR,
        _ => &[],
    };
    page.chain(RAIL.iter().chain(bar).copied().map(Stop::Button)).collect()
}

/// The list rows of the knob's line on the screen shown: `media_rows` is the media list's (Media, Browse, Queue,
/// Library).
fn line_rows(v: &View, app: &app::App) -> usize {
    match v.screen {
        _ if panel(v) => 0,
        _ if tiled(v) => app.get_tiles().row_count(),
        Screen::Media | Screen::Browse | Screen::Queue | Screen::Library => app.get_rows().row_count(),
        Screen::Phone if on_call(v) || v.phone_tab == 1 => 0,
        Screen::Phone if v.phone_tab == 2 => recent_rows(v).len(),
        Screen::Phone => 3 * v.paired.len().min(PAIRED_ROWS),
        Screen::Settings if v.confirm.is_some() => 0,
        Screen::Settings if v.sheet.is_some() => v.sheet.and_then(|b| choices(v, b)).map_or(0, |c| c.0.len()),
        Screen::Settings if phones_shown(v) => 3 * v.paired.len().min(PAIRED_ROWS),
        Screen::Equaliser | Screen::Speakers if v.dsp_panel.is_some() => 0,
        Screen::Equaliser | Screen::Speakers => sound::fields(v.screen, v.eq_detail.then_some(v.eq_band)).len(),
        Screen::Controls => v.controls_rows,
        Screen::Devices => v.devices_go.len(),
        Screen::Messages => v.msg_rows,
        Screen::NavSearch => v.nav_rows,
        Screen::Network => network::rows(&v.net).len(),
        Screen::Dashcam => v.dash.as_ref().map_or(0, |d| d.clips.len()),
        Screen::Radio => v.radio.rows().len(),
        Screen::Emergency => v.radio.emergency_rows().len(),
        Screen::Hobby => v.hobby.rows(&hobby::In { settings: &v.settings, view: &v.radio.view, source: v.radio.source, last: v.radio.settings.last, now: Instant::now() }).len(),
        _ => 0,
    }
}

/// O-14, for the tests: a stop's name, where it is drawn (x, y, w, h), and where Up, Down, Left and Right go from it.
pub type FocusStop = (String, Option<(f32, f32, f32, f32)>, [Option<usize>; 4]);

/// O-14: a list's rows looked for on each side of the focused one (focus probing): more than a 1080-line screen shows.
const ROWS_LOOKED: usize = 16;

/// O-14: Settings › Vehicle › Controls' rows for `device` (of `devices` seen), and the line beside its Back: the
/// device, what holding Select does, each action with the keys learnt for it there (the one awaiting its key says so),
/// and the reset.
fn controls_rows(c: &crate::input::controls::Controls, device: Option<&str>, devices: usize, learning: Option<crate::input::keys::Action>, reset_armed: bool) -> (Vec<MediaRow>, String) {
    let row = |text: String, note: String, current| MediaRow { text: text.into(), note: note.into(), current, ..Default::default() };
    let now = Instant::now();
    // f-install: the key test: the latest keys and what each does, until it ends (TEST_FOR after the last key).
    if let Some(seen) = c.testing(now) {
        let mut rows: Vec<MediaRow> = seen.iter().rev().map(|(d, k, does)| row(format!("{} on {d}", k.trim_start_matches("KEY_")), does.clone(), false)).collect();
        if rows.is_empty() {
            rows.push(row("Press a key on any device".into(), String::new(), false));
        }
        rows.push(row("Stop the key test".into(), String::new(), true));
        return (rows, "Key test: each key shows what it does, and does nothing else. It ends 15 s after the last key.".into());
    }
    let hold = match c.long_press() {
        LongPress::Back => "one step back",
        LongPress::Home => "Home",
    };
    let mut rows = vec![
        row(format!("Device: {}", device.unwrap_or("none yet")), if devices > 1 { "next".into() } else { String::new() }, false),
        row(format!("Hold Select: {hold}"), "switch".into(), false),
        // f-install: which press of a key the next one learnt is for.
        row(format!("Teach for: {}", c.learn_press().word()), "switch".into(), false),
    ];
    for &(a, name) in &ACTIONS {
        let keys: Vec<String> = device.map_or(Vec::new(), |d| c.learnt(d, a)).iter().map(|k| k.trim_start_matches("KEY_").to_string()).collect();
        rows.push(match learning == Some(a) {
            true => row(format!("Press the key for {name}"), "waiting".into(), true),
            false => row(name.to_string(), if keys.is_empty() { "default".into() } else { keys.join(", ") }, false),
        });
    }
    // f-install: what each control does (the help), and the key test.
    let help = device.map_or(Vec::new(), |d| c.help(d));
    let help_text = if help.is_empty() { "none learnt: the keys do their defaults".to_string() } else { help.iter().map(|(k, does)| format!("{}: {does}", k.trim_start_matches("KEY_"))).collect::<Vec<_>>().join("; ") };
    rows.push(row(format!("What this device's keys do: {help_text}"), String::new(), false));
    rows.push(row("Key test: press keys to see what each does".into(), "start".into(), false));
    rows.push(row(format!("Forget {}'s learnt keys", device.unwrap_or("this device")), String::new(), false));
    // O-20: every device back to the defaults, on a second press within CLEAR_WINDOW.
    rows.push(match reset_armed {
        true => row("Press again to reset every device".into(), String::new(), true), // the row is the question
        false => row("Reset all devices to the defaults".into(), "asks first".into(), false),
    });
    let note = match (learning, device) {
        (Some(a), _) => format!("Press the key for {} ({}) on any device, within 10 s.", ACTIONS.iter().find(|x| x.0 == a).map_or("it", |x| x.1), c.learn_press().word()),
        (None, Some(d)) => format!("The keys of {d}. Press a row, then the key to use for it."),
        (None, None) => "Press any key on a device to set its keys here.".into(),
    };
    (rows, note)
}

/// The seek bar held by the knob: ten seconds back or on, within the track; none without one.
fn seek_by(v: &View, by: i32) -> Option<UiAction> {
    v.media.now.as_ref().filter(|n| n.duration_ms > 0).map(|n| UiAction::Media(Cmd::Seek((n.position_ms as i64 + i64::from(by) * 10_000).clamp(0, n.duration_ms as i64) as u64)))
}

/// Browse offers "Play all" when its folder has music.
fn can_play_all(v: &View) -> bool {
    loaded(v).is_some_and(|f| shown(f).any(|i| i.kind == Kind::Audio))
}

fn repeat_label(r: Repeat) -> &'static str {
    match r {
        Repeat::Off => "Repeat",
        Repeat::All => "Repeat all",
        Repeat::One => "Repeat 1",
    }
}

/// Art as Slint shows it; none if its size and bytes disagree.
fn art_image(art: &Art) -> Option<slint::Image> {
    let len = art.width as usize * art.height as usize * 4;
    (art.rgba.len() == len && len > 0).then(|| slint::Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(&art.rgba, art.width, art.height)))
}

impl Ui {
    /// The UI for a `width` x `height` screen, starting on `Splash`.
    pub fn new(width: u32, height: u32) -> Self {
        // Slint keeps the platform per thread; a later `Ui` on this thread finds it already set.
        let _ = slint::platform::set_platform(Box::new(UiPlatform));
        let app = app::App::new().expect("create the Slint UI");
        let window = WINDOW.take().expect("Slint is set to another platform on this thread");
        window.set_size(slint::PhysicalSize::new(width, height));
        // The shell's measures: plain numbers, nothing drawn or loaded (tier 0).
        let (m, theme) = (metrics(height), app.global::<Theme>());
        theme.set_u(m.u);
        theme.set_pad(m.pad);
        theme.set_rail_w(m.rail_w);
        theme.set_status_h(m.status_h);
        theme.set_bar_h(m.bar_h);
        theme.set_gap(m.gap);
        app.show().expect("show the Slint UI");
        let actions = Rc::new(RefCell::new(Vec::new()));
        // Settings shows a group's sections and a section's rows side by side from 1280 px wide (Apps' five columns).
        let view = Rc::new(RefCell::new(View { narrow: apps::columns(width) < 5, ..View::default() }));
        // A tap on a button, a row or a key is done once Slint has dispatched the event (`Ui::tap`): some change this
        // UI's own state (the library's places, the keyboard).
        let taps = Rc::new(RefCell::new(Vec::new()));
        let clicked = taps.clone();
        app.on_clicked(move |b| clicked.borrow_mut().push(Tap::Button(b)));
        // R114: a long press on the status bar's clock opens Settings.
        let (held, timed) = (actions.clone(), view.clone());
        app.on_clock_held(move |down| {
            let at = std::mem::replace(&mut timed.borrow_mut().clock_down, down.then(std::time::Instant::now));
            if !down && at.is_some_and(|t| t.elapsed() >= LONG_PRESS) {
                held.borrow_mut().push(UiAction::OpenSettings);
            }
        });
        // f-install: a tap on the touch calibration's page, where the panel says it was (uncalibrated).
        let (caled, cal_view, cal_app) = (actions.clone(), view.clone(), app.as_weak());
        app.on_cal_tap(move |x, y| {
            if let Some(app) = cal_app.upgrade() {
                screen::cal_tap(&app, &mut cal_view.borrow_mut().touch_cal, &mut caled.borrow_mut(), (x, y), (width, height));
            }
        });
        // f-install: the power banner's "Stay on" tapped.
        let stayed = actions.clone();
        app.on_stay_tapped(move || stayed.borrow_mut().push(UiAction::StayOn));
        app.set_apps_cols(apps::columns(width));
        let (stepped, seen) = (actions.clone(), view.clone());
        app.on_step_setting(move |b, by| stepped.borrow_mut().extend(change(&seen.borrow(), b, by).map(UiAction::SetSetting)));
        let (slid_setting, slid_view, asked) = (actions.clone(), view.clone(), std::cell::Cell::new(None));
        app.on_slide_setting(move |b, f, last| slid_setting.borrow_mut().extend(slide_change(&slid_view.borrow(), b, f, last, &asked).map(UiAction::SetSetting)));
        let (picked, chosen) = (actions.clone(), view.clone());
        app.on_pick_setting(move |b, i| picked.borrow_mut().extend(usize::try_from(i).ok().and_then(|i| pick(&chosen.borrow(), b, i)).map(UiAction::SetSetting)));
        let tapped = taps.clone();
        app.on_row_clicked(move |i| tapped.borrow_mut().extend(usize::try_from(i).ok().map(Tap::Row)));
        let typed = taps.clone();
        app.on_key_pressed(move |i| typed.borrow_mut().extend(usize::try_from(i).ok().map(Tap::Key)));
        // w1-dsp: a DSP slider pressed or dragged: the value under the finger, once each time it changes.
        let (slid, sliding) = (actions.clone(), view.clone());
        app.on_slide(move |i, f| {
            let mut v = sliding.borrow_mut();
            let Some(field) = usize::try_from(i).ok().and_then(|i| sound::fields(v.screen, v.eq_detail.then_some(v.eq_band)).get(i).copied()) else { return };
            if let Field::Gain(b) = field {
                v.eq_band = b; // fx-dsp: Advanced opens on the band last touched
            }
            let x = sound::value(field, f);
            let a = UiAction::SetSetting(SettingChange::Dsp(DspCmd::Set(field, x)));
            let mut queued = slid.borrow_mut();
            if x != v.settings.dsp.get(field) && queued.last() != Some(&a) {
                queued.push(a);
            }
        });
        // fx-dsp: a DSP slider double-tapped: its default (a band's 0 dB, a crossover off), unless it is there already
        // (or will be, by a value still queued).
        let (zeroed, zeroing) = (actions.clone(), view.clone());
        app.on_zero(move |i| {
            let v = zeroing.borrow();
            let Some(f) = usize::try_from(i).ok().and_then(|i| sound::fields(v.screen, v.eq_detail.then_some(v.eq_band)).get(i).copied()) else { return };
            let mut queued = zeroed.borrow_mut();
            let pending = queued.iter().rev().find_map(|a| match a {
                UiAction::SetSetting(SettingChange::Dsp(DspCmd::Set(g, x))) if *g == f => Some(*x),
                _ => None,
            });
            if pending.unwrap_or(v.settings.dsp.get(f)) != f.default() {
                queued.push(UiAction::SetSetting(SettingChange::Dsp(DspCmd::Set(f, f.default()))));
            }
        });
        let (sought, playing) = (actions.clone(), view.clone());
        app.on_seek(move |f| {
            let duration = playing.borrow().media.now.as_ref().map_or(0, |n| n.duration_ms);
            if duration > 0 {
                sought.borrow_mut().push(UiAction::Media(Cmd::Seek((f64::from(f.clamp(0.0, 1.0)) * duration as f64) as u64)));
            }
        });
        // Nothing more at tier 0: Settings' rows, the registry's tiles and cards come with the shell (tier 2); album
        // art's loader starts at the first picture asked for (tier 3).
        let arts = Rc::new(RefCell::new(Arts::default()));
        let map_in = map::connect(&app);
        Self { app, window, actions, view, taps, lib_rows: None, lib_made: None, held: Default::default(), arts, np_job: None, controls: None, msgs: None, maps: None, full: true, map_in, mesh_layer: None }
    }

    /// The display's 60 Hz sizes, which the settings page offers after "auto" (R46).
    pub fn set_modes(&mut self, modes: &[(u16, u16)]) {
        self.view.borrow_mut().modes = modes.iter().map(|(w, h)| format!("{w}x{h}")).collect();
    }

    /// Tier 2 (w2-ui-shell): the shell's icons and the Race fonts, then the shell. With `animate`, the boot
    /// animation plays over the splash first (once a boot, after the first frame); without, the shell is ready at
    /// once (a display reopened later). Nothing happens a second time.
    pub fn load_shell(&mut self, animate: bool) {
        if self.view.borrow().shell != ShellState::Off {
            return;
        }
        shell::register_fonts();
        let icons = shell::icon_images(metrics(self.window.size().height).u);
        app::set_icons(&self.app.global::<Icons>(), &|name| icons.get(name).cloned().unwrap_or_default());
        let mut v = self.view.borrow_mut();
        v.icons = icons;
        self.app.global::<Live>().set_nav_icon(v.icons.get(v.nav.icon).cloned().unwrap_or_default());
        if animate {
            v.shell = ShellState::Booting(std::time::Instant::now());
            self.app.set_boot_t(0.0);
            self.app.set_booting(true);
        } else {
            v.shell = ShellState::Ready;
            self.app.set_shell_ready(true);
        }
        let audio = audio_out_label(&v.audio.0, &v.settings.audio_out);
        drop(v);
        self.app.global::<Live>().set_audio_out(audio.into());
        sync_view(&self.app, &self.view.borrow());
        self.show_source();
        self.show_links();
        self.show_panel();
    }

    /// The shell is up: loaded, and its boot animation over.
    pub fn shell_ready(&self) -> bool {
        self.view.borrow().shell == ShellState::Ready
    }

    /// Whether `load_shell` has run (the boot animation may still be playing).
    pub fn shell_loaded(&self) -> bool {
        self.view.borrow().shell != ShellState::Off
    }

    /// The values the settings page shows, and the theme, volume and day/night the shell shows. Draws nothing
    /// unless one changed.
    pub fn set_settings(&mut self, s: &Settings, bench: bool) {
        let mut v = self.view.borrow_mut();
        if v.settings.time_zone != s.time_zone {
            v.minute = None; // the clock again, in the new zone
        }
        (v.settings, v.bench) = (s.clone(), bench);
        v.guide.apply(s); // the voice on or off, its level
        v.guide.set_speed_alert(s.navigation.speed_alert);
        v.profiles = parts::profiles(std::path::Path::new(CLIMATE_DIR));
        crate::units::set(s.units());
        self.app.global::<app::DriveData>().set_speed_unit(s.units().speed_unit().into());
        drop(v);
        if let Some(p) = self.msgs.as_mut() {
            (p.share, p.roles) = (messages::share_of(&s.mesh_share), s.drive.serial.clone());
        }
        sync_view(&self.app, &self.view.borrow());
        self.show_registry();
        theme::apply(&self.app, &s.core, &s.scheme);
        let live = self.app.global::<Live>();
        live.set_volume(s.volume as i32);
        live.set_night(s.night);
        let muted = self.view.borrow().muted;
        self.volume_seen(s.volume, muted);
        let v = self.view.borrow();
        let audio = audio_out_label(&v.audio.0, &s.audio_out);
        if live.get_audio_out() != audio.as_str() {
            live.set_audio_out(audio.into());
        }
    }

    /// The mute key's state (the hub's, in memory). Draws nothing unless it changed.
    pub fn set_muted(&mut self, muted: bool) {
        self.view.borrow_mut().muted = muted;
        self.app.global::<Live>().set_muted(muted);
        let volume = self.view.borrow().settings.volume;
        self.volume_seen(volume, muted);
    }

    /// O-21: the volume or the mute changed (not the first values seen): the volume overlay for `VOLUME_FOR` from now.
    /// The App shows it only where no bottom bar shows the volume, and never over a ringing call's panel.
    fn volume_seen(&self, volume: u32, muted: bool) {
        let mut v = self.view.borrow_mut();
        if v.volume_seen.replace((volume, muted)).is_some_and(|was| was != (volume, muted)) {
            v.volume_until = Some(Instant::now() + VOLUME_FOR);
            self.app.set_volume_shown(true);
        }
    }

    /// pre2: Settings › Sound › Output and microphone is open and its cards weren't read within a second: the display
    /// thread reads them (`audio::out::cards`, no device opened) and gives them to `set_cards`.
    pub fn cards_wanted(&self) -> bool {
        let v = self.view.borrow();
        (v.screen == Screen::Settings && v.audio_page || v.screen == Screen::Devices) && v.cards_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(1))
    }

    /// pre2: Settings › Sound › Output and microphone, in Sound's place (its link's `UiAction::OpenAudioPage`); Back
    /// closes it.
    pub fn open_audio_page(&mut self) {
        let mut v = self.view.borrow_mut();
        open_audio(&mut v);
        sync_view(&self.app, &v);
    }

    pub fn set_cards(&mut self, cards: Vec<crate::audio::out::Card>) {
        let mut v = self.view.borrow_mut();
        v.cards_at = Some(Instant::now());
        if v.cards != cards {
            v.cards = cards;
            sync_view(&self.app, &v);
        }
    }

    /// O-18: About is open and its details not read since it opened: the display thread reads them (`about::read`) and
    /// gives them to `set_about`. Nothing of it is read at boot or on another page.
    pub fn about_wanted(&self) -> bool {
        let v = self.view.borrow();
        v.screen == Screen::About && v.about.is_none()
    }

    /// O-18: About's details (its slot line from oneauto_update::slots).
    pub fn set_about(&mut self, a: &crate::about::About) {
        self.app.set_about_version(a.version.as_str().into());
        let rows: Vec<MediaRow> = crate::about::rows(a).into_iter().map(|(label, value)| MediaRow { text: label.into(), note: value.into(), ..Default::default() }).collect();
        self.app.set_about_rows(ModelRc::new(VecModel::from(rows)));
        self.view.borrow_mut().about = Some(a.clone());
    }

    /// O-17: a line about the sound's card on the overlay layer for `NOTICE_FOR`; `warn` for something missing.
    fn notice(&self, v: &mut View, text: &str, warn: bool) {
        v.notice_until = Some(Instant::now() + NOTICE_FOR);
        self.app.set_notice(text.into());
        self.app.set_notice_warn(warn);
    }

    /// pre2: a short notice on the overlay layer (the steps around a hotspot move, for wireless Android Auto).
    pub fn say(&mut self, text: &str, warn: bool) {
        let mut v = self.view.borrow_mut();
        self.notice(&mut v, text, warn);
    }

    /// O-17: the mic thread found no mic when one was last wanted (`audio::mic::missing`): a call in the car says "No
    /// microphone" on its card, and once on the overlay layer (Android Auto has the screen in a projection).
    pub fn set_mic_missing(&mut self, missing: bool) {
        let mut v = self.view.borrow_mut();
        if std::mem::replace(&mut v.mic_missing, missing) != missing && missing && on_call(&v) && v.call.audio {
            self.notice(&mut v, "No microphone: the caller can't hear you", true);
        }
    }

    /// The clock, from the seconds since 1970, in the `time_zone` setting's zone: redrawn when the minute (or the
    /// units' 12 or 24 hours, or the zone) changes.
    pub fn tick(&mut self, epoch_secs: i64) {
        self.hobby_tick();
        let mut v = self.view.borrow_mut();
        let units = v.settings.units();
        let minute = (epoch_secs.div_euclid(60), units);
        if v.minute == Some(minute) {
            return;
        }
        v.minute = Some(minute);
        let offset = crate::clock::zone(&v.settings.time_zone).map_or(0, |z| crate::clock::offset(&z, epoch_secs));
        let (clock, date, greeting) = clock_text(wall_clock(epoch_secs, offset), units);
        let live = self.app.global::<Live>();
        live.set_clock(clock.into());
        live.set_date(date.into());
        live.set_greeting(greeting.into());
    }

    /// The audio thread's line (`audio::out::DIAG_LINE`): the card the status bar names. Draws nothing unless it changed.
    pub fn set_audio_line(&mut self, line: &str) {
        let mut v = self.view.borrow_mut();
        if v.audio.0 == line {
            return;
        }
        v.audio.0 = line.to_string();
        // O-17: the sound moved to another card (a USB DAC unplugged or plugged in), or has none left: said briefly.
        let card = line.strip_prefix("audio: ").and_then(|r| r.split(" (").next()).unwrap_or_default().to_string();
        match v.card.replace(card.clone()).as_deref() {
            Some(was) if card.is_empty() && !was.is_empty() => self.notice(&mut v, "No sound output", true),
            Some(was) if !card.is_empty() && was != card => self.notice(&mut v, &format!("Sound now on {card}"), false),
            _ => {}
        }
        let live = self.app.global::<Live>();
        live.set_audio_out(audio_out_label(line, &v.settings.audio_out).into());
        live.set_audio_ok(!line.is_empty());
        // w1-dsp: "Bit-perfect" or "DSP" beside the card's name, and Now Playing's format line to match.
        let mode = sound::audio_mode(line);
        if live.get_audio_mode() != mode {
            live.set_audio_mode(mode.into());
        }
        let dsp = mode == "DSP";
        if std::mem::replace(&mut v.dsp, dsp) != dsp {
            self.app.set_np_format(sound::with_dsp(v.media.now.as_ref().map_or("", |n| n.format.as_str()), dsp).into());
            drop(v);
            self.show_source();
        }
    }

    /// Android Auto's latest navigation and media status (`Metadata`), for Home's cards and the bottom bar.
    /// Draws nothing unless something shown changed.
    pub fn set_metadata(&mut self, nav: &NavUpdate, media: &MediaUpdate) {
        let (nav, aa) = (nav_view(nav), aa_media(media));
        self.view.borrow_mut().nav_aa = nav;
        self.show_nav();
        let mut v = self.view.borrow_mut();
        let live = self.app.global::<Live>();
        if v.aa != aa {
            live.set_aa_playing(aa.playing);
            live.set_aa_app(aa.app.as_str().into());
            live.set_aa_title(aa.title.as_str().into());
            live.set_aa_artist(aa.artist.as_str().into());
            live.set_aa_album(aa.album.as_str().into());
            let (pos, dur) = (aa.position_s.unwrap_or(0), aa.duration_s.filter(|&d| d > 0));
            live.set_aa_position(clock(u64::from(dur.map_or(pos, |d| pos.min(d)))).into());
            live.set_aa_duration(dur.map_or(String::new(), |d| clock(u64::from(d))).into());
            live.set_aa_progress(dur.map_or(0.0, |d| pos.min(d) as f32 / d as f32));
            v.aa = aa;
            let media = v.screen == Screen::Media;
            drop(v);
            self.show_source();
            if media {
                self.show_rows(); // O-11: Android Auto's tile
            }
        }
    }

    /// Home's turn card, the Map page's banner and the strip: Android Auto's guidance while the phone guides, else
    /// OneAuto's own. Draws nothing unless what is shown changed.
    fn show_nav(&mut self) {
        let mut v = self.view.borrow_mut();
        let (u, clock) = (crate::units::cur(), clock_now(&v.settings));
        let own = if v.nav_aa.active { None } else { v.guide.view(u, clock) };
        let (nav, is_own) = (own.clone().unwrap_or_else(|| v.nav_aa.clone()), own.is_some());
        if v.nav == nav && v.nav_own == is_own {
            return;
        }
        let live = self.app.global::<Live>();
        live.set_nav_active(nav.active);
        live.set_nav_own(is_own);
        live.set_nav_icon(v.icons.get(nav.icon).cloned().unwrap_or_default());
        live.set_nav_small_icon(v.icons.get(shell::small(nav.icon)).cloned().unwrap_or_default());
        live.set_nav_distance(nav.distance.as_str().into());
        live.set_nav_road(nav.road.as_str().into());
        live.set_nav_eta(nav.eta.as_str().into());
        live.set_nav_destination(nav.destination.as_str().into());
        let icon = |name: &str| v.icons.get(name).cloned().unwrap_or_default();
        live.set_nav_then_icon(icon(nav.then_icon));
        live.set_nav_then_road(nav.then_road.as_str().into());
        live.set_nav_remaining(nav.remaining.as_str().into());
        live.set_nav_rerouting(nav.rerouting);
        live.set_nav_current(nav.current_road.as_str().into());
        live.set_nav_stop(nav.stop.as_str().into());
        live.set_nav_can_skip(nav.can_skip);
        live.set_nav_limit(nav.limit.as_str().into());
        live.set_nav_speeding(nav.speeding);
        let lanes: Vec<app::NavLane> = nav.lanes.iter().map(|&(name, on)| app::NavLane { icon: icon(name), on }).collect();
        live.set_nav_lanes(ModelRc::new(VecModel::from(lanes)));
        (v.nav, v.nav_own) = (nav, is_own);
    }

    /// Offline navigation: what the guide shows, made again only when it (or the units, the screen, Android Auto's
    /// guidance) changed: the Map page's card and route, the turn card, the Search page's rows. A route that has just
    /// arrived is fitted on the page; guidance that has just begun is followed.
    fn nav_sync(&mut self) {
        let mut v = self.view.borrow_mut();
        let key = (v.guide.rev(), crate::units::cur(), v.nav_aa.active, v.screen);
        if v.nav_seen == Some(key) {
            return;
        }
        v.nav_seen = Some(key);
        let (u, clock, aa) = (key.1, clock_now(&v.settings), key.2);
        let phase = v.guide.phase();
        // Android Auto guiding: nothing of ours on the map (its banner is the turn card).
        let (mode, card) = (if aa { 0 } else { v.guide.mode() }, v.guide.card(u, clock));
        let ov = if aa { navigate::Overlay::default() } else { v.guide.overlay() };
        v.map.set_overlay(ov);
        if v.nav_phase != phase && !aa {
            match phase {
                navigate::Phase::Preview if v.guide.route().is_some() => v.map.fit_route(),
                navigate::Phase::Guiding => v.map.follow_car(),
                _ => {}
            }
            v.nav_phase = phase;
        }
        let d = self.app.global::<app::MapData>();
        d.set_nav_mode(mode);
        d.set_nav_title(card.title.as_str().into());
        d.set_nav_summary(card.summary.as_str().into());
        d.set_nav_problem(card.problem.as_str().into());
        d.set_nav_link(card.link);
        d.set_nav_can_start(card.can_start);
        d.set_nav_can_add(card.can_add);
        d.set_nav_has_stops(!card.stops.is_empty());
        if v.screen == Screen::NavStops {
            let names: Vec<slint::SharedString> = v.guide.stops().iter().map(|s| s.name.as_str().into()).collect();
            self.app.set_nav_can_add(names.len() < navigate::MAX_STOPS);
            self.app.set_nav_stop_names(ModelRc::new(VecModel::from(names)));
        }
        if v.screen == Screen::NavSearch {
            let rows: Vec<MediaRow> = v.guide.search.rows(v.guide.here(), u).into_iter().map(|r| MediaRow { text: r.text.into(), note: r.note.into(), ..Default::default() }).collect();
            v.nav_rows = rows.len();
            put_rows(self.app.get_nav_rows(), rows, |m| self.app.set_nav_rows(m));
            self.app.set_nav_empty(v.guide.search.empty().into());
            let chips: Vec<bool> = (0..navigate::CHIPS.len()).map(|i| v.guide.search.chip_on(i)).collect();
            self.app.set_nav_chips(ModelRc::new(VecModel::from(chips)));
            let typing = v.typing.is_some();
            drop(v);
            if !typing {
                self.show_keyboard(); // the field shows the query
            }
        } else {
            drop(v);
        }
        self.show_nav();
    }

    /// Row `i` of the Search page chosen: its route is asked for and the map shows the preview.
    fn nav_row(&mut self, i: usize) {
        let mut v = self.view.borrow_mut();
        let (here, u) = (v.guide.here(), crate::units::cur());
        let Some(row) = v.guide.search.rows(here, u).into_iter().nth(i) else { return };
        if v.guide.adding() {
            v.guide.add_stop(row.dest);
        } else {
            v.guide.choose(row.dest);
        }
        let typing = v.typing.is_some();
        drop(v);
        if typing {
            self.close_keyboard();
        }
        self.actions.borrow_mut().push(UiAction::OpenMap);
        self.nav_sync();
    }

    /// Home's Navigate entry: whether an installed pack has roads (a folder scan, no helper started), unless a test said.
    fn scan_offline_maps(&mut self) {
        let mut v = self.view.borrow_mut();
        if !v.nav_ready_set {
            v.nav_ready = v.map.media.as_ref().is_some_and(|m| oneauto_maps::packs::Packs::scan_media(m).list().iter().any(|p| p.usable() && p.route.is_some()));
        }
        self.app.global::<Live>().set_nav_offline(v.nav_ready);
    }

    /// Tests and previews: say whether offline maps with roads are installed (Home's Navigate entry).
    pub fn set_offline_maps(&mut self, ready: bool) {
        let mut v = self.view.borrow_mut();
        (v.nav_ready, v.nav_ready_set) = (ready, true);
        self.app.global::<Live>().set_nav_offline(ready);
    }

    /// A route is being asked for, shown or followed: the position keeps coming whatever the page.
    pub fn navigating(&self) -> bool {
        self.view.borrow().guide.phase() != navigate::Phase::Idle
    }

    /// Offline navigation, for the tests: the guide (its phase, route and search).
    pub fn guide(&self) -> std::cell::Ref<'_, navigate::Guide> {
        std::cell::Ref::map(self.view.borrow(), |v| &v.guide)
    }

    /// Offline navigation: the helper's client (tests and the demo: `Nav::demo()`; the image's is made at the first use).
    pub fn set_nav(&mut self, nav: crate::nav::Nav) {
        let mut v = self.view.borrow_mut();
        v.guide.set_nav(nav);
        v.nav_seen = None;
    }

    /// Offline navigation: what speaks the prompts (the app's `Voice`).
    pub fn set_speaker(&mut self, s: Arc<dyn navigate::Speak>) {
        let mut v = self.view.borrow_mut();
        v.guide.set_speaker(s);
        let settings = v.settings.clone();
        v.guide.apply(&settings);
    }

    /// The bottom bar's audio source: the local player while it plays, else Android Auto's app while the phone
    /// plays, else nothing.
    fn show_source(&self) {
        let v = self.view.borrow();
        let (source, note) = match (&v.media.now, &v.aa) {
            (Some(n), _) if !n.paused && n.format.starts_with("Bluetooth") => ("Bluetooth".to_string(), n.format.clone()),
            _ if v.radio.source.is_some() => ("Radio".to_string(), v.radio.now().2),
            (Some(n), _) if !n.paused => ("OneAuto player".to_string(), sound::with_dsp(&n.format, v.dsp)),
            (_, a) if a.playing => ("Android Auto".to_string(), a.app.clone()),
            _ => ("Nothing playing".to_string(), String::new()),
        };
        let target = media_target(&v);
        let playing = match target {
            1 if v.radio.source.is_some() => v.radio.playing,
            1 => v.media.now.as_ref().is_some_and(|n| !n.paused),
            _ => v.aa.playing,
        };
        let live = self.app.global::<Live>();
        live.set_source(source.into());
        live.set_source_note(note.into());
        live.set_media_target(target);
        live.set_media_playing(playing);
    }

    /// The status bar's links and the connect flow's wireless step, from the session and the wireless state.
    fn show_links(&self) {
        let v = self.view.borrow();
        let l = links(v.phone, v.over_air, &v.wireless);
        let live = self.app.global::<Live>();
        live.set_usb(l.usb);
        live.set_wireless(l.wireless);
        live.set_bluetooth(l.bluetooth);
        live.set_wifi(l.wifi);
        live.set_link(l.link.into());
        live.set_phone_name(if v.phone_name.is_empty() { "Android phone" } else { v.phone_name.as_str() }.into());
        self.app.set_wireless_step(wireless_step(&v.wireless));
        drop(v);
        self.show_registry();
    }

    /// R114: what the registry puts on screen: the Apps page's tiles, Home's bottom row, the rail's pinned slot and
    /// the status bar's slots, each set only where it changed. Nothing before the shell (its icons) is loaded.
    fn show_registry(&self) {
        let v = self.view.borrow();
        if v.shell == ShellState::Off {
            return;
        }
        let icon = |name: &str| v.icons.get(name).cloned().unwrap_or_default();
        let tiles: Vec<AppTile> = apps::listed(v.phone, &v.wireless).iter().map(|a| AppTile { id: a.open, name: if a.id == "messages" && v.mesh_unread > 0 { format!("{} ({})", a.name, v.mesh_unread).into() } else { a.name.into() }, icon: icon(a.icon) }).collect();
        if !self.app.get_apps().iter().eq(tiles.iter().cloned()) {
            self.app.set_apps(ModelRc::new(VecModel::from(tiles)));
        }
        let cards = home_cards(&v, &self.app.get_wireless_line());
        if !self.app.get_cards().iter().eq(cards.iter().cloned()) {
            self.app.set_cards(ModelRc::new(VecModel::from(cards)));
        }
        // The status bar's battery, as the Phone card has it (L4).
        let battery = phone_battery(&v).0;
        if self.app.global::<Live>().get_phone_battery() != battery.as_str() {
            self.app.global::<Live>().set_phone_battery(battery.into());
        }
        // GPS, radio, vehicle data and a call, each only while its feature is there: seam(gps), seam(radio) and
        // seam(calls) add theirs here; today only the vehicle's (OBD-II, once its polling runs) can be.
        let slots: Vec<StatusSlot> = v.vehicle_slot.iter().map(|&(text, ok)| StatusSlot { icon: icon("gauge-s"), text: text.into(), ok }).collect();
        if !self.app.get_slots().iter().eq(slots.iter().cloned()) {
            self.app.set_slots(ModelRc::new(VecModel::from(slots)));
        }
        let pinned = apps::pinned(&v.settings.pinned, v.phone, &v.wireless);
        let live = self.app.global::<Live>();
        live.set_pinned_icon(icon(pinned.icon));
        if live.get_pinned_name() != pinned.name {
            live.set_pinned_name(pinned.name.into());
        }
        live.set_pinned_active(v.screen == pinned.page || (pinned.page == Screen::Vehicle && v.screen == Screen::Drive));
    }

    /// R114, reserved for a reverse camera (seam(camera)): the overlay layer covers whatever page is up at once,
    /// transparent so the video plane under it shows, and takes every tap and key; the page keeps its state for when
    /// it goes. Draws nothing unless it changed.
    pub fn set_overlay(&mut self, on: bool) {
        self.view.borrow_mut().overlay = on;
        if on {
            self.app.set_focused(ButtonId::None);
        }
        self.app.set_overlay(on);
    }

    /// b2-split: how the projection's video sits on screen (`None`: the whole screen, Full), as the display thread
    /// placed it; the router has the same region. Inside the shell (Shell) the rail and the status bar stay around it;
    /// in Split and Strip the side shows beside it; the region stays clear for the video. During the projection a
    /// change gives the knob back to the phone. Draws nothing unless it changed.
    pub fn set_layout(&mut self, layout: Option<ProjectionLayout>) {
        let size = self.window.size();
        let side = layout.filter(|l| l.mode != LayoutMode::Shell).and_then(|l| beside(l.region, (size.width, size.height)));
        let r = side.unwrap_or(Rect { x: 0, y: 0, w: 0, h: 0 });
        let app = &self.app;
        app.set_side_x(r.x as f32);
        app.set_side_y(r.y as f32);
        app.set_side_w(r.w as f32);
        app.set_side_h(r.h as f32);
        app.set_aa_inside(layout.is_some_and(|l| l.mode == LayoutMode::Shell));
        let mut v = self.view.borrow_mut();
        v.layout = layout.map(|l| l.mode);
        v.region = layout.map(|l| l.region);
        if v.screen == Screen::Projection {
            app.set_focused(ButtonId::None);
        }
    }

    /// b2-split: the shell around the projection has the knob (Menu gave it, its outline is up): the keyboard's
    /// arrows, Enter and Back are the UI's then (`Router::set_knob`), not the phone's.
    pub fn holds_knob(&self) -> bool {
        let v = self.view.borrow();
        v.screen == Screen::Projection && focus_line(&v, true, 0).contains(&Stop::Button(self.app.get_focused()))
    }

    /// The pairing panel where `pair_panel` puts it.
    fn show_panel(&self) {
        let v = self.view.borrow();
        self.app.set_pair_panel(pair_panel(v.screen, v.pairing || v.noted, v.shown.is_some()));
    }


    /// Home's wireless line, and the pairing panel (R125): on Settings while the window is open, or after a tap on
    /// Pair phone that it can't open yet (T7 M6), and on Home too while a code waits for an answer. `off` is the
    /// launcher's reason. Draws nothing unless something changed.
    pub fn set_wireless(&mut self, state: &WirelessState, off: Option<&str>) {
        // A session over TCP is the phone on the car's Wi-Fi, whatever step the wireless side last saw (the realme on
        // the Pi never sends WPP's ConnectStatus, so it stays at Connecting); a pairing window still shows.
        // And a cable session is no wireless one, though the phone stays joined to the hotspot (round 2, C).
        let (joined, ready) = (WirelessState::Projecting, WirelessState::Ready);
        let (over_air, cable) = { let v = self.view.borrow(); (v.phone && v.over_air, v.phone && !v.over_air) };
        let state = match state {
            WirelessState::Pairing { .. } => state,
            _ if over_air => &joined,
            WirelessState::Projecting | WirelessState::Connecting(_) if cable => &ready,
            _ => state,
        };
        // Safe mode's message takes the line: wireless is what it turned off. seam(ui-shell): a banner of its own.
        let notice = self.view.borrow().update_notice.clone();
        let line = crate::health::safe_mode_line().map(str::to_string).or(notice).unwrap_or_else(|| wireless_line(state, off));
        let line_changed = self.app.get_wireless_line() != line.as_str();
        if line_changed {
            self.app.set_wireless_line(line.into());
        }
        let (pairing, shown, secs) = match state {
            WirelessState::Pairing { secs_left, request } => (true, request.clone(), *secs_left),
            _ => (false, None, 0),
        };
        let code = shown.as_ref().map(|c| pair_code(c.code)).unwrap_or_default();
        if self.app.get_pair_code() != code.as_str() {
            self.app.set_pair_code(code.as_str().into());
        }
        let secs = format!("Closes in {secs} s");
        if self.app.get_pair_secs() != secs.as_str() {
            self.app.set_pair_secs(secs.into());
        }
        let digits: Vec<slint::SharedString> = code.chars().map(|c| c.to_string().into()).collect();
        if !self.app.get_pair_digits().iter().eq(digits.iter().cloned()) {
            self.app.set_pair_digits(ModelRc::new(VecModel::from(digits)));
        }
        self.app.set_pairing(pairing);
        self.app.set_pair_request(shown.is_some());
        let mut v = self.view.borrow_mut();
        // Review M8: the tap was answered once the window opens; a later drop of BlueZ shows no note nobody asked for.
        v.pair_tapped &= !pairing;
        let note = if v.pair_tapped { pair_note(state, off, v.settings.wireless) } else { String::new() };
        if self.app.get_pair_note() != note.as_str() {
            self.app.set_pair_note(note.as_str().into());
        }
        (v.pairing, v.shown, v.noted) = (pairing, shown, !note.is_empty());
        let changed = std::mem::replace(&mut v.wireless, state.clone()) != *state;
        drop(v);
        if changed {
            self.show_links();
        } else if line_changed {
            self.show_registry(); // the Phone card's line
        }
        self.show_panel();
    }

    /// N-2: the Software update page, from the update worker's model; each property set only when it changed.
    pub fn set_update(&mut self, p: &oneauto_update::ui::Page) {
        let app = &self.app;
        let text = |get: String, set: &dyn Fn(slint::SharedString), new: &str| {
            if get != new {
                set(new.into());
            }
        };
        text(app.get_update_installed().into(), &|x| app.set_update_installed(x), &p.installed);
        text(app.get_update_result().into(), &|x| app.set_update_result(x), &p.result);
        text(app.get_update_status().into(), &|x| app.set_update_status(x), &p.status);
        text(app.get_update_notes().into(), &|x| app.set_update_notes(x), &p.notes);
        text(app.get_update_auto().into(), &|x| app.set_update_auto(x), &p.auto);
        text(app.get_update_title().into(), &|x| app.set_update_title(x), &p.title);
        text(app.get_update_hint().into(), &|x| app.set_update_hint(x), &p.hint);
        text(app.get_update_detail().into(), &|x| app.set_update_detail(x), &p.detail);
        app.set_update_stage(p.stage as i32);
        app.set_update_failed(p.failed);
        let (label, on) = p.button.as_ref().map_or((String::new(), true), |b| (b.1.clone(), b.2));
        text(app.get_update_action().into(), &|x| app.set_update_action(x), &label);
        app.set_update_action_on(on);
        app.set_update_percent(p.percent.map_or(-1, i32::from));
        let button = p.button.as_ref().filter(|b| b.2).map(|b| b.0);
        let mut v = self.view.borrow_mut();
        let changed = v.update_button != button;
        v.update_button = button;
        drop(v);
        // The action came or went: the knob's line changes; a focus on it moves to Back.
        if changed && button.is_none() && self.app.get_focused() == ButtonId::UpdateAction {
            self.app.set_focused(ButtonId::Back);
        }
    }

    /// The Calibrate microphone page's model (the display thread's capture, each frame while it shows).
    pub fn set_miccal(&mut self, p: &miccal::Page) {
        let app = &self.app;
        app.set_miccal_status(p.status.as_str().into());
        app.set_miccal_hint(p.hint.as_str().into());
        app.set_miccal_current(p.current.as_str().into());
        app.set_miccal_action(p.action.into());
        app.set_miccal_percent(p.percent);
        app.set_miccal_level(p.level);
        app.set_miccal_failed(p.failed);
        app.set_miccal_reset_on(p.reset_on);
    }

    /// N-2: Home's line for an update's outcome or one found when online (none: the wireless line). Takes effect at
    /// the next `set_wireless`.
    pub fn set_update_notice(&mut self, line: Option<String>) {
        self.view.borrow_mut().update_notice = line;
    }

    /// The diagnostics page's text. Draws nothing unless one changed.
    pub fn set_diag(&mut self, d: &Diag) {
        let (info, log) = (d.info(), d.log.as_str());
        if self.app.get_diag_info() != info.as_str() {
            self.app.set_diag_info(info.into());
        }
        if self.app.get_diag_log() != log {
            self.app.set_diag_log(log.into());
        }
    }

    /// w1-sys: whether a reliable source (an RTC, the network, the phone) set the clock (the power thread's
    /// `clock_verified`); without one the status bar marks the time "?". Draws nothing unless it changed.
    pub fn set_clock_verified(&mut self, verified: bool) {
        self.app.global::<Live>().set_clock_verified(verified);
    }

    /// f-install: the power banner offers "Stay on" (the grace period runs): a tap on it, over any screen.
    pub fn set_stay_offer(&mut self, on: bool) {
        if self.app.get_banner_stay() != on {
            self.app.set_banner_stay(on);
        }
    }

    /// The software dim's black overlay (percent) and the power banner, over every screen (docs/design/power-clock.md).
    /// Draws nothing unless one changed.
    pub fn set_power(&mut self, dim: u8, banner: &str) {
        self.app.set_dim(f32::from(dim.min(100)) / 100.0);
        if self.app.get_banner() != banner {
            self.app.set_banner(banner.into());
        }
    }

    pub fn set_screen(&mut self, s: Screen) {
        self.view.borrow_mut().pair_tapped = false; // a note is for the visit it was asked on
        if s != Screen::Settings {
            let mut v = self.view.borrow_mut();
            (v.audio_page, v.sheet, v.confirm) = (false, None, None); // pre2: the cards are read only while they show
        }
        self.view.borrow_mut().power_armed = None; // O-1: Restart's question is for this visit
        if self.view.borrow().screen != s {
            let mut v = self.view.borrow_mut();
            (v.last_focus, v.last_row) = (None, 0); // O-14: "where the focus was" is this page's
            (v.radio.edit, v.radio.sel) = (false, None); // f-radio: the Radio page opens on its list, not editing
        }
        if let Some(c) = self.controls.as_ref().filter(|_| s != Screen::Controls) {
            c.cancel_learning(); // O-14: "press the key for ..." is for its page
            self.view.borrow_mut().controls_reset_armed = None; // O-20: and Reset all's question
        }
        // Leaving the page the pairing panel waits on closes the window (a code waiting shows on every page).
        let v = self.view.borrow();
        if v.pairing && v.shown.is_none() && pair_panel(v.screen, true, false) && !pair_panel(s, true, false) {
            self.actions.borrow_mut().push(UiAction::CancelPairing);
        }
        drop(v);
        if s != Screen::About {
            let mut v = self.view.borrow_mut();
            v.about = None; // O-18: read again at the next visit
        }
        if s != Screen::Vehicle {
            let mut v = self.view.borrow_mut();
            (v.codes_open, v.clear_armed) = (false, None);
            v.forget_armed = v.forget_armed.filter(|_| s == Screen::Phone);
            sync_view(&self.app, &v);
        }
        let changed = std::mem::replace(&mut self.view.borrow_mut().screen, s) != s;
        if changed && s == Screen::TouchCal {
            screen::cal_start(&self.app, &mut self.view.borrow_mut().touch_cal); // f-install: from the first cross
        }
        if changed {
            let mut v = self.view.borrow_mut();
            (v.held, v.eq_detail, v.dsp_panel, v.net_panel) = (None, false, None, None);
            // vehnet: the sniffer stops when its page goes.
            if v.devices_mode == devices::Mode::Sniffer {
                self.actions.borrow_mut().push(UiAction::Can(oneauto_can::proto::Cmd::Sniff(None)));
            }
            v.devices_mode = devices::Mode::List;
        }
        // A row of another list; or a page's focus as the projection starts: the knob is the phone's there (b2-split).
        if changed && (self.app.get_focused() == ButtonId::Row || s == Screen::Projection) {
            self.app.set_focused(ButtonId::None);
        }
        self.app.set_page_kind(page_kind(s));
        self.app.set_screen(s);
        if changed && s == Screen::Devices {
            self.show_devices(); // devices: the rows at once; the display thread's Info follows
        }
        if changed && s == Screen::Maps {
            self.maps.get_or_insert_with(maps::Page::real).open();
        }
        if changed && matches!(s, Screen::Settings | Screen::Devices) {
            // The dashcam's camera choice: what is plugged in now (sysfs, a few small reads, once per visit).
            let sys = Path::new("/sys");
            let usb = oneauto_camera::capture_devices(sys).into_iter().map(|d| (d.path, d.name)).collect();
            self.set_cameras(usb, oneauto_camera::csi_present(sys));
        }
        if changed && s == Screen::Messages {
            self.msgs.get_or_insert_with(|| msgs_page(messages::Page::new, &self.view.borrow().settings)).open(Instant::now()); // f-mesh: made at the first visit
            self.show_messages();
        }
        if changed && s == Screen::Home {
            self.scan_offline_maps();
        }
        // f-radio hobby modes: the element files and the clock read again at each visit (and for Settings' file list).
        if changed && matches!(s, Screen::Hobby | Screen::Settings) {
            let mut v = self.view.borrow_mut();
            v.hobby.scan();
            if s == Screen::Hobby {
                v.hobby.clock = v.hobby.fixed.or_else(|| hobby::clock_set(std::path::Path::new(crate::clock::SOURCE_PATH)));
                (v.hobby.picked, v.hobby_at) = (None, None);
            }
        }
        if changed && s == Screen::NavStops {
            self.view.borrow_mut().nav_seen = None;
            self.nav_sync();
        }
        if changed && s == Screen::Climate {
            self.show_climate();
        }
        if changed && s == Screen::NavSearch {
            let mut v = self.view.borrow_mut();
            let (saved, dir) = (v.map.places().clone(), v.map.data());
            v.guide.search.open(saved, dir);
            v.nav_seen = None;
            drop(v);
            self.nav_sync();
        }
        if changed && s == Screen::Map {
            let mut v = self.view.borrow_mut();
            (v.nav_seen, v.nav_phase) = (None, navigate::Phase::Idle); // a route in view is fitted, or followed, again
            v.map.open(); // f-maps: the drives' map files looked for again
            // g-batch: the Mesh layer on: the radio's link starts with the map, so its nodes show without Messages first.
            if !v.map.hidden[2] {
                self.msgs.get_or_insert_with(|| msgs_page(messages::Page::for_map, &v.settings));
            }
        }
        if changed {
            (self.view.borrow_mut().controls_until, self.view.borrow_mut().swallowed) = (None, false); // a video starts bare
            self.app.set_video_controls(false);
            let mut v = self.view.borrow_mut();
            if matches!(s, Screen::Browse | Screen::Library | Screen::Dashcam) {
                v.last_list = Some(s);
            }
            if s == Screen::Dashcam {
                (v.dash_ask, v.dash_sel) = (false, None);
            }
            let typing = v.typing.take().is_some(); // the keyboard belongs to the screen it was opened on
            drop(v);
            if typing {
                self.show_keyboard();
            }
            sync_view(&self.app, &self.view.borrow()); // w1-dsp: the new page's own (the DSP pages' sliders)
            self.show_rows();
            self.show_panel();
            self.show_registry(); // the pinned slot lights on its app's page
            self.show_dashcam();
        }
    }

    /// The media screens' state (R163). Draws nothing unless something shown changed: Now Playing's
    /// times and bar move in whole seconds, so a playing track redraws once a second at most.
    pub fn set_media(&mut self, m: &MediaView) {
        let mut v = self.view.borrow_mut();
        if v.media == *m {
            return;
        }
        let old = std::mem::replace(&mut v.media, m.clone());
        drop(v);
        let now = m.now.as_ref();
        let app = &self.app;
        app.set_media_error(m.error.as_deref().unwrap_or("").into());
        app.set_media_title(now.filter(|n| !n.paused).map_or("", |n| n.title.as_str()).into());
        app.set_has_track(now.is_some());
        app.set_np_title(now.map_or("Nothing playing", |n| n.title.as_str()).into());
        app.set_np_artist(now.map_or("", |n| n.artist.as_str()).into());
        app.set_np_album(now.map_or("", |n| n.album.as_str()).into());
        app.set_np_format(sound::with_dsp(now.map_or("", |n| n.format.as_str()), self.view.borrow().dsp).into());
        let (pos, dur) = now.map_or((0, 0), |n| (n.position_ms / 1000, n.duration_ms / 1000));
        let pos = if dur > 0 { pos.min(dur) } else { pos };
        app.set_np_position(clock(pos).into());
        app.set_np_duration(if dur > 0 { clock(dur).into() } else { "".into() });
        app.set_np_total_s(i32::try_from(dur).unwrap_or(i32::MAX));
        let from = m.queue.get(m.current).and_then(|q| m.sources.iter().find(|s| s.id == q.source));
        app.set_np_source(from.map_or("", |s| s.name.as_str()).into());
        app.set_np_progress(if dur > 0 { pos as f32 / dur as f32 } else { 0.0 });
        app.set_np_paused(now.is_some_and(|n| n.paused));
        app.set_np_shuffle(now.is_some_and(|n| n.shuffle));
        let repeat = now.map_or(Repeat::Off, |n| n.repeat);
        app.set_np_repeat(repeat_label(repeat).into());
        app.set_np_repeat_on(repeat != Repeat::Off);
        let video = m.video.as_ref();
        app.set_video_start_over(video.is_some_and(|x| x.start_over));
        app.set_video_audio(video.and_then(|x| x.tracks.get(x.track)).map_or("", String::as_str).into());
        let sub = video.and_then(|x| x.sub.and_then(|i| x.subs.get(i)));
        app.set_video_subs(match (video, sub) {
            (Some(x), None) if !x.subs.is_empty() => "off",
            (_, Some(label)) => label.as_str(),
            _ => "none",
        }.into());
        app.set_can_save(!m.queue.is_empty());
        // The media thread's art, else the current file's, fetched here (Task 24); set only when it may differ.
        let art = old.now.as_ref().map(|n| n.art.as_ref()) != m.now.as_ref().map(|n| n.art.as_ref());
        if art || old.queue.get(old.current) != m.queue.get(m.current) || old.sources != m.sources {
            self.show_np_art();
        }
        // O-11: the tiles say what plays from each source, and offer the videos left part-way.
        let playing = |m: &MediaView| m.now.as_ref().map(|n| (n.title.clone(), n.paused));
        let listed = |m: &MediaView| (m.sources.clone(), m.notes.clone(), m.queue.clone(), m.current, m.bad.clone(), playing(m), m.library.clone(), m.playlists.clone(), m.videos.clone());
        if listed(&old) != listed(m) {
            self.show_rows();
        }
        self.show_source();
        self.show_radio_now();
    }

    /// f-radio: while the radio is the source, Home's card, the bottom bar and the chip show its station.
    fn show_radio_now(&self) {
        let v = self.view.borrow();
        if v.radio.source.is_none() {
            return;
        }
        let (name, text, line) = v.radio.now();
        let app = &self.app;
        app.set_media_title(if v.radio.playing { name.as_str() } else { "" }.into());
        app.set_has_track(true);
        app.set_np_title(name.into());
        app.set_np_artist(text.into());
        app.set_np_album("".into());
        app.set_np_format(line.into());
        app.set_np_source("Radio".into());
        app.set_np_position("".into());
        app.set_np_duration("".into());
        app.set_np_progress(0.0);
        app.set_np_paused(!v.radio.playing);
        app.set_np_has_art(false);
    }

    /// f-radio: the radio's state, its settings and its view, from the display thread; the page redrawn if shown.
    pub fn set_radio(&mut self, view: &crate::radio::RadioView, settings: &crate::radio::RadioSettings, source: Option<oneauto_radio::arbiter::Mode>, playing: bool) {
        let mut v = self.view.borrow_mut();
        let was = v.radio.source.is_some();
        let p = &mut v.radio;
        if p.view == *view && p.settings == *settings && p.source == source && p.playing == playing {
            return;
        }
        (p.view, p.settings, p.source, p.playing) = (view.clone(), settings.clone(), source, playing);
        let (screen, media) = (v.screen, v.screen == Screen::Media);
        drop(v);
        if screen == Screen::Radio {
            radio::sync(&self.app, &self.view.borrow().radio);
        }
        if screen == Screen::RadioTools {
            radio::sync_tools(&self.app, &self.view.borrow().radio);
        }
        if screen == Screen::Emergency {
            radio::sync_emergency(&self.app, &self.view.borrow().radio);
        }
        if screen == Screen::Hobby {
            self.sync_hobby();
        }
        if media {
            self.show_rows();
        }
        self.show_source();
        if source.is_some() {
            self.show_radio_now();
        } else if was {
            // The radio stopped: the local player's own again.
            let m = self.view.borrow().media.clone();
            self.view.borrow_mut().media = MediaView::default();
            self.set_media(&m);
        }
    }

    /// f-radio hobby modes, for the tests and the renders: the media partition's mount point and a fixed clock (Unix
    /// seconds) for the satellite predictions, and the Hobby page's tab.
    pub fn set_hobby_demo(&mut self, media: PathBuf, clock: f64, tab: hobby::Tab) {
        let mut v = self.view.borrow_mut();
        (v.hobby.media, v.hobby.fixed, v.hobby.clock, v.hobby.tab, v.hobby.pass) = (Some(media), Some(clock), Some(clock), tab, 0);
        v.hobby.computed = None;
        v.hobby.scan();
    }

    /// The predictor's work waited for (at most 60 s), then the page drawn: for the tests and the renders.
    pub fn hobby_settle(&mut self) {
        let end = Instant::now() + Duration::from_secs(60);
        loop {
            {
                let g = &mut *self.view.borrow_mut();
                g.hobby.work(&hobby::In { settings: &g.settings, view: &g.radio.view, source: g.radio.source, last: g.radio.settings.last, now: Instant::now() });
                if g.hobby.tab != hobby::Tab::Passes || (!g.hobby.busy() && g.hobby.computed.is_some()) || Instant::now() > end {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        self.sync_hobby();
    }

    /// f-radio hobby modes: the Hobby page drawn from what the radio last said.
    fn sync_hobby(&self) {
        let v = self.view.borrow();
        hobby::sync(&self.app, &v.hobby, &hobby::In { settings: &v.settings, view: &v.radio.view, source: v.radio.source, last: v.radio.settings.last, now: Instant::now() });
    }

    /// f-radio hobby modes, each loop: an APRS or sonde mode tuned stays on the frequency the setting names (the setting
    /// changed under it); on the Hobby page the clock, the predictor's work and the redraw (ages, the sky plot) every
    /// `REDRAW` (half a second while the predictor runs).
    fn hobby_tick(&mut self) {
        use oneauto_radio::arbiter::Mode;
        let now = Instant::now();
        let mut g = self.view.borrow_mut();
        let v = &mut *g;
        let want = match v.radio.source {
            Some(Mode::Aprs { hz }) if hz != v.settings.aprs_hz => Some(Mode::Aprs { hz: v.settings.aprs_hz }),
            Some(Mode::Sonde { hz }) if hz != v.settings.sonde_hz => Some(Mode::Sonde { hz: v.settings.sonde_hz }),
            _ => None,
        };
        if want.is_none() {
            v.hobby.asked = None;
        }
        if let Some(m) = want.filter(|m| v.hobby.asked != Some(*m)) {
            v.hobby.asked = Some(m);
            self.actions.borrow_mut().push(UiAction::Radio(crate::radio::RadioCmd::Tune(m)));
        }
        if v.screen != Screen::Hobby || v.hobby_at.is_some_and(|t| now.duration_since(t) < if v.hobby.busy() { Duration::from_millis(500) } else { hobby::REDRAW }) {
            return;
        }
        v.hobby_at = Some(now);
        v.hobby.clock = v.hobby.fixed.or_else(|| hobby::clock_set(std::path::Path::new(crate::clock::SOURCE_PATH)));
        v.hobby.work(&hobby::In { settings: &v.settings, view: &v.radio.view, source: v.radio.source, last: v.radio.settings.last, now });
        drop(g);
        self.sync_hobby();
    }

    /// f-radio: a call rings, is dialled or runs (a gap for the radio, §5).
    pub fn in_call(&self) -> bool {
        rings_or_runs(&self.view.borrow())
    }

    /// Now Playing's art: the media thread's, else the current file's own or its folder's, once fetched.
    fn show_np_art(&mut self) {
        let v = self.view.borrow();
        let now = v.media.now.as_ref();
        let given = now.and_then(|n| n.art.as_ref());
        let job = now.filter(|_| given.is_none()).and_then(|_| v.media.queue.get(v.media.current)).and_then(|q| {
            let root = v.media.sources.iter().find(|s| s.id == q.source)?.root.clone();
            Some(Job { source: q.source.clone(), root, rel: q.rel.clone(), px: NOW_PX })
        });
        let image = match (given, &job) {
            (Some(a), _) => art_image(a),
            (None, Some(j)) => self.arts.borrow_mut().now(j.clone()),
            (None, None) => None,
        };
        drop(v);
        self.np_job = job;
        self.app.set_np_has_art(image.is_some());
        self.app.set_np_art(image.unwrap_or_default());
    }

    /// Browse shows `rel` of `source`, loading until `set_folder` brings its items: no tap meanwhile acts
    /// on the rows of the folder before.
    pub fn browse(&mut self, source: &str, rel: &Path) {
        let mut v = self.view.borrow_mut();
        (v.folder, v.loading) = (Some(Folder { source: source.to_string(), rel: rel.to_path_buf(), ..Default::default() }), true);
        drop(v);
        self.show_rows();
    }

    /// Browse's items, read by `Folder::read` off this thread; a folder no longer asked for is dropped.
    pub fn set_folder(&mut self, f: Folder) {
        let mut v = self.view.borrow_mut();
        if v.folder.as_ref().is_none_or(|w| w.source != f.source || w.rel != f.rel) {
            return;
        }
        (v.folder, v.loading) = (Some(f), false);
        drop(v);
        self.show_rows();
    }

    /// O-11: what source `id` holds in the library (artists, albums, songs, videos; `None`: every source), kept until
    /// the library changes; none before the library has it.
    fn held(&mut self, id: Option<&str>) -> Option<[usize; 4]> {
        let lib = self.view.borrow().media.library.clone()?;
        if id.is_some_and(|id| lib.source(id).is_none()) {
            return None;
        }
        let at = Arc::as_ptr(&lib) as usize;
        if self.held.0 != at {
            self.held = (at, Default::default());
        }
        let count = || {
            let h = held(&lib, id);
            [h.artists.len(), h.albums.len(), h.songs.len(), h.videos.len()]
        };
        Some(*self.held.1.entry(id.unwrap_or_default().to_string()).or_insert_with(count))
    }

    /// The tiles on screen (O-11): Media home's, or a source's page's; none on any other.
    fn tiles(&mut self) -> Vec<(MediaTile, TileGo)> {
        let (screen, hub, scope) = {
            let v = self.view.borrow();
            (v.screen, is_hub(&v), v.scope.clone())
        };
        if screen == Screen::Media {
            let ids: Vec<String> = self.view.borrow().media.sources.iter().map(|s| s.id.clone()).collect();
            let held = ids.into_iter().filter_map(|id| Some((id.clone(), self.held(Some(&id))?))).collect();
            return media_tiles(&self.view.borrow(), &held);
        }
        if !hub {
            return Vec::new();
        }
        let held = self.held(scope.as_deref());
        hub_tiles(&self.view.borrow(), held)
    }

    /// A tile tapped (or Enter on it).
    fn tile_go(&mut self, go: TileGo) {
        match go {
            TileGo::Actions(a) => self.actions.borrow_mut().extend(a),
            TileGo::Source(id) => {
                let mut v = self.view.borrow_mut();
                (v.scope, v.lib, v.delete_armed) = (Some(id), vec![Place::Home], false);
                drop(v);
                self.actions.borrow_mut().push(UiAction::OpenLibrary);
                self.show_rows(); // already on the library: its page now
            }
            TileGo::Place(p) => self.go(p),
            TileGo::Nothing => {}
        }
    }

    /// The list for the screen shown, its title and the Play all button; set only where they changed.
    fn show_rows(&mut self) {
        let tiles: Vec<(MediaTile, TileGo)> = self.tiles();
        let strips = tiles.iter().take_while(|t| t.0.strip).count();
        let tiles: Vec<MediaTile> = tiles.into_iter().map(|t| t.0).collect();
        let app = &self.app;
        if !app.get_tiles().iter().eq(tiles.iter().cloned()) {
            if tiled(&self.view.borrow()) && app.get_focused() == ButtonId::Row && app.get_focused_row() as usize >= tiles.len() {
                app.set_focused(ButtonId::None);
            }
            app.set_tiles(ModelRc::new(VecModel::from(tiles)));
        }
        app.set_tile_strips(strips as i32);
        app.set_lib_hub(is_hub(&self.view.borrow()));
        if self.view.borrow().screen == Screen::Library {
            return self.show_library();
        }
        self.lib_made = None;
        let v = self.view.borrow();
        let (title, mut rows, empty, first) = media_rows(&v);
        let play_all = can_play_all(&v);
        let covers = folder_covers(&v);
        drop(v);
        if !covers.is_empty() {
            for (i, row) in rows.iter_mut().enumerate() {
                row.thumb = true;
                row.art = covers.get(i).and_then(|job| self.arts.borrow_mut().row(job.clone(), i)).unwrap_or_default();
            }
        }
        let app = &self.app;
        if !app.get_rows().iter().eq(rows.iter().cloned()) {
            if app.get_focused() == ButtonId::Row && app.get_focused_row() as usize >= rows.len() {
                app.set_focused(ButtonId::None);
            }
            put_rows(app.get_rows(), rows, |m| app.set_rows(m)); // in place: a cover coming in keeps the scroll
        }
        app.set_list_title(title.into());
        app.set_list_empty(empty.into());
        app.set_first_row(first as i32);
        app.set_can_play_all(play_all);
    }

    /// The Vehicle screen from the telemetry at `now` (freshness is against it). Draws nothing unless something changed.
    pub fn set_vehicle(&mut self, t: &Telemetry, now: std::time::Instant) {
        let gauges = vehicle::gauges(t, now);
        if !self.app.get_gauges().iter().eq(gauges.iter().cloned()) {
            self.app.set_gauges(ModelRc::new(VecModel::from(gauges)));
        }
        self.app.set_simulated(t.source == ObdSource::Simulated);
        let mut v = self.view.borrow_mut();
        v.logging = matches!(t.logging, Logging::On(_));
        if v.clear_armed.is_some_and(|at| at.elapsed() >= CLEAR_WINDOW) {
            v.clear_armed = None;
        }
        sync_view(&self.app, &v);
        // R114: Home's Vehicle card and the status bar's slot (was seam(obd)), from the same telemetry.
        let (card, slot) = (Some(vehicle::card(t, now)), vehicle::slot(t));
        let registry = v.vehicle_card != card || v.vehicle_slot != slot;
        (v.vehicle_card, v.vehicle_slot) = (card, slot);
        drop(v);
        if registry {
            self.show_registry();
        }
        self.app.global::<Live>().set_rpm_lights(vehicle::rpm_lights(t, now));
        let app = &self.app;
        let text = |shown: slint::SharedString, want: String, set: &dyn Fn(slint::SharedString)| {
            if shown != want.as_str() {
                set(want.into());
            }
        };
        text(app.get_vehicle_status(), vehicle::status_line(t), &|s| app.set_vehicle_status(s));
        text(app.get_vehicle_info(), vehicle::info_line(t), &|s| app.set_vehicle_info(s));
        text(app.get_trip_line(), vehicle::trip_line(t), &|s| app.set_trip_line(s));
        text(app.get_codes_text(), vehicle::codes_text(t), &|s| app.set_codes_text(s));
        text(app.get_log_label(), vehicle::log_label(&t.logging).into(), &|s| app.set_log_label(s));
    }

    /// drive: the Drive views and the alerts from the Drive model at `now` (ui::drive), each value set only when it
    /// changed. True when the takeover has just come up: the display thread leaves the projection or a video for it.
    pub fn set_drive(&mut self, d: &crate::vehicle::drive::Drive, alerts: &(Option<crate::vehicle::drive::Shown>, Option<crate::vehicle::drive::Shown>, Option<crate::vehicle::drive::Shown>), now: Instant) -> bool {
        let mut v = self.view.borrow_mut();
        if d.heard.len() != v.heard.len() || d.heard.iter().zip(&v.heard).any(|(h, id)| h.id != *id) {
            v.heard = d.heard.iter().map(|h| h.id.clone()).collect();
        }
        let take = alerts.0.is_some();
        let (new, changed) = (take && !v.take_on, take != v.take_on);
        v.take_on = take;
        let (view, settings, units) = (v.drive_view, v.settings.drive.clone(), v.settings.units());
        if v.clear_armed.is_some_and(|at| at.elapsed() >= CLEAR_WINDOW) {
            v.clear_armed = None;
            self.app.set_clear_armed(false);
        }
        drop(v);
        drive::show(&self.app, d, &settings, units, view, alerts, now);
        if new && matches!(self.view.borrow().screen, Screen::Projection | Screen::Video) {
            self.actions.borrow_mut().push(UiAction::OpenDrive);
        }
        if new && self.view.borrow().shell == ShellState::Ready {
            self.app.set_focused(ButtonId::AlertAck);
        } else if changed && !take && self.app.get_focused() == ButtonId::AlertAck {
            self.app.set_focused(ButtonId::None);
            self.keep_focus();
        }
        new
    }

    /// drive: the view the Drive page shows (ui::drive::VIEWS), and a view shown (the renders, the tests).
    pub fn drive_view(&self) -> usize {
        self.view.borrow().drive_view
    }

    pub fn set_drive_view(&mut self, view: usize) {
        let mut v = self.view.borrow_mut();
        v.drive_view = view % drive::VIEWS.len();
        sync_view(&self.app, &v);
    }

    /// The phone's make and model from the session (`Metadata`'s, empty until it says). Draws nothing unless it changed.
    /// f-maps: the position from the channel store, each Drive tick on any page (the map follows it).
    pub fn set_map_fix(&mut self, fix: Option<map::Fix>) {
        self.set_map_fix_at(fix, Instant::now());
    }

    /// As `set_map_fix` at time `now`: the same fix feeds offline navigation (on any page, so a route keeps running
    /// under Media); in the demo drive a route in guidance is driven along itself, and the map follows that.
    pub fn set_map_fix_at(&mut self, fix: Option<map::Fix>, now: Instant) {
        let mut v = self.view.borrow_mut();
        // Android Auto guiding or a call: nothing is said (the phone's own prompts speak, or the call has the audio).
        v.guide.quiet = v.nav_aa.active || on_call(&v) || ringing(&v);
        let demo = v.settings.drive.demo;
        let fix = v.guide.step(fix, demo, now).or(fix);
        v.map.set_fix(fix);
        drop(v);
        self.nav_sync();
    }

    /// Settings › Connections › Maps: each frame while the page shows, the packs and the check's progress.
    pub fn maps_tick(&mut self) {
        if self.view.borrow().screen != Screen::Maps {
            return;
        }
        let Some(p) = self.maps.as_mut() else { return };
        if p.poll() {
            let rows: Vec<MediaRow> = p.rows().into_iter().map(|(a, b)| MediaRow { text: a.into(), note: b.into(), ..Default::default() }).collect();
            self.app.set_maps_rows(ModelRc::new(VecModel::from(rows)));
            self.app.set_maps_check(p.check_text().into());
            self.app.set_maps_note(p.note().into());
        }
    }

    /// Apps › Dashcam: the display thread wants the recorder's and the drive's state while the page shows.
    pub fn dashcam_wanted(&self) -> bool {
        self.view.borrow().screen == Screen::Dashcam
    }

    /// Apps › Dashcam: the recorder's and the drive's state; draws nothing unless it changed.
    pub fn set_dashcam(&mut self, d: crate::dashcam::View) {
        if self.view.borrow().dash.as_ref() == Some(&d) {
            return;
        }
        self.view.borrow_mut().dash = Some(d);
        self.show_dashcam();
    }

    /// The status bar's red dot while recording, and the strip for a few seconds after an incident is saved.
    pub fn set_dashcam_flags(&mut self, recording: bool, incident: bool) {
        if std::mem::replace(&mut self.view.borrow_mut().dash_flags, (recording, incident)) == (recording, incident) {
            return;
        }
        let d = self.app.global::<app::DashData>();
        d.set_recording(recording);
        d.set_incident(incident);
        d.set_incident_text("This clip and the one before it are protected".into());
    }

    /// The cameras the Settings and Devices choices offer (the USB capture devices and whether a CSI camera is fitted).
    pub fn set_cameras(&mut self, usb: Vec<(String, String)>, csi: bool) {
        let mut v = self.view.borrow_mut();
        (v.cameras, v.csi) = (usb, csi);
    }

    /// The Dashcam page from the view.
    fn show_dashcam(&self) {
        let v = self.view.borrow();
        if v.screen != Screen::Dashcam {
            return;
        }
        let zone = crate::clock::zone(&v.settings.time_zone);
        let off = |t: u64| zone.as_ref().map_or(0, |z| crate::clock::offset(z, t as i64));
        dashcam::sync(&self.app, &dashcam::model(v.dash.as_ref(), v.dash_sel.as_deref(), v.dash_ask, &off, v.settings.units()));
    }

    /// A Dashcam page button: Save incident now, Play (the clip through the media player: MPEG-TS from the
    /// dashcam drive's source), Protect or Unprotect, Delete (asks first) and the question's answers.
    fn dash_button(&mut self, b: ButtonId) {
        let mut v = self.view.borrow_mut();
        let sel = dash_selected(&v).map(|c| (c.stem.clone(), c.protected));
        let a = match (b, sel) {
            (ButtonId::DashIncident, _) => Some(UiAction::Dashcam(crate::dashcam::DashCmd::Incident)),
            (ButtonId::DashPlay, Some((stem, _))) => {
                let rel = std::path::Path::new(oneauto_dashcam::store::DIR).join(format!("{stem}.ts"));
                Some(UiAction::Media(Cmd::PlayItems(vec![QItem { source: DASH_SOURCE.into(), rel }], 0)))
            }
            (ButtonId::DashProtect, Some((stem, was))) => Some(UiAction::Dashcam(crate::dashcam::DashCmd::Protect(stem, !was))),
            (ButtonId::DashDelete, Some(_)) => {
                v.dash_ask = true;
                None
            }
            // Only as the answer to the question: a stray press of this id (a stale knob target) deletes nothing.
            (ButtonId::DashDelYes, Some((stem, _))) if v.dash_ask => {
                (v.dash_ask, v.dash_sel) = (false, None);
                Some(UiAction::Dashcam(crate::dashcam::DashCmd::Delete(stem)))
            }
            (ButtonId::DashDrive, _) => v.dash.as_ref().and_then(dashcam::drive_action).map(|(_, c)| UiAction::Dashcam(c)),
            (ButtonId::DashDelNo, _) => {
                v.dash_ask = false;
                None
            }
            _ => None,
        };
        let ask = v.dash_ask;
        drop(v);
        self.actions.borrow_mut().extend(a);
        // The knob's outline goes with the button it was on: to the safe answer of the question, and back to Back after it.
        if self.app.get_focused() != ButtonId::None {
            match b {
                ButtonId::DashDelete if ask => self.app.set_focused(ButtonId::DashDelNo),
                ButtonId::DashDelYes | ButtonId::DashDelNo => self.app.set_focused(ButtonId::Back),
                _ => {}
            }
        }
        self.show_dashcam();
    }

    /// The Maps page, for tests (its packs from a simulated helper).
    pub fn set_maps(&mut self, p: maps::Page) {
        self.maps = Some(p);
    }

    /// f-maps: each frame while the Map page shows: its touch events, the tiles decoded since, the picture and overlay.
    pub fn map_tick(&mut self) {
        self.map_events();
        let v = &mut *self.view.borrow_mut();
        v.map.night = v.settings.night;
        v.map.labels = oneauto_maps::proto::LabelLang::parse(&v.settings.map.label_language).unwrap_or_default();
        v.map.sync(&self.app, v.settings.drive.demo); // the demo drive's simulated aircraft, vessels and nodes too
    }

    /// f-maps: a source of targets for the Map page's layers (f-radio's aircraft and vessels, f-mesh's nodes): see
    /// oneauto_maps::layers for the contract.
    pub fn add_map_layer(&mut self, layer: Box<dyn oneauto_maps::layers::Layer>) {
        self.view.borrow_mut().map.add_layer(layer);
    }

    fn map_events(&mut self) {
        let evs = self.map_in.take();
        if !evs.is_empty() {
            let mut v = self.view.borrow_mut();
            evs.into_iter().for_each(|e| v.map.event(e));
        }
    }

    /// f-maps: the Map page's state (tests).
    pub fn map(&self) -> std::cell::Ref<'_, map::Map> {
        std::cell::Ref::map(self.view.borrow(), |v| &v.map)
    }

    /// g-mapproc: how the Map page reaches its map reader (tests: one served from a thread); unset: root's process.
    pub fn set_map_reader(&mut self, reader: oneauto_maps::tiles::Connect) {
        self.view.borrow_mut().map.reader = Some(reader);
    }

    /// f-maps: where the Map page looks for `maps` folders and USB drives, and keeps its places and track (tests:
    /// folders of their own).
    pub fn set_map_dirs(&mut self, media: PathBuf, data: PathBuf) {
        let mut v = self.view.borrow_mut();
        (v.map.media, v.map.data) = (Some(media), Some(data));
    }

    pub fn set_phone_name(&mut self, name: &str) {
        let mut v = self.view.borrow_mut();
        if v.phone_name != name {
            v.phone_name = name.to_string();
            drop(v);
            self.show_links();
        }
    }

    /// The paired phones from the wireless side (`Wireless::phones`), newest first. Draws nothing unless they changed.
    pub fn set_paired(&mut self, phones: &[Phone]) {
        let mut v = self.view.borrow_mut();
        if v.paired == phones {
            return;
        }
        v.paired = phones.to_vec();
        v.forget_armed = v.forget_armed.filter(|&i| i < v.paired.len().min(PAIRED_ROWS));
        sync_view(&self.app, &v);
        drop(v);
        self.show_registry(); // Home's Phone card: signal and calls
    }

    /// w1-calls: the phone's call (`Wireless::phone`), each frame: the incoming panel over every screen, the knob on
    /// its Answer while it rings; the Phone page's call card and Home's Phone card; local music or a video paused for
    /// the call and played again after it; the Phone page once a call is answered on a page of the shell. Draws
    /// nothing unless something changed (a running call's time, once a second).
    pub fn set_call(&mut self, s: &PhoneState) {
        use crate::phone::View as Call;
        let size = self.window.size();
        let mut v = self.view.borrow_mut();
        let before = call_line(&v);
        let was = std::mem::replace(&mut v.call, s.clone());
        let busy = s.connected && !s.call.idle();
        let mut acts = Vec::new();
        if busy && !v.paused_for_call && v.media.now.as_ref().is_some_and(|n| !n.paused) {
            v.paused_for_call = true;
            acts.push(UiAction::Media(Cmd::Pause));
        } else if !busy && std::mem::take(&mut v.paused_for_call) {
            acts.push(UiAction::Media(Cmd::Play));
        }
        v.tones &= busy;
        let answered = was.call.setup == aa_wireless::hfp::Setup::Incoming && !was.call.active && s.call.active;
        if answered && !matches!(v.screen, Screen::Projection | Screen::Video | Screen::Splash | Screen::Phone) {
            acts.push(UiAction::OpenPhone);
        }
        let (who, line) = match v.call_screen.view(s, Instant::now()) {
            Call::Incoming { who } => (who, "Incoming call".to_string()),
            Call::Outgoing { who, ringing } => (who, if ringing { "Ringing…" } else { "Calling…" }.to_string()),
            // O-17: a call in the car with no mic says so.
            Call::InCall { who, time, on_phone, .. } => (who, match on_phone {
                true => format!("{time} · on the phone"),
                false if v.mic_missing => format!("{time} · No microphone"),
                false => time,
            }),
            Call::NoPhone | Call::Idle => Default::default(),
        };
        let number = crate::phone::number_under(s, &who);
        if self.app.get_call_who() != who.as_str() || self.app.get_call_number() != number.as_str() || self.app.get_call_line() != line.as_str() {
            self.app.set_call_who(who.into());
            self.app.set_call_number(number.into());
            self.app.set_call_line(line.into());
        }
        let r = incoming_rect(size.width, size.height);
        if self.app.get_call_w() != r.w as f32 {
            self.app.set_call_x(r.x as f32);
            self.app.set_call_y(r.y as f32);
            self.app.set_call_w(r.w as f32);
            self.app.set_call_h(r.h as f32);
        }
        let (rang, rings) = (self.app.get_call_incoming(), ringing(&v));
        sync_call(&self.app, &v);
        if rings && !rang && v.shell == ShellState::Ready {
            self.app.set_focused(ButtonId::CallAnswer);
        } else if !rings && matches!(self.app.get_focused(), ButtonId::CallAnswer | ButtonId::CallReject) {
            self.app.set_focused(ButtonId::None);
        }
        let home = call_line(&v) != before;
        drop(v);
        self.actions.borrow_mut().extend(acts);
        if home {
            self.show_registry(); // Home's Phone card
        }
    }

    /// w1-calls: where taps are the UI's while the phone projects: the incoming-call panel, while it shows.
    pub fn touch_panel(&self) -> Option<Rect> {
        let v = self.view.borrow();
        let size = self.window.size();
        let banner = self.app.get_banner_stay().then(|| Rect { x: 0, y: 0, w: size.width, h: (size.height as f32 * 0.09).max(40.0) as u32 });
        let trial = (v.mode_left > 0).then(|| screen::trial_rect(size.width, size.height));
        (ringing(&v) && v.shell == ShellState::Ready).then(|| incoming_rect(size.width, size.height)).or(trial).or(banner)
    }

    /// The phone's battery from the session (control message 23): on Home's Phone card and in the status bar, as a
    /// percentage only when the raw level is 0 to 100 (its unit isn't confirmed), unless its hands-free link has one
    /// (`phone_battery`). Draws nothing unless it changed.
    pub fn set_phone_battery(&mut self, battery: Option<(u32, bool)>) {
        if std::mem::replace(&mut self.view.borrow_mut().battery, battery) != battery {
            self.show_registry();
        }
    }

    /// The phone's album art, decoded (`Metadata::art`). Draws nothing unless it changed.
    pub fn set_aa_art(&mut self, art: Option<&Arc<Art>>) {
        let mut v = self.view.borrow_mut();
        if v.aa_art.as_ref().map(Arc::as_ptr) == art.map(Arc::as_ptr) {
            return;
        }
        v.aa_art = art.cloned();
        let image = art.and_then(|a| art_image(a));
        let live = self.app.global::<Live>();
        live.set_aa_has_art(image.is_some());
        live.set_aa_art(image.unwrap_or_default());
    }

    /// How the session's phone is connected: over TCP (wireless Android Auto) or the cable (`Metadata::wireless`).
    /// Draws nothing unless it changed; Home's wireless line follows at the next `set_wireless`.
    pub fn set_phone_link(&mut self, over_air: bool) {
        if std::mem::replace(&mut self.view.borrow_mut().over_air, over_air) != over_air {
            self.show_links();
        }
    }

    /// The library's place on top, its list made again only if the place, the library or the sources changed.
    fn show_library(&mut self) {
        let v = self.view.borrow();
        let place = v.lib.last().cloned().unwrap_or(Place::Home);
        let app = &self.app;
        app.set_lib_search(matches!(place, Place::Search(_)));
        app.set_first_row(0);
        app.set_can_play_all(false);
        if place == Place::Home {
            // O-11: the source's page is its tiles (`show_rows`), under its name.
            let name = v.scope.as_ref().and_then(|id| v.media.sources.iter().find(|s| s.id == *id)).map_or("All music", |s| s.name.as_str());
            app.set_list_title(name.into());
            app.set_list_empty("".into());
            drop(v);
            (self.lib_made, self.lib_rows) = (None, None);
            return app.set_rows(ModelRc::new(VecModel::from(Vec::<MediaRow>::new())));
        }
        if let Some((title, rows, empty)) = playlist_rows(&v, &place) {
            drop(v);
            (self.lib_made, self.lib_rows) = (None, None);
            if !app.get_rows().iter().eq(rows.iter().cloned()) {
                if app.get_focused() == ButtonId::Row && app.get_focused_row() as usize >= rows.len() {
                    app.set_focused(ButtonId::None);
                }
                app.set_rows(ModelRc::new(VecModel::from(rows)));
            }
            app.set_list_title(title.into());
            app.set_list_empty(empty.into());
            return;
        }
        let Some(lib) = v.media.library.clone() else {
            drop(v);
            self.lib_made = None;
            self.lib_rows = None;
            app.set_rows(ModelRc::new(VecModel::from(Vec::<MediaRow>::new())));
            app.set_list_title("Library".into());
            app.set_list_empty("The library isn't ready yet: the drives are still being read.".into());
            return;
        };
        let made = (Arc::as_ptr(&lib) as usize, place.clone(), v.scope.clone(), v.media.sources.clone());
        if self.lib_made.as_ref() == Some(&made) {
            return;
        }
        self.arts.borrow_mut().new_list();
        let (rows, title, empty) = LibRows::new(lib, &place, v.scope.as_deref(), v.media.sources.clone(), self.arts.clone());
        drop(v);
        if app.get_focused() == ButtonId::Row && app.get_focused_row() as usize >= rows.row_count() {
            app.set_focused(ButtonId::None);
        }
        app.set_rows(ModelRc::from(rows.clone()));
        app.set_list_title(title.into());
        app.set_list_empty(empty.into());
        (self.lib_rows, self.lib_made) = (Some(rows), Some(made));
    }

    /// Shows `p` in the library: the source's page or a way in starts again from it (the way in just after the page),
    /// a place already passed goes back to it, any other is a step further (at most 16 kept).
    fn go(&mut self, p: Place) {
        let mut v = self.view.borrow_mut();
        v.delete_armed = false;
        if v.lib.is_empty() {
            v.lib.push(Place::Home); // the source's page, shown until a way in is chosen
        }
        if p == Place::Home || p.tab().is_some() {
            v.lib = [Some(Place::Home), (p != Place::Home).then_some(p)].into_iter().flatten().collect();
        } else if let Some(i) = v.lib.iter().position(|q| *q == p) {
            v.lib.truncate(i + 1);
        } else {
            v.lib.push(p);
            if v.lib.len() > 16 {
                v.lib.remove(1);
            }
        }
        drop(v);
        self.show_rows();
        self.show_keyboard(); // the field: the query on search results, else empty
    }

    /// N-1: what the helper says about Wi-Fi internet, for the Network page, its Settings row and the status bar's
    /// icon. Draws nothing unless it changed.
    pub fn set_net(&mut self, n: &crate::net::NetView) {
        if self.view.borrow().net == *n {
            return;
        }
        self.view.borrow_mut().net = n.clone();
        sync_view(&self.app, &self.view.borrow());
    }

    /// N-1: row `i` of the Network page: an open network joins at once; a new one asks for its passphrase on the
    /// keyboard, a saved one offers Connect and Forget, the last row asks for a hidden network's name.
    fn net_row(&mut self, i: usize) {
        let tap = network::tap(&self.view.borrow().net, i);
        match tap {
            network::Tap::Nothing => {}
            network::Tap::Send(c) => self.actions.borrow_mut().push(UiAction::Net(c)),
            network::Tap::Open(p) => self.net_panel(p),
        }
    }

    /// N-1: a panel over the Network page, with the keyboard up for a passphrase (a secret) or a hidden name.
    fn net_panel(&mut self, p: network::Panel) {
        let typing = match p {
            network::Panel::Join { .. } => Some((Typing::Passphrase, Keyboard::new(Layout::Qwerty, "", network::PASS_MAX).secret())),
            network::Panel::Name => Some((Typing::NetName, Keyboard::new(Layout::Qwerty, "", network::NAME_MAX))),
            _ => None,
        };
        {
            let mut v = self.view.borrow_mut();
            (v.net_panel, v.typing) = (Some(p), typing);
        }
        // The knob goes to the panel's first button (the keyboard has its own focus).
        if self.app.get_focused() != ButtonId::None {
            let first = controls(&self.view.borrow(), false).into_iter().next().filter(|_| self.view.borrow().typing.is_none());
            self.app.set_focused(first.unwrap_or(ButtonId::None));
        }
        self.show_keyboard();
        sync_view(&self.app, &self.view.borrow());
    }

    /// N-1: a Network panel's button: Connect, Forget, a hidden network's security, or Cancel.
    fn net_button(&mut self, b: ButtonId) {
        use oneauto_net::Security;
        let p = self.view.borrow_mut().net_panel.take();
        if self.view.borrow().typing.is_some() {
            self.close_keyboard();
        }
        let cmd = match (b, p) {
            (ButtonId::NetConnect, Some(network::Panel::Saved(ssid))) => Some(oneauto_net::proto::Cmd::Connect(ssid)),
            (ButtonId::NetForget, Some(network::Panel::Saved(ssid))) => Some(oneauto_net::proto::Cmd::Forget(ssid)),
            (ButtonId::NetOpen, Some(network::Panel::Kind(ssid))) => Some(oneauto_net::proto::Cmd::Join { ssid, sec: Security::Open, hidden: true, secret: None }),
            // WPA2 (a WPA2/WPA3 network too); WPA3 only comes later.
            (ButtonId::NetWpa2, Some(network::Panel::Kind(ssid))) => return self.net_panel(network::Panel::Join { ssid, sec: Security::Psk, hidden: true }),
            _ => None,
        };
        self.actions.borrow_mut().extend(cmd.map(UiAction::Net));
        if self.app.get_focused() != ButtonId::None {
            self.app.set_focused(ButtonId::Back);
        }
        sync_view(&self.app, &self.view.borrow());
    }

    /// N-1: Done on the Network page's keyboard: a passphrase WPA takes joins (one it can't keeps the keyboard up, the
    /// field's hint saying why); a hidden network's name asks how it is secured.
    fn net_done(&mut self, t: Typing, text: &str) {
        let panel = self.view.borrow().net_panel.clone();
        match (t, panel) {
            (Typing::Passphrase, Some(p)) => match network::join(&p, text) {
                Some(cmd) => {
                    self.close_keyboard();
                    self.actions.borrow_mut().push(UiAction::Net(cmd));
                }
                None => self.show_keyboard(),
            },
            (Typing::NetName, _) if oneauto_net::ssid_ok(text.as_bytes()) => {
                self.close_keyboard();
                self.net_panel(network::Panel::Kind(text.as_bytes().to_vec()));
            }
            (Typing::NetName, _) => self.show_keyboard(),
            _ => self.close_keyboard(),
        }
    }

    /// The on-screen keyboard up, typing `text` for `t`.
    fn open_keyboard(&mut self, t: Typing, text: &str) {
        self.view.borrow_mut().typing = Some((t, Keyboard::new(Layout::Qwerty, text, TYPED)));
        self.show_keyboard();
    }

    fn close_keyboard(&mut self) {
        let mut v = self.view.borrow_mut();
        // N-1: the Network page's typing panel goes with its keyboard.
        if matches!(v.typing, Some((Typing::Passphrase | Typing::NetName, _))) {
            v.net_panel = None;
        }
        v.typing = None;
        drop(v);
        sync_view(&self.app, &self.view.borrow());
        if self.app.get_focused() == ButtonId::Entry {
            self.app.set_focused(ButtonId::None);
        }
        self.show_keyboard();
    }

    /// The keyboard's keys, the field's text, and whether they show.
    fn show_keyboard(&mut self) {
        let v = self.view.borrow();
        let app = &self.app;
        app.set_typing(v.typing.is_some());
        // A tall page while typing: the bottom bar's height goes to the keyboard (at 800x480 a result row stays above it).
        app.set_page_kind(if v.typing.is_some() { PageKind::Tall } else { page_kind(v.screen) });
        let query = match v.lib.last() {
            Some(Place::Search(q)) => q.as_str(),
            _ => "",
        };
        let (text, placeholder) = match &v.typing {
            Some((Typing::PlaylistName, k)) => (k.text(), "The playlist's name".to_string()),
            Some((Typing::Search, k)) => (k.text(), "Search".to_string()),
            // fx-dsp: Done with nothing typed saves as the name shown.
            Some((Typing::PresetName, k)) => (k.text(), sound::new_preset_name(&v.settings.dsp).unwrap_or_default()),
            Some((Typing::PresetRename, k)) => (k.text(), "The preset's new name".to_string()),
            // N-1: the passphrase as dots until Show (below); the field says what it still needs.
            Some((Typing::Passphrase, k)) => (k.text(), v.net_panel.as_ref().map_or("", |p| network::pass_hint(p, k.text())).to_string()),
            Some((Typing::NetName, k)) => (k.text(), "The network's name, exactly".to_string()),
            Some((Typing::MeshText, k)) => (k.text(), if self.msgs.as_ref().is_some_and(|p| p.compose == messages::NAME_TARGET) { "The radio's new name" } else { "Your message" }.to_string()),
            Some((Typing::RadioName, k)) => (k.text(), "The preset's name (empty: the station's own)".to_string()),
            Some((Typing::Place, k)) => (k.text(), "Place, address or coordinates".to_string()),
            None if v.screen == Screen::NavSearch => (v.guide.search.query.as_str(), "Place, address or coordinates".to_string()),
            None => (query, "Search".to_string()),
        };
        let secret = v.typing.as_ref().filter(|(t, _)| *t == Typing::Passphrase).map(|(_, k)| k.shown_text());
        app.set_entry_text(secret.as_deref().unwrap_or(text).into());
        app.set_entry_placeholder(placeholder.into());
        let Some((_, k)) = &v.typing else { return };
        let keys: Vec<KeyCap> = k
            .caps()
            .into_iter()
            .map(|c| KeyCap { label: c.label.into(), row: c.row.into(), x: c.x.into(), w: c.w.into(), special: !matches!(c.key, Key::Char(_)) })
            .collect();
        if !app.get_kb_keys().iter().eq(keys.iter().cloned()) {
            app.set_kb_keys(ModelRc::new(VecModel::from(keys)));
        }
        app.set_kb_focus(k.focus().map_or(-1, |f| f as i32));
    }

    /// Key `i` of the keyboard pressed: the search runs again as each key is typed; Done saves the queue under the
    /// name typed, or leaves the results on screen.
    fn press_key(&mut self, i: usize) {
        let mut v = self.view.borrow_mut();
        let Some((t, k)) = v.typing.as_mut() else { return };
        let (t, done) = (*t, k.press(i));
        let text = k.text().to_string();
        if t == Typing::Search
            && let Some(Place::Search(q)) = v.lib.last_mut()
        {
            *q = text.clone();
        }
        // Offline navigation: the results follow each key.
        if t == Typing::Place {
            v.guide.query(&text);
        }
        drop(v);
        if done && matches!(t, Typing::Passphrase | Typing::NetName) {
            return self.net_done(t, &text);
        }
        if done && t == Typing::MeshText {
            self.close_keyboard();
            let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            if let Some(p) = self.msgs.as_mut() {
                p.typed(&text, unix);
            }
            return self.show_messages();
        }
        if done {
            self.close_keyboard();
            let name = text.trim();
            if t == Typing::PlaylistName && !name.is_empty() {
                self.actions.borrow_mut().push(UiAction::SaveQueue(name.to_string()));
            }
            // f-radio: a preset's new name.
            let sel = self.view.borrow().radio.sel;
            if let (Typing::RadioName, Some(i)) = (t, sel) {
                self.actions.borrow_mut().push(UiAction::Radio(crate::radio::RadioCmd::Rename(i, name.to_string())));
            }
            // fx-dsp: the preset saved or renamed under the name typed.
            let d = &self.view.borrow().settings.dsp;
            let cmd = match t {
                Typing::PresetName => Some(DspCmd::SavePreset(if name.is_empty() { sound::new_preset_name(d).unwrap_or_default() } else { name.to_string() })),
                Typing::PresetRename if !name.is_empty() => sound::user_preset(d).map(|old| DspCmd::RenamePreset(old.into(), name.into())),
                _ => None,
            };
            self.actions.borrow_mut().extend(cmd.map(|c| UiAction::SetSetting(SettingChange::Dsp(c))));
        }
        self.show_keyboard();
        if t == Typing::Search {
            self.show_rows();
        }
        if t == Typing::Place {
            self.nav_sync();
        }
        if t == Typing::Passphrase {
            sync_view(&self.app, &self.view.borrow()); // the hint under the title, as it is typed
        }
    }

    /// A button pressed (a tap, or Enter on the focused one): the library's places, Search and the keyboard are this
    /// UI's own; the rest go to the display thread.
    fn press(&mut self, b: ButtonId) {
        let v = self.view.borrow();
        let (typing, library) = (v.typing.is_some(), v.screen == Screen::Library);
        let before = v.lib.len().checked_sub(2).map(|i| v.lib[i].clone());
        let query = match v.lib.last() {
            Some(Place::Search(q)) => q.clone(),
            _ => String::new(),
        };
        drop(v);
        // O-11: Back at a source's root folder goes to the source's page.
        let root = self.view.borrow().folder.as_ref().filter(|f| f.rel.as_os_str().is_empty() && self.app.get_screen() == Screen::Browse).map(|f| f.source.clone());
        match b {
            // O-13: the picture itself, under the Video screen's controls: they go at once.
            ButtonId::None => self.hide_controls(),
            ButtonId::Back if typing => self.close_keyboard(),
            ButtonId::Back if library && before.is_some() => self.go(before.unwrap_or(Place::Home)),
            ButtonId::Back if root.is_some() => self.tile_go(TileGo::Source(root.unwrap_or_default())),
            // The search field, on every library page: results as the keys are typed (Task 25).
            ButtonId::Entry if library && !typing => {
                if query.is_empty() {
                    self.go(Place::Search(String::new()));
                }
                self.open_keyboard(Typing::Search, &query);
            }
            ButtonId::Save => self.open_keyboard(Typing::PlaylistName, ""),
            // Offline navigation: the search field; a category chip runs its search (the keyboard goes away).
            ButtonId::Entry if self.view.borrow().screen == Screen::NavSearch && !typing => {
                let q = self.view.borrow().guide.search.query.clone();
                self.open_keyboard(Typing::Place, &q);
            }
            b if CHIP_IDS.contains(&b) => {
                if typing {
                    self.close_keyboard();
                }
                let i = CHIP_IDS.iter().position(|&c| c == b).unwrap_or(0);
                self.view.borrow_mut().guide.chip(i);
                self.nav_sync();
            }
            // devices: Back from the wizard or a panel to the list; the top button: Detect hardware, Add all found, Detect.
            ButtonId::Back if self.view.borrow().screen == Screen::Devices && self.view.borrow().devices_mode != devices::Mode::List => {
                let mut v = self.view.borrow_mut();
                // vehnet: Back from the sniffer is the CAN interfaces' panel, and the sniffer stops.
                v.devices_mode = if v.devices_mode == devices::Mode::Sniffer {
                    self.actions.borrow_mut().push(UiAction::Can(oneauto_can::proto::Cmd::Sniff(None)));
                    devices::Mode::Panel(devices::KINDS.iter().position(|k| k.0 == "can").unwrap_or(0))
                } else {
                    devices::Mode::List
                };
                drop(v);
                self.show_devices();
            }
            ButtonId::CheckMaps => {
                if let Some(p) = self.maps.as_mut() {
                    p.check();
                }
            }
            // Apps › Dashcam: its buttons, and Back from the delete question.
            ButtonId::DashIncident | ButtonId::DashPlay | ButtonId::DashProtect | ButtonId::DashDelete | ButtonId::DashDelYes | ButtonId::DashDelNo | ButtonId::DashDrive => self.dash_button(b),
            ButtonId::Back if self.view.borrow().screen == Screen::Dashcam && self.view.borrow().dash_ask => self.dash_button(ButtonId::DashDelNo),
            ButtonId::DevAction if self.view.borrow().screen == Screen::Messages => {
                if let Some(p) = self.msgs.as_mut() {
                    p.action();
                }
                self.show_messages();
            }
            ButtonId::Back if typing && self.view.borrow().screen == Screen::Messages => self.close_keyboard(),
            ButtonId::Back if self.view.borrow().screen == Screen::Messages && self.msgs.as_mut().is_some_and(|p| p.back()) => self.show_messages(),
            ButtonId::DevAction => self.devices_action(),
            // f-radio: the selected preset's name, typed.
            ButtonId::RadioRename => {
                let sel = self.view.borrow().radio.sel_name();
                if let Some((_, name)) = sel {
                    self.open_keyboard(Typing::RadioName, &name);
                }
            }
            // N-1: the Network page's panels.
            ButtonId::NetConnect | ButtonId::NetForget | ButtonId::NetOpen | ButtonId::NetWpa2 | ButtonId::NetCancel => self.net_button(b),
            ButtonId::Back if self.view.borrow().screen == Screen::Network && self.view.borrow().net_panel.is_some() => self.net_button(ButtonId::NetCancel),
            // fx-dsp: a preset's name, typed: a new one, or the shown user preset's new name.
            ButtonId::SavePreset | ButtonId::RenamePreset => {
                let mut v = self.view.borrow_mut();
                v.dsp_panel = None;
                let name = if b == ButtonId::RenamePreset { sound::user_preset(&v.settings.dsp).unwrap_or_default().to_string() } else { String::new() };
                drop(v);
                self.open_keyboard(if b == ButtonId::RenamePreset { Typing::PresetRename } else { Typing::PresetName }, &name);
                sync_view(&self.app, &self.view.borrow());
            }
            b => {
                let a = press(&self.view, b);
                self.actions.borrow_mut().extend(a);
                sync_view(&self.app, &self.view.borrow());
                self.nav_sync();
            }
        }
    }

    /// A tap Slint reported, or Enter or Back on the knob's stop.
    fn tap(&mut self, t: Tap) {
        match t {
            Tap::Button(b) => self.press(b),
            Tap::Row(i) => self.press_row(i),
            Tap::Key(i) => self.press_key(i),
        }
    }

    /// Row `i` of the list on screen tapped (or Enter on it): a paired phone's button on the Phone page, a library row,
    /// or another list's row.
    fn press_row(&mut self, i: usize) {
        let screen = self.view.borrow().screen;
        if screen == Screen::Controls {
            return self.controls_row(i);
        }
        if screen == Screen::Devices {
            return self.devices_row(i);
        }
        if screen == Screen::Messages {
            return self.messages_row(i);
        }
        if screen == Screen::Network {
            return self.net_row(i);
        }
        // Dashcam: a tap on a clip chooses it (Play, Protect and Delete then work on it).
        if screen == Screen::Dashcam {
            let mut v = self.view.borrow_mut();
            let stem = v.dash.as_ref().and_then(|d| d.clips.iter().rev().nth(i)).map(|c| c.stem.clone());
            v.dash_sel = stem;
            drop(v);
            return self.show_dashcam();
        }
        if screen == Screen::NavSearch {
            return self.nav_row(i);
        }
        if screen == Screen::Radio {
            let a = self.view.borrow_mut().radio.tap(i);
            self.actions.borrow_mut().extend(a);
            return radio::sync(&self.app, &self.view.borrow().radio);
        }
        if screen == Screen::Emergency {
            let a = self.view.borrow_mut().radio.emergency_tap(i);
            self.actions.borrow_mut().extend(a);
            return radio::sync_emergency(&self.app, &self.view.borrow().radio);
        }
        if screen == Screen::Hobby {
            let a = {
                let v = &mut *self.view.borrow_mut();
                v.hobby.tap(i, &hobby::In { settings: &v.settings, view: &v.radio.view, source: v.radio.source, last: v.radio.settings.last, now: Instant::now() })
            };
            self.actions.borrow_mut().extend(a);
            return self.sync_hobby();
        }
        // w1-calls: the Recents tab's rows dial.
        if screen == Screen::Phone && self.view.borrow().phone_tab == 2 {
            let a = recent_action(&self.view.borrow(), i);
            return self.actions.borrow_mut().extend(a);
        }
        // Settings: a choice of the sheet (and the sheet closes), or a paired phone's button in Phones.
        if screen == Screen::Settings {
            let mut v = self.view.borrow_mut();
            let a = match v.sheet.take() {
                Some(b) => pick(&v, b, i).map(UiAction::SetSetting),
                None => phone_row(&mut v, i),
            };
            drop(v);
            self.actions.borrow_mut().extend(a);
            return sync_view(&self.app, &self.view.borrow());
        }
        if screen == Screen::Phone {
            let a = phone_row(&mut self.view.borrow_mut(), i);
            self.actions.borrow_mut().extend(a);
            return sync_view(&self.app, &self.view.borrow());
        }
        if tiled(&self.view.borrow()) {
            let go = self.tiles().into_iter().nth(i).map_or(TileGo::Nothing, |t| t.1);
            return self.tile_go(go);
        }
        if screen != Screen::Library {
            let a = row_action(&self.view.borrow(), i);
            return self.actions.borrow_mut().extend(a);
        }
        let place = self.view.borrow().lib.last().cloned();
        match place {
            Some(Place::Playlists) => {
                let name = self.view.borrow().media.playlists.get(i).cloned();
                return name.into_iter().for_each(|n| self.go(Place::Playlist(n)));
            }
            Some(Place::Playlist(name)) => return self.playlist_row(name, i),
            // g-batch: a file played before plays again (a video from where it was left).
            Some(Place::Recent) => {
                let item = recent(&self.view.borrow()).nth(i).cloned();
                return self.actions.borrow_mut().extend(item.map(|q| UiAction::Media(Cmd::PlayItems(vec![q], 0))));
            }
            _ => {}
        }
        match self.lib_rows.as_ref().and_then(|r| r.go(i)) {
            Some(Go::To(p)) => self.go(p),
            Some(Go::Play(items, start)) => self.actions.borrow_mut().push(UiAction::Media(Cmd::PlayItems(items, start))),
            None => {}
        }
    }

    /// A saved playlist's row: Play, or Delete, which asks first (the knob waits on Keep, Delete's own row); then
    /// Delete it, which goes back to the list, or Keep.
    fn playlist_row(&mut self, name: String, i: usize) {
        let armed = self.view.borrow().delete_armed;
        match (i, armed) {
            (0, false) => self.actions.borrow_mut().push(UiAction::Media(Cmd::PlayPlaylist(name))),
            (0, true) => {
                self.actions.borrow_mut().push(UiAction::Media(Cmd::DeletePlaylist(name)));
                self.go(Place::Playlists);
            }
            (1, _) => {
                self.view.borrow_mut().delete_armed = !armed;
                self.show_rows();
            }
            _ => {}
        }
    }

    /// The text the on-screen keyboard is typing, while it is up.
    pub fn entry_text(&self) -> Option<String> {
        self.view.borrow().typing.as_ref().map(|(_, k)| k.text().to_string())
    }

    /// N-1, for the tests: the keyboard's keys as drawn, the field as drawn (a passphrase's dots), and key `i` pressed
    /// as a tap on it does.
    pub fn key_labels(&self) -> Vec<String> {
        self.app.get_kb_keys().iter().map(|k| k.label.to_string()).collect()
    }

    pub fn field_text(&self) -> String {
        self.app.get_entry_text().to_string()
    }

    pub fn net_note(&self) -> String {
        self.app.get_net_note().to_string()
    }

    pub fn press_key_index(&mut self, i: usize) {
        self.press_key(i);
    }

    /// Home shows the Android Auto button only while a phone is connected. Draws nothing unless it changed.
    pub fn set_phone(&mut self, connected: bool) {
        self.app.set_phone_connected(connected);
        if std::mem::replace(&mut self.view.borrow_mut().phone, connected) != connected {
            self.show_links();
            self.show_source(); // the phone's music is no longer one to drive
            self.show_rows(); // O-11: Media home's Android Auto tile
            sync_view(&self.app, &self.view.borrow()); // Home's offer of a nearby phone, the rows' states
        }
    }

    /// fx-dsp: OneAuto's DSP unavailable (`why`, one line) or available again (`None`).
    pub fn set_dsp_unavailable(&mut self, why: Option<&str>) {
        self.view.borrow_mut().dsp_unavailable = why.map(str::to_string);
        sync_view(&self.app, &self.view.borrow());
    }

    /// Home names a head-unit certificate that failed to load (R88). Draws nothing unless it changed.
    pub fn set_cert_missing(&mut self, missing: bool) {
        self.app.set_cert_missing(missing);
    }

    /// Home says the certificate and key do not match (M10), not that there is none. Draws nothing unless it changed.
    pub fn set_cert_mismatch(&mut self, mismatch: bool) {
        self.app.set_cert_mismatch(mismatch);
    }

    /// Pointers go to Slint, which clicks the button pressed and released on; a touch hides the knob's focus, so no
    /// stale outline stays on screen (R114), and the next key shows it where it was. The arrows move the focus by place,
    /// a rotary encoder's turn along the screen's line (O-14, docs/design/input-design.md); Enter (the push) presses the focused
    /// one, or holds a value for the arrows to change; Back goes up, Home and Menu home. Any input during the boot
    /// animation ends it, and does nothing else.
    pub fn input(&mut self, ev: UiInput) {
        let ev = match ev {
            UiInput::Untrusted(UiKey::Enter) if gates_security(&self.view.borrow()) => {
                return log::warn!("input: the canbox's Select on a page that gates security ({:?}): ignored", self.view.borrow().screen);
            }
            UiInput::Untrusted(k) => UiInput::Key(k),
            ev => ev,
        };
        if matches!(self.view.borrow().shell, ShellState::Booting(_)) && self.app.get_screen() != Screen::Projection && !matches!(ev, UiInput::Move { .. }) {
            self.finish_boot();
            return;
        }
        let (at, left) = (|x: i32, y: i32| LogicalPosition::new(x as f32, y as f32), PointerEventButton::Left);
        let touch = matches!(ev, UiInput::Pointer { down: true, .. } | UiInput::Key(_));
        // A call ringing over a video has the knob: its keys answer, they don't only show the video's controls.
        let video = self.app.get_screen() == Screen::Video && !ringing(&self.view.borrow());
        if touch && video {
            let hidden = self.view.borrow().controls_until.is_none();
            if hidden {
                // O-13: a touch on a bare video shows the controls and presses nothing (its lift and moves go
                // nowhere either), as the first arrow or Enter only shows them.
                self.show_controls(Instant::now());
                if matches!(ev, UiInput::Pointer { down: true, .. }) {
                    self.view.borrow_mut().swallowed = true;
                    return;
                }
                if matches!(ev, UiInput::Key(UiKey::Up | UiKey::Down | UiKey::Left | UiKey::Right | UiKey::Next | UiKey::Prev | UiKey::Enter)) {
                    return;
                }
            } else {
                self.view.borrow_mut().controls_until = Some(Instant::now() + CONTROLS_FOR);
            }
        }
        if matches!(ev, UiInput::Move { .. } | UiInput::Pointer { down: false, .. }) && self.view.borrow().swallowed {
            self.view.borrow_mut().swallowed = matches!(ev, UiInput::Move { .. });
            return;
        }
        // A drag on the seek bar keeps the controls up.
        if video && matches!(ev, UiInput::Move { .. }) && self.view.borrow().controls_until.is_some() {
            self.view.borrow_mut().controls_until = Some(Instant::now() + CONTROLS_FOR);
        }
        let ev = match ev {
            UiInput::Pointer { x, y, down: true } => {
                // O-14: a touch hides the focus (touch mode); the next key shows it where it was.
                let hidden = match self.app.get_focused() {
                    ButtonId::None => None,
                    ButtonId::Row => usize::try_from(self.app.get_focused_row()).ok().map(Stop::Row),
                    b => Some(Stop::Button(b)),
                };
                let mut v = self.view.borrow_mut();
                (v.key_mode, v.held_setting) = (false, None);
                v.last_focus = hidden.or(v.last_focus);
                drop(v);
                self.app.set_focused(ButtonId::None);
                if self.view.borrow_mut().held.take().is_some() {
                    sync_view(&self.app, &self.view.borrow()); // the knob let go of its slider
                }
                WindowEvent::PointerPressed { position: at(x, y), button: left }
            }
            UiInput::Pointer { x, y, down: false } => WindowEvent::PointerReleased { position: at(x, y), button: left },
            UiInput::Move { x, y } => WindowEvent::PointerMoved { position: at(x, y) },
            UiInput::Key(k) => return self.key(k, false),
            UiInput::Repeat(k) => return self.key(k, true),
            UiInput::Pinch(d) => return self.view.borrow_mut().map.pinch(d),
            UiInput::Dial(d, by) => return self.dial(d, by),
            // Made a Key (or dropped) at the top of this function.
            UiInput::Untrusted(k) => return self.key(k, false),
        };
        self.window.dispatch_event(ev);
        let taps = self.taps.take();
        taps.into_iter().for_each(|t| self.tap(t));
        self.map_events();
    }

    /// The Video screen's controls, until `CONTROLS_FOR` after `now`; a shown "too heavy" banner goes.
    fn show_controls(&mut self, now: Instant) {
        self.view.borrow_mut().controls_until = Some(now + CONTROLS_FOR);
        self.app.set_video_controls(true);
        self.app.set_video_heavy(false);
    }

    /// The clock for the Video screen's controls: while it plays they hide once `CONTROLS_FOR` has passed since the
    /// last touch (O-13: paused, they stay); nothing redraws otherwise.
    pub fn controls_tick(&mut self, now: Instant) {
        let mut v = self.view.borrow_mut();
        // O-21, O-17: the volume overlay and a notice go after their time.
        if v.volume_until.is_some_and(|t| now >= t) {
            v.volume_until = None;
            self.app.set_volume_shown(false);
        }
        if v.notice_until.is_some_and(|t| now >= t) {
            v.notice_until = None;
            self.app.set_notice("".into());
        }
        // O-1: Restart's or Power off's question goes after its window.
        if v.power_armed.is_some_and(|(_, at)| now.saturating_duration_since(at) >= CLEAR_WINDOW) {
            v.power_armed = None;
            sync_view(&self.app, &v);
        }
        let playing = v.media.now.as_ref().is_some_and(|n| !n.paused);
        if playing && v.controls_until.is_some_and(|t| now >= t) {
            drop(v);
            self.hide_controls();
            return;
        }
        drop(v);
        self.show_controls_page(now);
        self.keep_focus();
    }

    /// The Video screen's controls go, and the focused button with them.
    fn hide_controls(&mut self) {
        self.view.borrow_mut().controls_until = None;
        self.app.set_video_controls(false);
        if self.app.get_screen() == Screen::Video {
            self.app.set_focused(ButtonId::None);
        }
    }

    /// O-14: after a key, the focus is always on screen: a page opened, a panel gone or a list changed leave it on the
    /// page's first control. Not over the projection, whose knob is the phone's until Menu.
    fn keep_focus(&mut self) {
        let v = self.view.borrow();
        if !v.key_mode || v.shell != ShellState::Ready || v.screen == Screen::Projection || v.typing.is_some() {
            return;
        }
        let line = focus_line(&v, self.app.get_phone_connected(), line_rows(&v, &self.app));
        let shown = match self.app.get_focused() {
            ButtonId::None => false,
            ButtonId::Row => usize::try_from(self.app.get_focused_row()).is_ok_and(|r| line.contains(&Stop::Row(r))),
            b => line.contains(&Stop::Button(b)),
        };
        drop(v);
        if !shown {
            self.focus(line.first().copied());
        }
    }

    /// The Video screen's controls are up.
    pub fn controls_shown(&self) -> bool {
        self.app.get_video_controls()
    }

    /// The cue on screen (R155); none hides it. Draws nothing unless it changed.
    pub fn set_subtitle(&mut self, cue: Option<&str>) {
        let cue = cue.unwrap_or("");
        self.set_subtitle_styled(cue, &crate::media::ass::CueStyle::default(), 1.0);
    }

    /// A styled cue (an ASS file's): its colour, weight, slant, size, font, alignment, position and fade opacity.
    pub fn set_subtitle_styled(&mut self, cue: &str, st: &crate::media::ass::CueStyle, opacity: f32) {
        let c = st.color;
        self.app.set_video_cue_color(slint::Color::from_rgb_u8((c >> 16) as u8, (c >> 8) as u8, c as u8));
        self.app.set_video_cue_bold(st.bold);
        self.app.set_video_cue_italic(st.italic);
        self.app.set_video_cue_align(i32::from(st.align));
        let (x, y) = st.pos.unwrap_or((-1.0, -1.0));
        self.app.set_video_cue_x(x);
        self.app.set_video_cue_y(y);
        self.app.set_video_cue_size(st.size);
        self.app.set_video_cue_family(st.font.as_str().into());
        self.app.set_video_cue_opacity(opacity);
        if self.app.get_video_cue() != cue {
            self.app.set_video_cue(cue.into());
        }
    }

    /// R151's banner: this video drops more than one frame in ten.
    pub fn set_too_heavy(&mut self, heavy: bool) {
        self.app.set_video_heavy(heavy);
    }

    /// What the UI was asked since the last call.
    pub fn take_actions(&mut self) -> Vec<UiAction> {
        self.actions.take()
    }

    fn key(&mut self, k: UiKey, repeat: bool) {
        // O-15: the call keys work on every screen, over the keyboard and the overlay too; with no call they do nothing.
        if matches!(k, UiKey::Answer | UiKey::HangUp) {
            let v = self.view.borrow();
            let (rings, call) = (crate::phone::incoming_panel(&v.call), rings_or_runs(&v));
            drop(v);
            let c = match k {
                UiKey::Answer if rings => Some(CallCommand::Answer),
                UiKey::HangUp if call => Some(CallCommand::HangUp),
                _ => None,
            };
            return self.actions.borrow_mut().extend(c.map(UiAction::PhoneCall));
        }
        // The keyboard up: the arrows move over its keys, Enter presses one, Back puts it away (the overlay takes them).
        let typing = {
            let v = self.view.borrow();
            v.typing.as_ref().filter(|_| !v.overlay).map(|(_, kb)| kb.focus())
        };
        if let Some(focus) = typing {
            match k {
                UiKey::Up | UiKey::Down | UiKey::Left | UiKey::Right | UiKey::Next | UiKey::Prev => {
                    // A turn goes along the keys' rows, as Right and Left.
                    let k = match k {
                        UiKey::Next => UiKey::Right,
                        UiKey::Prev => UiKey::Left,
                        k => k,
                    };
                    if let Some((_, kb)) = self.view.borrow_mut().typing.as_mut() {
                        kb.arrow(k);
                    }
                    self.show_keyboard();
                }
                UiKey::Enter if !repeat => focus.into_iter().for_each(|i| self.press_key(i)),
                UiKey::Back => self.close_keyboard(),
                UiKey::Menu | UiKey::Home => {
                    self.close_keyboard();
                    self.actions.borrow_mut().push(UiAction::Home);
                }
                _ => {}
            }
            return;
        }
        let (screen, phone) = (self.app.get_screen(), self.app.get_phone_connected());
        // Mutable for w1-dsp's held slider; dropped before anything else borrows the view (the press, sync_view).
        let mut v = self.view.borrow_mut();
        // Until the shell shows, no button is on screen to move to or press; Menu still works. The overlay takes them all.
        if v.overlay || v.shell != ShellState::Ready && screen != Screen::Projection && !matches!(k, UiKey::Menu | UiKey::Home) {
            return;
        }
        let rows = line_rows(&v, &self.app);
        // f-maps: the knob holds the map (its Move pushed): the arrows pan it, a turn zooms, a push or Back lets go.
        if screen == Screen::Map && v.map.key(k) {
            return;
        }
        // w1-dsp, O-14: a value the knob pushed is held (a slider, a number of Settings, the seek bar): the arrows and a
        // turn change it (up, right and clockwise more), a push lets it go, and Back too (a slider back where it was);
        // Menu and Home let it go and do as they do.
        let by = match k {
            UiKey::Up | UiKey::Right | UiKey::Next => Some(1),
            UiKey::Down | UiKey::Left | UiKey::Prev => Some(-1),
            _ => None,
        };
        if let Some((f, was)) = v.held.filter(|_| !matches!(k, UiKey::Menu | UiKey::Home)) {
            let c = match by {
                Some(by) => Some(DspCmd::Step(f, by)),
                None if k == UiKey::Back => v.held.take().map(|_| DspCmd::Set(f, was)),
                None => v.held.take().and(None),
            };
            sync_view(&self.app, &v);
            drop(v);
            self.actions.borrow_mut().extend(c.map(|c| UiAction::SetSetting(SettingChange::Dsp(c))));
            return;
        }
        if let Some(b) = v.held_setting.filter(|_| !matches!(k, UiKey::Menu | UiKey::Home)) {
            let act = match by {
                Some(by) if b == ButtonId::Seek => seek_by(&v, by),
                // fx-dsp: the advanced view's band, the page's own state: a step to the band before or after.
                Some(by) if b == ButtonId::EqBand => {
                    v.eq_band = (v.eq_band + if by < 0 { oneauto_dsp::BANDS - 1 } else { 1 }) % oneauto_dsp::BANDS;
                    None
                }
                Some(by) => change(&v, b, by).map(UiAction::SetSetting),
                None => v.held_setting.take().and(None),
            };
            sync_view(&self.app, &v);
            drop(v);
            self.actions.borrow_mut().extend(act);
            return;
        }
        (v.held, v.held_setting, v.key_mode) = (None, None, true);
        let line = focus_line(&v, phone, rows);
        let focused = match self.app.get_focused() {
            ButtonId::None => None,
            ButtonId::Row => usize::try_from(self.app.get_focused_row()).ok().and_then(|r| line.iter().position(|&s| s == Stop::Row(r))),
            b => line.iter().position(|&s| s == Stop::Button(b)),
        };
        let last = line.len().saturating_sub(1);
        let button = focused.and_then(|i| match line[i] {
            Stop::Button(b) => Some(b),
            Stop::Row(_) => None,
        });
        let slider = focused.and_then(|i| match line[i] {
            Stop::Row(r) => sound::fields(screen, v.eq_detail.then_some(v.eq_band)).get(r).copied(),
            Stop::Button(_) => None,
        });
        // O-14: a number, a choice of more than two (the Equaliser's band too) and the seek bar are held by a push (then changed either way); an
        // on/off or a choice of two steps at each push.
        // Settings' sheet rows open their sheet instead.
        let button_set = button.filter(|&b| !(screen == Screen::Settings && kind(b) == Ctl::Sheet));
        let held = button_set.filter(|&b| b == ButtonId::EqBand || (b == ButtonId::Seek && seek_by(&v, 1).is_some()) || change(&v, b, 1).is_some_and(|up| Some(up) != change(&v, b, -1)));
        let step = button_set.and_then(|b| change(&v, b, 1)).map(UiAction::SetSetting);
        let dir = match k {
            UiKey::Up => Some(Dir::Up),
            UiKey::Down => Some(Dir::Down),
            UiKey::Left => Some(Dir::Left),
            UiKey::Right => Some(Dir::Right),
            _ => None,
        };
        // Where the focus was when a touch hid it, if it is still on screen; else the page's first control.
        let home = v.last_focus.and_then(|f| line.iter().position(|&s| s == f)).unwrap_or(0);
        // Enter and Back press once the focus is settled, as a tap does: some change this UI's own state.
        let (mut entered, mut released, mut press, mut go) = (None, false, None, None);
        let (to, act) = match (k, screen) {
            // O-14: the first key after a touch only shows the focus (AAOS's touch mode), where it was if it still can be.
            (UiKey::Up | UiKey::Down | UiKey::Left | UiKey::Right | UiKey::Next | UiKey::Prev | UiKey::Enter, _) if focused.is_none() && !line.is_empty() => (Some(home), None),
            (UiKey::Enter, _) if slider.is_some() => {
                v.held = slider.map(|f| (f, v.settings.dsp.get(f)));
                (None, None)
            }
            (UiKey::Enter, _) if held.is_some() => {
                v.held_setting = held;
                (None, None)
            }
            (UiKey::Enter, _) if step.is_some() => (None, step.filter(|_| !repeat)),
            // O-14: the arrows go by place (focus::nearest), a turn by reading order; both stop at the ends.
            (UiKey::Up | UiKey::Down | UiKey::Left | UiKey::Right, _) => {
                go = dir;
                (None, None)
            }
            (UiKey::Next, _) => (focused.map(|i| (i + 1).min(last)), None),
            (UiKey::Prev, _) => (focused.map(|i| i.saturating_sub(1)), None),
            (UiKey::Enter, _) => {
                press = focused.map(|i| match line[i] {
                    Stop::Button(b) => {
                        // Settings: a group or a section opened; the knob goes into it once it shows.
                        entered = (screen == Screen::Settings && (category_of(b).is_some() || section_of(&v, b).is_some() || kind(b) == Ctl::Sheet)).then_some(b);
                        Tap::Button(b)
                    }
                    Stop::Row(r) => Tap::Row(r),
                });
                (None, None)
            }
            (UiKey::Home, _) => (None, Some(UiAction::Home)),
            (UiKey::Menu | UiKey::Back, Screen::Vehicle) if v.codes_open => {
                press = Some(Tap::Button(ButtonId::CodesBack));
                (None, None)
            }
            // The pairing panel's Back (Escape) is its Cancel: a code's no, or the window closed.
            (UiKey::Back, _) if pair_panel(v.screen, v.pairing, v.shown.is_some()) => {
                press = Some(Tap::Button(if v.shown.is_some() { ButtonId::PairCancel } else { ButtonId::PairClose }));
                (None, None)
            }
            // b2-split: Menu gives the shell around the projection the knob; Menu from the shell goes Home, as Menu always
            // does from the projection; Back gives the knob back to the phone.
            (UiKey::Menu, Screen::Projection) if focused.is_none() && !line.is_empty() => (Some(0), None),
            (UiKey::Menu, Screen::Projection) => (None, Some(UiAction::Home)),
            (UiKey::Back, Screen::Projection) => {
                released = true;
                (None, None)
            }
            (UiKey::Menu, Screen::Home) if phone => (None, Some(UiAction::BackToAndroidAuto)),
            (_, Screen::Home | Screen::Splash) => (None, None),
            // Back is the page's Back button: the library walks back through its own places first.
            (UiKey::Back, _) => {
                press = Some(Tap::Button(ButtonId::Back));
                (None, None)
            }
            (UiKey::Menu, _) => (None, Some(UiAction::Home)),
            (UiKey::Answer | UiKey::HangUp, _) => (None, None), // taken above
        };
        let anchor = match focused.map(|i| line[i]) {
            Some(Stop::Row(r)) => r,
            _ => v.last_row,
        };
        drop(v);
        let to = match (go, focused) {
            (Some(d), Some(i)) => {
                let to = self.spatial(&line, i, d, anchor);
                // b2-split, O-14 (CarPlay's nudge): past the shell's last control toward the projection, the knob goes to
                // the phone; at another edge it stays.
                released = to.is_none() && screen == Screen::Projection && self.toward_projection(&line, i, d);
                to.map(|j| line[j])
            }
            _ => to.filter(|&i| i <= last).and_then(|i| line.get(i).copied()),
        };
        if released {
            self.app.set_focused(ButtonId::None);
        }
        self.focus(to);
        sync_view(&self.app, &self.view.borrow());
        self.actions.borrow_mut().extend(act);
        if let Some(t) = press {
            self.tap(t);
        }
        if let Some(b) = entered {
            self.settings_entered(b);
        }
    }

    /// Settings: a group, a section or a sheet opened by Enter: the knob goes to the section shown, the section's first
    /// row, or the sheet's choice now (not in the line computed before).
    fn settings_entered(&mut self, b: ButtonId) {
        let v = self.view.borrow();
        let want = match v.sheet {
            Some(s) => Some(Stop::Row(choices(&v, s).and_then(|c| c.1).unwrap_or(0))),
            None if category_of(b).is_some() => Some(Stop::Button(SECTS[if v.narrow { 0 } else { v.section }])),
            None => page_rows(&v).first().copied().map(Stop::Button),
        };
        let line = focus_line(&v, v.phone, line_rows(&v, &self.app));
        let to = want.filter(|w| line.contains(w));
        drop(v);
        if to.is_some() {
            self.focus(to);
            sync_view(&self.app, &self.view.borrow());
        }
    }

    /// O-14: the store Settings › Vehicle › Controls shows and changes (the display thread's, shared with the input
    /// threads).
    pub fn set_controls(&mut self, c: crate::input::controls::Controls) {
        self.controls = Some(c);
    }

    /// O-14: Settings › Vehicle › Controls' rows, made again when the store changed or a wait for a key ran out.
    fn show_controls_page(&mut self, now: Instant) {
        let Some(c) = self.controls.as_ref() else { return };
        if self.view.borrow().screen != Screen::Controls {
            return;
        }
        // f-install: the key test's rows are made again while it runs (it ends by time).
        let (version, learning) = (c.version() + u64::from(c.testing(now).is_some()), c.learning(now));
        // O-20: Reset all's question goes after its window.
        let mut v = self.view.borrow_mut();
        if v.controls_reset_armed.is_some_and(|at| now.saturating_duration_since(at) >= CLEAR_WINDOW) {
            (v.controls_reset_armed, v.controls_shown) = (None, None);
        }
        if v.controls_shown == Some((version, learning)) {
            return;
        }
        let (devices, last) = c.devices();
        let device = v.controls_device.clone().filter(|d| devices.contains(d)).or(last).or_else(|| devices.first().cloned());
        let (rows, note) = controls_rows(c, device.as_deref(), devices.len(), learning, v.controls_reset_armed.is_some());
        (v.controls_rows, v.controls_shown) = (rows.len(), Some((version, learning)));
        drop(v);
        self.app.set_controls_rows(ModelRc::new(VecModel::from(rows)));
        self.app.set_controls_note(note.into());
    }

    /// A row of Settings › Vehicle › Controls pressed: the device shown next, the long press switched, an action's key
    /// awaited (pressed again: not), or the device's learnt keys forgotten.
    fn controls_row(&mut self, i: usize) {
        let Some(c) = self.controls.clone() else { return };
        let now = Instant::now();
        let (devices, last) = c.devices();
        let shown = self.view.borrow().controls_device.clone().filter(|d| devices.contains(d)).or(last).or_else(|| devices.first().cloned());
        // f-install: any row of the key test stops it.
        if c.testing(now).is_some() {
            c.test(false, now);
            self.view.borrow_mut().controls_shown = None;
            return self.show_controls_page(now);
        }
        use crate::input::controls::Press;
        match i {
            0 => {
                let at = shown.as_ref().and_then(|d| devices.iter().position(|x| x == d)).map_or(0, |j| j + 1);
                self.view.borrow_mut().controls_device = devices.get(at % devices.len().max(1)).cloned();
                self.view.borrow_mut().controls_shown = None;
            }
            1 => c.set_long_press(match c.long_press() {
                LongPress::Back => LongPress::Home,
                LongPress::Home => LongPress::Back,
            }),
            2 => c.set_learn_press(match c.learn_press() {
                Press::Short => Press::Long,
                Press::Long => Press::Double,
                Press::Double => Press::Short,
            }),
            i if (3..3 + ACTIONS.len()).contains(&i) => {
                let a = ACTIONS[i - 3].0;
                if c.learning(now) == Some(a) {
                    c.cancel_learning();
                } else {
                    self.view.borrow_mut().controls_device = None; // the page follows the device the key comes from
                    c.learn(a, now);
                }
            }
            i if i == 3 + ACTIONS.len() => {} // the help: text only
            i if i == 4 + ACTIONS.len() => c.test(true, now),
            i if i == 5 + ACTIONS.len() => shown.iter().for_each(|d| c.reset(d)),
            // O-20: Reset all asks first: a second press after CLEAR_GUARD (not a bounce) and within CLEAR_WINDOW.
            _ => {
                let mut v = self.view.borrow_mut();
                match v.controls_reset_armed.map(|at| now.saturating_duration_since(at)) {
                    Some(e) if e < CLEAR_GUARD => {}
                    Some(e) if e < CLEAR_WINDOW => {
                        v.controls_reset_armed = None;
                        c.reset_all();
                    }
                    _ => v.controls_reset_armed = Some(now),
                }
            }
        }
        let mut v = self.view.borrow_mut();
        if i != 6 + ACTIONS.len() {
            v.controls_reset_armed = None; // another row: the question goes
        }
        v.controls_shown = None;
        drop(v);
        self.show_controls_page(now);
    }

    /// devices: what the display thread gathered for the Devices page (twice a second while it is shown); the lights
    /// input switches night brightness when the maintainer asked for it (a change of the input, not its level, so the
    /// Day/night key still works).
    pub fn set_devices(&mut self, mut info: devices::Info) {
        {
            let v = self.view.borrow();
            info.outputs = v.cards.iter().filter(|c| c.play).map(|c| c.name.clone()).collect();
            info.mics = v.cards.iter().filter(|c| c.capture).map(|c| c.name.clone()).collect();
        }
        info.knobs = self.controls.as_ref().map(|c| c.devices().0).unwrap_or_default();
        let lights = info.values.iter().find(|v| v.0 == oneauto_sensors::chan::Chan::Lights).map(|v| (v.1 > 0.5) == self.view.borrow().settings.drive.inputs_high);
        self.lights(lights);
        let mut v = self.view.borrow_mut();
        // Vehicle parts: a BLE tyre sensor's wheel being learnt: the first sensor whose pressure moves.
        info.parts.learn = v.learn.clone();
        if let Some(l) = v.learn.clone() {
            let heard: Vec<(String, f64)> = info.heard.iter().map(|h| (h.0.clone(), h.1)).collect();
            let taken: Vec<String> = v.settings.drive.tyres.iter().enumerate().filter(|(c, t)| *c != l.corner && !t.is_empty()).map(|(_, t)| t.clone()).collect();
            if let Some(id) = l.feed(&heard, &taken) {
                v.learn = None;
                info.parts.learn = None;
                self.actions.borrow_mut().push(UiAction::SetSetting(parts::learnt(l.corner, &id)));
            }
        }
        if v.devices_info != info {
            v.devices_info = info;
            drop(v);
            self.show_devices();
        }
    }

    /// devices: the lights input's state (on), from the Devices page's gathering or the Drive model.
    pub fn lights(&mut self, on: Option<bool>) {
        let mut v = self.view.borrow_mut();
        let Some(on) = on else { return };
        let was = v.lights_seen.replace(on);
        // Night mode Auto follows the input's level; the maintainer's lights switch, its changes in Day and Night.
        let auto = v.settings.night_mode == "auto";
        if (auto || v.settings.drive.lights_night && was.is_some_and(|w| w != on)) && v.settings.night != on {
            drop(v);
            self.actions.borrow_mut().push(UiAction::SetSetting(SettingChange::Night(on)));
        }
    }

    /// f-mesh: the Messages page's rows, line and top button, each set only when it changed.
    fn show_messages(&mut self) {
        let Some(p) = self.msgs.as_ref() else { return };
        let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let (rows, note, action) = p.page(unix);
        let unread = p.unread;
        let mut v = self.view.borrow_mut();
        let changed = (v.msg_rows, v.msg_action, v.mesh_unread) != (rows.len(), !action.is_empty(), unread);
        (v.msg_rows, v.msg_action, v.mesh_unread) = (rows.len(), !action.is_empty(), unread);
        drop(v);
        let rows: Vec<MediaRow> = rows.into_iter().map(|r| MediaRow { text: r.text.into(), note: r.note.into(), info: r.info, bad: r.bad, small: true, ..Default::default() }).collect();
        put_rows(self.app.get_msg_rows(), rows, |m| self.app.set_msg_rows(m));
        if self.app.get_msg_note() != note.as_str() {
            self.app.set_msg_note(note.into());
        }
        if self.app.get_msg_action() != action {
            self.app.set_msg_action(action.into());
        }
        if changed {
            self.show_registry(); // the Apps tile's unread count
        }
    }

    /// f-mesh: a row of the Messages page tapped.
    fn messages_row(&mut self, i: usize) {
        let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let Some(p) = self.msgs.as_mut() else { return };
        let Some(go) = p.page(unix).0.get(i).map(|r| r.go.clone()) else { return };
        let share = go == messages::Go::Share;
        let typing = p.go(go, Instant::now(), unix);
        if share {
            self.actions.borrow_mut().push(UiAction::SetSetting(SettingChange::MeshShare(messages::share_setting(p.share).into())));
        }
        if let Some(target) = typing {
            p.compose = target;
            self.open_keyboard(Typing::MeshText, "");
        }
        self.show_messages();
    }

    /// f-mesh, for the renders and the tests: the Messages page on the simulated mesh (no process, nothing on disk).
    pub fn set_messages_demo(&mut self, region: u32) {
        let mut p = messages::Page::simulated(region);
        let (t, unix) = (Instant::now(), 1_000_100);
        for i in 0..30 {
            p.tick(t + Duration::from_secs(i * 2), unix, true, std::path::Path::new("/none"), std::path::Path::new("/none"));
        }
        self.msgs = Some(p);
        self.show_messages();
    }

    /// f-mesh: the Messages page exists (it has been opened once): the display thread keeps it polled.
    pub fn messages_wanted(&self) -> bool {
        self.msgs.is_some()
    }

    /// f-mesh: one pass of the display thread (`unix` is the clock's seconds, `position` the unit's GNSS fix); the
    /// strip for a new message, for the alert tiers.
    pub fn messages_tick(&mut self, now: Instant, unix: u64, position: Option<(f64, f64)>) -> Option<(String, String)> {
        let on_page = self.view.borrow().screen == Screen::Messages;
        let (request, socket) = (std::path::Path::new(crate::power::REQUEST_PATH), std::path::Path::new(oneauto_mesh::wire::SOCKET));
        let p = self.msgs.as_mut()?;
        p.position = position;
        p.tick(now, unix, on_page, request, socket);
        let nodes: Vec<_> = p.map_nodes(unix).iter().map(|n| oneauto_maps::layers::node(n.id, &n.name, n.lat, n.lon, n.age_s, now)).collect();
        let notice = p.notice().map(|n| (n.title.clone(), n.text.clone()));
        // f-mesh + f-maps: the nodes with a position are the Map page's Mesh layer (layers::node), fresh at each poll.
        match &self.mesh_layer {
            Some(l) => *l.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = nodes,
            None => {
                let l: oneauto_maps::layers::Shared = std::sync::Arc::new(std::sync::Mutex::new(nodes));
                self.add_map_layer(Box::new(l.clone()));
                self.mesh_layer = Some(l);
            }
        }
        if on_page || self.view.borrow().mesh_unread != self.msgs.as_ref().map_or(0, |p| p.unread) {
            self.show_messages();
        }
        notice
    }

    /// f-mesh: what the Devices page says about the mesh radio.
    pub fn mesh_detected(&self) -> Option<(bool, String)> {
        self.msgs.as_ref().and_then(|p| p.detected())
    }

    /// devices: the Devices page is shown (the display thread gathers its `Info`).
    pub fn devices_wanted(&self) -> bool {
        self.view.borrow().screen == Screen::Devices
    }

    /// Vehicle parts: the Climate page's model, from a light gathering (the channels and the CAN process's statuses), twice a
    /// second while the Vehicle or Climate page is shown. The page's key and the Climate page follow it.
    pub fn climate_wanted(&self) -> bool {
        matches!(self.view.borrow().screen, Screen::Vehicle | Screen::Climate)
    }

    pub fn set_climate(&mut self, info: &devices::Info) {
        let mut m = climate::Model::from_info(info);
        let mut v = self.view.borrow_mut();
        m.pending = v.climate.pending.clone();
        if v.climate != m {
            v.climate = m;
            let (now, screen) = (v.climate.available(), v.screen);
            drop(v);
            self.app.set_clim_available(now);
            if screen == Screen::Climate {
                self.show_climate();
            }
        }
    }

    /// Vehicle parts: what the ring shows of the UI's state: night, a call, a speed limit exceeded.
    pub fn ring_state(&self) -> (bool, bool, bool) {
        let v = self.view.borrow();
        (v.settings.night, on_call(&v), self.app.global::<Live>().get_nav_speeding())
    }

    /// The Climate page's properties from its model.
    fn show_climate(&mut self) {
        let v = self.view.borrow();
        let p = climate::page(&v.climate, crate::units::cur());
        drop(v);
        self.app.set_clim_title(p.title.into());
        self.app.set_clim_note(p.note.into());
        self.app.set_clim_temp(p.temp.into());
        self.app.set_clim_fan(p.fan.into());
        self.app.set_clim_mode(p.mode.into());
        self.app.set_clim_ac(p.ac);
        self.app.set_clim_recirc(p.recirc);
        self.app.set_clim_defrost(p.defrost);
        self.app.set_clim_sendable(p.sendable);
    }

    /// The second knob's turn that is not a scroll or a volume step: the page it is on decides.
    fn dial(&mut self, d: Dial, by: i32) {
        let (screen, a) = {
            let v = self.view.borrow();
            let a = match (d, v.screen) {
                (Dial::Temperature, Screen::Climate) => climate::dial(&v.climate, by),
                (Dial::Tune, Screen::Radio | Screen::Emergency) => Some(UiAction::Radio(crate::radio::RadioCmd::Seek(by > 0))),
                _ => None,
            };
            (v.screen, a)
        };
        if d == Dial::Zoom && screen == Screen::Map {
            self.view.borrow_mut().map.zoom(by.signum());
        }
        self.actions.borrow_mut().extend(a);
    }

    /// devices: the page's rows, line and top button from the view, each set only when it changed.
    fn show_devices(&mut self) {
        let mut v = self.view.borrow_mut();
        if v.screen != Screen::Devices {
            return;
        }
        let (rows, note, action) = devices::page(v.devices_mode, &v.devices_info, &v.settings, Instant::now());
        v.devices_go = rows.iter().map(|r| r.go.clone()).collect();
        drop(v);
        let rows: Vec<MediaRow> = rows.into_iter().map(|r| MediaRow { text: r.text.into(), note: r.note.into(), info: r.info, bad: r.bad, folder: matches!(r.go, devices::Go::Open(_)), small: true, ..Default::default() }).collect();
        put_rows(self.app.get_devices_rows(), rows, |m| self.app.set_devices_rows(m));
        if self.app.get_devices_note() != note.as_str() {
            self.app.set_devices_note(note.into());
        }
        if self.app.get_devices_action() != action {
            self.app.set_devices_action(action.into());
        }
    }

    /// devices: a row tapped: a panel opened, a device added or removed, a setting, a calibration step, a page.
    fn devices_row(&mut self, i: usize) {
        let Some(go) = self.view.borrow().devices_go.get(i).cloned() else { return };
        let a = match go {
            devices::Go::Nothing => None,
            devices::Go::Open(k) => {
                self.view.borrow_mut().devices_mode = devices::Mode::Panel(k);
                None
            }
            devices::Go::Add(k) | devices::Go::Remove(k) => Some(UiAction::SetSetting(devices::add_change(devices::KINDS[k].0, matches!(go, devices::Go::Add(_))))),
            devices::Go::Set(c) => Some(UiAction::SetSetting(c)),
            devices::Go::Drive(c) => Some(UiAction::Drive(c)),
            // vehnet: the live CAN sniffer on an interface, and the CAN process's commands.
            devices::Go::Sniff(i) => {
                self.view.borrow_mut().devices_mode = devices::Mode::Sniffer;
                Some(UiAction::Can(oneauto_can::proto::Cmd::Sniff(Some(i))))
            }
            devices::Go::Can(c) => Some(UiAction::Can(c)),
            devices::Go::Ui(a) => Some(*a),
            devices::Go::Parts(parts::PartsCmd::Learn(c)) => {
                let heard: Vec<(String, f64)> = self.view.borrow().devices_info.heard.iter().map(|h| (h.0.clone(), h.1)).collect();
                let l = parts::Learn::new(c, &heard);
                let mut v = self.view.borrow_mut();
                v.devices_info.parts.learn = Some(l.clone());
                v.learn = Some(l);
                drop(v);
                self.show_devices();
                None
            }
            devices::Go::Parts(parts::PartsCmd::LearnCancel) => {
                let mut v = self.view.borrow_mut();
                (v.learn, v.devices_info.parts.learn) = (None, None);
                drop(v);
                self.show_devices();
                None
            }
            devices::Go::Parts(c) => Some(UiAction::Parts(c)),
            devices::Go::OpenControls => Some(UiAction::OpenControls),
            devices::Go::Preview => Some(UiAction::OpenCamera),
            devices::Go::StayOn => Some(UiAction::StayOn),
            devices::Go::ConfirmClock => Some(UiAction::ConfirmClock),
            devices::Go::OpenTouchCal => Some(UiAction::OpenTouchCal),
            devices::Go::OpenMessages => Some(UiAction::OpenMessages),
            devices::Go::OpenAudio => {
                // Settings › Sound › Output and microphone.
                open_audio(&mut self.view.borrow_mut());
                Some(UiAction::OpenSettings)
            }
        };
        self.actions.borrow_mut().extend(a);
        self.show_devices();
    }

    /// devices: the top button: Detect hardware (the wizard), Add all found (the wizard done), or Detect (a panel).
    fn devices_action(&mut self) {
        let now = Instant::now();
        let mut v = self.view.borrow_mut();
        let mut acts = Vec::new();
        match v.devices_mode {
            devices::Mode::List => {
                v.devices_mode = devices::Mode::Wizard { since: now, added: false };
                acts.push(UiAction::Detect);
                self.msgs.get_or_insert_with(|| msgs_page(messages::Page::new, &v.settings)); // f-mesh: Detect looks for the radio board too
            }
            devices::Mode::Wizard { since, added: false } => {
                acts.extend(devices::add_all(&v.devices_info, &v.settings).into_iter().map(UiAction::SetSetting));
                v.devices_mode = devices::Mode::Wizard { since, added: true };
            }
            devices::Mode::Wizard { .. } => {}
            devices::Mode::Panel(_) => acts.push(UiAction::Detect),
            devices::Mode::Sniffer => acts.push(UiAction::Can(oneauto_can::proto::Cmd::Mark)),
        }
        drop(v);
        self.actions.borrow_mut().extend(acts);
        self.show_devices();
    }

    /// O-14, for the tests: the knob's line on screen, each stop with where it is drawn (`None`: not drawn) and where
    /// Up, Down, Left and Right go from it (an index into the line; `None` is an edge).
    pub fn focus_map(&mut self) -> Vec<FocusStop> {
        let v = self.view.borrow();
        let line = focus_line(&v, self.app.get_phone_connected(), line_rows(&v, &self.app));
        let anchor = v.last_row;
        drop(v);
        let places = self.places(&line, anchor);
        let name = |s: Stop| match s {
            Stop::Button(b) => format!("{b:?}"),
            Stop::Row(r) => format!("Row({r})"),
        };
        (0..line.len())
            .map(|i| {
                let go = [Dir::Up, Dir::Down, Dir::Left, Dir::Right].map(|d| places[i].and(self.spatial(&line, i, d, anchor)));
                (name(line[i]), places[i].map(|a| (a.x, a.y, a.w, a.h)), go)
            })
            .collect()
    }

    /// The projection's video lies in direction `d` from the `from`th stop of `line`.
    fn toward_projection(&self, line: &[Stop], from: usize, d: Dir) -> bool {
        // A ringing call's panel keeps the knob until the call is answered or ends.
        let Some(r) = self.view.borrow().region.filter(|_| !ringing(&self.view.borrow())) else { return false };
        let video = focus::Area { x: r.x as f32, y: r.y as f32, w: r.w as f32, h: r.h as f32 };
        let anchor = self.view.borrow().last_row;
        self.places(line, anchor)[from].is_some_and(|at| focus::nearest(at, d, &[video]).is_some())
    }

    /// Focuses `to`, a list's row kept as the one to come back to.
    fn focus(&self, to: Option<Stop>) {
        match to {
            Some(Stop::Button(b)) => self.app.set_focused(b),
            Some(Stop::Row(r)) => {
                self.view.borrow_mut().last_row = r;
                self.app.set_focused_row(r as i32);
                self.app.set_focused(ButtonId::Row);
            }
            None => {}
        }
    }

    /// O-14: the stop of `line` nearest in direction `d` from its `from`th, by where each is drawn (focus::nearest);
    /// `None` at an edge. A list's next row up or down not drawn yet (scrolled away) is the next one there: the list
    /// scrolls to it. Rows are looked for near `anchor` (the focused row, else the last one); with none drawn, the list
    /// stands for its row `anchor` (it scrolls back to it).
    fn spatial(&self, line: &[Stop], from: usize, d: Dir, anchor: usize) -> Option<usize> {
        let places = self.places(line, anchor);
        if let Stop::Row(r) = line[from]
            && matches!(d, Dir::Up | Dir::Down)
        {
            let next = if d == Dir::Down { r.checked_add(1) } else { r.checked_sub(1) };
            if let Some(j) = next.and_then(|n| line.iter().position(|&s| s == Stop::Row(n))).filter(|&j| places[j].is_none()) {
                return Some(j);
            }
        }
        let Some(start) = places[from] else {
            // Not drawn (a row scrolled away): reading order.
            return match d {
                Dir::Up | Dir::Left => from.checked_sub(1),
                Dir::Down | Dir::Right => Some(from + 1).filter(|&j| j < line.len()),
            };
        };
        let others: Vec<(usize, focus::Area)> = places.iter().enumerate().filter(|&(j, _)| j != from).filter_map(|(j, a)| a.map(|a| (j, a))).collect();
        let areas: Vec<focus::Area> = others.iter().map(|o| o.1).collect();
        focus::nearest(start, d, &areas).map(|k| others[k].0)
    }

    /// Where each stop of `line` is drawn (`None`: not drawn), each found by focusing it in turn (focus::outline). Only a
    /// list's rows near `anchor` are looked for: Slint draws only the rows in view of a long list.
    fn places(&self, line: &[Stop], anchor: usize) -> Vec<Option<focus::Area>> {
        let (was, was_row) = (self.app.get_focused(), self.app.get_focused_row());
        let min = self.app.global::<Theme>().get_focus_w() - 0.5;
        let window = self.app.window();
        self.app.set_focused(ButtonId::None);
        let base = focus::outlines(window, min);
        let near = |r: usize| r.abs_diff(anchor) <= ROWS_LOOKED;
        let mut places: Vec<Option<focus::Area>> = line
            .iter()
            .map(|&s| match s {
                Stop::Button(b) => {
                    self.app.set_focused(b);
                    focus::outline(window, min, &base)
                }
                Stop::Row(r) if near(r) => {
                    self.app.set_focused_row(r as i32);
                    self.app.set_focused(ButtonId::Row);
                    focus::outline(window, min, &base)
                }
                Stop::Row(_) => None,
            })
            .collect();
        // A list scrolled away from `anchor` by touch: the list's place is its row `anchor`'s.
        let rows = || line.iter().zip(&places).filter(|(s, _)| matches!(s, Stop::Row(_)));
        if rows().next().is_some() && rows().all(|(_, p)| p.is_none())
            && let Some(list) = focus::lists(window).first().copied()
            && let Some(j) = line.iter().position(|&s| s == Stop::Row(anchor)).or_else(|| line.iter().position(|s| matches!(s, Stop::Row(_))))
        {
            places[j] = Some(list);
        }
        self.app.set_focused_row(was_row);
        self.app.set_focused(was);
        places
    }

    /// The boot animation's next frame, about every 33 ms, and the shell once it ends.
    fn boot_frame(&mut self) {
        let ShellState::Booting(start) = self.view.borrow().shell else { return };
        let ms = start.elapsed().as_millis() as u64;
        if ms >= BOOT_MS {
            return self.finish_boot();
        }
        self.app.set_boot_t((ms / BOOT_FRAME_MS * BOOT_FRAME_MS) as f32);
    }

    /// The boot animation's end (its time, or any input): the shell shows.
    fn finish_boot(&mut self) {
        self.view.borrow_mut().shell = ShellState::Ready;
        self.app.set_booting(false);
        self.app.set_shell_ready(true);
        self.show_panel();
    }

    /// Makes the next `render_into` draw the whole frame, even though nothing changed (a blank buffer, a screenshot).
    pub fn redraw(&mut self) {
        self.full = true;
        self.window.request_redraw();
    }

    /// drive: makes the next `render_into` draw even though nothing changed: the regions the last frame changed, which
    /// the display's other UI buffer lacks (Slint's swapped buffers).
    pub fn refresh(&mut self) {
        self.window.request_redraw();
    }

    /// Draws the whole frame into `argb` (premultiplied ARGB8888, bytes B, G, R, A, rows of width
    /// x 4 bytes) if anything changed since the last call. Returns whether it drew.
    pub fn render_into(&mut self, argb: &mut [u8]) -> bool {
        let size = self.window.size();
        assert_eq!(argb.len(), size.width as usize * size.height as usize * 4, "UI buffer size");
        // Art fetched since the last frame (Task 24): its rows, or Now Playing, drawn again with it.
        let back = self.arts.borrow_mut().take();
        if !back.is_empty() && self.view.borrow().screen == Screen::Browse {
            self.show_rows(); // g-batch: the Folders view's covers, as they come
        }
        for (job, rows) in back {
            if self.np_job.as_ref() == Some(&job) {
                self.show_np_art();
            } else if let Some(r) = &self.lib_rows {
                r.changed(&rows);
            }
        }
        slint::platform::update_timers_and_animations();
        self.boot_frame();
        // SAFETY: `Bgra` is four `u8`s (size 4, align 1, every bit pattern valid), so this views exactly `argb`.
        let pixels = unsafe { std::slice::from_raw_parts_mut(argb.as_mut_ptr().cast::<Bgra>(), argb.len() / 4) };
        // drive: only what changed in this frame and the last, which the other buffer lacks (the display alternates two),
        // unless a whole frame was asked for: the static parts of a page are not drawn again for a new value.
        let full = std::mem::take(&mut self.full);
        let drew = self.window.draw_if_needed(|renderer| {
            renderer.set_repaint_buffer_type(if full { RepaintBufferType::NewBuffer } else { RepaintBufferType::SwappedBuffers });
            renderer.render(pixels, size.width as usize);
        });
        // The panel, and so its code, shows where `pair_panel` says, once the shell is up.
        let mut v = self.view.borrow_mut();
        let visible = v.shell == ShellState::Ready && pair_panel(v.screen, v.pairing || v.noted, v.shown.is_some());
        let now = v.shown.clone().filter(|_| visible);
        if v.drawn.as_ref().map(|(c, _)| c) != now.as_ref() {
            v.drawn = now.map(|c| (c, std::time::Instant::now()));
        }
        drew
    }
}

std::thread_local! {
    /// The window `UiPlatform` made last, for `Ui::new` to pick up.
    static WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
}

struct UiPlatform;

impl Platform for UiPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        // drive: SwappedBuffers, as the display's two UI buffers alternate: a frame draws only the regions changed in it
        // and in the frame before (`Ui::redraw` asks for a whole one).
        let window = MinimalSoftwareWindow::new(RepaintBufferType::SwappedBuffers);
        WINDOW.set(Some(window.clone()));
        Ok(window)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// fb3: Forget's question during a cable session says the cable session continues; over Wi-Fi or with no session
    /// it doesn't, and the reason a Connect failed shows otherwise.
    #[test]
    fn forget_says_the_cable_session_continues() {
        let p = Phone { name: "realme".into(), progress: format!("Couldn't connect: {}", aa_wireless::BOND_BROKEN), ..Default::default() };
        let v = |phone, over_air, armed| View { paired: vec![p.clone()], phone, over_air, forget_armed: armed, ..Default::default() };
        assert_eq!(paired_note(&v(true, false, Some(0))), FORGET_UNDER_CABLE);
        let why = format!("realme: {}", aa_wireless::BOND_BROKEN);
        assert_eq!(paired_note(&v(true, true, Some(0))), why, "over Wi-Fi the session goes with the bond");
        assert_eq!(paired_note(&v(false, false, Some(0))), why);
        assert_eq!(paired_note(&v(true, false, None)), why, "not asking");
    }

    /// The maintainer's tablet: on its row and in full under the list, connected for calls with no Android Auto; Home
    /// offers it no wireless Connect.
    #[test]
    fn a_device_without_android_auto_is_for_calls() {
        let tab = Phone { name: "VarTab".into(), connected: true, no_aa: true, ..Default::default() };
        assert_eq!(paired_state(&tab, false, false), (aa_wireless::NO_AA.to_string(), "Connect"));
        assert_eq!(paired_state(&Phone { connected: false, ..tab.clone() }, false, false).0, "Not connected · calls only");
        let v = View { paired: vec![tab], ..Default::default() };
        assert_eq!(paired_note(&v), format!("VarTab: {}.", aa_wireless::NO_AA));
        assert!(nearby(&v).is_none());
    }

    /// R39, R114: each settings row's label, value and note, group by group and section by section.
    #[test]
    fn settings_rows_by_group() {
        let text = |s: &Settings, bench: bool| -> Vec<Vec<String>> {
            GROUPS
                .iter()
                .flat_map(|g| g.2.iter())
                .map(|(_, ids)| ids.iter().map(|&b| setting_row(&View { settings: s.clone(), bench, ..Default::default() }, b)).map(|r| format!("{} | {} | {}{}", r.text, r.note, r.numeric, if r.link { " | link" } else { "" })).collect())
                .collect()
        };
        let reconnect = "applies when the phone reconnects";
        let restart = "applies after restart";
        assert_eq!(
            text(&Settings::default(), false),
            [
                vec!["Night mode: day | darker colours and the night brightness | false".to_string(), "Brightness by day: 100 % |  | true".into(), "Brightness by night: 50 % |  | true".into()],
                vec!["Layout: Main | the shape of every screen | false".into(), "Colours: Amber | any colour scheme works with any layout | false".into()],
                vec!["Pinned app: Vehicle | the rail's fifth key | false".into(), "Display: auto | applies when you leave this page | false".into(), "Touch calibration | four crosses to touch, for a screen that misreads | false | link".into()],
                vec!["Units: Metric | 62 km/h · 24 °C · 2.2 bar · 12:54 PM | false".into(), "Speed: km/h |  | false".into(), "Distance: km |  | false".into(), "Temperature: °C |  | false".into()],
                vec!["Pressure: bar |  | false".into(), "Fuel economy: L/100 km |  | false".into(), "Altitude: m |  | false".into(), "Coordinates: Decimal degrees |  | false".into()],
                vec!["Backlight: software dim | PWM needs a backlight on GPIO 18 | false".into(), "Turn the screen off with the ignition: off | an HDMI monitor with DDC/CI or CEC, added under Devices | false".into()],
                vec!["Volume: 80 |  | true".into(), "Volume at start-up: 30 % | External DSP: set at each start, never above the highest | true".into(), "Highest volume: 70 % | External DSP: the volume stops here | true".into()],
                vec!["Output: Automatic | No sound card found | false".into(), "Microphone: Automatic | No card can record: no microphone | false".into(), "Profile: This unit's DAC | Choose an output card above to set its profile | false".into()],
                vec![
                    "Sound processing: off | Off keeps the output bit-perfect | false".into(),
                    "Equaliser | preset: Flat | false | link".into(),
                    "Speakers | level, distance, high-pass and low-pass | false | link".into(),
                    "Loudness: off | needs sound processing on | false".into(),
                ],
                vec!["Music sources | the card and USB drives | false | link".into()],
                vec!["Call clean-up: on | echo and noise removed from your voice on calls | false".into(), "Calibrate microphone | tap and talk for 8 seconds: evens out a dull or boomy microphone on calls | false | link".into()],
                vec!["Voice prompts: on | offline turn-by-turn directions, spoken over the music | false".into(), "Voice volume: 80 % |  | true".into()],
                vec!["Pair phone | for wireless Android Auto | false | link".into()],
                vec![format!("Wireless: on | {restart} | false"), "After unplugging: wait for Connect | the cable's phone, until you connect it | false".into()],
                vec![format!("Video: auto | {reconnect} | false"), format!("DPI: 160 | {reconnect} | true"), "Android Auto layout: in the main UI | the phone fits it when it reconnects | false".into()],
                vec!["Wi-Fi internet: off |  | false".into(), "Network | Wi-Fi internet: off | false | link".into(), "Wi-Fi country: IN | the hotspot's after restart | false".into()],
                vec!["Hotspot password: new after Forget | paired phones get the new one by themselves | false".into()],
                vec!["Share my position: off | with the mesh radio's other units | false".into(), "Messages | the off-grid mesh messenger | false | link".into()],
                vec!["Maps | installed map packs, check their files | false | link".into(), "Speed limit alert: off | says the limit once when you go over it | false".into(), "Map label language: automatic | the names the map's labels show; applies to new tiles | false".into(), "Spoken directions language: English | the language of the voice prompts; the screen stays in English | false".into()],
                vec!["Bluetooth OBD-II adapter | scan, pair and forget under Devices | false | link".into(), "Bluetooth tyre sensors: off | looks for sensors over Bluetooth; learn their wheels under Devices | false".into()],
                vec![
                    "APRS region: ISS / India | 145.825 MHz | false".into(),
                    "Radiosonde frequency: 403.000 MHz | RS41 sondes only, 400 to 406 MHz | false".into(),
                    "Satellite passes: all files | element files in the tle folder of the media partition | false".into(),
                    "DRM: on | needs the Dream decoder; AAC services only | false".into(),
                ],
                vec![
                    "Devices | detect and add the OBD adapter, sensors, clock, inputs and knob | false | link".into(),
                    "Sensors and tyres | IMU calibration, tyre sensors, each sensor's state | false | link".into(),
                    "Climate profile: none | a file in dbc/ on the data partition | false".into(),
                    "Controls | keys, remotes, knobs and the steering wheel's buttons | false | link".into(),
                ],
                vec!["Demo drive: off | a synthetic drive in place of the car and the sensors | false".into(), "Test alert | the strip, the block and the takeover, once | false | link".into()],
                vec!["Coolant alert: 105 °C | the takeover from 7 °C more | true".into(), "Battery alert: below 11.8 V |  | true".into(), "Tyre alert: below 1.90 bar | a puncture below 70 % of it | true".into()],
                vec![
                    "Reverse camera | its picture now; set it up under Devices | false | link".into(),
                    "Dashcam | clips, free space, Save incident now | false | link".into(),
                    "Record with the ignition: off | needs a USB drive or SSD named OneAutoCam | false".into(),
                    "Dashcam camera: Automatic |  | false".into(),
                ],
                vec![
                    "Clip length: 1 min | a power cut costs about the last second | false".into(),
                    "Storage cap: 32 GB | the oldest unprotected clips go first | false".into(),
                    "Incident sensitivity: 2.5 G | an impact over this protects the clip | false".into(),
                    "Record sound: off | off by default: the microphone chosen under Sound; check the law where you drive | false".into(),
                ],
                vec![
                    "Second knob: off | three GPIO pins; set under Devices | false".into(),
                    "Knob turn: Default | what a turn does on each kind of page | false".into(),
                    "LED ring: off | WS2812 on SPI0; needs dtparam=spi=on in config.txt | false".into(),
                    "Ring brightness: 25 % |  | true".into(),
                ],
                vec!["Grace period: 5:00 | from ignition off to the end | true".into(), "At its end: power off | low voltage always powers off | false".into(), "Bench mode: off | resets at boot | false".into()],
                vec!["Restart | the Pi starts again; Android Auto reconnects | false | link".into(), "Power off | a clean shutdown; the Pi waits for power again | false | link".into(), "Power button: off | tap: screen off or on; hold 2 s: power off; wiring in docs/user/power-button-wiring.md | false".into()],
                vec!["Fan: off | a fan on GPIO 24 by the CPU's temperature | false".into(), "Fan off below: 55 °C |  | true".into(), "Fan full at: 75 °C |  | true".into()],
                vec!["Software update | check for and install a new version | false | link".into()],
                vec!["Time zone: Asia/Kolkata |  | false".into(), "Clock: 12 hour |  | false".into(), "Date: Day, month |  | false".into()],
                vec!["Performance: off | video and audio on core 3, the rest on the others; takes effect at once | false".into()],
                vec!["Diagnostics | health, logs and versions | false | link".into()],
                vec!["About | version, hardware, licence and updates | false | link".into(), "Save a support bundle | logs and versions to the card, for a bug report | false | link".into()],
            ]
        );
        let mut s = Settings { display_mode: "1280x720".into(), video_tier: "1080p".into(), dpi: 200, volume: 0, night: true, night_mode: "night".into(), audio_out: "usb".into(), wireless: false, wifi_country: "DE".into(), core: "race".into(), scheme: "race".into(), grace_s: 90, shutdown: "stay".into(), time_zone: "UTC".into(), pinned: "settings".into(), vehicle_connect_at_start: true, after_unplug: "reconnect".into(), aa_layout: LayoutMode::Strip, backlight: "pwm".into(), hotspot_password: "start".into(), ..Default::default() };
        for c in [DspCmd::On(true), DspCmd::Loudness(true), DspCmd::Preset("Night".into())] {
            s.dsp.apply(c);
        }
        let shown: Vec<String> = text(&s, true).concat().iter().map(|t| t.split(" | ").next().unwrap().to_string()).collect();
        assert_eq!(
            shown,
            ["Night mode: night", "Brightness by day: 100 %", "Brightness by night: 50 %", "Layout: Race", "Colours: Race", "Pinned app: Settings", "Display: 1280x720", "Touch calibration",
             "Units: Metric", "Speed: km/h", "Distance: km", "Temperature: °C", "Pressure: bar", "Fuel economy: L/100 km", "Altitude: m", "Coordinates: Decimal degrees", "Backlight: PWM on GPIO 18", "Turn the screen off with the ignition: off",
             "Volume: 0", "Volume at start-up: 30 %", "Highest volume: 70 %", "Output: Automatic", "Microphone: Automatic", "Profile: This unit's DAC", "Sound processing: on", "Equaliser", "Speakers", "Loudness: normal level at 100 %", "Music sources", "Call clean-up: on", "Calibrate microphone", "Voice prompts: on", "Voice volume: 80 %",
             "Pair phone", "Wireless: off", "After unplugging: reconnect wirelessly", "Video: 1080p", "DPI: 200", "Android Auto layout: strip",
             "Wi-Fi internet: off", "Network", "Wi-Fi country: DE", "Hotspot password: new at every start", "Share my position: off", "Messages", "Maps", "Speed limit alert: off", "Map label language: automatic", "Spoken directions language: English", "Bluetooth OBD-II adapter", "Bluetooth tyre sensors: off", "APRS region: ISS / India", "Radiosonde frequency: 403.000 MHz", "Satellite passes: all files", "DRM: on",
             "Devices", "Sensors and tyres", "Climate profile: none", "Controls", "Demo drive: off", "Test alert", "Coolant alert: 105 °C", "Battery alert: below 11.8 V", "Tyre alert: below 1.90 bar", "Reverse camera", "Dashcam", "Record with the ignition: off", "Dashcam camera: Automatic", "Clip length: 1 min", "Storage cap: 32 GB", "Incident sensitivity: 2.5 G", "Record sound: off", "Second knob: off", "Knob turn: Default", "LED ring: off", "Ring brightness: 25 %",
             "Grace period: 1:30", "At its end: stay on, dimmed", "Bench mode: on", "Restart", "Power off", "Power button: off", "Fan: off", "Fan off below: 55 °C", "Fan full at: 75 °C", "Software update", "Time zone: UTC", "Clock: 24 hour", "Date: Day, month", "Performance: off", "Diagnostics", "About", "Save a support bundle"]
        );
    }

    /// O-9: with sound processing off, the Loudness row is dimmed, says why, and no step or press switches it. On, a
    /// step turns it on at its reference; further steps walk the references, the volume at which the system plays at
    /// a normal level from 30 % to 100 %, then for a volume knob outside OneAuto (a fixed boost at 100 %), and past
    /// either end it is off again.
    #[test]
    fn loudness_row_needs_the_dsp_and_steps_its_reference() {
        let mut v = View::default();
        let r = setting_row(&v, ButtonId::Loudness);
        assert!(r.disabled && r.note.contains("needs sound processing"), "{r:?}");
        assert_eq!((change(&v, ButtonId::Loudness, 1), change(&v, ButtonId::Loudness, -1)), (None, None));
        assert!(!setting_row(&v, ButtonId::Dsp).disabled, "only Loudness waits for the DSP");
        v.settings.dsp.apply(DspCmd::On(true));
        assert!(!setting_row(&v, ButtonId::Loudness).disabled);
        let dsp = |c| Some(SettingChange::Dsp(c));
        assert_eq!(change(&v, ButtonId::Loudness, -1), dsp(DspCmd::Loudness(true)), "on where it was");
        v.settings.dsp.apply(DspCmd::Loudness(true));
        assert_eq!(setting_row(&v, ButtonId::Loudness).text, "Loudness: normal level at 100 %");
        let mut seen = Vec::new();
        while let Some(SettingChange::Dsp(DspCmd::Set(Field::LoudnessRef, db))) = change(&v, ButtonId::Loudness, 1) {
            v.settings.dsp.apply(DspCmd::Set(Field::LoudnessRef, db));
            seen.push(setting_row(&v, ButtonId::Loudness).text.to_string());
        }
        assert_eq!(seen, ["Loudness: outside volume knob, light", "Loudness: outside volume knob, medium", "Loudness: outside volume knob, strong"]);
        assert_eq!(change(&v, ButtonId::Loudness, 1), dsp(DspCmd::Loudness(false)), "past the strongest: off");
        assert!((v.settings.dsp.loudness_ref_db - 30.0).abs() < 1e-9);
        v.settings.dsp.apply(DspCmd::Set(Field::LoudnessRef, 40.0 * 0.7f64.log10()));
        assert_eq!(setting_row(&v, ButtonId::Loudness).text, "Loudness: normal level at 70 %");
        for _ in 0..4 {
            let Some(SettingChange::Dsp(c)) = change(&v, ButtonId::Loudness, -1) else { panic!() };
            v.settings.dsp.apply(c);
        }
        assert_eq!(setting_row(&v, ButtonId::Loudness).text, "Loudness: normal level at 30 %");
        assert_eq!(change(&v, ButtonId::Loudness, -1), dsp(DspCmd::Loudness(false)), "below the weakest: off");
    }

    /// fx-dsp: when the output forces OneAuto's DSP off (an external DSP amplifier does the processing), Sound shows
    /// Sound processing and Loudness unavailable, each with the one-line reason, and neither takes a step.
    #[test]
    fn the_dsp_can_be_unavailable_with_a_reason() {
        let why = "the car's DSP amplifier processes the sound";
        let mut v = View { dsp_unavailable: Some(why.into()), ..Default::default() };
        v.settings.dsp.apply(DspCmd::On(true));
        v.settings.dsp.apply(DspCmd::Loudness(true));
        for b in [ButtonId::Dsp, ButtonId::Loudness] {
            let r = setting_row(&v, b);
            assert!(r.disabled && r.note == why, "{b:?}: {r:?}");
            assert_eq!(change(&v, b, 1), None, "{b:?}");
        }
        assert_eq!(setting_row(&v, ButtonId::Dsp).text, "Sound processing: unavailable");
        v.dsp_unavailable = None;
        assert!(!setting_row(&v, ButtonId::Dsp).disabled && change(&v, ButtonId::Dsp, 1).is_some(), "available again");
    }

    /// The redesign's seven groups hold every row of the old page once, and each section's rows fit 800×480 under
    /// its Back without scrolling (a sheet's, a switch's or a link's row a touch target high, a slider with its track
    /// or a choice one and a half, the theme's two pickers their own).
    #[test]
    fn settings_groups_hold_every_row_once() {
        let all: Vec<ButtonId> = GROUPS.iter().flat_map(|g| g.2.iter().flat_map(|s| s.1.iter().copied())).collect();
        for (i, b) in all.iter().enumerate() {
            assert!(!all[..i].contains(b), "{b:?} twice");
        }
        let old = [
            ButtonId::DisplayMode, ButtonId::Night, ButtonId::BrightDay, ButtonId::BrightNight, ButtonId::Backlight, ButtonId::Theme, ButtonId::Volume, ButtonId::Dsp, ButtonId::Equaliser,
            ButtonId::Speakers, ButtonId::Loudness, ButtonId::Wireless, ButtonId::Network, ButtonId::PairPhone, ButtonId::AfterUnplug, ButtonId::Hotspot, ButtonId::Tier, ButtonId::Dpi,
            ButtonId::AaLayout, ButtonId::Sources, ButtonId::Devices, ButtonId::Grace, ButtonId::Shutdown, ButtonId::Bench, ButtonId::Controls, ButtonId::Pinned, ButtonId::TimeZone,
            ButtonId::Diagnostics, ButtonId::About, ButtonId::Restart, ButtonId::PowerOff,
            // Output and microphone's and Drive displays' pages: sections now.
            ButtonId::OutCard, ButtonId::MicCard, ButtonId::OutProfile, ButtonId::VolStart, ButtonId::VolMax, ButtonId::DriveDemo, ButtonId::AlertCoolant, ButtonId::AlertBattery,
            ButtonId::AlertTyre, ButtonId::TestAlert, ButtonId::DriveSensors,
        ];
        for b in old {
            assert!(all.contains(&b), "{b:?} has no group");
        }
        let names: Vec<&str> = GROUPS.iter().map(|g| g.1).collect();
        assert_eq!(names, ["Display & Home", "Sound", "Phone & Android Auto", "Connections", "Vehicle", "Power", "System"]);
        // In 64 px rows at 800×480: 412 px of tall page, less Back (64 and a gap).
        // The sizes of settings.slint's SetSize: every target 64 px each way (R40).
        let size = |b: ButtonId| match kind(b) {
            Ctl::Segmented | Ctl::Chips => 1.6,
            Ctl::Slider if b != ButtonId::Loudness => 1.6,
            Ctl::Cores => 118.0 / 64.0,
            Ctl::Schemes => 174.0 / 64.0,
            _ => 1.0,
        };
        for g in &GROUPS {
            assert!(g.2.len() <= SECTS.len(), "{}: {} sections", g.1, g.2.len());
            for (name, ids) in g.2 {
                let phones = if ids == &[ButtonId::PairPhone] { PAIRED_ROWS as f32 * 74.0 / 64.0 } else { 0.0 };
                let h = (ids.iter().map(|&b| size(b)).sum::<f32>() + phones) * 64.0 + 8.0 * (ids.len() as f32 + phones.ceil() - 1.0);
                assert!(h <= 412.0 - 72.0, "{name}: {h} px");
            }
        }
    }

    /// Units: the preset and every unit pick their change; a row shows the unit in force (the clock the layout's until
    /// chosen); the alerts show, and step, in the unit chosen while they are stored metric.
    #[test]
    fn units_rows_pick_show_and_step() {
        let mut v = View::default();
        assert_eq!(pick(&v, ButtonId::UnitPreset, 2), Some(SettingChange::UnitPreset("us".into())));
        assert_eq!(pick(&v, ButtonId::UnitSpeed, 1), Some(SettingChange::Unit("speed", "mph".into())));
        assert_eq!(pick(&v, ButtonId::UnitCoords, 1), Some(SettingChange::Unit("coordinates", "dms".into())));
        assert_eq!(change(&v, ButtonId::UnitDate, 1), Some(SettingChange::Unit("date", "mdy".into())));
        assert_eq!(setting_row(&v, ButtonId::UnitTime).text, "Clock: 12 hour");
        v.settings.core = "race".into();
        assert_eq!(setting_row(&v, ButtonId::UnitTime).text, "Clock: 24 hour", "the layout's clock until one is chosen");
        v.settings.units.set_preset("us");
        assert_eq!(setting_row(&v, ButtonId::UnitPreset).text, "Units: US");
        assert_eq!(setting_row(&v, ButtonId::UnitPreset).note, "39 mph · 75 °F · 32 psi · 12:54 PM", "the live preview");
        assert_eq!((setting_row(&v, ButtonId::AlertCoolant).text.as_str(), setting_row(&v, ButtonId::AlertCoolant).note.as_str()), ("Coolant alert: 221 °F", "the takeover from 13 °F more"));
        assert_eq!(setting_row(&v, ButtonId::AlertTyre).text, "Tyre alert: below 27.6 psi");
        assert_eq!(v.settings.drive.coolant_c, 105, "stored metric");
        assert_eq!(change(&v, ButtonId::AlertCoolant, 1), Some(SettingChange::Drive(DriveChange::CoolantStep(1))));
        assert_eq!(change(&v, ButtonId::AlertTyre, 1), Some(SettingChange::Drive(DriveChange::TyreStep(3))), "a psi step is 3 kPa from 190");
        let row = control(&v, ButtonId::UnitSpeed);
        assert_eq!((row.text.as_str(), row.value.as_str(), row.kind), ("Speed", "mph", Ctl::Sheet as i32));
    }

    /// Settings' controls: each choice picked is the change that gets there; a sheet's row shows its choice now.
    #[test]
    fn settings_choices_pick_their_values() {
        let mut v = View { modes: vec!["1920x1080".into(), "1280x720".into()], ..View::default() };
        assert_eq!(pick(&v, ButtonId::Tier, 3), Some(SettingChange::Tier("1080p".into())));
        assert_eq!(pick(&v, ButtonId::DisplayMode, 2), Some(SettingChange::DisplayMode("1280x720".into())));
        assert_eq!(pick(&v, ButtonId::Night, 0), Some(SettingChange::NightMode("auto".into())));
        assert_eq!(pick(&v, ButtonId::Grace, 3), Some(SettingChange::GraceStep(120 - 300)));
        assert_eq!(pick(&v, ButtonId::Theme, 4), Some(SettingChange::Core("mosaic".into())));
        assert_eq!(pick(&v, ButtonId::Scheme, 10), Some(SettingChange::Scheme("daylight".into())));
        assert_eq!(pick(&v, ButtonId::Dpi, 0), Some(SettingChange::DpiStep(-40)));
        assert_eq!(pick(&v, ButtonId::TimeZone, 99), None, "past the list");
        assert_eq!(pick(&v, ButtonId::Wireless, 0), None, "a switch has no choices");
        v.settings.video_tier = "720p".into();
        assert_eq!(control(&v, ButtonId::Tier).value, "720p");
        assert_eq!((control(&v, ButtonId::Volume).level, control(&v, ButtonId::Volume).text.as_str(), control(&v, ButtonId::Volume).value.as_str()), (0.8, "Volume", "80"));
        assert!((0.0..=1.0).contains(&control(&v, ButtonId::AlertCoolant).level), "a drive alert has a track now");
        assert_eq!(control(&v, ButtonId::Loudness).level, -1.0, "minus and plus alone");
        assert!(control(&v, ButtonId::Wireless).on);
        assert_eq!(control(&v, ButtonId::Restart).kind, Ctl::Danger as i32);
    }

    /// Settings' levels: home, a group, a section (800×480: one pane at a time), a sheet; Back closes each in turn.
    #[test]
    fn settings_back_goes_up_a_level() {
        let mut v = View { screen: Screen::Settings, narrow: true, ..View::default() };
        assert_eq!(settings_controls(&v)[..5], QUICK, "home: the quick toggles, then the tiles");
        assert_eq!(action(&mut v, ButtonId::CatPhone), None);
        assert_eq!(settings_controls(&v), [ButtonId::Back, ButtonId::Sect0, ButtonId::Sect1, ButtonId::Sect2]);
        assert_eq!(action(&mut v, ButtonId::Sect2), None);
        assert_eq!(settings_controls(&v), [ButtonId::Back, ButtonId::Tier, ButtonId::Dpi, ButtonId::AaLayout]);
        assert_eq!(action(&mut v, ButtonId::Tier), None);
        assert_eq!((v.sheet, settings_controls(&v)), (Some(ButtonId::Tier), vec![ButtonId::SheetClose]));
        for (sheet, section, group) in [(false, true, true), (false, false, true), (false, false, false)] {
            assert_eq!(action(&mut v, ButtonId::Back), None);
            assert_eq!((v.sheet.is_some(), v.section_open, v.group_open), (sheet, section, group));
        }
        assert_eq!(action(&mut v, ButtonId::Back), Some(UiAction::OpenApps), "then out of Settings");
        v.narrow = false;
        action(&mut v, ButtonId::CatPower);
        assert_eq!(settings_controls(&v), [ButtonId::Back, ButtonId::Sect0, ButtonId::Sect1, ButtonId::Sect2, ButtonId::Grace, ButtonId::Shutdown, ButtonId::Bench], "side by side");
    }

    /// O-1: Settings › System's Restart and Power off ask first: the first press changes the row to the question, a
    /// second press within the guard (a bounce) does nothing, one after it asks the power thread; the question goes
    /// after its window, or when the other row is pressed.
    #[test]
    fn restart_and_power_off_ask_first() {
        // Settings asks on the confirm sheet: Cancel keeps it running, the yes asks the power thread.
        let mut v = View { screen: Screen::Settings, ..View::default() };
        assert_eq!(action(&mut v, ButtonId::PowerOff), None);
        assert_eq!((v.confirm, settings_controls(&v)), (Some(ButtonId::PowerOff), vec![ButtonId::ConfirmNo, ButtonId::ConfirmYes]));
        assert_eq!(action(&mut v, ButtonId::ConfirmNo), None);
        assert_eq!(v.confirm, None);
        action(&mut v, ButtonId::Restart);
        assert_eq!(action(&mut v, ButtonId::ConfirmYes), Some(UiAction::Power(crate::power::Request::Reboot)));
        // Elsewhere (the Network page's Restart) the second press asks, as before.
        let mut v = View::default();
        let text = |v: &View, b| setting_row(v, b).text.to_string();
        assert_eq!((text(&v, ButtonId::Restart), text(&v, ButtonId::PowerOff)), ("Restart".into(), "Power off".into()));
        assert!(setting_row(&v, ButtonId::Restart).link);
        assert_eq!(action(&mut v, ButtonId::Restart), None);
        assert_eq!(text(&v, ButtonId::Restart), "Press again to restart");
        assert_eq!(action(&mut v, ButtonId::Restart), None, "within the guard: a bounce");
        let ago = |d| std::time::Instant::now() - d;
        v.power_armed = Some((ButtonId::Restart, ago(CLEAR_GUARD)));
        assert_eq!(action(&mut v, ButtonId::PowerOff), None, "the other row asks its own question");
        assert_eq!((text(&v, ButtonId::Restart), text(&v, ButtonId::PowerOff)), ("Restart".into(), "Press again to power off".into()));
        v.power_armed = Some((ButtonId::PowerOff, ago(CLEAR_GUARD)));
        assert_eq!(action(&mut v, ButtonId::PowerOff), Some(UiAction::Power(crate::power::Request::PowerOff)));
        v.power_armed = Some((ButtonId::Restart, ago(CLEAR_GUARD)));
        assert_eq!(action(&mut v, ButtonId::Restart), Some(UiAction::Power(crate::power::Request::Reboot)));
        v.power_armed = Some((ButtonId::Restart, ago(CLEAR_WINDOW)));
        assert_eq!(action(&mut v, ButtonId::Restart), None, "too late: asks again");
        assert_eq!(text(&v, ButtonId::Restart), "Press again to restart");
    }

    /// Security review 0.12.0: the canbox's Enter (`UiInput::Untrusted`) presses nothing on the pages that gate
    /// security, where a keyboard's would; elsewhere it is any Enter.
    #[test]
    fn the_canbox_never_presses_select_where_security_rests() {
        let run = |screen: Screen, untrusted: bool| {
            let mut ui = Ui::new(800, 480);
            ui.load_shell(false);
            ui.set_screen(screen);
            let k = |k| if untrusted { UiInput::Untrusted(k) } else { UiInput::Key(k) };
            ui.input(k(UiKey::Down)); // the focus shows: the arrows are the canbox's too
            let focused = ui.app.get_focused();
            ui.input(k(UiKey::Enter));
            (ui.app.get_screen(), ui.app.get_focused() == focused, ui.take_actions())
        };
        for screen in [Screen::About, Screen::SoftwareUpdate, Screen::Devices, Screen::Phone] {
            assert_eq!(run(screen, true), (screen, true, vec![]), "{screen:?}: the canbox's Enter did something");
            assert_ne!(run(screen, false), (screen, true, vec![]), "{screen:?}: a keyboard's Enter does something there");
        }
        assert_eq!(run(Screen::Home, true), run(Screen::Home, false));
    }

    /// O-14: Settings › Vehicle › Controls: the device a key came from; Hold Select switched; a row pressed waits for
    /// its key, which then shows on its row for that device; Forget clears them; leaving the page stops the wait.
    #[test]
    fn controls_page_learns_keys() {
        use crate::input::controls::{Controls, Input};
        let path = std::env::temp_dir().join(format!("oneauto-ui-controls-{}.toml", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let c = Controls::new(path.clone());
        let mut ui = Ui::new(800, 480);
        ui.load_shell(false);
        ui.set_controls(c.clone());
        let t = Instant::now();
        c.seen("Remote");
        c.action("Remote", Input::Key(evdev::KeyCode::KEY_A), t);
        ui.set_screen(Screen::Controls);
        ui.controls_tick(t);
        let text = |ui: &Ui, i: usize| ui.app.get_controls_rows().row_data(i).map(|r| (r.text.to_string(), r.note.to_string())).unwrap();
        assert_eq!(text(&ui, 0).0, "Device: Remote");
        assert_eq!((text(&ui, 1).0, text(&ui, 3)), ("Hold Select: one step back".into(), ("Up".into(), "default".into())));
        assert_eq!(ui.app.get_controls_rows().row_count(), 3 + ACTIONS.len() + 4, "O-20 and f-install: the help, the key test, Forget, then Reset all");
        ui.press_row(1);
        assert_eq!((text(&ui, 1).0, c.long_press()), ("Hold Select: Home".into(), LongPress::Home));
        ui.press_row(3); // Up
        assert_eq!(text(&ui, 3).0, "Press the key for Up");
        assert!(ui.app.get_controls_note().contains("Press the key for Up"));
        assert_eq!(c.action("Remote", Input::Key(evdev::KeyCode::KEY_F13), t), None, "learnt");
        ui.controls_tick(t);
        assert_eq!(text(&ui, 3), ("Up".into(), "F13".into()));
        // f-install: a hold taught beside it; the help says both.
        ui.press_row(2);
        assert_eq!(text(&ui, 2).0, "Teach for: hold");
        ui.press_row(3 + 6); // Home
        c.action("Remote", Input::Key(evdev::KeyCode::KEY_F13), t);
        ui.controls_tick(t);
        assert_eq!(text(&ui, 3 + ACTIONS.len()).0, "What this device's keys do: F13: Up · hold: Home");
        // The key test: a key is shown, not done; any row stops it.
        ui.press_row(4 + ACTIONS.len());
        assert_eq!(c.action("Remote", Input::Key(evdev::KeyCode::KEY_F13), t), None);
        ui.controls_tick(t);
        assert_eq!(text(&ui, 0), ("F13 on Remote".into(), "Up · hold: Home".into()));
        ui.press_row(0);
        ui.controls_tick(t);
        assert_eq!(text(&ui, 0).0, "Device: Remote");
        let last = 5 + ACTIONS.len();
        ui.press_row(last);
        assert_eq!(text(&ui, 3), ("Up".into(), "default".into()), "forgotten");
        ui.press_row(4);
        ui.set_screen(Screen::Settings);
        assert_eq!(c.learning(t), None, "the wait is the page's");
        assert_eq!(action(&mut View::default(), ButtonId::Controls), Some(UiAction::OpenControls));
        let _ = std::fs::remove_file(path);
    }

    /// R114: the new rows step their settings; the pinned slot steps through the apps that may take it.
    /// A slider dragged: the fraction maps to percent in steps of 5 from the range's start; brightness follows the finger
    /// (from what was last asked, as the view lags), a volume waits for the release.
    #[test]
    fn sliders_map_a_drag_to_steps() {
        use std::cell::Cell;
        let mut v = View::default();
        v.settings.brightness_day = 50;
        v.settings.volume = 20;
        let asked = Cell::new(None);
        let b = |f: f32, last: bool, asked: &Cell<Option<(ButtonId, u32)>>, v: &View| slide_change(v, ButtonId::BrightDay, f, last, asked);
        assert_eq!(b(0.5, false, &asked, &v), None, "already there");
        assert_eq!(b(0.8, false, &asked, &v), Some(SettingChange::BrightnessStep { night: false, by: 30 }));
        assert_eq!(b(0.81, false, &asked, &v), None, "the view still says 50, but 80 was asked and 81 rounds to it");
        assert_eq!(b(0.9, false, &asked, &v), Some(SettingChange::BrightnessStep { night: false, by: 10 }), "from what was asked");
        assert_eq!(b(0.0, true, &asked, &v), Some(SettingChange::BrightnessStep { night: false, by: -90 }), "from 90 asked; the end clamps in the hub");
        assert_eq!(asked.get(), None, "the release ends the drag");
        let asked = Cell::new(None);
        assert_eq!(slide_change(&v, ButtonId::Volume, 0.9, false, &asked), None, "a volume applies on release");
        assert_eq!(slide_change(&v, ButtonId::Volume, 0.9, true, &asked), Some(SettingChange::VolumeStep(70)));
        assert_eq!(slide_change(&v, ButtonId::VolMax, 1.7, true, &asked), Some(SettingChange::VolumeMaxStep(30)), "past the end is the end");
        assert_eq!(slide_change(&v, ButtonId::Dpi, 0.5, true, &asked), None);
    }

    /// Drive alert sliders: let go at a fraction of the range, they take the value there on the stored unit's grid;
    /// while the finger is down nothing is asked; the other rows are none of this function's.
    #[test]
    fn drive_alert_sliders_drag_to_the_value_under_the_finger() {
        use crate::settings::{BATTERY_LOW_DV, COOLANT_C, DriveSettings, TYRE_LOW_KPA};
        use std::cell::Cell;
        let d = DriveSettings { coolant_c: 100, battery_low_dv: 118, tyre_low_kpa: 200, ..DriveSettings::default() };
        assert_eq!(alert_slide(ButtonId::AlertCoolant, 0.0), Some(DriveChange::CoolantTo(COOLANT_C.0)));
        assert_eq!(alert_slide(ButtonId::AlertCoolant, 1.0), Some(DriveChange::CoolantTo(COOLANT_C.1)));
        assert_eq!(alert_slide(ButtonId::AlertCoolant, 9.0), alert_slide(ButtonId::AlertCoolant, 1.0), "past the end is the end");
        assert_eq!(alert_slide(ButtonId::AlertBattery, 1.0), Some(DriveChange::BatteryTo(BATTERY_LOW_DV.1)));
        // 120 + 0.5 * 140 = 190 kPa, on the 5 kPa grid.
        assert_eq!(alert_slide(ButtonId::AlertTyre, 0.5), Some(DriveChange::TyreTo(190)));
        assert_eq!(alert_slide(ButtonId::AlertTyre, 0.013), Some(DriveChange::TyreTo(TYRE_LOW_KPA.0)), "snaps to the grid, never below the range");
        assert_eq!(alert_slide(ButtonId::Volume, 0.5), None);
        // The value is absolute: the same whatever the (lagging) view holds, and applying it twice is the same as once.
        let mut s = d.clone();
        s.apply(DriveChange::TyreTo(190));
        s.apply(DriveChange::TyreTo(190));
        assert_eq!(s.tyre_low_kpa, 190);
        s.apply(DriveChange::CoolantTo(9999));
        assert_eq!(s.coolant_c, COOLANT_C.1);
        // Through the Settings handler: only on release.
        let mut v = View::default();
        v.settings.drive = d;
        let asked = Cell::new(None);
        assert_eq!(slide_change(&v, ButtonId::AlertCoolant, 1.0, false, &asked), None);
        assert_eq!(slide_change(&v, ButtonId::AlertCoolant, 1.0, true, &asked), Some(SettingChange::Drive(DriveChange::CoolantTo(COOLANT_C.1))));
    }

    #[test]
    fn new_rows_step() {
        let v = View { wireless: WirelessState::Ready, ..Default::default() };
        let step = |b, by| change(&v, b, by);
        assert_eq!(step(ButtonId::BrightDay, -1), Some(SettingChange::BrightnessStep { night: false, by: -5 }));
        assert_eq!(step(ButtonId::BrightNight, 1), Some(SettingChange::BrightnessStep { night: true, by: 5 }));
        // w1-sys: the backlight row cycles the outputs power::backlight has, either way.
        for by in [1, -1] {
            assert_eq!(step(ButtonId::Backlight, by), Some(SettingChange::Backlight("pwm".into())));
        }
        assert_eq!(step(ButtonId::Grace, 1), Some(SettingChange::GraceStep(30)));
        assert_eq!(step(ButtonId::Shutdown, 1), Some(SettingChange::Shutdown("stay".into())));
        assert_eq!(step(ButtonId::AfterUnplug, 1), Some(SettingChange::AfterUnplug("reconnect".into())));
        // Security audit M1: a new hotspot password when a phone is forgotten (the default), or at every start.
        assert_eq!(step(ButtonId::Hotspot, 1), Some(SettingChange::HotspotPassword("start".into())));
        assert_eq!(step(ButtonId::Hotspot, -1), Some(SettingChange::HotspotPassword("start".into())));
        assert_eq!(step(ButtonId::TimeZone, 1), Some(SettingChange::TimeZone("Asia/Kathmandu".into())));
        assert_eq!(step(ButtonId::TimeZone, -1), Some(SettingChange::TimeZone("UTC".into())));
        assert_eq!(step(ButtonId::Pinned, 1), Some(SettingChange::Pinned("drive".into())));
        assert_eq!(step(ButtonId::Pinned, -1), Some(SettingChange::Pinned("diagnostics".into())), "the last pinnable app");
        assert_eq!(step(ButtonId::ConnectAtStart, 1), Some(SettingChange::VehicleConnectAtStart(true)));
        assert_eq!(step(ButtonId::PairPhone, 1), None, "a link opens a page");
        // b2-split: the Android Auto layout steps through the shell (the default), full screen, split and strip, both
        // ways round.
        assert_eq!(step(ButtonId::AaLayout, 1), Some(SettingChange::AaLayout(LayoutMode::Full)));
        assert_eq!(step(ButtonId::AaLayout, -1), Some(SettingChange::AaLayout(LayoutMode::Strip)));
        let strip = View { settings: Settings { aa_layout: LayoutMode::Strip, ..Default::default() }, ..Default::default() };
        assert_eq!(change(&strip, ButtonId::AaLayout, 1), Some(SettingChange::AaLayout(LayoutMode::Shell)));
    }

    /// The maintainer's Pi: a route on the realme (0x8003, 0x8006 and 0x8007 only) left Home's next-turn card at "No
    /// route"; it now shows the turn's icon, distance, road, destination and ETA.
    #[test]
    fn next_turn_card_from_the_newer_messages() {
        use aa_channels::{CurrentPosition, RouteState};
        let mut ui = Ui::new(800, 480);
        ui.load_shell(false);
        ui.set_screen(Screen::Home);
        let state = RouteState { maneuver: Some(8), road: Some("MG Road".into()), destination: Some("Home".into()), ..Default::default() };
        let position = CurrentPosition { distance_m: Some(320), display_distance: Some("300".into()), unit: Some(1), eta: Some("10:42".into()), ..Default::default() };
        ui.set_metadata(&NavUpdate { status: Some(1), state: Some(state), position: Some(position), ..Default::default() }, &MediaUpdate::default());
        let live = ui.app.global::<Live>();
        let shown = (live.get_nav_active(), live.get_nav_distance(), live.get_nav_road(), live.get_nav_destination(), live.get_nav_eta());
        assert_eq!(shown, (true, "320 m".into(), "MG Road".into(), "Home".into(), "10:42".into()));
        assert!(live.get_nav_icon().size().width > 0, "the turn's icon");
        // Round 2 (F): then, the lanes and what remains.
        let state = RouteState { maneuver: Some(8), road: Some("MG Road".into()), then_maneuver: Some(39), then_road: Some("Home".into()), lanes: vec![aa_channels::Lane { shapes: vec![1], highlighted: true }; 3], ..Default::default() };
        let position = CurrentPosition { distance_m: Some(320), remaining_m: Some(1800), remaining_s: Some(240), ..Default::default() };
        ui.set_metadata(&NavUpdate { status: Some(1), state: Some(state), position: Some(position), ..Default::default() }, &MediaUpdate::default());
        let live = ui.app.global::<Live>();
        assert_eq!((live.get_nav_then_road(), live.get_nav_remaining(), live.get_nav_lanes().row_count()), ("Home".into(), "1.8 km · 4 min".into(), 3));
        assert!(!live.get_nav_rerouting());
        assert!(live.get_nav_then_icon().size().width > 0 && live.get_nav_lanes().row_data(0).is_some_and(|l| l.on && l.icon.size().width > 0));
    }

    /// Round 2 (E): the phone's track on Home's card: elapsed and total time, the progress, and its album art.
    #[test]
    fn now_playing_card_has_progress_times_and_art() {
        use aa_channels::{Playback, Track};
        let mut ui = Ui::new(800, 480);
        ui.load_shell(false);
        ui.set_screen(Screen::Home);
        ui.set_phone(true);
        let m = MediaUpdate { playback: Some(Playback { state: Some(2), position_s: Some(83), ..Default::default() }), track: Some(Track { song: Some("S".into()), duration_s: Some(180), ..Default::default() }) };
        ui.set_metadata(&NavUpdate::default(), &m);
        let live = ui.app.global::<Live>();
        assert_eq!((live.get_aa_position(), live.get_aa_duration()), ("1:23".into(), "3:00".into()));
        assert!((live.get_aa_progress() - 83.0 / 180.0).abs() < 1e-3);
        let art = Arc::new(Art { width: 2, height: 2, rgba: vec![255; 16] });
        ui.set_aa_art(Some(&art));
        let live = ui.app.global::<Live>();
        assert!(live.get_aa_has_art() && live.get_aa_art().size().width == 2);
        ui.set_aa_art(None);
        assert!(!ui.app.global::<Live>().get_aa_has_art());
    }

    /// Round 2 (G): the phone's battery on Home's Phone card and in the status bar; a raw level over 100 is not shown
    /// as a percentage; a critical battery is the warning colour.
    #[test]
    fn the_phone_battery_shows_when_it_is_a_percentage() {
        let mut ui = Ui::new(800, 480);
        ui.load_shell(false);
        ui.set_screen(Screen::Home);
        ui.set_phone(true);
        // O-19: the compact card's battery beside its signal; its link on its line of state.
        let card = |ui: &Ui| ui.app.get_cards().iter().find(|c| c.title == "PHONE").map(|c| (c.note.to_string(), c.ok, c.line.to_string())).unwrap();
        ui.set_phone_battery(Some((82, false)));
        assert_eq!((card(&ui), ui.app.global::<Live>().get_phone_battery().to_string()), (("82%".into(), true, "USB".into()), "82%".into()));
        ui.set_phone_battery(Some((4, true)));
        assert_eq!(card(&ui), ("4%".into(), false, "USB".into()), "critical");
        ui.set_phone_battery(Some((3200, false)));
        assert_eq!(card(&ui), ("".into(), true, "USB".into()), "not a percentage: only in the log");
    }

    /// Bug audit L4 and the maintainer's O-5: the hands-free link's battery (battchg 0 to 5, so in 20 % steps, marked as
    /// approximate) on the Phone card and in the status bar whenever the session's phone has one; message 23's otherwise;
    /// an empty battery is the warning colour.
    #[test]
    fn the_phone_battery_from_the_hands_free_link() {
        let mut ui = Ui::new(800, 480);
        ui.load_shell(false);
        ui.set_screen(Screen::Home);
        ui.set_phone(true);
        let card = |ui: &Ui| ui.app.get_cards().iter().find(|c| c.title == "PHONE").map(|c| (c.note.to_string(), c.ok)).unwrap();
        let status = |ui: &Ui| ui.app.global::<Live>().get_phone_battery().to_string();
        let p = Phone { name: "realme".into(), address: "A".into(), connected: true, aa: true, battery: Some(4), ..Default::default() };
        ui.set_paired(std::slice::from_ref(&p));
        assert_eq!((card(&ui), status(&ui)), (("~80%".into(), true), "~80%".into()));
        ui.set_phone_battery(Some((55, false)));
        assert_eq!(card(&ui), ("~80%".into(), true), "the hands-free link's first");
        ui.set_paired(&[Phone { battery: None, ..p.clone() }]);
        assert_eq!((card(&ui), status(&ui)), (("55%".into(), true), "55%".into()), "message 23's without it");
        ui.set_paired(&[Phone { battery: Some(0), ..p }]);
        assert_eq!(card(&ui), ("~0%".into(), false), "empty: the warning colour");
    }

    /// The maintainer's O-6: an empty recents list says why the phone's history isn't there, and how to share it.
    #[test]
    fn the_recents_note_says_why_the_list_is_empty() {
        use aa_wireless::History;
        let on = |history| PhoneState { connected: true, history, ..Default::default() };
        assert!(recents_note(&PhoneState::default()).starts_with("Recent calls come from a phone connected"));
        assert!(recents_note(&on(History::NotShared)).contains("allow contacts and call history"));
        assert!(recents_note(&on(History::NoAnswer)).contains("may be asking"));
        assert!(recents_note(&on(History::NotOffered)).contains("doesn't share"));
        assert_eq!(recents_note(&on(History::Shared)), "No calls in this list.");
    }

    /// The research (round 2, G): the hands-free link's signal bars and call state on Home's Phone card.
    #[test]
    fn the_phone_card_shows_signal_and_calls() {
        let mut ui = Ui::new(800, 480);
        ui.load_shell(false);
        ui.set_screen(Screen::Home);
        ui.set_phone(true);
        let card = |ui: &Ui| ui.app.get_cards().iter().find(|c| c.title == "PHONE").map(|c| (c.bars, c.line.to_string())).unwrap();
        assert_eq!(card(&ui).0, -1, "no indicators: no bars");
        let p = Phone { name: "realme".into(), address: "A".into(), connected: true, aa: true, signal: Some(3), ..Default::default() };
        ui.set_paired(std::slice::from_ref(&p));
        assert_eq!(card(&ui).0, 3);
        ui.set_paired(&[Phone { call: "In a call".into(), ..p }]);
        assert_eq!(card(&ui), (3, "In a call".into()));
    }

    /// Bug audit H3: on a cable session (no phone marked as running Android Auto) the card shows the session's phone's
    /// bars, by its name when its Bluetooth name is its make and model, not the tablet's that connected first; never a
    /// device without Android Auto's.
    #[test]
    fn the_phone_card_shows_the_sessions_phone_not_the_tablet() {
        let mut ui = Ui::new(800, 480);
        ui.load_shell(false);
        ui.set_screen(Screen::Home);
        ui.set_phone(true);
        ui.set_phone_name("realme 9");
        let bars = |ui: &Ui| ui.app.get_cards().iter().find(|c| c.title == "PHONE").map(|c| c.bars).unwrap();
        let tablet = Phone { name: "VarTab".into(), address: "B".into(), connected: true, no_aa: true, signal: Some(0), ..Default::default() };
        let phone = Phone { name: "realme 9".into(), address: "A".into(), connected: true, signal: Some(4), ..Default::default() };
        ui.set_paired(&[tablet.clone(), phone.clone()]);
        assert_eq!(bars(&ui), 4, "the session's phone, by name");
        let pixel = Phone { name: "Pixel".into(), address: "C".into(), signal: Some(2), ..phone.clone() };
        ui.set_paired(&[pixel.clone(), phone]);
        assert_eq!(bars(&ui), 4, "the session's phone by name, before another connected first");
        ui.set_paired(&[tablet.clone(), pixel]);
        assert_eq!(bars(&ui), 2, "no name matches: a connected device with Android Auto, never the tablet");
        ui.set_paired(std::slice::from_ref(&tablet));
        assert_eq!(bars(&ui), -1, "a device without Android Auto: never its bars");
    }

    /// Round 2 (C): during a cable session the phone stays joined to the car's hotspot (its own Wi-Fi behaviour), and
    /// the wireless side may still say Projecting or Connecting; nothing on screen says wireless then.
    #[test]
    fn a_cable_session_never_reads_as_wireless() {
        let mut ui = Ui::new(800, 480);
        ui.load_shell(false);
        ui.set_screen(Screen::Home);
        ui.set_phone(true);
        for state in [WirelessState::Projecting, WirelessState::Connecting("RFCOMM")] {
            ui.set_wireless(&state, None);
            let live = ui.app.global::<Live>();
            assert_eq!((live.get_link().to_string(), live.get_wireless(), live.get_wifi()), ("USB".into(), 0, 1), "{state:?}");
            assert_eq!(ui.app.get_wireless_line(), "Wireless: ready", "{state:?}");
        }
    }

    /// The maintainer's Pi: wireless Android Auto said "USB". The realme never sends WPP's ConnectStatus, so the wireless
    /// side stays at Connecting the whole session; the session's own link decides, on Home's Phone card, the Phone
    /// page and the status bar.
    #[test]
    fn the_link_is_the_sessions_own() {
        let mut ui = Ui::new(800, 480);
        ui.load_shell(false);
        ui.set_screen(Screen::Home);
        let shown = |ui: &Ui| {
            let card = ui.app.get_cards().iter().find(|c| c.title == "PHONE").map(|c| (c.note.to_string(), c.line.to_string()));
            (ui.app.global::<Live>().get_link().to_string(), card)
        };
        ui.set_phone(true);
        ui.set_wireless(&WirelessState::Connecting("RFCOMM"), None);
        assert_eq!(shown(&ui), ("USB".into(), Some(("".into(), "USB".into()))), "a cable session (round 2, C: never wireless)");
        ui.set_phone_link(true);
        ui.set_wireless(&WirelessState::Connecting("RFCOMM"), None);
        assert_eq!(shown(&ui), ("Wireless".into(), Some(("".into(), "Wi-Fi".into()))), "a session over TCP");
        assert_eq!(ui.app.global::<Live>().get_wireless(), 2, "the status bar's wireless link in use");
        ui.set_phone(false);
        ui.set_phone_link(false);
        ui.set_wireless(&WirelessState::Ready, None);
        assert_eq!(shown(&ui).0, "", "no session, no link");
    }

    fn tap(ui: &mut Ui, x: i32, y: i32) -> Vec<UiAction> {
        ui.input(UiInput::Pointer { x, y, down: true });
        ui.input(UiInput::Pointer { x, y, down: false });
        ui.take_actions()
    }

    /// R114, reserved for a map: a map-class page collapses the rail to its icons and takes the rest of the screen,
    /// the status bar's height and the bottom bar's included; the rail's keys still work.
    #[test]
    fn map_class_page_takes_the_whole_height() {
        let (w, h) = (800, 480);
        let mut ui = Ui::new(w, h);
        ui.load_shell(false);
        ui.set_screen(Screen::Home);
        let (rx, ry) = (84, 30); // right of the collapsed rail; the status bar's row
        assert_eq!(tap(&mut ui, rx, ry), [UiAction::Home], "a normal page: the rail is 80 px wide");
        assert_eq!(tap(&mut ui, 120, ry), [], "the status bar is no target");
        assert_eq!(tap(&mut ui, 120, 440), [UiAction::SetSetting(SettingChange::VolumeStep(-5))], "the bottom bar");
        ui.app.set_page_kind(PageKind::Map);
        assert_eq!(page_rect(PageKind::Map, w, h), (80, 8, 712, 464));
        assert_eq!(tap(&mut ui, 40, 30), [UiAction::Home], "the collapsed rail's keys");
        assert_eq!(tap(&mut ui, rx, ry), [UiAction::OpenConnect], "the page starts at the collapsed rail");
        assert_eq!(tap(&mut ui, 120, ry), [UiAction::OpenConnect], "and at the screen's top");
        assert_eq!(tap(&mut ui, 120, 440), [UiAction::OpenConnect], "and goes to its foot");
        assert_eq!(page_kind(Screen::Home), PageKind::Normal, "no page is map-class yet");
    }
}

/// A premultiplied ARGB8888 pixel in memory order.
#[derive(Clone, Copy)]
#[repr(C)]
struct Bgra {
    b: u8,
    g: u8,
    r: u8,
    a: u8,
}

impl TargetPixel for Bgra {
    fn blend(&mut self, color: PremultipliedRgbaColor) {
        let mut p = PremultipliedRgbaColor { red: self.r, green: self.g, blue: self.b, alpha: self.a };
        p.blend(color);
        *self = Self { b: p.blue, g: p.green, r: p.red, a: p.alpha };
    }

    fn from_rgb(r: u8, g: u8, b: u8) -> Self {
        Self { b, g, r, a: 255 }
    }

    fn background() -> Self {
        Self { b: 0, g: 0, r: 0, a: 0 }
    }
}

/// fx2-ui (O-17, O-21): the overlay layer's notices.
#[cfg(test)]
mod fx2_tests {
    use super::*;

    /// O-17: the sound moving to another card under a stream says so for a while (not the first card, not a reopen on
    /// the same card at another rate or with the DSP); no card left says that, in the warning colour.
    #[test]
    fn the_sound_moving_to_another_card_says_so() {
        let mut ui = Ui::new(800, 480);
        ui.load_shell(false);
        let t = Instant::now();
        let notice = |ui: &Ui| (ui.app.get_notice().to_string(), ui.app.get_notice_warn());
        ui.set_audio_line("audio: vc4-hdmi-0 (hdmi) 48000 Hz S32_LE via hdmi:CARD=vc4hdmi0,DEV=0");
        assert_eq!(notice(&ui).0, "", "the first card is no news");
        ui.set_audio_line("audio: Fosi Audio ZD3 (usb) 48000 Hz S32_LE bit-perfect");
        assert_eq!(notice(&ui), ("Sound now on Fosi Audio ZD3".into(), false));
        ui.controls_tick(t + NOTICE_FOR + Duration::from_millis(10));
        assert_eq!(notice(&ui).0, "", "gone after its time");
        ui.set_audio_line("audio: Fosi Audio ZD3 (usb) 96000 Hz S32_LE bit-perfect");
        ui.set_audio_line("audio: Fosi Audio ZD3 (usb) 96000 Hz S32_LE DSP");
        assert_eq!(notice(&ui).0, "", "the same card");
        ui.set_audio_line("");
        assert_eq!(notice(&ui), ("No sound output".into(), true));
        ui.set_audio_line("audio: vc4-hdmi-0 (hdmi) 48000 Hz S32_LE via hdmi:CARD=vc4hdmi0,DEV=0");
        assert_eq!(notice(&ui).0, "Sound now on vc4-hdmi-0", "back");
    }

    /// O-17: a call in the car with no mic says "No microphone" on its card, and once on the overlay layer; on the phone
    /// it needs none.
    #[test]
    fn a_call_with_no_mic_says_so() {
        use aa_wireless::hfp::{Call, Setup};
        let mut ui = Ui::new(800, 480);
        ui.load_shell(false);
        ui.set_phone(true);
        let call = |audio| PhoneState { connected: true, call: Call { active: true, setup: Setup::None, number: Some("+919845012345".into()), ..Default::default() }, audio, ..Default::default() };
        ui.set_call(&call(true));
        assert!(!ui.app.get_call_line().contains("microphone"));
        ui.set_mic_missing(true);
        ui.set_call(&call(true));
        assert!(ui.app.get_call_line().ends_with(" · No microphone"), "{}", ui.app.get_call_line());
        assert!(ui.app.get_notice().starts_with("No microphone") && ui.app.get_notice_warn());
        ui.set_call(&call(false));
        assert!(ui.app.get_call_line().ends_with("on the phone"), "{}", ui.app.get_call_line());
        ui.set_mic_missing(false);
        ui.set_call(&call(true));
        assert!(!ui.app.get_call_line().contains("microphone"), "found: {}", ui.app.get_call_line());
    }

    /// O-21: a change of the volume or the mute (not the first values) shows the volume overlay for VOLUME_FOR after
    /// the last change; other settings changing don't.
    #[test]
    fn the_volume_overlay_follows_changes_and_goes() {
        let mut ui = Ui::new(800, 480);
        ui.load_shell(false);
        let s = Settings { volume: 40, ..Default::default() };
        ui.set_settings(&s, false);
        ui.set_muted(false);
        assert!(!ui.app.get_volume_shown(), "the values at start are no change");
        ui.set_settings(&Settings { night: true, ..s.clone() }, false);
        assert!(!ui.app.get_volume_shown(), "another setting");
        ui.set_settings(&Settings { volume: 45, ..s.clone() }, false);
        assert!(ui.app.get_volume_shown());
        let t = Instant::now();
        ui.controls_tick(t + Duration::from_millis(1000));
        assert!(ui.app.get_volume_shown(), "up for 1.5 s");
        ui.controls_tick(t + VOLUME_FOR + Duration::from_millis(10));
        assert!(!ui.app.get_volume_shown(), "then gone");
        ui.set_muted(true);
        assert!(ui.app.get_volume_shown(), "the mute too");
    }
}

/// fx2-ui (O-18): Settings › System › About.
#[cfg(test)]
mod about_tests {
    use super::*;

    /// About is System's row; nothing is read until the page opens, once a visit; its details show; Check for update's
    /// panel says so with the slot and has the knob to itself; Back closes it, then goes to Settings; the next visit
    /// reads again. The credit is the maintainer's text, exactly.
    #[test]
    fn about_reads_when_it_opens_and_opens_the_update_page() {
        assert!(GROUPS.iter().find(|g| g.1 == "System").unwrap().2.iter().any(|s| s.1.contains(&ButtonId::About)));
        assert_eq!(action(&mut View::default(), ButtonId::About), Some(UiAction::OpenAbout));
        assert!(include_str!("../../ui/about.slint").contains("\"Designed and Engineered by Varun Lakshmaiah\""));
        let mut ui = Ui::new(800, 480);
        ui.load_shell(false);
        ui.set_screen(Screen::Settings);
        assert!(!ui.about_wanted(), "nothing read off the page");
        ui.set_screen(Screen::About);
        assert!(ui.about_wanted());
        assert_eq!(ui.app.get_page_kind(), PageKind::Tall);
        ui.set_about(&crate::about::About { version: "0.9.0-rc1".into(), slot: Some('A'), ..Default::default() });
        assert!(!ui.about_wanted(), "once a visit");
        assert_eq!(ui.app.get_about_rows().row_data(0).map(|r| (r.text.to_string(), r.note.to_string())), Some(("Version".into(), "0.9.0-rc1".into())));
        // N-2: Check for update opens the Software update page, whose Back comes here again.
        assert_eq!(controls(&ui.view.borrow(), false), [ButtonId::Back, ButtonId::SupportBundle, ButtonId::SoftwareUpdate]);
        // f-install: the support bundle, for the display thread.
        ui.press(ButtonId::SupportBundle);
        assert_eq!(ui.take_actions(), [UiAction::SupportBundle]);
        ui.press(ButtonId::SoftwareUpdate);
        assert_eq!(ui.take_actions(), [UiAction::OpenUpdate]);
        ui.set_screen(Screen::SoftwareUpdate);
        ui.input(UiInput::Key(UiKey::Back));
        assert_eq!(ui.take_actions(), [UiAction::OpenAbout]);
        ui.set_screen(Screen::About);
        ui.input(UiInput::Key(UiKey::Back));
        assert_eq!(ui.take_actions(), [UiAction::OpenSettings]);
        ui.set_screen(Screen::Settings);
        ui.set_screen(Screen::About);
        assert!(ui.about_wanted(), "read again at the next visit");
    }
}

/// fx2-ui (O-20): Settings › Vehicle › Controls' Reset all.
#[cfg(test)]
mod reset_all_tests {
    use super::*;

    /// The last row resets every device after a confirming second press: not a bounce within CLEAR_GUARD, not after
    /// CLEAR_WINDOW (the question goes, and the row says so again), and another row in between cancels it.
    #[test]
    fn reset_all_asks_first() {
        use crate::input::controls::{Controls, Input};
        let path = std::env::temp_dir().join(format!("oneauto-ui-reset-all-{}.toml", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let c = Controls::new(path.clone());
        let t = Instant::now();
        let f13 = Input::Key(evdev::KeyCode::KEY_F13);
        for device in ["Remote", "Wheel"] {
            c.seen(device);
            c.learn(crate::input::keys::Action::Up, t);
            c.action(device, f13, t);
        }
        let mut ui = Ui::new(800, 480);
        ui.load_shell(false);
        ui.set_controls(c.clone());
        ui.set_screen(Screen::Controls);
        ui.controls_tick(t);
        let last = 6 + ACTIONS.len();
        let row = |ui: &Ui| ui.app.get_controls_rows().row_data(last).map(|r| (r.text.to_string(), r.current)).unwrap();
        assert_eq!(row(&ui), ("Reset all devices to the defaults".into(), false));
        ui.press_row(last);
        assert_eq!(row(&ui), ("Press again to reset every device".into(), true));
        ui.press_row(last);
        assert_eq!(c.action("Wheel", f13, Instant::now()), Some(crate::input::keys::Action::Up), "a bounce resets nothing");
        ui.press_row(1); // Hold Select: another row cancels the question
        assert_eq!(row(&ui).0, "Reset all devices to the defaults");
        ui.press_row(last);
        ui.view.borrow_mut().controls_reset_armed = Some(Instant::now() - CLEAR_WINDOW);
        ui.controls_tick(Instant::now());
        assert_eq!(row(&ui).0, "Reset all devices to the defaults", "too late: the question went");
        ui.press_row(last);
        ui.view.borrow_mut().controls_reset_armed = Some(Instant::now() - CLEAR_GUARD);
        ui.press_row(last);
        let now = Instant::now();
        assert_eq!((c.action("Remote", f13, now), c.action("Wheel", f13, now), c.long_press()), (None, None, LongPress::Back), "every device's defaults");
        assert_eq!(row(&ui).0, "Reset all devices to the defaults");
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod seam_tests {
    use super::*;

    /// 0.12 integration: the mesh's nodes (f-mesh, here its simulator) are the Map page's Mesh layer (f-maps).
    #[test]
    fn mesh_nodes_are_on_the_map() {
        let mut ui = Ui::new(800, 480);
        ui.load_shell(false);
        ui.set_messages_demo(10);
        let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        ui.messages_tick(Instant::now(), unix, None);
        ui.set_screen(Screen::Map);
        ui.map_tick();
        let nodes: Vec<String> = ui.map().targets().iter().filter(|t| t.kind == oneauto_maps::layers::Kind::Node).map(|t| t.name.clone()).collect();
        assert!(!nodes.is_empty(), "no mesh node on the map");
    }

    /// g-batch: the Map with its Mesh layer on starts the radio's link (Messages never opened); with it off, nothing.
    #[test]
    fn the_map_starts_the_mesh_link() {
        let mut ui = Ui::new(800, 480);
        ui.load_shell(false);
        ui.view.borrow_mut().map.hidden[2] = true;
        ui.set_screen(Screen::Map);
        assert!(!ui.messages_wanted(), "the layer off: no radio");
        ui.set_screen(Screen::Home);
        ui.view.borrow_mut().map.hidden[2] = false;
        ui.set_screen(Screen::Map);
        assert!(ui.messages_wanted(), "the layer on: the link polled by the display thread");
    }

    /// g-batch: "Share my position" is saved through the settings store, and a page made later starts from it; unread
    /// messages put a card on Home that opens Messages.
    #[test]
    fn mesh_share_is_saved_and_unread_is_on_home() {
        let mut ui = Ui::new(800, 480);
        ui.load_shell(false);
        ui.set_messages_demo(10);
        assert!(ui.app.get_cards().iter().any(|c| c.title == "MESSAGES" && c.id == ButtonId::Messages && c.value.ends_with("unread")), "the Home card");
        ui.msgs.as_mut().unwrap().mode = messages::Mode::Radio;
        let i = ui.msgs.as_ref().unwrap().page(1_000_100).0.iter().position(|r| r.go == messages::Go::Share).unwrap();
        ui.take_actions();
        ui.messages_row(i);
        assert!(ui.take_actions().contains(&UiAction::SetSetting(SettingChange::MeshShare("request".into()))));
        let s = Settings { mesh_share: "periodic".into(), ..Default::default() };
        ui.set_settings(&s, false);
        assert_eq!(ui.msgs.as_ref().unwrap().share, oneauto_mesh::app::Share::Periodic, "the store's value");
        ui.msgs = None;
        ui.set_screen(Screen::Messages);
        assert_eq!(ui.msgs.as_ref().unwrap().share, oneauto_mesh::app::Share::Periodic, "a new page starts from the store");
    }
}

/// Offline navigation in the UI: the guide's state on the Map page's properties, Home's turn card and the Search page;
/// Android Auto's guidance outranking ours; the voice's settings.
#[cfg(test)]
mod nav_tests {
    use super::*;
    use crate::nav::{LatLon, Nav};
    use std::sync::Mutex;

    const FIX: map::Fix = map::Fix { lat: 12.9716, lon: 77.5946, heading: Some(0.0), kph: Some(0.0), acc_m: 5.0, stale: false };

    #[derive(Default)]
    struct Rec(Mutex<Vec<String>>);
    impl navigate::Speak for Rec {
        fn maneuver(&self, m: &crate::nav::Maneuver, to_m: f64, _: f64) {
            self.0.lock().unwrap().push(format!("{:?} {to_m:.0}", m.turn));
        }
        fn recalculating(&self) {}
        fn arrived(&self) {
            self.0.lock().unwrap().push("arrived".into());
        }
        fn cancel(&self) {}
        fn apply(&self, s: &Settings) {
            self.0.lock().unwrap().push(format!("voice {} {}", s.speech.voice, s.speech.volume));
        }
    }

    fn ui(demo: bool) -> Ui {
        let mut ui = Ui::new(800, 480);
        ui.load_shell(false);
        let mut s = Settings::default();
        s.drive.demo = demo;
        ui.set_settings(&s, false);
        ui.set_nav(Nav::demo());
        // One folder per Ui: places and recents are written there, so tests must not share it.
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!("oneauto-navui-{}-{demo}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(dir.join("data"));
        ui.set_map_dirs(dir.clone(), dir.join("data"));
        ui.set_map_reader(Arc::new(|| Err(std::io::Error::other("no map reader in this test"))));
        ui
    }

    /// Steps the guide with `fix` until `done`, a second of clock a step.
    fn pump(ui: &mut Ui, t0: Instant, from: u64, fix: Option<map::Fix>, done: impl Fn(&Ui) -> bool) -> u64 {
        for s in from..from + 600 {
            ui.set_map_fix_at(fix, t0 + Duration::from_secs(s));
            if done(ui) {
                return s;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("never settled: {:?}", ui.guide().phase());
    }

    fn data(ui: &Ui) -> (i32, String, String, bool) {
        let d = ui.app.global::<app::MapData>();
        (d.get_nav_mode(), d.get_nav_title().into(), d.get_nav_problem().into(), d.get_nav_link())
    }

    fn live(ui: &Ui) -> (bool, bool, String, String) {
        let l = ui.app.global::<Live>();
        (l.get_nav_active(), l.get_nav_own(), l.get_nav_distance().into(), l.get_nav_destination().into())
    }

    /// Search to arrival through the buttons: the Search page's chip and row, the preview, Start, the demo car along
    /// the route (on a page that is not the map, too), the arrival and Done.
    #[test]
    fn the_flow_through_the_pages_and_their_properties() {
        let mut ui = ui(true);
        let t0 = Instant::now();
        let say = Arc::new(Rec::default());
        ui.set_speaker(say.clone());
        ui.set_map_fix_at(Some(FIX), t0);
        // The Map page's Navigate key opens the Search page: saved places (none here) and the chips.
        ui.set_screen(Screen::Map);
        assert!(ui.focus_map().iter().any(|s| s.0 == "NavGo"));
        ui.press(ButtonId::NavGo);
        assert_eq!(ui.take_actions(), [UiAction::OpenNavSearch]);
        ui.set_screen(Screen::NavSearch);
        assert_eq!(ui.app.get_nav_rows().row_count(), 0);
        assert!(ui.app.get_nav_empty().contains("No saved or recent places"));
        ui.press(ButtonId::NavFuel);
        assert_eq!(ui.field_text(), "fuel", "the field shows the search");
        pump(&mut ui, t0, 1, Some(FIX), |u| u.app.get_nav_rows().row_count() == 1);
        let row = ui.app.get_nav_rows().row_data(0).unwrap();
        assert_eq!(row.text, "Demo Fuel Station");
        assert!(row.note.ends_with(" · Fuel · Demo city"), "{}", row.note);
        assert!(ui.app.get_nav_chips().row_data(0).unwrap() && !ui.app.get_nav_chips().row_data(1).unwrap());
        // The row opens the Map page, asking for its route; the preview shows it.
        ui.press_row(0);
        assert_eq!(ui.take_actions(), [UiAction::OpenMap]);
        ui.set_screen(Screen::Map);
        assert_eq!(data(&ui).0, 1, "finding a route");
        let s = pump(&mut ui, t0, 10, Some(FIX), |u| u.guide().phase() == navigate::Phase::Preview);
        let d = ui.app.global::<app::MapData>();
        assert_eq!((d.get_nav_mode(), d.get_nav_title().to_string(), d.get_nav_can_start()), (2, "Demo Fuel Station".into(), true));
        assert!(d.get_nav_summary().contains(" km · ") && d.get_nav_summary().contains(" min"), "{}", d.get_nav_summary());
        assert!(!live(&ui).0, "no turn card before Start");
        assert!(ui.focus_map().iter().any(|s| s.0 == "NavStart") && ui.focus_map().iter().any(|s| s.0 == "NavCancel"));
        // Start: guidance; Home's card has our turn; the car (the demo's) follows the route while the user is on Media.
        ui.press(ButtonId::NavStart);
        assert_eq!(ui.guide().phase(), navigate::Phase::Guiding);
        ui.set_screen(Screen::Media);
        let s = pump(&mut ui, t0, s + 1, Some(FIX), |u| live(u).0);
        let (active, own, dist, dest) = live(&ui);
        assert!(active && own && dist.ends_with(" m") && dest == "Demo Fuel Station", "{:?}", live(&ui));
        assert_eq!(data(&ui).0, 3);
        ui.set_screen(Screen::Map);
        assert_eq!(ui.focus_map().iter().filter(|s| s.0 == "NavStop").count(), 1, "End is on the banner");
        pump(&mut ui, t0, s + 1, Some(FIX), |u| u.guide().phase() == navigate::Phase::Arrived);
        assert_eq!(data(&ui).0, 4);
        assert!(say.0.lock().unwrap().iter().any(|m| m.starts_with("Right") || m.starts_with("Left")), "the turn was spoken: {:?}", say.0.lock().unwrap());
        assert_eq!(say.0.lock().unwrap().iter().filter(|m| *m == "arrived").count(), 1);
        assert!(!live(&ui).0, "arrived: the turn card is gone");
        ui.press(ButtonId::NavDone);
        assert_eq!((data(&ui).0, ui.guide().phase()), (0, navigate::Phase::Idle));
    }

    #[test]
    fn route_problems_show_with_a_link_to_maps_and_no_fix_explains() {
        let mut ui = ui(false);
        let t0 = Instant::now();
        ui.set_screen(Screen::Map);
        // No position yet.
        ui.view.borrow_mut().guide.choose(navigate::Dest { name: "Cafe".into(), pos: LatLon::new(12.98, 77.6) });
        ui.set_map_fix_at(None, t0);
        let d = data(&ui);
        assert_eq!((d.0, d.2.contains("No position yet"), d.3), (2, true, false));
        assert!(!ui.focus_map().iter().any(|s| s.0 == "NavStart"), "nothing to start");
        ui.press(ButtonId::NavCancel);
        // A destination no pack covers.
        ui.set_map_fix_at(Some(FIX), t0 + Duration::from_secs(1));
        ui.view.borrow_mut().guide.choose(navigate::Dest { name: "Far away".into(), pos: LatLon::new(40.0, 10.0) });
        pump(&mut ui, t0, 2, Some(FIX), |u| u.guide().phase() == navigate::Phase::Preview);
        let d = data(&ui);
        assert_eq!((d.0, d.1.as_str(), d.2.starts_with("No installed map covers this area"), d.3), (2, "Far away", true, true));
        assert!(ui.focus_map().iter().any(|s| s.0 == "NavMaps"), "the link to Settings > Maps");
        ui.press(ButtonId::NavMaps);
        assert_eq!(ui.take_actions(), [UiAction::OpenMaps]);
    }

    #[test]
    fn android_autos_guidance_outranks_ours_and_ours_comes_back() {
        use aa_channels::{CurrentPosition, RouteState};
        let mut ui = ui(true);
        let t0 = Instant::now();
        let say = Arc::new(Rec::default());
        ui.set_speaker(say.clone());
        ui.set_map_fix_at(Some(FIX), t0);
        ui.view.borrow_mut().guide.choose(navigate::Dest { name: "Demo Cafe".into(), pos: LatLon::new(12.9756, 77.6006) });
        pump(&mut ui, t0, 1, Some(FIX), |u| u.guide().phase() == navigate::Phase::Preview);
        ui.press(ButtonId::NavStart);
        let s = pump(&mut ui, t0, 5, Some(FIX), |u| live(u).1);
        // The phone starts guiding: its turn card, none of ours on the map, nothing said.
        let state = RouteState { maneuver: Some(8), road: Some("MG Road".into()), destination: Some("Home".into()), ..Default::default() };
        let position = CurrentPosition { distance_m: Some(320), ..Default::default() };
        ui.set_metadata(&NavUpdate { status: Some(1), state: Some(state), position: Some(position), ..Default::default() }, &MediaUpdate::default());
        assert_eq!((live(&ui).1, live(&ui).3.as_str()), (false, "Home"));
        ui.set_map_fix_at(Some(FIX), t0 + Duration::from_secs(s + 1));
        assert_eq!(data(&ui).0, 0, "nothing of ours on the map");
        let before = say.0.lock().unwrap().len();
        for k in 2..8 {
            ui.set_map_fix_at(Some(FIX), t0 + Duration::from_secs(s + k));
        }
        assert_eq!(say.0.lock().unwrap().len(), before, "nothing said while the phone guides");
        // The phone stops: ours is shown again, still on its route.
        ui.set_metadata(&NavUpdate { status: Some(0), ..Default::default() }, &MediaUpdate::default());
        ui.set_map_fix_at(Some(FIX), t0 + Duration::from_secs(s + 9));
        assert_eq!((live(&ui).1, data(&ui).0), (true, 3));
    }

    /// Several stops through the buttons: Add stop opens the search, the next place joins, the card and the list show
    /// them, Remove takes one out, Start then offers Skip stop.
    #[test]
    fn stops_are_added_listed_removed_and_skipped_through_the_buttons() {
        let mut ui = ui(true);
        let t0 = Instant::now();
        ui.set_map_fix_at(Some(FIX), t0);
        ui.set_screen(Screen::Map);
        ui.view.borrow_mut().guide.choose(navigate::Dest { name: "Demo Cafe".into(), pos: LatLon::new(12.9756, 77.6006) });
        pump(&mut ui, t0, 1, Some(FIX), |u| u.guide().phase() == navigate::Phase::Preview);
        ui.press(ButtonId::NavAdd);
        assert_eq!(ui.take_actions(), [UiAction::OpenNavSearch]);
        ui.set_screen(Screen::NavSearch);
        ui.view.borrow_mut().guide.query("12.9616, 77.6066");
        ui.press_row(0);
        assert_eq!(ui.take_actions(), [UiAction::OpenMap]);
        ui.set_screen(Screen::Map);
        let s = pump(&mut ui, t0, 5, Some(FIX), |u| u.guide().phase() == navigate::Phase::Preview && u.guide().stops().len() == 2);
        let d = ui.app.global::<app::MapData>();
        assert!(d.get_nav_has_stops() && d.get_nav_can_add() && d.get_nav_summary().starts_with("2 stops · "), "{}", d.get_nav_summary());
        ui.press(ButtonId::NavStops);
        assert_eq!(ui.take_actions(), [UiAction::OpenNavStops]);
        ui.set_screen(Screen::NavStops);
        assert_eq!(ui.app.get_nav_stop_names().row_count(), 2);
        assert!(ui.focus_map().iter().filter(|s| s.0.starts_with("NavRm")).count() == 2);
        ui.press(ButtonId::NavRm0);
        assert_eq!(ui.guide().stops().len(), 1);
        ui.set_map_fix_at(Some(FIX), t0 + Duration::from_secs(s + 1));
        assert_eq!(ui.app.get_nav_stop_names().row_count(), 1);
        // Back to the map and add one more, then drive: Skip stop is offered, drops the stop, and is gone.
        ui.press(ButtonId::Back);
        assert_eq!(ui.take_actions(), [UiAction::OpenMap]);
        ui.set_screen(Screen::Map);
        let s = pump(&mut ui, t0, s + 1, Some(FIX), |u| u.guide().phase() == navigate::Phase::Preview);
        ui.press(ButtonId::NavAdd);
        ui.take_actions();
        ui.set_screen(Screen::NavSearch);
        ui.view.borrow_mut().guide.query("12.9816, 77.5896");
        ui.press_row(0);
        ui.take_actions();
        ui.set_screen(Screen::Map);
        let s = pump(&mut ui, t0, s + 1, Some(FIX), |u| u.guide().phase() == navigate::Phase::Preview && u.guide().stops().len() == 2);
        ui.press(ButtonId::NavStart);
        let s = pump(&mut ui, t0, s + 1, Some(FIX), |u| u.guide().output().is_some());
        assert!(ui.app.global::<Live>().get_nav_can_skip());
        assert_eq!(ui.app.global::<Live>().get_nav_stop().to_string(), "Stop 1 of 2");
        ui.press(ButtonId::NavSkip);
        pump(&mut ui, t0, s + 1, Some(FIX), |u| !u.app.global::<Live>().get_nav_can_skip());
        assert_eq!(ui.app.global::<Live>().get_nav_stop().to_string(), "Stop 2 of 2");
    }

    /// Home offers Navigate only with offline maps (and no guidance); the speed alert reaches the guide.
    #[test]
    fn home_offers_navigate_with_maps_and_the_speed_alert_is_set() {
        let mut ui = ui(false);
        ui.set_screen(Screen::Home);
        assert!(!ui.focus_map().iter().any(|s| s.0 == "NavGo"), "no maps");
        ui.set_offline_maps(true);
        ui.set_screen(Screen::Map);
        ui.set_screen(Screen::Home);
        assert!(ui.focus_map().iter().any(|s| s.0 == "NavGo"));
        ui.press(ButtonId::NavGo);
        assert_eq!(ui.take_actions(), [UiAction::OpenNavSearch]);
        let mut s = Settings::default();
        s.navigation.speed_alert = true;
        ui.set_settings(&s, false);
        ui.set_nav(Nav::demo());
        assert!(ui.view.borrow().settings.navigation.speed_alert);
    }

    #[test]
    fn the_voice_follows_the_settings() {
        let mut ui = ui(false);
        let say = Arc::new(Rec::default());
        ui.set_speaker(say.clone());
        let mut s = Settings::default();
        s.speech.voice = false;
        s.speech.volume = 40;
        ui.set_settings(&s, false);
        let log = say.0.lock().unwrap().clone();
        assert_eq!(log.last().map(String::as_str), Some("voice false 40"), "{log:?}");
    }

    /// The strip over the status bar's row on pages that have no turn card of their own, only while ours guides.
    #[test]
    fn the_strip_shows_on_other_pages_while_guiding() {
        let (w, h) = (800u32, 480u32);
        let mut ui = ui(true);
        let t0 = Instant::now();
        ui.set_map_fix_at(Some(FIX), t0);
        ui.view.borrow_mut().guide.choose(navigate::Dest { name: "Demo Cafe".into(), pos: LatLon::new(12.9756, 77.6006) });
        pump(&mut ui, t0, 1, Some(FIX), |u| u.guide().phase() == navigate::Phase::Preview);
        ui.set_screen(Screen::Media);
        let mut before = vec![0u8; (w * h * 4) as usize];
        ui.redraw();
        ui.render_into(&mut before);
        ui.press(ButtonId::NavStart);
        pump(&mut ui, t0, 5, Some(FIX), |u| live(u).0);
        let mut after = vec![0u8; (w * h * 4) as usize];
        ui.redraw();
        ui.render_into(&mut after);
        let row = |b: &[u8]| b[(8 * w * 4) as usize..((8 + 40) * w * 4) as usize].to_vec();
        assert_ne!(row(&before), row(&after), "the strip is drawn over the status bar's row");
        assert!(ui.app.global::<Live>().get_nav_own());
    }
}

#[cfg(test)]
mod miccal_tests {
    use super::*;

    /// Calibrate microphone: a link under Phone calls, a tall page whose Start goes to the display thread, whose Reset clears
    /// the setting itself, and whose Back returns to Settings; the page's model reaches the screen.
    #[test]
    fn the_calibration_page_opens_starts_resets_and_shows_its_model() {
        assert!(GROUPS.iter().flat_map(|g| g.2.iter()).any(|s| s.0 == "Phone calls" && s.1.contains(&ButtonId::MicCalPage)));
        assert_eq!(action(&mut View::default(), ButtonId::MicCalPage), Some(UiAction::OpenMicCal));
        let mut ui = Ui::new(800, 480);
        ui.load_shell(false);
        ui.set_screen(Screen::MicCal);
        assert_eq!(ui.app.get_page_kind(), PageKind::Tall);
        assert_eq!(controls(&ui.view.borrow(), false), [ButtonId::Back, ButtonId::MicCalStart, ButtonId::MicCalReset]);
        ui.press(ButtonId::MicCalStart);
        ui.press(ButtonId::MicCalReset);
        assert_eq!(ui.take_actions(), [UiAction::MicCalStart, UiAction::SetSetting(SettingChange::CallMicEq(String::new()))]);
        ui.input(UiInput::Key(UiKey::Back));
        assert_eq!(ui.take_actions(), [UiAction::OpenSettings]);
        ui.set_miccal(&miccal::Cal::default().page("0,0,0,0,0,-3,0"));
        assert_eq!((ui.app.get_miccal_action().to_string(), ui.app.get_miccal_current().to_string(), ui.app.get_miccal_reset_on()), ("Start".into(), "4 kHz -3 dB".into(), true));
    }
}
