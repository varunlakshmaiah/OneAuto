// SPDX-License-Identifier: GPL-3.0-or-later
//! User settings (spec 7.11, R37, R38): one TOML file, read at start-up and written atomically.
//! Bench mode is deliberately not a setting: it lives in the hub's memory and is off at every boot (spec 7.8b).

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::display::geometry::{LayoutMode, ProjectionLayout};
pub use oneauto_dsp::DspSettings;

pub const SETTINGS_PATH: &str = "/var/lib/oneauto/settings.toml";
const MAX_FILE: u64 = 64 * 1024;
const MAX_STR: usize = 256;
/// R38's ranges, lowest and highest.
const DPI: (u32, u32) = (120, 240);
const VOLUME: (u32, u32) = (0, 100);
/// Power and clock (docs/design/power-clock.md): the grace period in seconds, and the backlight's percent.
const GRACE: (u32, u32) = (0, 3600);
/// f-install: the battery cut-offs offered, tenths of a volt; 0 is off.
pub const LOW_BATTERY: [u32; 9] = [0, 110, 112, 114, 116, 118, 120, 122, 124];
const BRIGHTNESS: (u32, u32) = (crate::power::backlight::MIN_LEVEL, 100);
/// The `shutdown` values: power off at the grace period's end (or after a minute of low voltage), or stay on, dimmed.
/// The `night_mode` values: Auto follows the lights input (Day without one), or always day, or always night.
pub const NIGHT_MODES: [&str; 3] = ["auto", "day", "night"];
pub const SHUTDOWNS: [&str; 2] = ["poweroff", "stay"];
/// The `after_unplug` values (round 2): after the cable's phone leaves, wireless waits for Connect, or reconnects.
pub const AFTER_UNPLUG: [&str; 2] = ["wait", "reconnect"];
/// The `hotspot_password` values (security audit M1): a new hotspot password when a phone is forgotten, or at every
/// start as well (root's oneauto-wireless makes it; Forget asks oneauto-power, the start asks through ui-up).
pub const HOTSPOT_PASSWORD: [&str; 2] = ["forget", "start"];
/// `[speech] language`: the voices the image carries data for (oneauto_speech::proto::LANGS without its "en-US" twin).
pub const SPEECH_LANGUAGE: [&str; 5] = ["en", "hi", "kn", "ta", "te"];
/// `[map] label_language` (oneauto_maps::proto::LabelLang's words).
pub const LABEL_LANGUAGE: [&str; 3] = ["auto", "local", "english"];
/// g-batch: the `mesh_share` values: the Messages radio's "Share my position" (oneauto_mesh::app::Share).
pub const MESH_SHARE: [&str; 3] = ["off", "request", "periodic"];
/// f-radio: the APRS frequencies and the radiosonde frequencies a setting may hold, in Hz (the 2 m band; the 70 cm
/// meteorological band).
pub const APRS_HZ: (u32, u32) = (144_000_000, 146_000_000);
pub const SONDE_HZ: (u32, u32) = (400_000_000, 406_000_000);

/// A TLE file's name in the `tle` setting: "auto", or letters, digits, `-` and `_` (the file's name without `.txt`), so
/// the setting can never name a path.
pub fn valid_tle(v: &str) -> bool {
    v == "auto" || (!v.is_empty() && v.len() <= 32 && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
}
/// g-batch 7: a USB serial port's roles (`DriveSettings::serial`), in the order a tap steps them; "auto" (the chip's
/// guess, oneauto-ttyperm's) is a port with none saved.
pub const SERIAL_ROLES: [&str; 3] = ["auto", "mesh", "obd"];
/// How long `apply_deferred` waits before it writes the file.
const DEFERRED_SAVE: Duration = Duration::from_secs(1);
/// The `video_tier` values (R38).
pub const TIERS: [&str; 4] = ["auto", "480p", "720p", "1080p"];
/// The `audio_out` values (R97): "auto" takes a USB card, then HDMI 0, HDMI 1, then the headphone jack. pre2: or
/// "card:<ALSA id>", one card chosen in Settings › Sound (automatic while it is not plugged in).
pub const AUDIO_OUTS: [&str; 4] = ["auto", "usb", "hdmi", "headphones"];
/// pre2: the External DSP profile's volume limits, lowest and highest: the start-up level and the ceiling.
const VOLUME_START: (u32, u32) = (0, 100);
/// The spoken directions' level, in percent: never silent by the slider (the switch is off for that).
const SPEECH_VOLUME: (u32, u32) = (10, 100);
const VOLUME_MAX: (u32, u32) = (10, 100);
/// pre2: the most cards the External DSP profile is kept for.
const EXTERNAL_CARDS: usize = 8;

/// pre2: an ALSA card id as a saved choice names it ("card:<id>"): what the kernel makes of a card's name, short and
/// plain, so it survives reboots and port changes where the card's index doesn't.
pub fn valid_card_id(id: &str) -> bool {
    (1..=32).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// An `audio_out` value: one of `AUDIO_OUTS`, or a card.
pub fn valid_audio_out(v: &str) -> bool {
    AUDIO_OUTS.contains(&v) || v.strip_prefix("card:").is_some_and(valid_card_id)
}
/// The countries the settings page steps through (R126); the file takes any two capitals.
// shortcut: a short list, IN first (the maintainer's); add a code here if a car needs one.
pub const COUNTRIES: [&str; 10] = ["IN", "US", "GB", "DE", "FR", "JP", "AU", "CA", "AE", "SG"];
/// The `core` values: the look's layout, shapes and type (ui::theme), Main the default.
pub const CORES: [&str; 5] = ["main", "race", "cockpit", "editorial", "mosaic"];
/// The `scheme` values: the look's colours (ui::theme::SCHEMES), Amber the default.
pub const SCHEMES: [&str; 12] = ["amber", "race", "glacier", "volt", "rosso", "ember", "aurora", "synthwave", "stealth", "heritage", "daylight", "ultraviolet"];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// "auto" or "WIDTHxHEIGHT" (always 60 Hz).
    pub display_mode: String,
    /// "auto", "480p", "720p" or "1080p".
    pub video_tier: String,
    pub dpi: u32,
    pub volume: u32,
    /// Night now (the backlight's night level, the night look): set by `night_mode`, and in Auto by the lights input.
    pub night: bool,
    /// One of `NIGHT_MODES`; a file without it takes `night` (true: "night", else "day").
    pub night_mode: String,
    /// One of `AUDIO_OUTS` (R97); `ONEAUTO_AUDIO_OUT`, when set, overrides it.
    pub audio_out: String,
    /// Empty means automatic; "card:<ALSA id>" a card chosen in Settings › Sound; anything else an ALSA device.
    pub mic: String,
    /// R126: Bluetooth and the AP; off powers the adapter off at once, the AP stops from the next boot.
    pub wireless: bool,
    /// R126: the AP's regulatory country, two capitals; it goes into hostapd.conf.
    pub wifi_country: String,
    /// Seconds from ignition off to the clean shutdown; meanwhile the screen dims and Android Auto stays connected.
    pub grace_s: u32,
    /// One of `SHUTDOWNS`.
    pub shutdown: String,
    /// f-install: the car battery's cut-off in tenths of a volt, one of `LOW_BATTERY` (0: off, the default): below it
    /// for 30 s with the ignition off, the unit shuts down to protect the battery (power::BATT_FOR).
    pub low_battery_dv: u32,
    /// A name in `clock::ZONES`, or a POSIX TZ string.
    pub time_zone: String,
    /// The backlight's percent by day and by night (the `night` setting).
    pub brightness_day: u32,
    pub brightness_night: u32,
    /// One of `power::backlight::OUTPUTS`: the software dim, or PWM on GPIO 18.
    pub backlight: String,
    /// The OBD-II polling starts at ui-up, not only when the Vehicle screen is first opened (tier 3).
    pub vehicle_connect_at_start: bool,
    /// The UI's look: a core of `CORES` and a colour scheme of `SCHEMES` (the old `theme` key is read once: "race" is
    /// Race × Race, anything else Main × Amber).
    pub core: String,
    pub scheme: String,
    /// R114: the app in the rail's one pinnable slot, an id of `ui::apps::APPS` that may be pinned.
    pub pinned: String,
    /// One of `AFTER_UNPLUG`: "wait" (the maintainer's choice) keeps wireless quiet after the cable until Connect.
    pub after_unplug: String,
    /// One of `HOTSPOT_PASSWORD`: "forget" (the default) or "start".
    pub hotspot_password: String,
    /// "Android Auto layout": the projection inside the shell (the default), full screen, or beside OneAuto's widgets.
    pub aa_layout: LayoutMode,
    /// N-1: Wi-Fi internet (Settings › Phone and wireless › Network). Off by default: nothing connects anywhere until
    /// the maintainer switches it on (docs/design/network-design.md N18).
    pub wifi_internet: bool,
    /// Echo cancellation and noise suppression on the mic during a Bluetooth call (oneauto-dsp `CallCleaner`); on by default.
    pub call_cleanup: bool,
    /// The microphone's auto-EQ for calls: seven whole dB for 125 Hz to 8 kHz octaves ("0,0,-3,2,0,4,0"), set by the
    /// calibration step; empty is flat (oneauto-dsp `mic_eq`).
    pub call_mic_eq: String,
    /// N-2 (docs/design/ota-design.md D8): look for an update once a boot when the internet is reachable, and only say so on
    /// Home; off by default (the maintainer checks on the Software update page). Installing always needs a tap.
    pub update_check_online: bool,
    /// N-2: the signed index's address; empty takes the image's (/etc/oneauto/update-url). https:// or file://.
    pub update_url: String,
    /// pre2: the output cards (ALSA ids) with the External DSP profile: 48 kHz fixed, OneAuto's DSP off, the volume at
    /// most `volume_max` and `volume_start` at each start (while any card has the profile).
    pub external_dsp: Vec<String>,
    pub volume_start: u32,
    pub volume_max: u32,
    /// g-batch: one of `MESH_SHARE` (Messages › Radio › Share my position); off by default.
    pub mesh_share: String,
    /// f-radio hobby modes (Settings › Connections › Hobby radio): the APRS frequency in Hz (a region's preset or any
    /// frequency in `APRS_HZ`), the radiosonde frequency (`SONDE_HZ`), which TLE file the satellite passes use ("auto":
    /// every file in the media partition's `tle` folder, else a file's name without `.txt`), and DRM on or off.
    pub aprs_hz: u32,
    pub sonde_hz: u32,
    pub tle: String,
    pub drm: bool,
    /// The audio DSP, the `[dsp]` table; off by default, the bit-perfect path. Last: TOML puts tables after values.
    pub dsp: DspSettings,
    /// drive: the Drive displays and their sensors.
    pub drive: DriveSettings,
    /// f-install: the reverse camera (oneauto-camera), the `[camera]` table.
    pub camera: oneauto_camera::Settings,
    /// The dashcam (oneauto-dashcam), the `[dashcam]` table; off by default.
    pub dashcam: oneauto_dashcam::Settings,
    /// f-install: the in-dash display's setup (oneauto-screen), the `[screen]` table.
    pub screen: oneauto_screen::Settings,
    /// vehnet: the CAN interfaces, the sensor bus and the canbox.
    pub can: crate::vehicle::can::CanSettings,
    /// One of `PERFORMANCE`: "dedicated" keeps the last core for the video and audio threads (performance.rs), applied at
    /// run time; "off" (the default) leaves every thread where the scheduler puts it.
    pub performance: String,
    /// The display units, the `[units]` table (crate::units): the values stay metric, only their showing changes.
    pub units: crate::units::UnitSettings,
    /// The `[media]` table: local music's decoding (read at start: a change takes effect at the next boot).
    pub media: MediaSettings,
    /// The `[speech]` table: offline spoken directions (crate::speech).
    pub speech: SpeechSettings,
    /// The `[navigation]` table: offline guidance's options (crate::ui::navigate).
    pub navigation: NavigationSettings,
    /// The `[parts]` table: the Bluetooth OBD adapter, BLE tyre sensors, fan, second knob, ring and Climate profile.
    pub parts: crate::parts::PartsSettings,
    /// The `[map]` table: how the map draws (the labels' language).
    pub map: MapSettings,
    /// The `[perf]` table: the UI renderer (docs/design/boot-6s.md section 7).
    pub perf: PerfSettings,
}

/// The renderers `[perf] renderer` may name. "gpu" needs a build with the GPU path (buildroot/configs/oneauto_gpu.fragment's
/// image); this build has none, so it is accepted and then runs "software" with a log line (`PerfSettings::effective`).
pub const RENDERERS: [&str; 2] = ["software", "gpu"];

/// The `[perf]` table. `renderer`: "software" (the default, Slint's software renderer into the KMS buffers) or "gpu".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PerfSettings {
    pub renderer: String,
}

