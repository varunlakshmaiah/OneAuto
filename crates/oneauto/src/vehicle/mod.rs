// SPDX-License-Identifier: GPL-3.0-or-later
//! Vehicle telemetry over OBD-II (load tier 3): oneauto-obd's polling loop on its own low-priority thread. Nothing runs,
//! opens or reads a file until the Vehicle screen is first opened, or ui-up comes with "connect at start" on, and
//! never before ui-up. Then: a USB adapter, else a bonded Bluetooth one, else the simulator, with hot-plug.
//! S-H2: a real adapter is reached only through the OBD broker (oneauto-obd, its own uid, which root starts at the
//! first start here), with its closed set of requests; the simulator stays here, as it touches no hardware.

pub mod blescan;
pub mod bluez;
pub mod btobd;
pub mod can;
pub mod drag;
pub mod drive;
pub mod gears;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::SeqCst};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use oneauto_obd::Link;
use oneauto_obd::broker::{BrokerLink, SOCKET, usb_ports};
use oneauto_obd::run::{Adapters, Command, Files, Timing, run};
use oneauto_obd::sim::SimLink;
use oneauto_obd::telemetry::Shared;

/// The data partition: the trip, and the CSV logs while the user has logging on.
pub const TRIP_PATH: &str = "/var/lib/oneauto/trip.txt";
pub const LOG_DIR: &str = "/var/lib/oneauto/obd-logs";
/// The polling thread's nice value: the lowest priority, below audio, video and the UI.
pub const NICE: i32 = 19;

#[derive(Clone, Debug)]
pub struct VehicleConfig {
    /// Where the ttyUSB and ttyACM nodes are.
    pub dev: PathBuf,
    /// The D-Bus address for BlueZ; `None` is the system bus.
    pub bus: Option<String>,
    pub files: Files,
    pub timing: Timing,
    /// How often a bonded Bluetooth adapter is paged while there is none.
    pub bluetooth_every: Duration,
    /// The OBD broker's socket, and root's request FIFO that starts it (oneauto-power's `o`).
    pub socket: PathBuf,
    pub request: PathBuf,
}

impl Default for VehicleConfig {
    fn default() -> Self {
        VehicleConfig {
            dev: PathBuf::from("/dev"),
            bus: None,
            files: Files { trip: Some(PathBuf::from(TRIP_PATH)), log_dir: Some(PathBuf::from(LOG_DIR)), dids: Vec::new() },
            timing: Timing::default(),
            bluetooth_every: Duration::from_secs(30),
            socket: PathBuf::from(SOCKET),
            request: PathBuf::from(crate::power::REQUEST_PATH),
        }
    }
}

struct Inner {
    cfg: Mutex<Option<VehicleConfig>>,
    /// Made on first use: before the first frame there is only this handle.
    shared: OnceLock<Shared>,
    tx: Mutex<Option<Sender<Command>>>,
    ui_up: AtomicBool,
    wanted: AtomicBool,
    started: AtomicBool,
    /// drive: the Drive displays' model, made when first asked for; the sensor link's settings and its socket.
    drive: OnceLock<Arc<Mutex<drive::Drive>>>,
    drive_settings: Mutex<crate::settings::DriveSettings>,
    sensors: Mutex<Option<std::os::unix::net::UnixStream>>,
    sensors_started: AtomicBool,
    /// devices: a Detect asked for before the sensor process was connected; the wired ignition (0 unknown, 1 off,
    /// 2 on) while "Ignition and power latch" is added; the hw file and the request FIFO.
    detect_pending: AtomicBool,
    ignition: Arc<AtomicU8>,
    /// f-install: the reverse input the same way (0 no reading, 1 off, 2 on) while "Reverse and lights inputs" is
    /// added, or as the canbox (or a DBC mapping) says it (vehicle::can::link): the camera reads it at each display
    /// pass, not through the Drive model's 4 Hz.
    reverse: AtomicU8,
    /// The power button's pin as the sensor link last said: 0 no reading (or no pin), 1 released, 2 pressed (low).
    button: Arc<AtomicU8>,
    hw: PathBuf,
    /// vehnet: the CAN process's link, its settings (and whether "CAN interfaces" and the canbox are added), and
    /// root's can file.
    can: can::Can,
    can_settings: Mutex<Option<(can::CanSettings, bool, bool)>>,
    can_file: PathBuf,
    /// f-radio: the radio process's link (the tyres' RTL-SDR is its), made at the first use.
    radio: OnceLock<crate::radio::Radio>,
    /// Vehicle parts: the Bluetooth OBD adapter's page state, the BLE tyre scan, and the `[parts]` settings last given.
    bt: btobd::State,
    ble: blescan::Scan,
    parts: Mutex<crate::parts::PartsSettings>,
}

