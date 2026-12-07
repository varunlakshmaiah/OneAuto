// SPDX-License-Identifier: GPL-3.0-or-later
//! Optional vehicle parts (docs/user/knobs-and-rings.md, docs/user/vehicle-bluetooth-and-climate.md): the `[parts]`
//! settings table and the three small hardware threads that `oneauto-ctl`'s logic drives: a second knob on three GPIO pins
//! (1 ms), a WS2812 ring on SPI0 and a fan on one GPIO. Nothing here starts before the first frame, and nothing at all
//! unless its setting is on. Root's `oneauto-power` exports the pins and gives the files to `oneauto` (the `i` request,
//! `hw_line`'s sibling `parts_line`); the threads only read and write those files, so a missing part is a status line, never
//! a fault.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oneauto_ctl::encoder::{Encoder, Event};
use oneauto_ctl::fan::{self, Curve, Fan, Gpio};
use oneauto_ctl::knobmap::{self, Context, Turn};
use oneauto_ctl::ring;
use serde::{Deserialize, Serialize};

/// What oneauto-power writes about the pins it set up (`/run/oneauto-power/parts`): `knob A B SW` and `fan N`, each a sysfs
/// GPIO number, read by oneauto.
pub const PARTS_FILE: &str = "/run/oneauto-power/parts";
/// OneAuto's word to root about which parts are on (read by `oneauto-power` as oneauto, digits only).
pub const PARTS_REQUEST: &str = "/var/lib/oneauto/parts";
/// The pins the page offers: the header's free ones (docs/user/pi4-pin-plan.md). 24 is the fan's (docs/user/fan-wiring.md).
pub const FREE_PINS: [u8; 5] = [5, 19, 21, 24, 26];
pub const KNOB_PINS: [u8; 3] = [19, 26, 21];
pub const FAN_PIN: u8 = 24;
pub const SPIDEV: &str = "/dev/spidev0.0";
/// The ring's size: a ring of 12 up to a strip of 64 (`oneauto_ctl::ring::MAX_LEDS`).
pub const LEDS: (u8, u8) = (12, 64);
pub const BRIGHTNESS: (u8, u8) = (5, 100);
/// The knob mapping tables the Settings row offers; any other text in the file is a table of its own (`knobmap::Map::parse`).
pub const KNOB_MAPS: [(&str, &str, &str); 3] = [
    ("default", "Default", "volume on media, zoom on the map, scroll on lists, tune on the radio, temperature on Climate"),
    ("scroll", "Scroll everywhere", "media=scroll,map=scroll,list=scroll,radio=scroll,climate=temp"),
    ("volume", "Volume first", "media=volume,map=volume,list=scroll,radio=volume,climate=temp"),
];

/// The `[parts]` table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PartsSettings {
    /// The remembered Bluetooth OBD-II adapter's address and name ("" none).
    pub obd_bt: String,
    pub obd_bt_name: String,
    /// BLE tyre sensors on or off (the sensors' wheels are `drive.tyres`, as for the 433 MHz ones).
    pub ble_tpms: bool,
    pub fan: bool,
    pub fan_off_c: u8,
    pub fan_full_c: u8,
    pub knob2: bool,
    /// The knob's A, B and switch pins.
    pub knob2_pins: [u8; 3],
    /// One of `KNOB_MAPS`' names, or a table `media=volume,...`.
    pub knob_map: String,
    pub ring: bool,
    pub ring_leds: u8,
    pub ring_brightness: u8,
    /// The Climate profile's file stem ("" none).
    pub climate: String,
}