impl Default for PerfSettings {
    fn default() -> Self {
        PerfSettings { renderer: "software".into() }
    }
}

impl PerfSettings {
    /// The renderer this build runs for the setting: always "software" until the GPU path exists (it is not compiled in).
    pub fn effective(&self) -> &'static str {
        "software"
    }
}

/// The `[navigation]` table. `speed_alert`: say the posted limit (once) when the car goes over it (default off; the
/// limit sign on the map is always shown while the map has a limit).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NavigationSettings {
    pub speed_alert: bool,
}

/// The `[speech]` table. `voice`: the spoken directions on or off (nothing starts before the first prompt either way);
/// `volume`: their level, 0 to 100 %, on top of the system volume (the mixer ducks the music under them); `language`: the
/// prompts' language, one of `SPEECH_LANGUAGE` (English by default; the others speak in their own script).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpeechSettings {
    pub voice: bool,
    pub volume: u32,
    pub language: String,
}

impl Default for SpeechSettings {
    fn default() -> Self {
        SpeechSettings { voice: true, volume: 80, language: "en".into() }
    }
}

/// The `[map]` table. `label_language`: which name the map's labels show where a place has several, one of
/// `LABEL_LANGUAGE`: "auto" (the local script where it can be drawn, else English), "local" or "english".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MapSettings {
    pub label_language: String,
}

impl Default for MapSettings {
    fn default() -> Self {
        MapSettings { label_language: "auto".into() }
    }
}

impl SpeechSettings {
    /// Held in range; whether anything changed.
    pub fn sanitize(&mut self) -> bool {
        let v = self.volume.clamp(SPEECH_VOLUME.0, SPEECH_VOLUME.1);
        let bad_language = !SPEECH_LANGUAGE.contains(&self.language.as_str());
        if bad_language {
            self.language = "en".into();
        }
        std::mem::replace(&mut self.volume, v) != v || bad_language
    }
}

/// The `[media]` table. `isolate_decode` (default false until the Pi has run it): local audio files are decoded by the restricted
/// `oneauto-mediad` process, not by GStreamer inside OneAuto (docs/security/decoder-isolation.md). Where the image has
/// no helper (a desktop build) files decode in process either way; false forces that.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaSettings {
    pub isolate_decode: bool,
}

/// drive: the Drive displays' settings (Settings › Vehicle › Drive displays, and the Drive page's Sensors view).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DriveSettings {
    /// The synthetic drive through every channel, in place of the car and the sensors.
    pub demo: bool,
    /// km/h per 1000 rpm in each gear, first to fifth. The defaults are the 1.5 TDCi's five-speed on 175/65 R14
    /// (3.58, 1.93, 1.28, 0.95, 0.76, final drive 3.37, 1.80 m a turn): to calibrate on the maintainer's car.
    pub gears: Vec<f64>,
    /// Coolant caution from this; critical (the takeover) from 7 °C more.
    pub coolant_c: u32,
    /// Battery caution below this many tenths of a volt.
    pub battery_low_dv: u32,
    /// Tyre caution below this; a puncture (the takeover) below 70 % of it.
    pub tyre_low_kpa: u32,
    /// The RTL-SDR listens for tyre sensors.
    pub tpms: bool,
    /// The tyre sensors' ids (`model-id`, as the pairing page shows them) at front left, front right, rear left and
    /// rear right; "" none.
    pub tyres: Vec<String>,
    /// The IMU's mounting from its calibration: the car's up and forward in the chip's axes; empty until calibrated.
    pub imu_mount: Vec<f64>,
    /// devices (Settings › Vehicle › Devices): what is added, of `devices::KINDS`' ids ("imu", "gnss", "temp",
    /// "rtc", "power", "body", "adc"). The OBD-II adapter's is `vehicle_connect_at_start`, the tyres' `tpms`.
    pub added: Vec<String>,
    /// The GPIO pins (BCM numbers, docs/user/pi4-pin-plan.md): ignition in, keep-power out, amplifier remote-on out (0:
    /// none), reverse in, lights in. One of `PINS` each.
    pub pin_ignition: u8,
    pub pin_latch: u8,
    pub pin_remote: u8,
    pub pin_reverse: u8,
    pub pin_lights: u8,
    /// The power button's pin, one of `BUTTON_PINS` (0: no button, the default): docs/user/power-button-wiring.md.
    pub pin_button: u8,
    /// The ignition (and reverse, lights) inputs are on when their pin reads high (a divider, or an optocoupler's
    /// output with a pull-down); off: on when low.
    pub inputs_high: bool,
    /// The lights input switches day and night brightness.
    pub lights_night: bool,
    /// The DS18B20 probes by id: "outside" (ambient.temp_c) or "cabin" (cabin.temp_c).
    pub probes: std::collections::BTreeMap<String, String>,
    /// The ADS1115's four inputs.
    pub analog: Vec<Analog>,
    /// Fuel: the tank's litres, and the trip's litres at the last fill-up (Fill-up on the OBD panel; -1 never).
    pub tank_l: u32,
    pub fill_at_l: f64,
    /// Tyre pressures shown in one of `TYRE_UNITS`; the sensors on 315 MHz (some regions), not 433.92 MHz.
    pub tyre_unit: String,
    pub tpms_315: bool,
    /// g-batch 7: a USB serial port's role by its name ("ttyUSB0": "mesh" or "obd", one of `SERIAL_ROLES`), over the
    /// chip's guess: a CH340 board set to "mesh" is the mesh radio's. Root reads it (vehicle::serial_line) when the
    /// port appears.
    pub serial: std::collections::BTreeMap<String, String>,
}