/// devices: OneAuto's word to root about what needs root (oneauto-power reads it as oneauto, digits only, after the
/// first frame and at each `d`): the clock module, the GNSS UART (uart5), and the GPIO pins: ignition, keep-power and
/// amplifier (0 unless the latch is added), reverse, lights, and the power button's (0: none). The inputs are always set up (a pin reading is harmless,
/// and Detect shows it); an output only once its device is added.
pub const HW_PATH: &str = "/var/lib/oneauto/hw";

pub fn hw_line(s: &crate::settings::DriveSettings) -> String {
    let power = s.has("power");
    let b = |on: bool| u8::from(on);
    format!(
        "{} {} {} {} {} {} {} {}\n",
        b(s.has("rtc")),
        b(s.has("gnss")),
        s.pin_ignition,
        if power { s.pin_latch } else { 0 },
        if power { s.pin_remote } else { 0 },
        s.pin_reverse,
        s.pin_lights,
        s.pin_button
    )
}

/// g-batch 7: the USB serial ports' roles for root (oneauto-ttyperm reads it as oneauto when a ttyUSB or ttyACM node
/// appears): "ttyUSB0=mesh ttyACM1=obd", the ports left to auto not named. Beside the hw file.
pub fn serial_line(s: &crate::settings::DriveSettings) -> String {
    format!("{}\n", s.serial.iter().map(|(p, r)| format!("{p}={r}")).collect::<Vec<_>>().join(" "))
}

/// devices: what the sensor process runs (`use`): the devices added. The tyres are the radio process's (f-radio).
pub fn use_line(s: &crate::settings::DriveSettings) -> String {
    let on: Vec<&str> = ["imu", "gnss", "temp", "adc"].into_iter().filter(|k| s.has(k)).collect();
    format!("use {}\n", on.join(" "))
}

/// f-radio: the tyres the radio listens for: `Some(mhz315)` while they are added.
pub fn tyres(s: &crate::settings::DriveSettings) -> Option<bool> {
    s.has("tpms").then_some(s.tpms_315)
}

/// The handle the UI and the ui-up thread share.
#[derive(Clone)]
pub struct Vehicle(Arc<Inner>);

impl Vehicle {
    /// Starts nothing and makes nothing but the handle.
    pub fn new(cfg: VehicleConfig) -> Self {
        let no = || AtomicBool::new(false);
        Vehicle(Arc::new(Inner {
            cfg: Mutex::new(Some(cfg)),
            shared: OnceLock::new(),
            tx: Mutex::new(None),
            ui_up: no(),
            wanted: no(),
            started: no(),
            drive: OnceLock::new(),
            drive_settings: Mutex::default(),
            sensors: Mutex::new(None),
            sensors_started: no(),
            detect_pending: no(),
            ignition: Arc::new(AtomicU8::new(0)),
            reverse: AtomicU8::new(0),
            button: Arc::new(AtomicU8::new(0)),
            hw: PathBuf::from(HW_PATH),
            can: can::Can::default(),
            can_settings: Mutex::new(None),
            can_file: PathBuf::from(can::CAN_PATH),
            radio: OnceLock::new(),
            bt: Default::default(),
            ble: Default::default(),
            parts: Mutex::default(),
        }))
    }

    /// devices: the hw file somewhere else (the tests).
    pub fn with_hw(self, path: PathBuf) -> Self {
        let mut v = self;
        if let Some(i) = Arc::get_mut(&mut v.0) {
            i.hw = path;
        }
        v
    }

    /// devices: the wired ignition the power thread reads (power::ignition::Wired).
    pub fn ignition(&self) -> Arc<AtomicU8> {
        self.0.ignition.clone()
    }

    /// The power button's reading for `power::button::spawn`.
    pub fn button(&self) -> Arc<AtomicU8> {
        self.0.button.clone()
    }

    /// f-install: reverse selected, as the wired input last said; `None` without a reading.
    pub fn reverse(&self) -> Option<bool> {
        match self.0.reverse.load(SeqCst) {
            0 => None,
            r => Some(r == 2),
        }
    }