impl Default for PartsSettings {
    fn default() -> Self {
        let c = Curve::default();
        PartsSettings {
            obd_bt: String::new(),
            obd_bt_name: String::new(),
            ble_tpms: false,
            fan: false,
            fan_off_c: c.off_c,
            fan_full_c: c.full_c,
            knob2: false,
            knob2_pins: KNOB_PINS,
            knob_map: "default".into(),
            ring: false,
            ring_leds: 16,
            ring_brightness: 25,
            climate: String::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum PartsChange {
    /// A Bluetooth adapter paired and remembered (address, name), or forgotten.
    RememberObd(String, String),
    ForgetObd,
    BleTpms(bool),
    Fan(bool),
    FanOffStep(i32),
    FanFullStep(i32),
    Knob2(bool),
    /// The knob's A, B or switch pin (0, 1, 2) moved to the next free one (by 1 or -1).
    KnobPin(usize, i32),
    KnobMap(String),
    Ring(bool),
    RingLedsStep(i32),
    RingBrightnessStep(i32),
    Climate(String),
}

/// A name that is safe as a file stem and a command word.
pub fn stem_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// A Bluetooth address, AA:BB:CC:DD:EE:FF.
pub fn addr_ok(s: &str) -> bool {
    s.len() == 17 && s.split(':').count() == 6 && s.split(':').all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

impl PartsSettings {
    /// Every number in range, the pins free and distinct, the texts valid; whether anything changed.
    pub fn sanitize(&mut self) -> bool {
        let before = self.clone();
        self.fan_off_c = self.fan_off_c.clamp(fan::OFF_C.0, fan::OFF_C.1);
        self.fan_full_c = self.fan_full_c.clamp(fan::FULL_C.0, fan::FULL_C.1).max(self.fan_off_c + 5);
        self.ring_leds = self.ring_leds.clamp(LEDS.0, LEDS.1);
        self.ring_brightness = self.ring_brightness.clamp(BRIGHTNESS.0, BRIGHTNESS.1);
        let p = self.knob2_pins;
        if p.iter().any(|x| !FREE_PINS.contains(x) || *x == FAN_PIN) || p[0] == p[1] || p[0] == p[2] || p[1] == p[2] {
            self.knob2_pins = KNOB_PINS;
        }
        if !addr_ok(&self.obd_bt) {
            (self.obd_bt, self.obd_bt_name) = Default::default();
        }
        self.obd_bt_name = self.obd_bt_name.chars().filter(|c| !c.is_control()).take(32).collect();
        if self.knob_map.is_empty() || self.knob_map.len() > 120 || !self.knob_map.is_ascii() {
            self.knob_map = "default".into();
        }
        if !self.climate.is_empty() && !stem_ok(&self.climate) {
            self.climate.clear();
        }
        *self != before
    }

    pub fn curve(&self) -> Curve {
        Curve { off_c: self.fan_off_c, full_c: self.fan_full_c, ..Curve::default() }.clamped()
    }

    /// The knob's table.
    pub fn map(&self) -> knobmap::Map {
        let text = KNOB_MAPS.iter().find(|m| m.0 == self.knob_map).map_or(self.knob_map.as_str(), |m| m.2);
        if self.knob_map == "default" { knobmap::Map::default() } else { knobmap::Map::parse(text) }
    }

    /// Whether any part needs oneauto-power's pins (the `i` request).
    pub fn wants_pins(&self) -> bool {
        self.knob2 || self.fan
    }

    /// OneAuto's word to root: `knob A B SW fan PIN ring` as digits (a part off: its numbers 0). Digits only.
    pub fn parts_line(&self) -> String {
        let k = if self.knob2 { self.knob2_pins } else { [0; 3] };
        format!("{} {} {} {} {} {}\n", k[0], k[1], k[2], if self.fan { FAN_PIN } else { 0 }, u8::from(self.ring), 0)
    }

    pub fn apply(&mut self, c: PartsChange) -> bool {
        let step = |v: u8, by: i32, r: (u8, u8), unit: i32| (i32::from(v) + by.signum() * unit).clamp(i32::from(r.0), i32::from(r.1)) as u8;
        let before = self.clone();
        match c {
            PartsChange::RememberObd(a, n) if addr_ok(&a) => (self.obd_bt, self.obd_bt_name) = (a, n),
            PartsChange::RememberObd(..) => return false,
            PartsChange::ForgetObd => (self.obd_bt, self.obd_bt_name) = Default::default(),
            PartsChange::BleTpms(on) => self.ble_tpms = on,
            PartsChange::Fan(on) => self.fan = on,
            PartsChange::FanOffStep(by) => self.fan_off_c = step(self.fan_off_c, by, fan::OFF_C, 5),
            PartsChange::FanFullStep(by) => self.fan_full_c = step(self.fan_full_c, by, fan::FULL_C, 5),
            PartsChange::Knob2(on) => self.knob2 = on,
            PartsChange::KnobPin(i, by) if i < 3 => {
                let free: Vec<u8> = FREE_PINS.into_iter().filter(|p| *p != FAN_PIN && (*p == self.knob2_pins[i] || !self.knob2_pins.contains(p))).collect();
                let at = free.iter().position(|p| *p == self.knob2_pins[i]).unwrap_or(0) as i32;
                self.knob2_pins[i] = free[(at + by.signum()).rem_euclid(free.len() as i32) as usize];
            }
            PartsChange::KnobPin(..) => return false,
            PartsChange::KnobMap(m) => self.knob_map = m,
            PartsChange::Ring(on) => self.ring = on,
            PartsChange::RingLedsStep(by) => self.ring_leds = step(self.ring_leds, by, LEDS, 4),
            PartsChange::RingBrightnessStep(by) => self.ring_brightness = step(self.ring_brightness, by, BRIGHTNESS, 5),
            PartsChange::Climate(n) if n.is_empty() || stem_ok(&n) => self.climate = n,
            PartsChange::Climate(_) => return false,
        }
        self.sanitize();
        *self != before
    }
}

// --- The second knob ---

/// What a turn of the second knob asks of the UI, after the table has been read for the page it is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KnobAct {
    /// A step of the media volume.
    Volume(i32),
    /// The next or previous control in reading order (the first knob's turn).
    Scroll(i32),
    Zoom(i32),
    Tune(i32),
    Temperature(i32),
    Select,
    Back,
}

/// A decoded event on a page of kind `ctx`: what it does under `map`. A turn the table gives to `None` does nothing.
pub fn act(map: &knobmap::Map, ctx: Context, e: Event) -> Option<KnobAct> {
    Some(match e {
        Event::Push => KnobAct::Select,
        Event::Long => KnobAct::Back,
        Event::Turn(d) => match map.turn(ctx) {
            Turn::Volume => KnobAct::Volume(d),
            Turn::Zoom => KnobAct::Zoom(d),
            Turn::Scroll => KnobAct::Scroll(d),
            Turn::Tune => KnobAct::Tune(d),
            Turn::Temperature => KnobAct::Temperature(d),
            Turn::None => return None,
        },
    })
}

/// The page kind a screen is read as (the table's contexts).
pub fn context(s: crate::ui::Screen) -> Context {
    use crate::ui::Screen as S;
    match s {
        S::Media | S::NowPlaying | S::Projection => Context::Media,
        S::Map => Context::Map, // the lists on the way (NavSearch, NavStops) scroll: dial() zooms only the map itself
        S::Radio | S::Emergency => Context::Radio,
        S::Climate => Context::Climate,
        _ => Context::List,
    }
}

/// A sysfs GPIO's value file read: `Some(true)` for high; `None` when it cannot be read.
fn level(f: &mut std::fs::File) -> Option<bool> {
    use std::os::unix::fs::FileExt;
    let mut b = [0u8; 1];
    f.read_at(&mut b, 0).ok()?;
    Some(b[0] == b'1')
}

/// The poll period: the encoder's debounce is 1 ms, so a 1 ms read never misses a transition of a hand-turned knob.
pub const POLL: Duration = Duration::from_millis(1);

/// Reads the three files every millisecond and hands each event to `out`, until `stop` is set or `out` returns false.
/// A file that cannot be read keeps the last level (the knob does nothing: no events from a missing pin).
pub fn knob_loop(files: [PathBuf; 3], stop: &AtomicBool, mut out: impl FnMut(Event) -> bool) -> io::Result<()> {
    let mut f = Vec::new();
    for p in &files {
        f.push(std::fs::File::open(p)?);
    }
    let mut enc = Encoder::new(4);
    let mut last = [true; 3]; // pulled up: open reads high
    let t0 = Instant::now();
    let mut next = t0;
    while !stop.load(Relaxed) {
        for (i, file) in f.iter_mut().enumerate() {
            if let Some(l) = level(file) {
                last[i] = l;
            }
        }
        // A closed contact reads low: the decoder wants "pressed" as the level it debounces; it takes the raw levels.
        for e in enc.feed(t0.elapsed().as_millis() as u64, last[0], last[1], last[2]) {
            if !out(e) {
                return Ok(());
            }
        }
        next += POLL;
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
        if next + Duration::from_millis(50) < Instant::now() {
            next = Instant::now(); // a stalled thread does not replay the time it lost
        }
    }
    Ok(())
}

/// The sysfs files root set up for the knob and the fan (`PARTS_FILE`): `knob A B SW`, `fan N` (sysfs numbers).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pins {
    pub knob: Option<[u32; 3]>,
    pub fan: Option<u32>,
}

impl Pins {
    pub fn parse(text: &str) -> Pins {
        let mut p = Pins::default();
        for l in text.lines().take(8) {
            let w: Vec<&str> = l.split_whitespace().collect();
            let n: Vec<u32> = w.iter().skip(1).filter_map(|x| x.parse().ok().filter(|v: &u32| *v < 100_000)).collect();
            match (w.first().copied(), n.len() == w.len().saturating_sub(1)) {
                (Some("knob"), true) if n.len() == 3 => p.knob = Some([n[0], n[1], n[2]]),
                (Some("fan"), true) if n.len() == 1 => p.fan = Some(n[0]),
                _ => {}
            }
        }
        p
    }

    pub fn value(n: u32) -> PathBuf {
        PathBuf::from(format!("/sys/class/gpio/gpio{n}/value"))
    }
}

// --- The fan ---

/// What the Devices page shows about the fan, written by its thread.
#[derive(Clone, Debug, Default)]
pub struct FanView(Arc<Mutex<Option<fan::Status>>>);

impl FanView {
    pub fn get(&self) -> Option<fan::Status> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
    pub fn set(&self, s: Option<fan::Status>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = s;
    }
}

/// One look every 2 s: the CPU's temperature, the curve, the output. Runs until `stop`; `curve` is read each time so a
/// setting applies at once.
pub fn fan_loop(output: PathBuf, thermal: PathBuf, curve: &dyn Fn() -> Curve, view: &FanView, stop: &AtomicBool) {
    let _full = FullOnDrop(output.clone());
    let mut fan = Fan::new(curve(), Gpio(output));
    while !stop.load(Relaxed) {
        fan.curve = curve();
        view.set(Some(fan.poll(&thermal)));
        for _ in 0..20 {
            if stop.load(Relaxed) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    view.set(None);
}

/// A stopped fan thread (the setting off, a restart, a panic) leaves the fan on: the pin goes high as the thread ends. A
/// killed process can't run this; root's fan_watch (oneauto-power) puts the pin high then.
struct FullOnDrop(PathBuf);

impl Drop for FullOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::write(&self.0, "1");
    }
}

// --- The ring ---

/// What the ring shows: the display thread updates these from the app's state (cheap atomics).
#[derive(Clone, Debug, Default)]
pub struct RingInputs(Arc<[AtomicBool; 5]>);

impl RingInputs {
    pub fn set(&self, i: ring::Inputs) {
        for (a, v) in self.0.iter().zip([i.ignition, i.night, i.speeding, i.call, i.alert]) {
            a.store(v, Relaxed);
        }
    }
    pub fn get(&self) -> ring::Inputs {
        let g = |i: usize| self.0[i].load(Relaxed);
        ring::Inputs { ignition: g(0), night: g(1), speeding: g(2), call: g(3), alert: g(4) }
    }
}

/// Where the ring's bytes go: the spidev file, or a test's buffer.
pub trait RingOut: Send {
    fn send(&mut self, bytes: &[u8]) -> io::Result<()>;
}

/// `/dev/spidev0.0` set to mode 0, 8 bits and 2.4 MHz, and written once a frame (the driver's buffer is 4096 bytes: 64
/// LEDs and the reset are 9 x 64 + 90 = 666).
pub struct Spidev(std::fs::File);

impl Spidev {
    pub fn open(path: &Path) -> io::Result<Self> {
        use std::os::fd::AsRawFd;
        let f = std::fs::OpenOptions::new().write(true).open(path)?;
        let fd = f.as_raw_fd();
        // SPI_IOC_WR_MODE, _BITS_PER_WORD, _MAX_SPEED_HZ (linux/spi/spidev.h).
        let (mode, bits, hz): (u8, u8, u32) = (0, 8, ring::SPI_HZ);
        // SAFETY: each ioctl reads one value of the stated size from a local that outlives the call; the fd is ours.
        let ok = unsafe { libc::ioctl(fd, 0x4001_6b01, &mode) | libc::ioctl(fd, 0x4001_6b03, &bits) | libc::ioctl(fd, 0x4004_6b04, &hz) };
        if ok < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Spidev(f))
    }
}

impl RingOut for Spidev {
    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        io::Write::write_all(&mut self.0, bytes)
    }
}