/// devices: one ADS1115 input: its name and unit (empty name: not shown), and its line: value = (volts - zero_v) × scale.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Analog {
    pub name: String,
    pub unit: String,
    pub zero_v: f64,
    pub scale: f64,
}

impl Default for Analog {
    fn default() -> Self {
        Analog { name: String::new(), unit: "V".into(), zero_v: 0.0, scale: 1.0 }
    }
}

impl Analog {
    pub fn value(&self, volts: f64) -> f64 {
        (volts - self.zero_v) * self.scale
    }
}

/// devices: the header pins a GPIO role may take: those docs/user/pi4-pin-plan.md leaves free (root's oneauto-power holds
/// the same list). 0 is "none" for the amplifier's output.
pub const PINS: [u8; 10] = [5, 16, 17, 19, 20, 21, 22, 24, 26, 27];
/// The plan's pins: ignition 17 (pin 11), keep-power 27 (pin 13), amplifier 22 (pin 15), reverse 16 (pin 36),
/// lights 20 (pin 38).
pub const DEFAULT_PINS: [u8; 5] = [17, 27, 22, 16, 20];
/// The pins the power button may take: free in the plan, and not the fan's 24, the backlight's PWM 18 or the old power-off 26. 5
/// is pulled up at reset (a switch to GND needs that); 19 and 21 need `gpio=<pin>=pu` in config.txt first.
pub const BUTTON_PINS: [u8; 3] = [5, 19, 21];
pub const TYRE_UNITS: [&str; 3] = ["kPa", "psi", "bar"];
pub const ANALOG_NAMES: [&str; 7] = ["", "Oil pressure", "Fuel level", "Boost", "Oil temperature", "Voltage", "Analogue"];
pub const ANALOG_UNITS: [&str; 6] = ["V", "bar", "psi", "kPa", "%", "°C"];
/// Units per volt a scale steps through.
pub const SCALES: [f64; 15] = [-100.0, -25.0, -10.0, -2.5, -1.0, 0.1, 0.2, 0.25, 0.5, 1.0, 2.0, 2.5, 5.0, 10.0, 25.0];
pub const TANK_L: (u32, u32) = (20, 120);
/// The tank sizes the Devices page steps through, litres.
pub const TANKS: [u32; 12] = [30, 35, 38, 40, 42, 45, 50, 55, 60, 65, 70, 80];
const DEVICE_IDS: [&str; 10] = ["imu", "gnss", "temp", "rtc", "power", "body", "adc", "can", "canbox", "hdmi"];

pub const GEARS: [f64; 5] = [8.9, 16.6, 25.0, 33.7, 42.2];
pub const COOLANT_C: (u32, u32) = (95, 115);
pub const BATTERY_LOW_DV: (u32, u32) = (110, 126);
pub const TYRE_LOW_KPA: (u32, u32) = (120, 260);

impl Default for DriveSettings {
    fn default() -> Self {
        let [pin_ignition, pin_latch, pin_remote, pin_reverse, pin_lights] = DEFAULT_PINS;
        DriveSettings {
            demo: false,
            gears: GEARS.to_vec(),
            coolant_c: 105,
            battery_low_dv: 118,
            tyre_low_kpa: 190,
            tpms: false,
            tyres: vec![String::new(); 4],
            imu_mount: Vec::new(),
            added: Vec::new(),
            pin_ignition,
            pin_latch,
            pin_remote,
            pin_reverse,
            pin_lights,
            pin_button: 0,
            inputs_high: true,
            lights_night: false,
            probes: Default::default(),
            analog: vec![Analog::default(); 4],
            // The reference car's 42 L (a 2016 compact sedan).
            tank_l: 42,
            fill_at_l: -1.0,
            tyre_unit: "bar".into(),
            tpms_315: false,
            serial: Default::default(),
        }
    }
}

/// A change to `DriveSettings`.
#[derive(Clone, Debug, PartialEq)]
pub enum DriveChange {
    Demo(bool),
    CoolantStep(i32),
    BatteryStep(i32),
    TyreStep(i32),
    /// A slider let go: the value itself, not a step from what the screen showed (the view lags the hub).
    CoolantTo(u32),
    BatteryTo(u32),
    TyreTo(u32),
    Tpms(bool),
    /// A corner (0 to 3) to a heard sensor's id, or "" for none; an id already at another corner leaves it.
    Tyre(usize, String),
    ImuMount(Vec<f64>),
    /// devices: a device (an id of `DEVICE_IDS`) added or removed.
    Added(String, bool),
    /// A GPIO role (0 ignition, 1 keep-power, 2 amplifier, 3 reverse, 4 lights, 5 the power button) to the next or previous free pin.
    PinStep(usize, i32),
    InputsHigh(bool),
    LightsNight(bool),
    /// A probe's name: "outside", "cabin" or "" (not used).
    Probe(String, String),
    /// An analogue input's name, unit or scale stepped; or its zero set to these volts.
    AnalogName(usize, i32),
    AnalogUnit(usize, i32),
    AnalogScale(usize, i32),
    AnalogZero(usize, f64),
    TankStep(i32),
    /// Fill-up: the fuel left is the tank's again, from this trip fuel.
    FillUp(f64),
    TyreUnit(i32),
    Tpms315(bool),
    /// g-batch 7: a USB serial port's role to the next of `SERIAL_ROLES`.
    Serial(String),
}

/// The next of `list` after (or before) `now`, round.
fn cycle<T: PartialEq + Copy>(list: &[T], now: T, by: i32) -> T {
    let i = list.iter().position(|x| *x == now).unwrap_or(0) as i32;
    list[(i + by).rem_euclid(list.len() as i32) as usize]
}