    /// ui-up is written: the polling may start, now if `connect_at_start` or once the screen has been opened.
    pub fn ui_up(&self, connect_at_start: bool) {
        self.0.ui_up.store(true, SeqCst);
        if connect_at_start {
            self.0.wanted.store(true, SeqCst);
        }
        self.start();
        // devices: what is added starts by itself, now, after the first frame; root's word is brought up to date.
        let s = self.0.drive_settings.lock().unwrap_or_else(PoisonError::into_inner).clone();
        self.sync_hw(&hw_line(&s));
        self.sync_serial(&serial_line(&s));
        if use_line(&s) != use_line(&Default::default()) || s.has("power") || s.has("body") {
            self.start_sensors();
        }
        self.sync_can(); // vehnet
        self.start_can(false);
        self.radio().ui_up();
        self.radio().tyres(tyres(&s));
        let parts = self.0.parts.lock().unwrap_or_else(PoisonError::into_inner).clone();
        self.parts_settings(&parts);
    }

    /// f-radio: the radio's link; the tyre lines and statuses it passes on go to the Drive model, as the sensor
    /// process's did.
    pub fn radio(&self) -> &crate::radio::Radio {
        self.0.radio.get_or_init(|| {
            let me = self.clone();
            let on = move |l: oneauto_sensors::chan::Line| {
                let s = me.0.drive_settings.lock().unwrap_or_else(PoisonError::into_inner).clone();
                me.drive().lock().unwrap_or_else(PoisonError::into_inner).line(l, std::time::Instant::now(), &s);
            };
            let me = self.clone();
            let position = move || {
                use oneauto_sensors::chan::Chan;
                let d = me.drive().lock().unwrap_or_else(PoisonError::into_inner);
                let now = std::time::Instant::now();
                Some((d.store.state(Chan::Lat, now).fresh()?, d.store.state(Chan::Lon, now).fresh()?))
            };
            crate::radio::Radio::new(self.request(), Box::new(on)).with_position(Box::new(position))
        })
    }

    /// The Bluetooth OBD adapter's state for the Devices page and its commands.
    pub fn bt(&self) -> &btobd::State {
        &self.0.bt
    }

    /// The BLE tyre scan's state for the Devices page.
    pub fn ble(&self) -> &blescan::Scan {
        &self.0.ble
    }

    /// Vehicle parts: the `[parts]` settings, at ui-up and at each change. The remembered adapter is told to the Bluetooth
    /// finder (its polling starts at once if there is one); the BLE tyre scan starts or stops, never before ui-up.
    pub fn parts_settings(&self, p: &crate::parts::PartsSettings) {
        let climate_was = std::mem::replace(&mut *self.0.parts.lock().unwrap_or_else(PoisonError::into_inner), p.clone()).climate;
        self.0.bt.remember(&p.obd_bt);
        if climate_was != p.climate {
            // A new Climate profile (or none): the CAN process is told, and started if it is not up.
            let now = self.0.can_settings.lock().unwrap_or_else(PoisonError::into_inner).clone().unwrap_or_default();
            self.0.can.set(self.can_cmds(&now.0, now.1, now.2));
            self.start_can(false);
        }
        if !p.obd_bt.is_empty() {
            self.open();
        }
        if !self.0.ui_up.load(SeqCst) {
            return;
        }
        if p.ble_tpms {
            self.0.ble.set_paired(&self.0.drive_settings.lock().unwrap_or_else(PoisonError::into_inner).tyres);
            let me = self.clone();
            let sink = move |l: oneauto_sensors::chan::Line| {
                let s = me.0.drive_settings.lock().unwrap_or_else(PoisonError::into_inner).clone();
                me.drive().lock().unwrap_or_else(PoisonError::into_inner).line(l, std::time::Instant::now(), &s);
            };
            self.0.ble.start(self.0.cfg.lock().unwrap_or_else(PoisonError::into_inner).as_ref().and_then(|c| c.bus.clone()), sink);
        } else {
            self.0.ble.stop();
        }
    }

    /// The Vehicle screen is shown: the polling starts if it hasn't (after ui-up), and keeps going from then on.
    pub fn open(&self) {
        self.0.wanted.store(true, SeqCst);
        self.start();
    }