/// The ring's frames at 30 Hz until `stop`; `leds` and `brightness` are read each frame. The first write that fails ends
/// the loop with the error (the Devices page says "cannot be driven").
pub fn ring_loop(out: &mut dyn RingOut, inputs: &RingInputs, leds: &dyn Fn() -> (u8, u8), stop: &AtomicBool, mut seen: impl FnMut(ring::State)) -> io::Result<()> {
    let t0 = Instant::now();
    while !stop.load(Relaxed) {
        let (n, b) = leds();
        let s = ring::state(&inputs.get());
        seen(s);
        out.send(&ring::bytes(&ring::frame(s, t0.elapsed().as_millis() as u64, usize::from(n), b)))?;
        std::thread::sleep(Duration::from_millis(33));
    }
    out.send(&ring::bytes(&vec![[0, 0, 0]; usize::from(leds().0)]))
}

// --- The supervisor ---

/// What the display thread and the threads share: the fan's status, the ring's inputs and the knob's and ring's own words.
#[derive(Default)]
pub struct Runtime {
    pub fan: FanView,
    pub ring: RingInputs,
    knob_say: Mutex<String>,
    ring_say: Mutex<String>,
}

impl Runtime {
    pub fn knob(&self) -> String {
        self.knob_say.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
    pub fn ring(&self) -> String {
        self.ring_say.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
    fn say_knob(&self, t: String) {
        *self.knob_say.lock().unwrap_or_else(PoisonError::into_inner) = t;
    }
    fn say_ring(&self, t: String) {
        *self.ring_say.lock().unwrap_or_else(PoisonError::into_inner) = t;
    }
}

/// Made at first use: nothing before the Devices page or the supervisor asks.
pub fn runtime() -> &'static Runtime {
    static RT: std::sync::OnceLock<Runtime> = std::sync::OnceLock::new();
    RT.get_or_init(Runtime::default)
}

/// A worker thread and what it was started for: a change of the latter stops it and starts it again.
struct Worker<K: PartialEq> {
    key: K,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl<K: PartialEq> Worker<K> {
    fn start(key: K, run: impl FnOnce(Arc<AtomicBool>) + Send + 'static) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let handle = std::thread::Builder::new().name("parts".into()).spawn(move || run(s)).ok();
        Worker { key, stop, handle }
    }

    fn stop(mut self) {
        self.stop.store(true, Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Writes the parts line where root reads it and asks root (`i`) to; true when root was asked, or when the file already said
/// it and `again` is not set (a boot that finds its own line there). A failed write or request is false: the caller retries.
fn announce(line: &str, file: &Path, request: &Path, again: bool) -> bool {
    if !again && crate::data::read_text(file, 64).ok().as_deref() == Some(line) {
        return true;
    }
    if let Err(e) = crate::data::write_atomic(file, line.as_bytes()) {
        log::warn!("parts: {}: {e}", file.display());
        return false;
    }
    crate::power::request(request, crate::power::Request::Parts).is_ok()
}

/// The one thread: once a second it looks at the `[parts]` settings and at root's pins file, and starts, stops or restarts
/// the knob, fan and ring threads to match; root is asked (`i`) when the settings' pins changed. Starts after the first
/// frame (input::devices::run, which has the key route), and does nothing at all while no part is on.
pub fn supervise(hub: crate::settings::SettingsHub, router: crate::input::route::Router, make_keys: impl Fn() -> crate::input::keys::KeyRoute + Send + 'static, request: PathBuf) {
    let rt = runtime();
    let map = Arc::new(Mutex::new(knobmap::Map::default()));
    let curve = Arc::new(Mutex::new(Curve::default()));
    let ring_cfg = Arc::new(Mutex::new((16u8, 25u8)));
    let mut knob: Option<Worker<[u32; 3]>> = None;
    let mut fan_w: Option<Worker<u32>> = None;
    let mut ring_w: Option<Worker<()>> = None;
    let mut said = String::new();
    let mut resend = false; // the file is written, root was not told: tell it again
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let p = hub.get().parts;
        if !(p.wants_pins() || p.ring || knob.is_some() || fan_w.is_some() || ring_w.is_some()) {
            continue;
        }
        *map.lock().unwrap_or_else(PoisonError::into_inner) = p.map();
        *curve.lock().unwrap_or_else(PoisonError::into_inner) = p.curve();
        *ring_cfg.lock().unwrap_or_else(PoisonError::into_inner) = (p.ring_leds, p.ring_brightness);
        let line = p.parts_line();
        if said != line || resend {
            resend = !announce(&line, Path::new(PARTS_REQUEST), &request, resend);
            said = line.clone();
        }
        let pins = Pins::parse(&crate::data::read_text(Path::new(PARTS_FILE), 256).unwrap_or_default());
        // The knob.
        let want = pins.knob.filter(|_| p.knob2);
        if knob.as_ref().map(|w| w.key) != want {
            if let Some(w) = knob.take() {
                w.stop();
            }
            if let Some(n) = want {
                let (m, r, k) = (map.clone(), router.clone(), make_keys());
                knob = Some(Worker::start(n, move |stop| knob_thread(n.map(Pins::value), m, r, k, &stop)));
            } else if p.knob2 {
                rt.say_knob(String::new());
            }
        }
        // The fan.
        let want = pins.fan.filter(|_| p.fan);
        if fan_w.as_ref().map(|w| w.key) != want {
            if let Some(w) = fan_w.take() {
                w.stop();
            }
            if let Some(n) = want {
                let c = curve.clone();
                fan_w = Some(Worker::start(n, move |stop| fan_loop(Pins::value(n), PathBuf::from(fan::THERMAL), &|| *c.lock().unwrap_or_else(PoisonError::into_inner), &runtime().fan, &stop)));
            }
        }
        // The ring.
        if p.ring != ring_w.is_some() {
            if let Some(w) = ring_w.take() {
                w.stop();
            }
            if p.ring {
                let c = ring_cfg.clone();
                ring_w = Some(Worker::start((), move |stop| ring_thread(&c, &stop)));
            } else {
                rt.say_ring(String::new());
            }
        }
    }
}

fn knob_thread(files: [PathBuf; 3], map: Arc<Mutex<knobmap::Map>>, router: crate::input::route::Router, mut keys: crate::input::keys::KeyRoute, stop: &AtomicBool) {
    use crate::input::keys::Action;
    use crate::ui::{Dial, UiInput};
    let rt = runtime();
    rt.say_knob("Reading the pins: turn the knob".into());
    let r = knob_loop(files, stop, |e| {
        let ctx = router.context();
        let m = *map.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(a) = act(&m, ctx, e) else { return true };
        let words = knobmap::CONTEXTS.iter().find(|c| c.0 == ctx).map_or("", |c| c.2);
        match a {
            KnobAct::Volume(d) => (0..d.unsigned_abs()).for_each(|_| keys.knob(if d > 0 { Action::VolumeUp } else { Action::VolumeDown })),
            KnobAct::Scroll(d) => keys.knob(if d > 0 { Action::Next } else { Action::Previous }),
            KnobAct::Select => keys.knob(Action::Select),
            KnobAct::Back => keys.knob(Action::Back),
            KnobAct::Zoom(d) => router.send_ui(UiInput::Dial(Dial::Zoom, d)),
            KnobAct::Tune(d) => router.send_ui(UiInput::Dial(Dial::Tune, d)),
            KnobAct::Temperature(d) => router.send_ui(UiInput::Dial(Dial::Temperature, d)),
        }
        rt.say_knob(format!("Last: {a:?} on {words}"));
        true
    });
    if let Err(e) = r {
        rt.say_knob(format!("The knob's pins cannot be read ({e}): root has not set them up, or another driver holds them"));
    }
}

fn ring_thread(cfg: &Mutex<(u8, u8)>, stop: &AtomicBool) {
    let rt = runtime();
    let leds = || *cfg.lock().unwrap_or_else(PoisonError::into_inner);
    let open = || Spidev::open(Path::new(SPIDEV)).map(|s| Box::new(s) as Box<dyn RingOut>);
    ring_retrying(&open, &rt.ring, &leds, stop, &|w| rt.say_ring(w), Duration::from_secs(2));
}

/// The ring for as long as `stop` is not set: a failed open or write (a loose lead, SPI not up yet, a HAT taking the bus) is
/// said and tried again, the pause doubling from `pause` to 30 s, and back to `pause` after a good run.
fn ring_retrying(open: &dyn Fn() -> io::Result<Box<dyn RingOut>>, inputs: &RingInputs, leds: &dyn Fn() -> (u8, u8), stop: &AtomicBool, say: &dyn Fn(String), pause: Duration) {
    let mut wait = pause;
    while !stop.load(Relaxed) {
        let started = Instant::now();
        let r = match open() {
            Ok(mut spi) => {
                let mut last = None;
                ring_loop(&mut *spi, inputs, leds, stop, |s| {
                    if last != Some(s) {
                        last = Some(s);
                        say(format!("Ring: {} LEDs, showing {s:?}", leds().0));
                    }
                })
            }
            Err(e) => {
                say(format!("Ring: cannot be driven ({e}): turn SPI on (config.txt's dtparam=spi=on), and not with a SPI CAN HAT"));
                Err(e)
            }
        };
        let Err(e) = r else { break };
        if started.elapsed() > Duration::from_secs(10) {
            wait = pause;
        }
        say(format!("Ring: cannot be driven ({e}); trying again"));
        let until = Instant::now() + wait;
        while Instant::now() < until && !stop.load(Relaxed) {
            std::thread::sleep(Duration::from_millis(20).min(wait));
        }
        wait = (wait * 2).min(Duration::from_secs(30));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_off_and_in_range() {
        let mut s = PartsSettings::default();
        assert!(!s.sanitize());
        assert!(!s.fan && !s.knob2 && !s.ring && !s.ble_tpms && s.obd_bt.is_empty());
        assert_eq!((s.fan_off_c, s.fan_full_c), (55, 75));
        assert_eq!(s.parts_line(), "0 0 0 0 0 0\n");
        assert_eq!(s.map(), knobmap::Map::default());
    }

    #[test]
    fn sanitize_holds_everything_in_range() {
        let mut s = PartsSettings { fan_off_c: 3, fan_full_c: 200, ring_leds: 200, ring_brightness: 0, knob2_pins: [19, 19, 3], obd_bt: "nonsense".into(), obd_bt_name: "x".into(), knob_map: String::new(), climate: "../x".into(), ..Default::default() };
        assert!(s.sanitize());
        assert_eq!((s.fan_off_c, s.fan_full_c, s.ring_leds, s.ring_brightness), (30, 95, 64, 5));
        assert_eq!(s.knob2_pins, KNOB_PINS);
        assert!(s.obd_bt.is_empty() && s.obd_bt_name.is_empty() && s.climate.is_empty());
        assert_eq!(s.knob_map, "default");
        let mut t = PartsSettings { fan_off_c: 80, fan_full_c: 45, ..Default::default() };
        t.sanitize();
        assert_eq!((t.fan_off_c, t.fan_full_c), (80, 85), "full is 5 degrees over off at least");
    }

    #[test]
    fn changes_step_cycle_and_refuse_junk() {
        let mut s = PartsSettings::default();
        assert!(s.apply(PartsChange::FanOffStep(1)) && s.fan_off_c == 60);
        assert!(s.apply(PartsChange::RingLedsStep(-1)) && s.ring_leds == 12);
        assert!(!s.apply(PartsChange::RingLedsStep(-1)), "at the bottom");
        assert!(s.apply(PartsChange::KnobPin(0, 1)) && s.knob2_pins == [5, 26, 21], "the next free pin, none another role's");
        let p = s.knob2_pins;
        assert!(p[0] != p[1] && p[0] != p[2] && p[1] != p[2] && p.iter().all(|x| FREE_PINS.contains(x) && *x != FAN_PIN), "{p:?}");
        assert!(!s.apply(PartsChange::RememberObd("nope".into(), "x".into())));
        assert!(s.apply(PartsChange::RememberObd("AA:BB:CC:DD:EE:FF".into(), "OBDII".into())) && s.obd_bt_name == "OBDII");
        assert!(s.apply(PartsChange::ForgetObd) && s.obd_bt.is_empty());
        assert!(!s.apply(PartsChange::Climate("a b".into())));
        assert!(s.apply(PartsChange::Climate("mycar".into())));
        s.apply(PartsChange::Fan(true));
        s.apply(PartsChange::Knob2(true));
        assert_eq!(s.parts_line(), format!("{} {} {} 24 0 0\n", p[0], p[1], p[2]));
        // The file round-trips through TOML, every field.
        let text = toml::to_string(&s).unwrap();
        assert_eq!(toml::from_str::<PartsSettings>(&text).unwrap(), s);
        assert_eq!(toml::from_str::<PartsSettings>("").unwrap(), PartsSettings::default(), "an old file");
    }

    #[test]
    fn the_table_reads_a_preset_or_a_table_of_its_own() {
        let mut s = PartsSettings { knob_map: "scroll".into(), ..Default::default() };
        assert_eq!(s.map().turn(Context::Media), Turn::Scroll);
        s.knob_map = "media=tune,climate=volume".into();
        assert_eq!(s.map().turn(Context::Media), Turn::Tune);
        assert_eq!(s.map().turn(Context::Climate), Turn::Volume);
        assert_eq!(s.map().turn(Context::Map), Turn::Zoom, "what the file does not say stays default");
    }

    #[test]
    fn a_turn_is_read_by_the_page_it_is_on() {
        let m = knobmap::Map::default();
        assert_eq!(act(&m, Context::Media, Event::Turn(1)), Some(KnobAct::Volume(1)));
        assert_eq!(act(&m, Context::Map, Event::Turn(-1)), Some(KnobAct::Zoom(-1)));
        assert_eq!(act(&m, Context::List, Event::Turn(1)), Some(KnobAct::Scroll(1)));
        assert_eq!(act(&m, Context::Radio, Event::Turn(1)), Some(KnobAct::Tune(1)));
        assert_eq!(act(&m, Context::Climate, Event::Turn(1)), Some(KnobAct::Temperature(1)));
        assert_eq!((act(&m, Context::Map, Event::Push), act(&m, Context::Map, Event::Long)), (Some(KnobAct::Select), Some(KnobAct::Back)));
        let none = knobmap::Map::parse("list=none");
        assert_eq!(act(&none, Context::List, Event::Turn(1)), None);
        use crate::ui::Screen as S;
        assert_eq!((context(S::NavSearch), context(S::NavStops)), (Context::List, Context::List), "the dial zooms only on the map");
        assert_eq!((context(S::Map), context(S::Climate), context(S::Settings), context(S::Media), context(S::Radio)), (Context::Map, Context::Climate, Context::List, Context::Media, Context::Radio));
    }

    #[test]
    fn pins_file_is_read_strictly() {
        assert_eq!(Pins::parse("knob 531 538 533\nfan 536\n"), Pins { knob: Some([531, 538, 533]), fan: Some(536) });
        assert_eq!(Pins::parse("knob 1 2\nfan x\nfan 1 2\nknob 1 2 3 4\nbogus 1\n"), Pins::default());
        assert_eq!(Pins::parse(&"knob 1 2 3\n".repeat(1000)).knob, Some([1, 2, 3]));
    }

    /// Three sysfs files driven by a script; the knob loop turns them into events.
    #[test]
    fn the_knob_loop_reads_files_and_decodes_a_turn_and_a_push() {
        let d = std::env::temp_dir().join(format!("oneauto-knob-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let files: [PathBuf; 3] = ["a", "b", "sw"].map(|n| d.join(n));
        for f in &files {
            std::fs::write(f, "1\n").unwrap();
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let (st, fl) = (stop.clone(), files.clone());
        let h = std::thread::spawn(move || knob_loop(fl, &st, |e| tx.send(e).is_ok()));
        std::thread::sleep(Duration::from_millis(60)); // the loop's first look is the knob's rest position
        // One clockwise detent: AB = 11 -> 10? The decoder's own table is Gray 00,01,11,10; walk it one full cycle.
        let set = |a: &str, b: &str| {
            std::fs::write(&files[0], a).unwrap();
            std::fs::write(&files[1], b).unwrap();
            std::thread::sleep(Duration::from_millis(15));
        };
        // Idle is 11 (open, pulled up): a closed A then B walks 11 -> 01 -> 00 -> 10 -> 11 one way.
        for (a, b) in [("1", "0"), ("0", "0"), ("0", "1"), ("1", "1")] {
            set(a, b);
        }
        for (a, b) in [("0", "1"), ("0", "0"), ("1", "0"), ("1", "1")] {
            set(a, b);
        }
        // A push of 100 ms on the switch (low is closed).
        std::fs::write(&files[2], "0\n").unwrap();
        std::thread::sleep(Duration::from_millis(100));
        std::fs::write(&files[2], "1\n").unwrap();
        std::thread::sleep(Duration::from_millis(80));
        stop.store(true, Relaxed);
        h.join().unwrap().unwrap();
        let got: Vec<Event> = rx.try_iter().collect();
        assert!(got.iter().any(|e| matches!(e, Event::Turn(1))) && got.iter().any(|e| matches!(e, Event::Turn(-1))), "both ways: {got:?}");
        assert!(got.contains(&Event::Push), "{got:?}");
        let _ = std::fs::remove_dir_all(&d);
        assert!(knob_loop(["/nonexistent/a".into(), "/nonexistent/b".into(), "/nonexistent/c".into()], &AtomicBool::new(true), |_| true).is_err(), "a missing pin is an error, not a hang");
    }

    #[test]
    fn the_fan_loop_writes_the_output_and_reports() {
        let d = std::env::temp_dir().join(format!("oneauto-fan-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let (out, thermal) = (d.join("value"), d.join("temp"));
        std::fs::write(&out, "0").unwrap();
        std::fs::write(&thermal, "70000\n").unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let view = FanView::default();
        let (st, v, o, t) = (stop.clone(), view.clone(), out.clone(), thermal.clone());
        let h = std::thread::spawn(move || fan_loop(o, t, &|| Curve::default(), &v, &st));
        std::thread::sleep(Duration::from_millis(300));
        let s = view.get().expect("a status");
        assert!(s.percent > 0 && s.error.is_none(), "{s:?}");
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "1");
        // Unreadable temperature: full speed.
        std::fs::remove_file(&thermal).unwrap();
        std::thread::sleep(Duration::from_millis(2300));
        assert_eq!(view.get().unwrap().percent, 100);
        stop.store(true, Relaxed);
        h.join().unwrap();
        assert!(view.get().is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_ring_comes_back_after_a_write_error() {
        struct Flaky(usize, bool);
        impl RingOut for Flaky {
            fn send(&mut self, _: &[u8]) -> io::Result<()> {
                self.0 += 1;
                if self.1 && self.0 == 5 { Err(io::ErrorKind::BrokenPipe.into()) } else { Ok(()) }
            }
        }
        let opens = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let o2 = opens.clone();
        // The first two links fail on their fifth frame; the third is good for good.
        let open = move || -> io::Result<Box<dyn RingOut>> { Ok(Box::new(Flaky(0, o2.fetch_add(1, Relaxed) < 2))) };
        let stop = Arc::new(AtomicBool::new(false));
        let said = Arc::new(Mutex::new(Vec::<String>::new()));
        let (st, sd) = (stop.clone(), said.clone());
        let inputs = RingInputs::default();
        let h = std::thread::spawn(move || ring_retrying(&open, &inputs, &|| (12, 50), &st, &|w| sd.lock().unwrap().push(w), Duration::from_millis(10)));
        let end = Instant::now() + Duration::from_secs(10);
        while opens.load(Relaxed) < 3 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(200));
        stop.store(true, Relaxed);
        h.join().unwrap();
        assert_eq!(opens.load(Relaxed), 3, "it opened the link again after each error, and then stayed");
        assert!(said.lock().unwrap().iter().any(|w| w.contains("trying again")), "{:?}", said.lock().unwrap());
    }

    #[test]
    fn a_lost_parts_request_is_retried() {
        let d = std::env::temp_dir().join(format!("oneauto-announce-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let (file, fifo) = (d.join("parts"), d.join("request"));
        assert!(!announce("1 2 3 0 0 0\n", &file, &fifo, false), "no root: not told");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "1 2 3 0 0 0\n");
        assert!(!announce("1 2 3 0 0 0\n", &file, &fifo, true), "and again: still not told, so still false");
        std::fs::write(&fifo, "").unwrap(); // root is there now
        assert!(announce("1 2 3 0 0 0\n", &file, &fifo, true), "the retry reaches it");
        assert_eq!(std::fs::read_to_string(&fifo).unwrap(), "i");
        assert!(announce("1 2 3 0 0 0\n", &file, &fifo, false), "a boot that finds its own line asks for nothing");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_stopped_fan_loop_leaves_the_fan_on() {
        let d = std::env::temp_dir().join(format!("oneauto-fan-stop-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let (out, thermal) = (d.join("value"), d.join("temp"));
        std::fs::write(&thermal, "40000\n").unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let (st, o, t) = (stop.clone(), out.clone(), thermal.clone());
        let h = std::thread::spawn(move || fan_loop(o, t, &|| Curve::default(), &FanView::default(), &st));
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "0", "cool CPU: off while it runs");
        stop.store(true, Relaxed);
        h.join().unwrap();
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "1", "stopped: full");
        // A panic in the loop ends it the same way.
        std::fs::write(&out, "0").unwrap();
        let (o, t) = (out.clone(), thermal);
        let r = std::thread::spawn(move || fan_loop(o, t, &|| -> Curve { panic!("boom") }, &FanView::default(), &AtomicBool::new(false))).join();
        assert!(r.is_err());
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "1", "a panic: full");
        let _ = std::fs::remove_dir_all(&d);
    }

    struct Rec(Vec<Vec<u8>>);
    impl RingOut for Rec {
        fn send(&mut self, b: &[u8]) -> io::Result<()> {
            self.0.push(b.to_vec());
            if self.0.len() > 3 { Err(io::ErrorKind::BrokenPipe.into()) } else { Ok(()) }
        }
    }

    #[test]
    fn the_ring_loop_shows_the_state_and_stops_on_a_write_error() {
        let inputs = RingInputs::default();
        inputs.set(ring::Inputs { ignition: true, ..Default::default() });
        assert_eq!(inputs.get().ignition, true);
        let mut rec = Rec(Vec::new());
        let mut states = Vec::new();
        let r = ring_loop(&mut rec, &inputs, &|| (12, 50), &AtomicBool::new(false), |s| states.push(s));
        assert!(r.is_err());
        assert!(states.iter().all(|s| *s == ring::State::Ignition));
        assert!(rec.0.iter().all(|f| f.len() == 12 * 9 + ring::RESET_BYTES));
    }
}