fn tyre_id_ok(id: &str) -> bool {
    id.len() <= 24 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

impl DriveSettings {
    /// Holds every value in range; true if anything had to change.
    pub fn sanitize(&mut self) -> bool {
        let old = self.clone();
        let d = DriveSettings::default();
        if self.gears.len() != 5 || !self.gears.iter().all(|g| g.is_finite() && (2.0..=80.0).contains(g)) || self.gears.windows(2).any(|w| w[0] >= w[1]) {
            self.gears = d.gears;
        }
        self.coolant_c = self.coolant_c.clamp(COOLANT_C.0, COOLANT_C.1);
        self.battery_low_dv = self.battery_low_dv.clamp(BATTERY_LOW_DV.0, BATTERY_LOW_DV.1);
        self.tyre_low_kpa = self.tyre_low_kpa.clamp(TYRE_LOW_KPA.0, TYRE_LOW_KPA.1);
        self.tyres.resize(4, String::new());
        for t in &mut self.tyres {
            if !tyre_id_ok(t) {
                t.clear();
            }
        }
        if !self.imu_mount.is_empty() && oneauto_sensors::imu::Mount::from_slice(&self.imu_mount).is_none() {
            self.imu_mount.clear();
        }
        self.added.retain(|a| DEVICE_IDS.contains(&a.as_str()));
        self.added.sort();
        self.added.dedup();
        let pins = [&mut self.pin_ignition, &mut self.pin_latch, &mut self.pin_remote, &mut self.pin_reverse, &mut self.pin_lights];
        for (i, p) in pins.into_iter().enumerate() {
            if !(PINS.contains(p) || (i == 2 && *p == 0)) {
                *p = DEFAULT_PINS[i];
            }
        }
        if self.pins_clash() {
            [self.pin_ignition, self.pin_latch, self.pin_remote, self.pin_reverse, self.pin_lights] = DEFAULT_PINS;
        }
        let roles = [self.pin_ignition, self.pin_latch, self.pin_remote, self.pin_reverse, self.pin_lights];
        if self.pin_button != 0 && (!BUTTON_PINS.contains(&self.pin_button) || roles.contains(&self.pin_button)) {
            self.pin_button = 0;
        }
        self.probes.retain(|id, n| oneauto_sensors::w1::is_probe(id) && ["outside", "cabin"].contains(&n.as_str()));
        self.analog.resize(4, Analog::default());
        for a in &mut self.analog {
            if !ANALOG_NAMES.contains(&a.name.as_str()) || !ANALOG_UNITS.contains(&a.unit.as_str()) || !SCALES.contains(&a.scale) || !(a.zero_v.is_finite() && (-5.0..=5.0).contains(&a.zero_v)) {
                *a = Analog::default();
            }
        }
        self.tank_l = self.tank_l.clamp(TANK_L.0, TANK_L.1);
        if !(self.fill_at_l.is_finite() && self.fill_at_l >= -1.0) {
            self.fill_at_l = -1.0;
        }
        if !TYRE_UNITS.contains(&self.tyre_unit.as_str()) {
            self.tyre_unit = "bar".into();
        }
        self.serial.retain(|p, r| oneauto_mesh::link::port_ok(p) && SERIAL_ROLES[1..].contains(&r.as_str()));
        *self != old
    }

    /// What the power button's setting offers: off (0), then each of `BUTTON_PINS` no other role has.
    pub fn button_choices(&self) -> Vec<u8> {
        let roles = [self.pin_ignition, self.pin_latch, self.pin_remote, self.pin_reverse, self.pin_lights];
        std::iter::once(0).chain(BUTTON_PINS.into_iter().filter(|p| !roles.contains(p))).collect()
    }

    /// Two roles on one pin (the amplifier's 0 is none).
    pub fn pins_clash(&self) -> bool {
        let p = [self.pin_ignition, self.pin_latch, self.pin_remote, self.pin_reverse, self.pin_lights];
        p.iter().enumerate().any(|(i, a)| *a != 0 && p[i + 1..].contains(a))
    }

    pub fn has(&self, id: &str) -> bool {
        match id {
            "obd" => false, // vehicle_connect_at_start, in Settings
            "tpms" => self.tpms,
            _ => self.added.iter().any(|a| a == id),
        }
    }

    pub fn apply(&mut self, c: DriveChange) {
        let step = |v: u32, by: i32, (lo, hi): (u32, u32)| v.saturating_add_signed(by).clamp(lo, hi);
        match c {
            DriveChange::Demo(on) => self.demo = on,
            DriveChange::CoolantStep(by) => self.coolant_c = step(self.coolant_c, by, COOLANT_C),
            DriveChange::BatteryStep(by) => self.battery_low_dv = step(self.battery_low_dv, by, BATTERY_LOW_DV),
            DriveChange::TyreStep(by) => self.tyre_low_kpa = step(self.tyre_low_kpa, by, TYRE_LOW_KPA),
            DriveChange::CoolantTo(v) => self.coolant_c = step(v, 0, COOLANT_C),
            DriveChange::BatteryTo(v) => self.battery_low_dv = step(v, 0, BATTERY_LOW_DV),
            DriveChange::TyreTo(v) => self.tyre_low_kpa = step(v, 0, TYRE_LOW_KPA),
            DriveChange::Tpms(on) => self.tpms = on,
            DriveChange::Tyre(corner, id) if corner < 4 && tyre_id_ok(&id) => {
                self.tyres.resize(4, String::new());
                if !id.is_empty() {
                    self.tyres.iter_mut().filter(|t| **t == id).for_each(String::clear);
                }
                self.tyres[corner] = id;
            }
            DriveChange::Tyre(..) => {}
            DriveChange::ImuMount(m) if oneauto_sensors::imu::Mount::from_slice(&m).is_some() => self.imu_mount = m,
            DriveChange::ImuMount(_) => {}
            DriveChange::Added(id, on) if id == "tpms" => self.tpms = on,
            DriveChange::Added(id, on) if DEVICE_IDS.contains(&id.as_str()) => {
                self.added.retain(|a| *a != id);
                if on {
                    self.added.push(id);
                    self.added.sort();
                }
            }
            DriveChange::Added(..) => {}
            DriveChange::PinStep(5, by) => {
                self.pin_button = cycle(&self.button_choices(), self.pin_button, by);
            }
            DriveChange::PinStep(role, by) if role < 5 => {
                // The next pin no other role has; the amplifier may also have none (0).
                let mut list: Vec<u8> = PINS.to_vec();
                if role == 2 {
                    list.insert(0, 0);
                }
                let mut pins = [self.pin_ignition, self.pin_latch, self.pin_remote, self.pin_reverse, self.pin_lights];
                let taken: Vec<u8> = pins.iter().enumerate().filter(|(i, p)| *i != role && **p != 0).map(|(_, p)| *p).chain([self.pin_button]).collect();
                list.retain(|p| !taken.contains(p) || *p == pins[role]);
                pins[role] = cycle(&list, pins[role], by.signum());
                [self.pin_ignition, self.pin_latch, self.pin_remote, self.pin_reverse, self.pin_lights] = pins;
            }
            DriveChange::PinStep(..) => {}
            DriveChange::InputsHigh(on) => self.inputs_high = on,
            DriveChange::LightsNight(on) => self.lights_night = on,
            DriveChange::Probe(id, name) if oneauto_sensors::w1::is_probe(&id) => {
                if name == "outside" || name == "cabin" {
                    self.probes.retain(|_, n| *n != name); // one probe a place
                    self.probes.insert(id, name);
                } else {
                    self.probes.remove(&id);
                }
            }
            DriveChange::Probe(..) => {}
            DriveChange::AnalogName(i, by) if i < 4 => {
                self.analog.resize(4, Analog::default());
                self.analog[i].name = cycle(&ANALOG_NAMES, self.analog[i].name.as_str(), by).into();
            }
            DriveChange::AnalogUnit(i, by) if i < 4 => {
                self.analog.resize(4, Analog::default());
                self.analog[i].unit = cycle(&ANALOG_UNITS, self.analog[i].unit.as_str(), by).into();
            }
            DriveChange::AnalogScale(i, by) if i < 4 => {
                self.analog.resize(4, Analog::default());
                self.analog[i].scale = cycle(&SCALES, self.analog[i].scale, by);
            }
            DriveChange::AnalogZero(i, v) if i < 4 && v.is_finite() && (-5.0..=5.0).contains(&v) => {
                self.analog.resize(4, Analog::default());
                self.analog[i].zero_v = (v * 1000.0).round() / 1000.0;
            }
            DriveChange::AnalogName(..) | DriveChange::AnalogUnit(..) | DriveChange::AnalogScale(..) | DriveChange::AnalogZero(..) => {}
            DriveChange::TankStep(by) => self.tank_l = cycle(&TANKS, self.tank_l, by),
            DriveChange::FillUp(l) if l.is_finite() && l >= 0.0 => self.fill_at_l = l,
            DriveChange::FillUp(_) => {}
            DriveChange::TyreUnit(by) => self.tyre_unit = cycle(&TYRE_UNITS, self.tyre_unit.as_str(), by).into(),
            DriveChange::Tpms315(on) => self.tpms_315 = on,
            DriveChange::Serial(port) if oneauto_mesh::link::port_ok(&port) => {
                let now = self.serial.get(&port).map_or("auto", String::as_str);
                match cycle(&SERIAL_ROLES, now, 1) {
                    "auto" => self.serial.remove(&port),
                    r => self.serial.insert(port, r.into()),
                };
            }
            DriveChange::Serial(_) => {}
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            display_mode: "auto".into(),
            video_tier: "auto".into(),
            dpi: 160,
            volume: 80,
            night: false,
            night_mode: "day".into(),
            audio_out: "auto".into(),
            mic: String::new(),
            wireless: true,
            wifi_country: "IN".into(),
            grace_s: 300,
            low_battery_dv: 0,
            shutdown: "poweroff".into(),
            time_zone: crate::clock::DEFAULT_ZONE.into(),
            brightness_day: 100,
            brightness_night: 50,
            backlight: "software".into(),
            vehicle_connect_at_start: false,
            core: "main".into(),
            scheme: "amber".into(),
            pinned: crate::ui::apps::DEFAULT_PIN.into(),
            after_unplug: "wait".into(),
            hotspot_password: "forget".into(),
            aa_layout: LayoutMode::default(),
            wifi_internet: false,
            call_cleanup: true,
            call_mic_eq: String::new(),
            update_check_online: false,
            update_url: String::new(),
            external_dsp: Vec::new(),
            volume_start: 30,
            volume_max: 70,
            mesh_share: "off".into(),
            aprs_hz: 145_825_000,
            sonde_hz: 403_000_000,
            tle: "auto".into(),
            drm: true,
            dsp: DspSettings::default(),
            drive: DriveSettings::default(),
            camera: Default::default(),
            dashcam: Default::default(),
            screen: Default::default(),
            can: Default::default(),
            units: Default::default(),
            media: Default::default(),
            speech: Default::default(),
            navigation: Default::default(),
            parts: Default::default(),
            map: Default::default(),
            perf: Default::default(),
            performance: "off".into(),
        }
    }
}

impl Settings {
    /// The units in force: the `[units]` table, its pressure (unset) the tyre setting's and its clock (unset) the layout's.
    pub fn units(&self) -> crate::units::Units {
        self.units.resolve(&self.drive.tyre_unit, &self.core)
    }
}

/// R126: `^[A-Z]{2}$`.
pub fn valid_country(s: &str) -> bool {
    s.len() == 2 && s.bytes().all(|b| b.is_ascii_uppercase())
}

fn valid_mode(s: &str) -> bool {
    s == "auto" || wanted_mode(s).is_some()
}

/// The size a `display_mode` asks for; `None` is "auto".
pub fn wanted_mode(display_mode: &str) -> Option<(u16, u16)> {
    let (w, h) = display_mode.split_once('x')?;
    Some((w.parse().ok().filter(|&v| v > 0)?, h.parse().ok().filter(|&v| v > 0)?))
}

/// Reads the file; on any error, or for any bad field, takes the defaults and logs one line.
pub fn load(path: &Path) -> Settings {
    let mut s = Settings::default();
    // data::read: a FIFO, a link or anything but a small regular file fails at once (opening a FIFO would wait for ever).
    let text = match crate::data::read_text(path, MAX_FILE) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            log::info!("settings: {}: {e}; using defaults", path.display());
            return s;
        }
        Err(e) => {
            log::warn!("settings: {}: {e}; using defaults", path.display());
            return s;
        }
    };
    let table: toml::Table = match text.parse() {
        Ok(t) => t,
        Err(e) => {
            log::warn!("settings: {}: {}; using defaults", path.display(), e.message());
            return s;
        }
    };
    let num = |k: &str, lo: u32, hi: u32, dst: &mut u32| match table.get(k) {
        None => {}
        Some(toml::Value::Integer(v)) => {
            let c = (*v).clamp(lo as i64, hi as i64) as u32;
            if c as i64 != *v {
                log::warn!("settings: {k} = {v} is out of range {lo}..={hi}; using {c}");
            }
            *dst = c;
        }
        Some(_) => log::warn!("settings: {k} has the wrong type; using {dst}"),
    };
    let text = |k: &str, ok: &dyn Fn(&str) -> bool, dst: &mut String| match table.get(k) {
        None => {}
        Some(toml::Value::String(v)) if v.len() <= MAX_STR && ok(v) => *dst = v.clone(),
        Some(_) => log::warn!("settings: {k} is not a valid string; using {dst:?}"),
    };
    num("dpi", DPI.0, DPI.1, &mut s.dpi);
    num("volume", VOLUME.0, VOLUME.1, &mut s.volume);
    text("display_mode", &valid_mode, &mut s.display_mode);
    text("video_tier", &|v| TIERS.contains(&v), &mut s.video_tier);
    // The old default was "" (any device): it is "auto" now, and needs no warning at every boot.
    if table.get("audio_out").and_then(|v| v.as_str()) == Some("") {
        log::debug!("settings: audio_out = \"\" (before R97) is \"auto\"");
    } else {
        text("audio_out", &valid_audio_out, &mut s.audio_out);
    }
    text("mic", &|_| true, &mut s.mic);
    text("wifi_country", &valid_country, &mut s.wifi_country);
    num("grace_s", GRACE.0, GRACE.1, &mut s.grace_s);
    if let Some(v) = table.get("low_battery_dv") {
        match v.as_integer().and_then(|n| u32::try_from(n).ok()).filter(|n| LOW_BATTERY.contains(n)) {
            Some(n) => s.low_battery_dv = n,
            None => log::warn!("settings: low_battery_dv is not one of {LOW_BATTERY:?}; the cut-off is off"),
        }
    }
    num("volume_start", VOLUME_START.0, VOLUME_START.1, &mut s.volume_start);
    num("volume_max", VOLUME_MAX.0, VOLUME_MAX.1, &mut s.volume_max);
    match table.get("external_dsp").map(|v| v.as_array().map(|a| a.iter().map(|c| c.as_str().filter(|c| valid_card_id(c)).map(str::to_string)).collect::<Option<Vec<_>>>())) {
        None => {}
        Some(Some(Some(ids))) if ids.len() <= EXTERNAL_CARDS => s.external_dsp = ids,
        Some(_) => log::warn!("settings: external_dsp is not a list of at most {EXTERNAL_CARDS} card ids; no card has the profile"),
    }
    num("brightness_day", BRIGHTNESS.0, BRIGHTNESS.1, &mut s.brightness_day);
    num("brightness_night", BRIGHTNESS.0, BRIGHTNESS.1, &mut s.brightness_night);
    text("shutdown", &|v| SHUTDOWNS.contains(&v), &mut s.shutdown);
    text("time_zone", &crate::clock::valid_zone, &mut s.time_zone);
    text("backlight", &|v| crate::power::backlight::OUTPUTS.contains(&v), &mut s.backlight);
    if !table.contains_key("core") && table.get("theme").and_then(|v| v.as_str()) == Some("race") {
        (s.core, s.scheme) = ("race".into(), "race".into());
    }
    text("core", &|v| CORES.contains(&v), &mut s.core);
    text("scheme", &|v| SCHEMES.contains(&v), &mut s.scheme);
    text("pinned", &crate::ui::apps::pinnable, &mut s.pinned);
    text("after_unplug", &|v| AFTER_UNPLUG.contains(&v), &mut s.after_unplug);
    text("hotspot_password", &|v| HOTSPOT_PASSWORD.contains(&v), &mut s.hotspot_password);
    text("mesh_share", &|v| MESH_SHARE.contains(&v), &mut s.mesh_share);
    num("aprs_hz", APRS_HZ.0, APRS_HZ.1, &mut s.aprs_hz);
    num("sonde_hz", SONDE_HZ.0, SONDE_HZ.1, &mut s.sonde_hz);
    text("tle", &valid_tle, &mut s.tle);
    text("performance", &|v| crate::performance::MODES.contains(&v), &mut s.performance);
    let flag = |k: &str, dst: &mut bool| match table.get(k) {
        None => {}
        Some(toml::Value::Boolean(b)) => *dst = *b,
        Some(_) => log::warn!("settings: {k} has the wrong type; using {dst}"),
    };
    flag("night", &mut s.night);
    s.night_mode = if s.night { "night" } else { "day" }.into();
    text("night_mode", &|v| NIGHT_MODES.contains(&v), &mut s.night_mode);
    flag("wireless", &mut s.wireless);
    flag("vehicle_connect_at_start", &mut s.vehicle_connect_at_start);
    flag("wifi_internet", &mut s.wifi_internet);
    flag("drm", &mut s.drm);
    flag("call_cleanup", &mut s.call_cleanup);
    text("call_mic_eq", &|v| oneauto_dsp::mic_eq_parse(v).is_some(), &mut s.call_mic_eq);
    flag("update_check_online", &mut s.update_check_online);
    text("update_url", &|v| v.is_empty() || ((v.starts_with("https://") || v.starts_with("file:///")) && v.bytes().all(|b| b.is_ascii_graphic())), &mut s.update_url);
    match table.get("aa_layout").map(|v| v.as_str().and_then(LayoutMode::parse)) {
        None => {}
        Some(Some(m)) => s.aa_layout = m,
        Some(None) => log::warn!("settings: aa_layout is not \"shell\", \"full\", \"split\" or \"strip\"; using shell"),
    }
    // Taken whole or not at all; then every value is held in its range.
    match table.get("dsp").cloned().map(toml::Value::try_into::<DspSettings>) {
        None => {}
        Some(Ok(mut d)) => {
            if d.sanitize() {
                log::warn!("settings: dsp has values out of range or not numbers; held in range");
            }
            s.dsp = d;
        }
        Some(Err(e)) => log::warn!("settings: dsp: {}; using its defaults", e.message().lines().next().unwrap_or_default()),
    }
    match table.get("drive").cloned().map(toml::Value::try_into::<DriveSettings>) {
        None => {}
        Some(Ok(mut d)) => {
            if d.sanitize() {
                log::warn!("settings: drive has values out of range; held in range");
            }
            s.drive = d;
        }
        Some(Err(e)) => log::warn!("settings: drive: {}; using its defaults", e.message().lines().next().unwrap_or_default()),
    }
    // f-install: the reverse camera's table, the same way.
    match table.get("camera").cloned().map(toml::Value::try_into::<oneauto_camera::Settings>) {
        None => {}
        Some(Ok(mut c)) => {
            if c.sanitize() {
                log::warn!("settings: camera has values out of range or a device that is not a camera; held in range");
            }
            s.camera = c;
        }
        Some(Err(e)) => log::warn!("settings: camera: {}; using its defaults", e.message().lines().next().unwrap_or_default()),
    }
    match table.get("dashcam").cloned().map(toml::Value::try_into::<oneauto_dashcam::Settings>) {
        None => {}
        Some(Ok(mut c)) => {
            if c.sanitize() {
                log::warn!("settings: dashcam has values out of range; held in range");
            }
            s.dashcam = c;
        }
        Some(Err(e)) => log::warn!("settings: dashcam: {}; using its defaults", e.message().lines().next().unwrap_or_default()),
    }
    match table.get("screen").cloned().map(toml::Value::try_into::<oneauto_screen::Settings>) {
        None => {}
        Some(Ok(mut c)) => {
            if c.sanitize() {
                log::warn!("settings: screen has a calibration that isn't sane or hours out of range; held in range");
            }
            s.screen = c;
        }
        Some(Err(e)) => log::warn!("settings: screen: {}; using its defaults", e.message().lines().next().unwrap_or_default()),
    }
    match table.get("units").cloned().map(toml::Value::try_into::<crate::units::UnitSettings>) {
        None => {}
        Some(Ok(mut u)) => {
            if u.sanitize() {
                log::warn!("settings: units has a value that is not one of its choices; those take their defaults");
            }
            s.units = u;
        }
        Some(Err(e)) => log::warn!("settings: units: {}; using its defaults", e.message().lines().next().unwrap_or_default()),
    }
    match table.get("media").cloned().map(toml::Value::try_into::<MediaSettings>) {
        None => {}
        Some(Ok(m)) => s.media = m,
        Some(Err(e)) => log::warn!("settings: media: {}; using its defaults", e.message().lines().next().unwrap_or_default()),
    }
    match table.get("speech").cloned().map(toml::Value::try_into::<SpeechSettings>) {
        None => {}
        Some(Ok(mut c)) => {
            if c.sanitize() {
                log::warn!("settings: speech volume is out of range {SPEECH_VOLUME:?}, or its language is not one of {SPEECH_LANGUAGE:?}; held in range");
            }
            s.speech = c;
        }
        Some(Err(e)) => log::warn!("settings: speech: {}; using its defaults", e.message().lines().next().unwrap_or_default()),
    }
    match table.get("map").cloned().map(toml::Value::try_into::<MapSettings>) {
        None => {}
        Some(Ok(mut m)) => {
            if !LABEL_LANGUAGE.contains(&m.label_language.as_str()) {
                log::warn!("settings: map label_language {:?} is not one of {LABEL_LANGUAGE:?}; auto", m.label_language);
                m.label_language = "auto".into();
            }
            s.map = m;
        }
        Some(Err(e)) => log::warn!("settings: map: {}; using its defaults", e.message().lines().next().unwrap_or_default()),
    }
    match table.get("perf").cloned().map(toml::Value::try_into::<PerfSettings>) {
        None => {}
        Some(Ok(p)) if RENDERERS.contains(&p.renderer.as_str()) => s.perf = p,
        Some(Ok(p)) => log::warn!("settings: perf renderer {:?} is not one of {RENDERERS:?}; using software", p.renderer),
        Some(Err(e)) => log::warn!("settings: perf: {}; using its defaults", e.message().lines().next().unwrap_or_default()),
    }
    match table.get("navigation").cloned().map(toml::Value::try_into::<NavigationSettings>) {
        None => {}
        Some(Ok(n)) => s.navigation = n,
        Some(Err(e)) => log::warn!("settings: navigation: {}; using its defaults", e.message().lines().next().unwrap_or_default()),
    }
    match table.get("parts").cloned().map(toml::Value::try_into::<crate::parts::PartsSettings>) {
        None => {}
        Some(Ok(mut c)) => {
            if c.sanitize() {
                log::warn!("settings: parts has values out of range; held in range");
            }
            s.parts = c;
        }
        Some(Err(e)) => log::warn!("settings: parts: {}; using its defaults", e.message().lines().next().unwrap_or_default()),
    }
    // vehnet: the [can] table, as drive's.
    match table.get("can").cloned().map(toml::Value::try_into::<crate::vehicle::can::CanSettings>) {
        None => {}
        Some(Ok(mut c)) => {
            if c.sanitize() {
                log::warn!("settings: can has values out of range; held in range");
            }
            s.can = c;
        }
        Some(Err(e)) => log::warn!("settings: can: {}; using its defaults", e.message().lines().next().unwrap_or_default()),
    }
    s
}