    /// drive: the Drive displays' model (made on first use).
    pub fn drive(&self) -> &Arc<Mutex<drive::Drive>> {
        self.0.drive.get_or_init(|| Arc::new(Mutex::new(drive::Drive::new(std::time::Instant::now()).with_known(PathBuf::from(drive::TYRES_PATH)).with_drag_log(PathBuf::from(drag::LOG_PATH)))))
    }

    pub fn drive_started(&self) -> bool {
        self.0.drive.get().is_some()
    }

    /// drive: the settings the sensor link uses (tyre ids, the IMU's mounting), and the radio on or off with them.
    /// devices: also what is added: the sensor process told (`use`), root's hw file written and root asked (`d`) when
    /// they change; the first call after start writes the file only if it differs (root read it at its own start).
    pub fn drive_settings(&self, s: &crate::settings::DriveSettings) {
        let mut cur = self.0.drive_settings.lock().unwrap_or_else(PoisonError::into_inner);
        if *cur == *s {
            return;
        }
        let (tell, hw) = (use_line(&cur) != use_line(s), hw_line(s));
        let tyres_changed = tyres(&cur) != tyres(s);
        let wires = cur.has("power") != s.has("power") || cur.has("body") != s.has("body");
        *cur = s.clone();
        drop(cur);
        if tell {
            self.tell_sensors(s);
        }
        if self.0.ui_up.load(SeqCst) {
            self.sync_hw(&hw);
            self.sync_serial(&serial_line(s));
        }
        if !s.has("power") {
            self.0.ignition.store(0, SeqCst); // the simulated input again (power::ignition)
        } else if self.0.ignition.load(SeqCst) == 0 {
            self.0.ignition.store(3, SeqCst); // M1: the latch added, no reading yet: unknown
        }
        if (tell || wires) && self.0.ui_up.load(SeqCst) && (use_line(s) != use_line(&Default::default()) || s.has("power") || s.has("body")) {
            self.start_sensors();
        }
        if tyres_changed {
            self.radio().tyres(tyres(s));
        }
    }

    /// devices: root's hw file, written (and root asked) only when it differs; never before ui-up.
    fn sync_hw(&self, hw: &str) {
        if crate::data::read_text(&self.0.hw, 64).ok().as_deref() == Some(hw) {
            return;
        }
        match crate::data::write_atomic(&self.0.hw, hw.as_bytes()) {
            Ok(()) => {
                let _ = crate::power::request(&self.request(), crate::power::Request::Devices);
            }
            Err(e) => log::warn!("devices: {}: {e}", self.0.hw.display()),
        }
    }

    /// g-batch 7: root's serial-roles file, written when it differs (root reads it at the next plug-in: no request).
    fn sync_serial(&self, line: &str) {
        let f = self.0.hw.with_file_name("serial-roles");
        if crate::data::read_text(&f, 1024).ok().as_deref() != Some(line)
            && let Err(e) = crate::data::write_atomic(&f, line.as_bytes())
        {
            log::warn!("devices: {}: {e}", f.display());
        }
    }

    fn tell_sensors(&self, s: &crate::settings::DriveSettings) {
        use std::io::Write;
        if let Some(out) = self.0.sensors.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
            let _ = out.write_all(use_line(s).as_bytes());
        }
    }

    fn request(&self) -> PathBuf {
        self.0.cfg.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map_or_else(|| PathBuf::from(crate::power::REQUEST_PATH), |c| c.request.clone())
    }

    /// devices: Detect: the sensor process (started if need be) probes every device once; its answers replace the
    /// last run's.
    pub fn detect(&self) {
        {
            let mut d = self.drive().lock().unwrap_or_else(PoisonError::into_inner);
            (d.found, d.detect_done) = (Vec::new(), None);
        }
        self.0.detect_pending.store(true, SeqCst);
        self.start_sensors();
        self.send_detect();
        self.radio().detect(); // f-radio: the tyres' RTL-SDR answers for itself
        // vehnet: the CAN process looks for its interfaces too (started for it, after ui-up).
        self.0.can.detect();
        self.start_can(true);
    }

    /// vehnet: the CAN process's link (its model for the Devices page, and commands to it).
    pub fn can(&self) -> &can::Can {
        &self.0.can
    }

    /// vehnet: the CAN settings and what is added: the process told what to run, root's can file written (and root
    /// asked, `c`) when it changes; the process started once anything is wanted. Never before ui-up.
    pub fn can_settings(&self, s: &can::CanSettings, d: &crate::settings::DriveSettings) {
        let now = (s.clone(), d.has("can"), d.has("canbox"));
        let mut cur = self.0.can_settings.lock().unwrap_or_else(PoisonError::into_inner);
        if cur.as_ref() == Some(&now) {
            return;
        }
        *cur = Some(now.clone());
        drop(cur);
        self.0.can.model.lock().unwrap_or_else(PoisonError::into_inner).cfg = now.0.clone();
        self.0.can.set(self.can_cmds(&now.0, now.1, now.2));
        self.sync_can();
        self.start_can(false);
    }

    /// The CAN process's commands: the interfaces and canbox of the settings, and the Climate profile chosen.
    fn can_cmds(&self, s: &can::CanSettings, can: bool, canbox: bool) -> Vec<oneauto_can::proto::Cmd> {
        let mut c = can::commands(s, can, canbox);
        let stem = self.0.parts.lock().unwrap_or_else(PoisonError::into_inner).climate.clone();
        c.push(oneauto_can::proto::Cmd::Climate((!stem.is_empty()).then_some(stem)));
        c
    }

    /// vehnet: root's can file, written (and root asked) only when it differs, after ui-up.
    fn sync_can(&self) {
        let Some((s, can, _)) = self.0.can_settings.lock().unwrap_or_else(PoisonError::into_inner).clone() else { return };
        let body = can::can_file(&s, can);
        if !self.0.ui_up.load(SeqCst) || crate::data::read_text(&self.0.can_file, 256).ok().unwrap_or_default() == body {
            return;
        }
        match crate::data::write_atomic(&self.0.can_file, body.as_bytes()) {
            Ok(()) => {
                let _ = crate::power::request(&self.request(), crate::power::Request::StartCan);
            }
            Err(e) => log::warn!("vehnet: {}: {e}", self.0.can_file.display()),
        }
    }

    /// vehnet: the link to the CAN process, once, after ui-up, when anything is added (or Detect asks).
    fn start_can(&self, detect: bool) {
        let wanted = self.0.can_settings.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|(s, can, canbox)| *can || *canbox || s.sim) || !self.0.parts.lock().unwrap_or_else(PoisonError::into_inner).climate.is_empty();
        if !self.0.ui_up.load(SeqCst) || !(wanted || detect) {
            return;
        }
        let (me, request) = (self.clone(), self.request());
        self.0.can.start(move || {
            lower_priority();
            can::link(&me, &request, Path::new(can::SOCKET));
        });
    }

    fn send_detect(&self) {
        use std::io::Write;
        if let Some(out) = self.0.sensors.lock().unwrap_or_else(PoisonError::into_inner).as_mut()
            && self.0.detect_pending.swap(false, SeqCst)
            && out.write_all(b"detect\n").is_err()
        {
            self.0.detect_pending.store(true, SeqCst);
        }
    }

    /// drive: a Drive view was opened (after ui-up): root starts the sensor process, and a thread here reads it
    /// (tier 3; once). The OBD-II polling starts too, as the Vehicle page's does.
    pub fn open_drive(&self) {
        self.open();
        self.start_sensors();
    }

    /// devices: the sensor link alone (the Devices page, Detect, a device added): root starts the process, a thread
    /// here reads it; once, and never before ui-up.
    pub fn start_sensors(&self) {
        let request = self.request();
        if !self.0.ui_up.load(SeqCst) || self.0.sensors_started.swap(true, SeqCst) {
            return;
        }
        let me = self.clone();
        let link = move || {
            lower_priority();
            sensor_link(&me, &request, Path::new(SENSORS_SOCKET));
        };
        if let Err(e) = std::thread::Builder::new().name("sensors".into()).spawn(link) {
            log::error!("vehicle: cannot start the sensor link: {e}");
        }
    }

    pub fn running(&self) -> bool {
        self.0.started.load(SeqCst)
    }

    pub fn shared(&self) -> &Shared {
        self.0.shared.get_or_init(Shared::new)
    }

    /// A command from the screen; dropped if nothing runs.
    pub fn send(&self, c: Command) {
        if let Some(tx) = self.0.tx.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            let _ = tx.send(c);
        }
    }

    fn start(&self) {
        if !self.0.ui_up.load(SeqCst) || !self.0.wanted.load(SeqCst) || self.0.started.swap(true, SeqCst) {
            return;
        }
        let Some(mut cfg) = self.0.cfg.lock().unwrap_or_else(PoisonError::into_inner).take() else { return };
        // vehnet 6: the maintainer's manufacturer values (UDS 0x22), read now (tier 3, the polling's start), validated.
        if cfg.files.dids.is_empty() {
            cfg.files.dids = load_dids(Path::new(oneauto_obd::did::TABLE_PATH));
        }
        let (tx, rx) = channel();
        *self.0.tx.lock().unwrap_or_else(PoisonError::into_inner) = Some(tx);
        let me = self.clone();
        let poll = move || {
            lower_priority();
            start_broker(&cfg.request, &cfg.socket);
            let bt = bluez::Bluetooth::new(cfg.bus.clone(), cfg.socket.clone(), cfg.bluetooth_every).with_state(me.0.bt.clone());
            let dids = cfg.files.dids.iter().map(|d| d.id).collect();
            let mut adapters = System { dev: cfg.dev.clone(), socket: cfg.socket.clone(), bt, dids, v: me.clone() };
            run(&mut adapters, me.shared(), &rx, &cfg.files, &cfg.timing);
        };
        if let Err(e) = std::thread::Builder::new().name("obd".into()).spawn(poll) {
            log::error!("vehicle: cannot start the polling thread: {e}");
        }
    }
}