/// pre2: at start-up, with a card on the External DSP profile, the volume is its start-up level, never above the
/// ceiling (the amplifier's speakers: never the last drive's level, whatever it was). In memory; saved with the next change.
pub fn at_start(s: &mut Settings) {
    if !s.external_dsp.is_empty() {
        s.volume = s.volume_start.min(s.volume_max);
    }
}

/// `oneauto --check-settings`: `Ok` only if the file reads, parses and `load` changed none of its values (no fallback, no clamp).
pub fn check_strict(path: &Path) -> Result<(), String> {
    let at = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    // `load`'s read: a FIFO is refused at once, and an oversized file by its size, not read whole.
    let text = crate::data::read_text(path, MAX_FILE).map_err(|e| at(&e))?;
    let table: toml::Table = text.parse().map_err(|e: toml::de::Error| format!("{}: {}", path.display(), e.message()))?;
    let canon = toml::Table::try_from(load(path)).map_err(|e| e.to_string())?;
    // Unknown keys are ignored by `load`, so they pass here too.
    // A table written with fewer keys than the settings have (a field added since) passes; a key the canonical table lacks (a typo) does not.
    fn differs(canon: &toml::Value, file: &toml::Value) -> bool {
        match (canon, file) {
            (toml::Value::Table(c), toml::Value::Table(f)) => f.iter().any(|(k, v)| c.get(k).is_none_or(|c| differs(c, v))),
            _ => canon != file,
        }
    }
    match table.iter().find(|(k, v)| canon.get(*k).is_some_and(|c| differs(c, v))) {
        Some((k, v)) => Err(format!("{k} = {v} was not accepted as written (out of range, wrong type or invalid)")),
        None => Ok(()),
    }
}

/// Written through `data::write_atomic`: power-cut safe, and past anything planted at the temp path.
pub fn save(path: &Path, s: &Settings) -> std::io::Result<()> {
    crate::data::write_atomic(path, toml::to_string(s).map_err(std::io::Error::other)?.as_bytes())
}

struct Inner {
    state: Mutex<(Settings, u64)>,
    /// Serializes file writes so the last writer holds the newest value; never held with `state`.
    io: Mutex<()>,
    path: PathBuf,
    bench: AtomicBool,
    /// The mute key: in memory like bench, off at every boot.
    muted: AtomicBool,
    save_failed: AtomicBool,
    /// A deferred save is waiting (`apply_deferred`).
    save_pending: AtomicBool,
}

/// One change from the settings page or a volume key (R39).
#[derive(Debug, Clone, PartialEq)]
pub enum SettingChange {
    DisplayMode(String),
    Tier(String),
    AudioOut(String),
    /// pre2: Settings › Sound › Output and microphone: the microphone's card ("" automatic), a card's External DSP
    /// profile on or off, and the profile's start-up level and ceiling.
    Mic(String),
    ExternalDsp(String, bool),
    VolumeStartStep(i32),
    VolumeMaxStep(i32),
    DpiStep(i32),
    VolumeStep(i32),
    /// Night now: the lights input in Auto (and the maintainer's lights switch), not the mode.
    Night(bool),
    /// One of `NIGHT_MODES`: Day and Night set `night` too; Auto starts as Day.
    NightMode(String),
    Bench(bool),
    Wireless(bool),
    Country(String),
    GraceStep(i32),
    Shutdown(String),
    TimeZone(String),
    BrightnessStep { night: bool, by: i32 },
    /// One of `power::backlight::OUTPUTS` (w1-sys: Settings › Display's backlight row).
    Backlight(String),
    VehicleConnectAtStart(bool),
    Core(String),
    Scheme(String),
    Mute(bool),
    Pinned(String),
    AfterUnplug(String),
    HotspotPassword(String),
    AaLayout(LayoutMode),
    /// N-1: Wi-Fi internet on or off.
    WifiInternet(bool),
    CallCleanup(bool),
    /// The call microphone's corrections (`oneauto_dsp::mic_eq`'s text; empty: none).
    CallMicEq(String),
    /// Spoken directions on or off, and their level in steps of percent.
    SpeechVoice(bool),
    SpeedAlert(bool),
    /// The optional vehicle parts (crate::parts).
    Parts(crate::parts::PartsChange),
    SpeechVolumeStep(i32),
    /// One of `SPEECH_LANGUAGE`, and one of `LABEL_LANGUAGE`.
    SpeechLanguage(String),
    MapLabelLanguage(String),
    /// N-2: the Software update page's "Check when online".
    UpdateCheckOnline(bool),
    /// From the DSP screen (seam(ui-shell)): a slider's moves are many, so send them with `apply_deferred`.
    Dsp(oneauto_dsp::Cmd),
    /// drive: the Drive displays' settings.
    Drive(DriveChange),
    /// f-install: the reverse camera's (Settings › Vehicle › Devices › Reverse camera).
    Camera(oneauto_camera::Change),
    /// The dashcam's settings (Settings page and the Dashcam page).
    Dashcam(oneauto_dashcam::Change),
    /// f-install: the car battery's cut-off, to the next of `LOW_BATTERY` (Devices › Ignition and power latch).
    LowBatteryNext,
    /// f-install: the display's setup (Devices › Display and touch).
    Screen(oneauto_screen::Change),
    /// vehnet: the CAN interfaces, the sensor bus and the canbox.
    Can(crate::vehicle::can::CanChange),
    /// g-batch: Messages › Radio's position sharing, one of `MESH_SHARE`.
    MeshShare(String),
    /// f-radio hobby modes: the APRS and radiosonde frequencies, the TLE file, DRM on or off.
    AprsHz(u32),
    SondeHz(u32),
    Tle(String),
    Drm(bool),
    /// Settings › Display & Home › Units: a preset ("metric", "uk", "us", "custom"), or one unit by its field and key
    /// (`units::FIELDS`); a unit makes the preset "custom".
    UnitPreset(String),
    Unit(&'static str, String),
    /// Settings › System › Performance: one of `performance::MODES`.
    Performance(String),
}

/// The settings shared across threads.
#[derive(Clone)]
pub struct SettingsHub(Arc<Inner>);

impl SettingsHub {
    pub fn new(s: Settings, path: PathBuf) -> Self {
        let no = || AtomicBool::new(false);
        SettingsHub(Arc::new(Inner { state: Mutex::new((s, 0)), io: Mutex::new(()), path, bench: no(), muted: no(), save_failed: no(), save_pending: no() }))
    }