/// drive: the sensor process's socket (root's /run/oneauto-sensors, sensors:oneauto 0750).
pub const SENSORS_SOCKET: &str = "/run/oneauto-sensors/sock";

/// drive: the sensor process's lines into the Drive model, for good: connect (root starts the process first), read
/// lines of at most `LINE` bytes (untrusted: `Line::decode` refuses anything else), and connect again 10 s after it
/// goes. The radio's state goes to each new connection.
fn sensor_link(v: &Vehicle, request: &Path, socket: &Path) {
    use std::io::{BufRead, Read};
    use oneauto_sensors::chan::{LINE, Line};
    let (mut asked, mut clock) = (false, false);
    loop {
        if !asked || !socket.exists() {
            asked = crate::power::request(request, crate::power::Request::StartSensors).is_ok();
            let end = std::time::Instant::now() + Duration::from_secs(3);
            while !socket.exists() && std::time::Instant::now() < end {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        let say = |s: String| v.drive().lock().unwrap_or_else(PoisonError::into_inner).link = s;
        match std::os::unix::net::UnixStream::connect(socket) {
            Err(e) => say(format!("No sensor process ({e}): the sensors are off")),
            Ok(conn) => {
                say("Sensor process connected".into());
                *v.0.sensors.lock().unwrap_or_else(PoisonError::into_inner) = conn.try_clone().ok();
                let s = v.0.drive_settings.lock().unwrap_or_else(PoisonError::into_inner).clone();
                v.tell_sensors(&s);
                v.send_detect();
                let mut r = std::io::BufReader::new(conn);
                let mut buf = Vec::new();
                loop {
                    buf.clear();
                    match (&mut r).take(LINE as u64 + 1).read_until(b'\n', &mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                    if buf.last() != Some(&b'\n') {
                        // Too long: skip to the end of this line.
                        let mut skip = Vec::new();
                        if (&mut r).take(64 * 1024).read_until(b'\n', &mut skip).map_or(true, |n| n == 0) {
                            break;
                        }
                        continue;
                    }
                    let Some(l) = std::str::from_utf8(&buf[..buf.len() - 1]).ok().and_then(Line::decode) else { continue };
                    // The first good GNSS fix: root sets the clock from the process's clock file, once a run.
                    if !clock && matches!(&l, Line::Status { sensor, state, .. } if sensor == "gnss" && state == "data") {
                        clock = crate::power::request(request, crate::power::Request::GnssClock).is_ok();
                    }
                    let s = v.0.drive_settings.lock().unwrap_or_else(PoisonError::into_inner).clone();
                    // devices: the wired ignition, with the maintainer's polarity, while the latch is added.
                    if let Line::Value(oneauto_sensors::chan::Chan::Ignition, x) = l {
                        let now = if !s.has("power") { 0 } else if (x > 0.5) == s.inputs_high { 2 } else { 1 };
                        // Vehicle parts: the ignition came on: the remembered Bluetooth adapter is tried now.
                        if v.0.ignition.swap(now, SeqCst) != 2 && now == 2 {
                            v.0.bt.kick();
                        }
                    }
                    if let Line::Value(oneauto_sensors::chan::Chan::Button, x) = l {
                        v.0.button.store(if s.pin_button == 0 { 0 } else if x > 0.5 { 1 } else { 2 }, SeqCst);
                    }
                    if let Line::Value(oneauto_sensors::chan::Chan::Reverse, x) = l {
                        v.0.reverse.store(if !s.has("body") { 0 } else if (x > 0.5) == s.inputs_high { 2 } else { 1 }, SeqCst);
                    }
                    v.drive().lock().unwrap_or_else(PoisonError::into_inner).line(l, std::time::Instant::now(), &s);
                }
                *v.0.sensors.lock().unwrap_or_else(PoisonError::into_inner) = None;
                // M1: no reading. With the latch added that is unknown (on for a bounded time, power::UNKNOWN_FOR).
                let latch = v.0.drive_settings.lock().unwrap_or_else(PoisonError::into_inner).has("power");
                v.0.ignition.store(if latch { 3 } else { 0 }, SeqCst);
                v.0.reverse.store(0, SeqCst);
                v.0.button.store(0, SeqCst);
                say("The sensor process stopped: starting it again".into());
                asked = false;
            }
        }
        std::thread::sleep(Duration::from_secs(10));
    }
}

/// The lowest priority for this thread (and the threads it starts, which inherit it): OBD polling waits behind audio,
/// video and the UI.
pub fn lower_priority() {
    #[cfg(target_os = "linux")]
    if let Err(e) = rustix::process::setpriority_process(Some(rustix::thread::gettid()), NICE) {
        log::warn!("vehicle: nice {NICE}: {e}");
    }
}

/// Asks root for the OBD broker (it starts one if none runs), and waits up to 3 s for its socket.
fn start_broker(request: &Path, socket: &Path) {
    if let Err(e) = crate::power::request(request, crate::power::Request::StartObd) {
        log::info!("vehicle: no OBD broker asked for ({e}); the simulator only, unless one runs");
        return;
    }
    let end = std::time::Instant::now() + Duration::from_secs(3);
    while !socket.exists() && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
}

struct System {
    dev: PathBuf,
    socket: PathBuf,
    bt: bluez::Bluetooth,
    /// vehnet 6: the table's identifiers, registered with the broker for each adapter it opens.
    dids: Vec<u16>,
    /// g-batch 7: the ports' roles (the drive settings): one set to the mesh radio is never probed.
    v: Vehicle,
}

/// vehnet 6: the maintainer's table of manufacturer values (oneauto_obd::did), 16 KiB at most; none if there is none.
pub fn load_dids(path: &Path) -> Vec<oneauto_obd::did::Did> {
    let Ok(text) = crate::data::read_text(path, 16 * 1024) else { return Vec::new() };
    let (dids, skipped) = oneauto_obd::did::parse(&text, &|c| oneauto_sensors::chan::Chan::by_name(c).is_some());
    if skipped > 0 {
        log::warn!("vehicle: {}: {skipped} line(s) not understood, skipped", path.display());
    }
    dids
}

impl Adapters for System {
    fn usb_ports(&mut self) -> Vec<String> {
        let roles = self.v.0.drive_settings.lock().unwrap_or_else(PoisonError::into_inner).serial.clone();
        usb_ports(&self.dev).into_iter().filter(|p| roles.get(p).is_none_or(|r| r != "mesh")).collect()
    }

    fn open_usb(&mut self, port: &str, baud: u32) -> io::Result<Box<dyn Link>> {
        let mut l = BrokerLink::open(&self.socket, &format!("U {port} {baud}"))?;
        l.register(&self.dids)?;
        Ok(Box::new(l))
    }

    fn bluetooth(&mut self) -> Option<(String, Box<dyn Link>)> {
        let (name, mut link) = self.bt.poll()?;
        // vehnet 6: a Bluetooth adapter reads the table's identifiers too (a refusal only leaves them unread).
        if let Err(e) = link.register(&self.dids) {
            log::info!("vehicle: {name}: the manufacturer values: {e}");
        }
        Some((name, Box::new(link)))
    }

    fn simulator(&mut self) -> Box<dyn Link> {
        Box::new(SimLink::new())
    }
}