    pub fn get(&self) -> Settings {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner()).0.clone()
    }

    pub fn version(&self) -> u64 {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner()).1
    }

    /// Applies `f`; on a real change, bumps the version and saves. A failed save is logged once and the value stays.
    pub fn update(&self, f: impl FnOnce(&mut Settings)) {
        if self.set(f) {
            self.save_now();
        }
    }

    /// Applies `f`; true on a real change, which bumps the version.
    fn set(&self, f: impl FnOnce(&mut Settings)) -> bool {
        let mut st = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = st.0.clone();
        f(&mut next);
        if next == st.0 {
            return false;
        }
        *st = (next, st.1 + 1);
        true
    }

    /// Writes the newest value. Never called with `state` held.
    fn save_now(&self) {
        let _io = self.0.io.lock().unwrap_or_else(|e| e.into_inner());
        match save(&self.0.path, &self.get()) {
            Ok(()) => self.0.save_failed.store(false, Ordering::Relaxed),
            Err(e) => {
                if !self.0.save_failed.swap(true, Ordering::Relaxed) {
                    log::warn!("settings: cannot save {}: {e}; keeping the value in memory", self.0.path.display());
                }
            }
        }
    }

    pub fn muted(&self) -> bool {
        self.0.muted.load(Ordering::Relaxed)
    }

    /// Mutes or unmutes; a change moves the version (nothing is saved), so the audio thread reads it.
    fn mute(&self, on: bool) {
        if self.0.muted.swap(on, Ordering::Relaxed) != on {
            self.0.state.lock().unwrap_or_else(|e| e.into_inner()).1 += 1;
        }
    }

    pub fn bench(&self) -> bool {
        self.0.bench.load(Ordering::Relaxed)
    }

    pub fn set_bench(&self, on: bool) {
        self.0.bench.store(on, Ordering::Relaxed);
    }

    /// `c`, with steps clamped to R38's ranges; saved like `update`, except bench, which never is.
    pub fn apply(&self, c: SettingChange) {
        if self.change(c) {
            self.save_now();
        }
    }

    /// As `apply`, but saved about a second later, in one write with every change made meanwhile: for
    /// the volume keys, as a USB knob sends dozens of steps a second and each write is two fsyncs. The
    /// value is in memory at once; a power cut within that second loses it.
    pub fn apply_deferred(&self, c: SettingChange) {
        if !self.change(c) || self.0.save_pending.swap(true, Ordering::Relaxed) {
            return;
        }
        let hub = self.clone();
        let saver = move || {
            std::thread::sleep(DEFERRED_SAVE);
            // Cleared before `save_now` reads the value: a change after this has a save of its own.
            hub.0.save_pending.store(false, Ordering::Relaxed);
            hub.save_now();
        };
        if std::thread::Builder::new().name("settings-save".into()).spawn(saver).is_err() {
            self.0.save_pending.store(false, Ordering::Relaxed);
            self.save_now();
        }
    }

    /// True if a saved setting changed.
    fn change(&self, c: SettingChange) -> bool {
        log::info!("settings: {c:?}");
        let step = |v: u32, by: i32, (lo, hi): (u32, u32)| v.saturating_add_signed(by).clamp(lo, hi);
        match c {
            SettingChange::Bench(on) => {
                self.set_bench(on);
                false
            }
            SettingChange::DisplayMode(m) => self.set(|s| s.display_mode = m),
            SettingChange::Tier(t) => self.set(|s| s.video_tier = t),
            SettingChange::AudioOut(o) if valid_audio_out(&o) => self.set(|s| s.audio_out = o),
            SettingChange::Mic(m) if m.is_empty() || m.strip_prefix("card:").is_some_and(valid_card_id) => self.set(|s| s.mic = m),
            SettingChange::AudioOut(v) | SettingChange::Mic(v) => {
                log::warn!("settings: {v:?} is not a card; ignored");
                false
            }
            // The ceiling holds from the moment a card has the profile, and when it is lowered.
            SettingChange::ExternalDsp(id, on) if valid_card_id(&id) => self.set(|s| {
                s.external_dsp.retain(|c| *c != id);
                if on && s.external_dsp.len() < EXTERNAL_CARDS {
                    s.external_dsp.push(id);
                    s.volume = s.volume.min(s.volume_max);
                }
            }),
            SettingChange::ExternalDsp(..) => false,
            SettingChange::VolumeStartStep(by) => self.set(|s| s.volume_start = step(s.volume_start, by, VOLUME_START)),
            SettingChange::VolumeMaxStep(by) => self.set(|s| {
                s.volume_max = step(s.volume_max, by, VOLUME_MAX);
                if !s.external_dsp.is_empty() {
                    s.volume = s.volume.min(s.volume_max);
                }
            }),
            SettingChange::DpiStep(by) => self.set(|s| s.dpi = step(s.dpi, by, DPI)),
            SettingChange::VolumeStep(by) => {
                self.mute(false); // a volume key unmutes, as a car's does
                // pre2: never past the External DSP profile's ceiling while a card has it.
                self.set(|s| s.volume = step(s.volume, by, VOLUME).min(if s.external_dsp.is_empty() { VOLUME.1 } else { s.volume_max }))
            }
            SettingChange::Night(on) => self.set(|s| s.night = on),
            SettingChange::NightMode(m) if NIGHT_MODES.contains(&m.as_str()) => self.set(|s| (s.night, s.night_mode) = (m == "night", m)),
            SettingChange::NightMode(m) => {
                log::warn!("settings: night_mode {m:?} is not one of {NIGHT_MODES:?}; ignored");
                false
            }
            SettingChange::Wireless(on) => self.set(|s| s.wireless = on),
            SettingChange::WifiInternet(on) => self.set(|s| s.wifi_internet = on),
            SettingChange::CallCleanup(on) => self.set(|s| s.call_cleanup = on),
            SettingChange::CallMicEq(t) if oneauto_dsp::mic_eq_parse(&t).is_some() => self.set(|s| s.call_mic_eq = t),
            SettingChange::CallMicEq(t) => {
                log::warn!("settings: call_mic_eq {t:?} is not seven whole dB within 9; ignored");
                false
            }
            SettingChange::SpeechVoice(on) => self.set(|s| s.speech.voice = on),
            SettingChange::SpeechLanguage(l) if SPEECH_LANGUAGE.contains(&l.as_str()) => self.set(|s| s.speech.language = l),
            SettingChange::MapLabelLanguage(l) if LABEL_LANGUAGE.contains(&l.as_str()) => self.set(|s| s.map.label_language = l),
            SettingChange::SpeechLanguage(l) | SettingChange::MapLabelLanguage(l) => {
                log::warn!("settings: language {l:?} is not one of {SPEECH_LANGUAGE:?} or {LABEL_LANGUAGE:?}; ignored");
                false
            }
            SettingChange::SpeedAlert(on) => self.set(|s| s.navigation.speed_alert = on),
            SettingChange::Parts(c) => self.set(|s| {
                s.parts.apply(c);
            }),
            SettingChange::SpeechVolumeStep(by) => self.set(|s| s.speech.volume = step(s.speech.volume, by, SPEECH_VOLUME)),
            SettingChange::VehicleConnectAtStart(on) => self.set(|s| s.vehicle_connect_at_start = on),
            SettingChange::Country(c) if valid_country(&c) => self.set(|s| s.wifi_country = c),
            SettingChange::Country(c) => {
                log::warn!("settings: country {c:?} is not two capitals; ignored");
                false
            }
            SettingChange::GraceStep(by) => self.set(|s| s.grace_s = step(s.grace_s, by, GRACE)),
            SettingChange::Shutdown(v) if SHUTDOWNS.contains(&v.as_str()) => self.set(|s| s.shutdown = v),
            SettingChange::TimeZone(z) if crate::clock::valid_zone(&z) => self.set(|s| s.time_zone = z),
            SettingChange::BrightnessStep { night: true, by } => self.set(|s| s.brightness_night = step(s.brightness_night, by, BRIGHTNESS)),
            SettingChange::BrightnessStep { night: false, by } => self.set(|s| s.brightness_day = step(s.brightness_day, by, BRIGHTNESS)),
            SettingChange::Shutdown(v) | SettingChange::TimeZone(v) => {
                log::warn!("settings: {v:?} is not a valid value; ignored");
                false
            }
            SettingChange::Backlight(o) if crate::power::backlight::OUTPUTS.contains(&o.as_str()) => self.set(|s| s.backlight = o),
            SettingChange::Backlight(o) => {
                log::warn!("settings: backlight {o:?} is not one of {:?}; ignored", crate::power::backlight::OUTPUTS);
                false
            }
            SettingChange::Core(t) if CORES.contains(&t.as_str()) => self.set(|s| s.core = t),
            SettingChange::Scheme(t) if SCHEMES.contains(&t.as_str()) => self.set(|s| s.scheme = t),
            SettingChange::Core(t) | SettingChange::Scheme(t) => {
                log::warn!("settings: look {t:?} is not a core of {CORES:?} or a scheme of {SCHEMES:?}; ignored");
                false
            }
            SettingChange::AfterUnplug(v) if AFTER_UNPLUG.contains(&v.as_str()) => self.set(|s| s.after_unplug = v),
            SettingChange::AfterUnplug(v) => {
                log::warn!("settings: after_unplug {v:?} is not one of {AFTER_UNPLUG:?}; ignored");
                false
            }
            SettingChange::HotspotPassword(v) if HOTSPOT_PASSWORD.contains(&v.as_str()) => self.set(|s| s.hotspot_password = v),
            SettingChange::HotspotPassword(v) => {
                log::warn!("settings: hotspot_password {v:?} is not one of {HOTSPOT_PASSWORD:?}; ignored");
                false
            }
            SettingChange::Performance(v) if crate::performance::MODES.contains(&v.as_str()) => self.set(|s| s.performance = v),
            SettingChange::Performance(v) => {
                log::warn!("settings: performance {v:?} is not one of {:?}; ignored", crate::performance::MODES);
                false
            }
            SettingChange::UnitPreset(p) => {
                let mut u = self.get().units;
                let ok = u.set_preset(&p);
                if !ok {
                    log::warn!("settings: unit preset {p:?} is not one of {:?}; ignored", crate::units::PRESET_KEYS);
                }
                ok && self.set(|s| s.units = u)
            }
            SettingChange::Unit(field, v) => {
                let mut u = self.get().units;
                let ok = u.set(field, &v);
                if !ok {
                    log::warn!("settings: unit {field} {v:?} is not a choice; ignored");
                }
                ok && self.set(|s| s.units = u)
            }
            SettingChange::MeshShare(v) if MESH_SHARE.contains(&v.as_str()) => self.set(|s| s.mesh_share = v),
            SettingChange::MeshShare(v) => {
                log::warn!("settings: mesh_share {v:?} is not one of {MESH_SHARE:?}; ignored");
                false
            }
            SettingChange::AprsHz(hz) if (APRS_HZ.0..=APRS_HZ.1).contains(&hz) => self.set(|s| s.aprs_hz = hz),
            SettingChange::SondeHz(hz) if (SONDE_HZ.0..=SONDE_HZ.1).contains(&hz) => self.set(|s| s.sonde_hz = hz),
            SettingChange::AprsHz(_) | SettingChange::SondeHz(_) => {
                log::warn!("settings: a hobby radio frequency outside its band; ignored");
                false
            }
            SettingChange::Tle(v) if valid_tle(&v) => self.set(|s| s.tle = v),
            SettingChange::Tle(v) => {
                log::warn!("settings: tle {v:?} is not a file name; ignored");
                false
            }
            SettingChange::Drm(on) => self.set(|s| s.drm = on),
            SettingChange::Pinned(id) if crate::ui::apps::pinnable(&id) => self.set(|s| s.pinned = id),
            SettingChange::Pinned(id) => {
                log::warn!("settings: {id:?} can't be pinned; ignored");
                false
            }
            SettingChange::Mute(on) => {
                self.mute(on);
                false
            }
            SettingChange::AaLayout(m) => self.set(|s| s.aa_layout = m),
            SettingChange::UpdateCheckOnline(on) => self.set(|s| s.update_check_online = on),
            SettingChange::Dsp(c) => self.set(|s| s.dsp.apply(c)),
            SettingChange::Drive(c) => self.set(|s| s.drive.apply(c)),
            SettingChange::Camera(c) => self.set(|s| s.camera.apply(c)),
            SettingChange::Dashcam(c) => self.set(|s| s.dashcam.apply(c)),
            SettingChange::Screen(c) => self.set(|s| s.screen.apply(c)),
            SettingChange::LowBatteryNext => self.set(|s| {
                let i = LOW_BATTERY.iter().position(|&v| v == s.low_battery_dv).unwrap_or(0);
                s.low_battery_dv = LOW_BATTERY[(i + 1) % LOW_BATTERY.len()];
            }),
            SettingChange::Can(c) => self.set(|s| crate::vehicle::can::apply(s, c)),
        }
    }
}

/// The video resolution to ask the phone for: "auto" follows the display, a fixed tier is capped at 1080p.
pub fn tier_for(s: &Settings, display: (u32, u32)) -> (u32, u32) {
    match s.video_tier.as_str() {
        "480p" => (800, 480),
        "720p" => (1280, 720),
        "1080p" => (1920, 1080),
        _ => aa_channels::video_tier(display.0, display.1),
    }
}

/// A session's config for `display` (R39: the tier, DPI and Android Auto layout are taken at each phone
/// connection). The phone lays out for the layout's region (its margins, M1 5.7) in the display's own
/// tier: a change mid-session only rescales the stream, as the video config is offered once, at
/// service discovery. b2-split: a region is offered exactly (margins on both axes when it is smaller
/// both ways, as the shell's page area is), so the phone draws it pixel for pixel; Full is as before.
pub fn session_config(s: &Settings, display: (u32, u32)) -> aa_channels::HeadUnitConfig {
    let r = ProjectionLayout::with_nav(crate::ui::Nav::of(&s.core), s.aa_layout, display).region;
    let exact = s.aa_layout != LayoutMode::Full;
    aa_channels::HeadUnitConfig { display_width: r.w, display_height: r.h, dpi: s.dpi, tier: Some(tier_for(s, display)), exact, ..Default::default() }
}
