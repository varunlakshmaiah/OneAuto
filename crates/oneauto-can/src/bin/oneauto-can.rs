// SPDX-License-Identifier: GPL-3.0-or-later
//! `oneauto-can`, the vehicle-network process (tier 3): the one process that opens a CAN interface or the canbox's
//! UART, so OneAuto never does. Root starts it on OneAuto's request (oneauto-power's `c`, which runs oneauto-canup:
//! each interface brought up at its bit rate, a car's with `listen-only on`), as uid and gid `can`, with no new
//! privileges, no capabilities and only Unix and CAN sockets (oneauto-data's filter).
//!
//! It runs what OneAuto says (`use can0=car:500000 can1=bus:500000 sim`): each interface on its own thread, a car's
//! opened as a `sock::Listener` (no way to send), the sensor bus's as a `sock::Talker`; the simulator's two (sim0, the
//! invented car from a candump log, sim1 the sensor bus) when `sim` is there. Nothing runs before the first `use`, and
//! nothing once OneAuto is gone. Its lines to OneAuto are `proto::Line`s: decoded channels, never raw car frames.
//! Its log lines go to stderr, which root points at the kernel log.
//! Usage: oneauto-can [SOCKET]

use std::process::ExitCode;

fn main() -> ExitCode {
    #[cfg(target_os = "linux")]
    return linux::main();
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("oneauto-can runs on Linux only");
        ExitCode::FAILURE
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::io::{self, BufRead, BufReader, Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};
    use std::process::ExitCode;
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
    use std::sync::mpsc::{Sender, channel};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use oneauto_can::dbc::{self, Decoder};
    use oneauto_can::engine::Engine;
    use oneauto_can::canbox;
    use oneauto_can::climate;
    use oneauto_can::frame::{Frame, Player};
    use oneauto_can::proto::{Cmd, LINE, Line, Role};
    use oneauto_can::sim;
    use oneauto_can::sock::{self, Port, Rx, Talker};

    const SOCKET: &str = "/run/oneauto-can/sock";
    /// H1 (security review 0.12.0): root's copy of the maintainer's DBC files, in root's own directory (root:can 0750), never
    /// below this process's /run/oneauto-can.
    const DBC_DIR: &str = "/run/oneauto-candbc";
    /// The media partition's directory for captures, the canbox's logs and a recorded drive to replay.
    pub const MEDIA: &str = "/run/media/internal/can";
    const AGAIN: Duration = Duration::from_secs(10);

    fn log(s: &str) {
        let _ = io::stderr().write_all(format!("oneauto-can: {s}\n").as_bytes());
    }

    enum Ev {
        Frame(String, Frame),
        /// vehnet 5: bytes from the canbox (or the simulated one), and the port it was opened on.
        Box(Vec<u8>),
        BoxPort(Option<String>),
        Err(String, u32, u8),
        Line(Line),
        Cmd(Cmd),
        Conn(UnixStream),
        Gone,
    }

    /// What the threads share: the configuration's generation (a thread whose generation went stops), and the sensor
    /// bus's sockets, the only ones anything is sent on.
    #[derive(Default)]
    struct Shared {
        generation: AtomicU64,
        talkers: Mutex<Vec<(String, Arc<Talker>)>>,
        /// vehnet 5: the canbox thread's generation, and the simulated box's profile (0 none, 1 Raise, 2 HiWorld).
        box_generation: AtomicU64,
        sim_box: std::sync::atomic::AtomicU8,
    }

    fn status(tx: &Sender<Ev>, what: &str, state: &str, text: &str) {
        let _ = tx.send(Ev::Line(Line::Status { what: what.into(), state: state.into(), text: text.into() }));
    }

    /// Waits `d` in steps, false once the generation moved on.
    fn wait(s: &Shared, generation: u64, d: Duration) -> bool {
        let end = Instant::now() + d;
        while Instant::now() < end {
            if s.generation.load(SeqCst) != generation {
                return false;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        s.generation.load(SeqCst) == generation
    }

    fn iface_loop(name: String, role: Role, generation: u64, s: Arc<Shared>, tx: Sender<Ev>) {
        while s.generation.load(SeqCst) == generation {
            let port = match sock::open(&name, role, Duration::from_millis(250)) {
                Ok(p) => p,
                Err(e) => {
                    let why = if e.kind() == io::ErrorKind::NotFound { "no such interface (is the CAN HAT's overlay loaded and the interface up?)".to_string() } else { e.to_string() };
                    status(&tx, &name, "absent", &why);
                    if !wait(&s, generation, AGAIN) {
                        return;
                    }
                    continue;
                }
            };
            let port = match port {
                Port::Bus(t) => {
                    let t = Arc::new(t);
                    s.talkers.lock().unwrap_or_else(|e| e.into_inner()).push((name.clone(), t.clone()));
                    status(&tx, &name, "data", "the sensor bus: open");
                    Either::Bus(t)
                }
                Port::Car(l) => {
                    status(&tx, &name, "data", "the car's bus: listening only");
                    Either::Car(l)
                }
            };
            loop {
                if s.generation.load(SeqCst) != generation {
                    s.talkers.lock().unwrap_or_else(|e| e.into_inner()).retain(|t| t.0 != name);
                    return;
                }
                let r = match &port {
                    Either::Car(l) => l.recv(),
                    Either::Bus(t) => t.recv(),
                };
                let sent = match r {
                    Ok(Rx::Frame(f)) => tx.send(Ev::Frame(name.clone(), f)).is_ok(),
                    Ok(Rx::Error { class, ctrl }) => tx.send(Ev::Err(name.clone(), class, ctrl)).is_ok(),
                    Ok(Rx::Idle) => true,
                    Err(e) => {
                        status(&tx, &name, "absent", &format!("stopped: {e}"));
                        false
                    }
                };
                if !sent {
                    break;
                }
            }
            s.talkers.lock().unwrap_or_else(|e| e.into_inner()).retain(|t| t.0 != name);
            if !wait(&s, generation, AGAIN) {
                return;
            }
        }
    }

    enum Either {
        Car(sock::Listener),
        Bus(Arc<Talker>),
    }

    /// The simulator's car: the maintainer's recorded drive (`MEDIA/replay.log`, at most 16 MB) or the generated one,
    /// played in a loop at its own pace.
    /// vehnet 4: and the simulated sensor nodes on sim1, which hear OneAuto's announce requests on `host`.
    fn sim_loop(generation: u64, s: Arc<Shared>, tx: Sender<Ev>, host: std::sync::mpsc::Receiver<Frame>) {
        let recorded = std::fs::File::open(Path::new(MEDIA).join("replay.log")).ok().and_then(|f| {
            let mut t = String::new();
            f.take(16 << 20).read_to_string(&mut t).ok().map(|_| t)
        });
        let (text, what) = match recorded {
            Some(t) => (t, "a recorded drive (replay.log)"),
            None => (sim::car_log(120), "the invented test car"),
        };
        let mut p = Player::new(&text);
        status(&tx, sim::CAR, "data", &format!("simulator: {what}, {} frames in a loop", p.len()));
        let start = Instant::now();
        let mut nodes = sim::SimBus::default();
        let mut last = 0.0;
        while s.generation.load(SeqCst) == generation {
            let t = start.elapsed().as_secs_f64();
            let profile = match s.sim_box.load(SeqCst) {
                1 => Some(canbox::Profile::Raise),
                2 => Some(canbox::Profile::HiWorld),
                _ => None,
            };
            if let Some(p) = profile {
                let b = canbox::sim_bytes(p, t, last);
                if !b.is_empty() && tx.send(Ev::Box(b)).is_err() {
                    return;
                }
            }
            last = t;
            // A recorded log's frames all come in on the simulator's car interface, whatever they were captured on.
            let car = p.due(t, 2000).into_iter().map(|(_, f)| (sim::CAR, f));
            while let Ok(f) = host.try_recv() {
                nodes.heard(&f);
            }
            let bus = nodes.due(t).into_iter().map(|f| (sim::BUS, f));
            for (i, f) in car.chain(bus) {
                if tx.send(Ev::Frame(i.into(), f)).is_err() {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// vehnet 5: a serial port read raw at the canbox's 38400 baud, read only (OneAuto never answers a box).
    fn open_tty(path: &Path) -> io::Result<std::fs::File> {
        use rustix::termios::{ControlModes, OptionalActions, SpecialCodeIndex, tcgetattr, tcsetattr};
        use std::os::unix::fs::OpenOptionsExt;
        let f = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOCTTY).open(path)?;
        let mut t = tcgetattr(&f)?;
        t.make_raw();
        t.control_modes |= ControlModes::CLOCAL | ControlModes::CREAD;
        t.special_codes[SpecialCodeIndex::VMIN] = 0;
        t.special_codes[SpecialCodeIndex::VTIME] = 5; // a read returns after 0.5 s of silence
        t.set_speed(canbox::BAUD)?;
        tcsetattr(&f, OptionalActions::Now, &t)?;
        Ok(f)
    }

    /// The ports a canbox may be on: the header's mini UART (the car image's; group can), then USB serial adapters this
    /// uid may open (the OBD broker's adapters are group obd, so they never open here).
    fn box_ports(port: &str) -> Vec<PathBuf> {
        if port != "auto" {
            return vec![Path::new("/dev").join(port)];
        }
        let mut v = vec![PathBuf::from("/dev/ttyS0")];
        let mut usb: Vec<PathBuf> = std::fs::read_dir("/dev").into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("ttyUSB") || n.starts_with("ttyACM"))).collect();
        usb.sort();
        v.extend(usb);
        v.retain(|p| p.exists());
        v
    }

    fn canbox_loop(port: String, generation: u64, s: Arc<Shared>, tx: Sender<Ev>) {
        while s.box_generation.load(SeqCst) == generation {
            let opened = box_ports(&port).into_iter().find_map(|p| open_tty(&p).ok().map(|f| (f, p)));
            let Some((mut f, p)) = opened else {
                status(&tx, "canbox", "absent", &format!("no canbox port to open ({}): the header's UART (pins 8, 10) or a USB serial adapter", if port == "auto" { "looked at ttyS0, ttyUSB, ttyACM" } else { &port }));
                let _ = tx.send(Ev::BoxPort(None));
                let end = Instant::now() + AGAIN;
                while Instant::now() < end && s.box_generation.load(SeqCst) == generation {
                    std::thread::sleep(Duration::from_millis(250));
                }
                continue;
            };
            let _ = tx.send(Ev::BoxPort(Some(p.display().to_string())));
            let mut buf = [0u8; 256];
            while s.box_generation.load(SeqCst) == generation {
                match f.read(&mut buf) {
                    Ok(0) => {}
                    Ok(n) => {
                        if tx.send(Ev::Box(buf[..n].to_vec())).is_err() {
                            return;
                        }
                    }
                    Err(e) => {
                        status(&tx, "canbox", "absent", &format!("{}: {e}", p.display()));
                        break;
                    }
                }
            }
        }
    }

    /// vehnet 5: the logging mode: every whole frame, raw, to the media partition, for a day at most (64 MiB).
    struct BoxLog {
        out: std::io::BufWriter<std::fs::File>,
        path: PathBuf,
        start: Instant,
        frames: u64,
        bytes: u64,
    }

    const BOX_LOG_FOR: Duration = Duration::from_secs(24 * 3600);
    const BOX_LOG_MAX: u64 = 64 << 20;

    /// Detect: the CAN interfaces the kernel has, by name, and whether each is up; reads alone. The sensor bus's and the
    /// canbox's answers follow from the main loop.
    fn detect(tx: &Sender<Ev>) {
        let names: Vec<String> = std::fs::read_dir("/sys/class/net").into_iter().flatten().flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| ["can", "vcan", "slcan"].iter().any(|p| n.starts_with(p))).collect();
        let found: Vec<String> = names.iter().filter_map(|n| sock::sysfs(n).map(|(up, ..)| format!("{n} ({})", if up { "up" } else { "down" }))).collect();
        if found.is_empty() {
            status(tx, "can", "none", "no CAN interface: the dual CAN HAT's overlays (mcp2515-can0, -can1) aren't loaded, or no HAT");
        } else {
            status(tx, "can", "found", &found.join(", "));
        }
    }

    /// The DBC files and their mappings: root's copy of the maintainer's (`DBC_DIR`; on a bench, `<socket dir>/dbc`) and the
    /// image's, at most 16
    /// files of 1 MiB each; the invented test car's for the simulator.
    fn decoder(dir: &Path, sim: bool, climate: Option<&climate::Unit>) -> Decoder {
        let (mut dbcs, mut maps): (Vec<(Option<String>, String)>, Vec<String>) = (Vec::new(), Vec::new());
        for (name, t) in dbc_files(dir) {
            if name.ends_with(".dbc") {
                dbcs.push((dbc::iface_of(&name), t));
            } else if name.ends_with(".map") {
                maps.push(t);
            }
        }
        if sim {
            dbcs.push((Some(sim::CAR.into()), dbc::SIM_DBC.into()));
            maps.push(dbc::SIM_MAP.into());
        }
        // The Climate profile's `show` lines are an ordinary mapping; the example's DBC is added for the simulator's.
        if let Some(u) = climate {
            maps.push(u.profile.map_text());
            if sim {
                dbcs.push((Some(sim::CAR.into()), dbc::CLIMATE_DBC.into()));
            }
        }
        let d: Vec<(Option<String>, &str)> = dbcs.iter().map(|(i, t)| (i.clone(), t.as_str())).collect();
        let m: Vec<&str> = maps.iter().map(String::as_str).collect();
        Decoder::new(&d, &m)
    }

    /// The directories the maintainer's files live in: root's copy (`DBC_DIR`; on a bench `<socket dir>/dbc`), then the
    /// image's.
    fn dbc_dirs(dir: &Path) -> [PathBuf; 2] {
        let own = if dir == Path::new(SOCKET).parent().unwrap_or(Path::new("/")) { PathBuf::from(DBC_DIR) } else { dir.join("dbc") };
        [own, PathBuf::from("/usr/share/oneauto/dbc")]
    }

    /// Every `.dbc`, `.map` and `.profile` file there, at most 16 a directory, each read up to `dbc::MAX_FILE`.
    fn dbc_files(dir: &Path) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for d in dbc_dirs(dir) {
            for e in std::fs::read_dir(&d).into_iter().flatten().flatten().take(16) {
                let Ok(name) = e.file_name().into_string() else { continue };
                let Ok(f) = std::fs::File::open(e.path()) else { continue };
                let mut b = Vec::new();
                // Lossy: a multibyte character cut by the limit must not drop the file.
                if f.take(dbc::MAX_FILE as u64).read_to_end(&mut b).is_ok() {
                    out.push((name, String::from_utf8_lossy(&b).into_owned()));
                }
            }
        }
        out
    }

    /// The Climate profile `stem` (a `<stem>.profile` file; in the simulator `example` is the built-in one) with the DBCs'
    /// messages for its `send` lines.
    fn load_climate(dir: &Path, stem: &str, sim: bool) -> Option<climate::Unit> {
        let files = dbc_files(dir);
        let text = files.iter().find(|f| f.0 == format!("{stem}.profile")).map(|f| f.1.clone()).or_else(|| (sim && stem == "example").then(|| climate::EXAMPLE.to_string()))?;
        let mut dbcs: Vec<&str> = files.iter().filter(|f| f.0.ends_with(".dbc")).map(|f| f.1.as_str()).collect();
        if sim && stem == "example" {
            dbcs.push(dbc::CLIMATE_DBC);
        }
        Some(climate::Unit::new(stem, &text, &dbcs).0)
    }

    /// vehnet 3: a capture of the sniffed interface to the media partition, in candump's format.
    struct Capture {
        out: std::io::BufWriter<std::fs::File>,
        path: PathBuf,
        iface: String,
        frames: u64,
        bytes: u64,
    }

    /// A capture stops by itself at this size.
    const CAPTURE_MAX: u64 = 256 << 20;

    struct Run {
        /// vehnet 5: the canbox as OneAuto asked (profile, port, logging), the port it is on, and its log.
        box_cmd: Option<(Option<canbox::Profile>, String, bool)>,
        box_port: Option<String>,
        box_log: Option<BoxLog>,
        /// The simulated nodes' ear (OneAuto's frames for sim1).
        sim_bus: Option<Sender<Frame>>,
        capture: Option<Capture>,
        dir: PathBuf,
        engine: Engine,
        shared: Arc<Shared>,
        tx: Sender<Ev>,
        want: Vec<(String, Role, u32)>,
        sim: bool,
        /// Vehicle parts: the Climate profile OneAuto asked for (its stem, the loaded unit) and, in the simulator, the
        /// made-up unit that shows what it is told.
        climate: Option<(String, Option<climate::Unit>)>,
        loopback: climate::Loopback,
    }

    impl Run {
        /// A new `use`: every thread of the old one stops, and the new set starts.
        fn reconfigure(&mut self, ifaces: Vec<(String, Role, u32)>, sim: bool) {
            // C1 (security review 0.12.0): only root's interface may be the bus (able to send); any other OneAuto calls
            // the bus runs as the car's, listen-only, with no way to send.
            let marked = oneauto_can::mark::read(std::path::Path::new(oneauto_can::mark::MARK));
            let (ifaces, refused) = oneauto_can::mark::enforce(ifaces, marked.as_deref());
            for name in &refused {
                let why = format!("refused as the sensor bus: only {} may send (oneauto-canbus.txt on the card's boot partition); listen-only", marked.as_deref().unwrap_or("no interface"));
                log(&format!("{name}: {why}"));
                status(&self.tx, name, "error", &why);
            }
            if ifaces == self.want && sim == self.sim {
                return;
            }
            let generation = self.shared.generation.fetch_add(1, SeqCst) + 1;
            (self.want, self.sim) = (ifaces, sim);
            // The built-in `example` profile exists only in the simulator: reload the selected one when that changes.
            self.climate = self.climate.take().map(|(n, _)| {
                let u = load_climate(&self.dir, &n, sim);
                (n, u)
            });
            let mut all = self.want.clone();
            if sim {
                all.push((sim::CAR.into(), Role::Car, 500_000));
                all.push((sim::BUS.into(), Role::Bus, 500_000));
            }
            self.engine.configure(&all);
            self.engine.decoder = decoder(&self.dir, sim, self.climate.as_ref().and_then(|c| c.1.as_ref()));
            self.climate_status();
            let (state, text) = if self.engine.decoder.is_empty() { ("absent", format!("nothing decoded: put a DBC and its .map in dbc/ on the data partition ({})", self.engine.decoder.summary)) } else { ("data", self.engine.decoder.summary.clone()) };
            status(&self.tx, "dbc", state, &text);
            for (name, role, _) in self.want.clone() {
                let (s, tx) = (self.shared.clone(), self.tx.clone());
                let _ = std::thread::Builder::new().name(name.clone()).spawn(move || iface_loop(name, role, generation, s, tx));
            }
            self.sim_bus = None;
            if sim {
                let (s, tx) = (self.shared.clone(), self.tx.clone());
                let (host_tx, host) = channel();
                self.sim_bus = Some(host_tx);
                let _ = std::thread::Builder::new().name("sim".into()).spawn(move || sim_loop(generation, s, tx, host));
            }
            log(&format!("running {} interface(s){}", self.want.len(), if sim { " and the simulator" } else { "" }));
            // The canbox follows the simulator: simulated with it, the real port without.
            if let Some((p, port, l)) = self.box_cmd.take() {
                self.canbox(p, port, l);
            }
        }

        /// vehnet 5: the canbox with this profile (none: off) on this port, its log on or off.
        fn canbox(&mut self, profile: Option<canbox::Profile>, port: String, log_on: bool) {
            let same = self.box_cmd.as_ref().is_some_and(|c| c.0 == profile && c.1 == port);
            self.box_cmd = Some((profile, port.clone(), log_on));
            if !same {
                self.engine.set_canbox(profile);
                let generation = self.shared.box_generation.fetch_add(1, SeqCst) + 1;
                let simulated = match (profile, self.sim) {
                    (Some(canbox::Profile::Raise), true) => 1,
                    (Some(canbox::Profile::HiWorld), true) => 2,
                    _ => 0,
                };
                self.shared.sim_box.store(simulated, SeqCst);
                self.box_port = (simulated != 0).then(|| "the simulator".to_string());
                match profile {
                    None => status(&self.tx, "canbox", "off", ""),
                    Some(_) if simulated != 0 => {}
                    Some(_) => {
                        let (s, tx) = (self.shared.clone(), self.tx.clone());
                        let _ = std::thread::Builder::new().name("canbox".into()).spawn(move || canbox_loop(port, generation, s, tx));
                    }
                }
            }
            match (log_on && profile.is_some(), self.box_log.is_some()) {
                (true, false) => {
                    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
                    let path = Path::new(MEDIA).join(format!("canbox-{unix}.log"));
                    match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                        Ok(f) => {
                            let mut out = std::io::BufWriter::new(f);
                            let _ = writeln!(out, "# canbox {} raw frames from {unix} (seconds, type, data)", profile.map_or("", |p| p.name()));
                            self.box_log = Some(BoxLog { out, path, start: Instant::now(), frames: 0, bytes: 0 });
                        }
                        Err(e) => status(&self.tx, "canbox", "error", &format!("no log: {}: {e} (is the media partition there?)", path.display())),
                    }
                }
                (false, true) => self.stop_box_log(),
                _ => {}
            }
        }

        fn stop_box_log(&mut self) {
            if let Some(mut l) = self.box_log.take() {
                let _ = l.out.flush();
                log(&format!("canbox log {}: {} frames", l.path.display(), l.frames));
            }
        }

        /// The canbox's state once a second: where, how many frames, and the log.
        fn canbox_status(&mut self) {
            let (Some(p), Some(port)) = (self.engine.canbox.as_ref().map(|c| c.profile), self.box_port.clone()) else { return };
            let bad = self.engine.canbox.as_ref().map_or(0, |c| c.bad);
            let mut text = format!("{} on {port}: {} frames, {bad} refused", p.name(), self.engine.box_frames);
            if let Some(l) = self.box_log.as_ref() {
                let left = BOX_LOG_FOR.saturating_sub(l.start.elapsed()).as_secs();
                text.push_str(&format!("; logging to {} ({} h {} min left)", l.path.display(), left / 3600, left / 60 % 60));
            }
            status(&self.tx, "canbox", "data", &text);
            if self.box_log.as_ref().is_some_and(|l| l.start.elapsed() >= BOX_LOG_FOR || l.bytes >= BOX_LOG_MAX) {
                self.stop_box_log();
            }
        }

        fn capture(&mut self, on: bool) {
            if let Some(mut c) = self.capture.take() {
                let _ = c.out.flush();
                status(&self.tx, "capture", "off", &format!("{}: {} frames", c.path.display(), c.frames));
            }
            let Some(iface) = self.engine.sniffer.iface.clone().filter(|_| on) else { return };
            let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let path = Path::new(MEDIA).join(format!("capture-{unix}-{iface}.log"));
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(f) => {
                    status(&self.tx, "capture", "on", &path.display().to_string());
                    self.capture = Some(Capture { out: std::io::BufWriter::new(f), path, iface, frames: 0, bytes: 0 });
                }
                Err(e) => status(&self.tx, "capture", "error", &format!("{}: {e} (is the media partition there?)", path.display())),
            }
        }

        /// A frame for the capture, if it is the captured interface's.
        fn captured(&mut self, iface: &str, f: &Frame) {
            let Some(c) = self.capture.as_mut().filter(|c| c.iface == iface) else { return };
            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
            let line = format!("{}\n", oneauto_can::frame::log_line(t, iface, f));
            c.frames += 1;
            c.bytes += line.len() as u64;
            if c.out.write_all(line.as_bytes()).is_err() || c.bytes >= CAPTURE_MAX {
                self.capture(false);
            }
        }

        fn command(&mut self, c: Cmd) {
            match c {
                Cmd::Use { ifaces, sim } => self.reconfigure(ifaces, sim),
                Cmd::Sniff(i) => {
                    if self.capture.is_some() {
                        self.capture(false);
                    }
                    let l = self.engine.sniff(i);
                    let _ = self.tx.send(Ev::Line(l));
                }
                Cmd::Mark => self.engine.sniffer.mark(Instant::now()),
                Cmd::Capture(on) => self.capture(on),
                Cmd::Canbox { profile, port, log } => self.canbox(canbox::Profile::from_word(&profile), port, log),
                Cmd::Detect => {
                    detect(&self.tx);
                    let _ = self.tx.send(Ev::Line(self.engine.bus_found()));
                    let ports: Vec<String> = box_ports("auto").iter().map(|p| p.display().to_string()).collect();
                    match (&self.box_port, self.engine.box_frames) {
                        (Some(port), n) if n > 0 => status(&self.tx, "canbox", "found", &format!("frames on {port}")),
                        _ if ports.is_empty() => status(&self.tx, "canbox", "none", "no serial port for a canbox (the header's UART or a USB serial adapter)"),
                        _ => status(&self.tx, "canbox", "none", &format!("no frames from a canbox yet; ports here: {} (add it with its profile)", ports.join(", "))),
                    }
                    status(&self.tx, "detect", "data", "");
                }
                Cmd::Announce => self.engine.announce(),
                Cmd::Climate(stem) => {
                    self.climate = stem.map(|n| {
                        let u = load_climate(&self.dir, &n, self.sim);
                        (n, u)
                    });
                    self.loopback = Default::default();
                    self.engine.decoder = decoder(&self.dir, self.sim, self.climate.as_ref().and_then(|c| c.1.as_ref()));
                    self.climate_status();
                }
                Cmd::ClimSet(role, v) => self.climate_set(role, v),
            }
        }

        /// The interface frames to the climate unit may go to: the sensor bus (the one root marked), or the simulator's.
        fn bus(&self) -> Option<String> {
            self.want.iter().find(|w| w.1 == Role::Bus).map(|w| w.0.clone()).or_else(|| self.sim.then(|| sim::BUS.to_string()))
        }

        fn climate_status(&self) {
            match &self.climate {
                None => status(&self.tx, "climate", "off", ""),
                Some((n, None)) => status(&self.tx, "climate", "absent", &format!("no {n}.profile in the DBC directory (the data partition's dbc/)")),
                Some((_, Some(u))) => {
                    let (state, text) = u.status(self.bus().as_deref());
                    status(&self.tx, "climate", state, &text);
                }
            }
        }

        fn climate_set(&mut self, role: climate::Role, v: f64) {
            let Some((_, Some(u))) = &self.climate else { return status(&self.tx, "climate-send", "error", "no Climate profile is loaded") };
            let bus = self.bus();
            let now = Instant::now();
            // What the unit shows: the simulator's own state, or what the car's frames last said.
            let seen = |r: climate::Role| if bus.as_deref() == Some(sim::BUS) { self.loopback.value(r) } else { self.engine.seen(r.chan(), now) };
            match u.send(role, v, bus.as_deref(), &seen) {
                Err(e) => status(&self.tx, "climate-send", "error", &e),
                Ok((iface, f)) if iface == sim::BUS => {
                    // The simulator: its unit shows the change a moment later (the loopback's values go out each second).
                    let _ = f;
                    let p = u.profile.clone();
                    self.loopback.apply(&p, role, v);
                    status(&self.tx, "climate-send", "sent", &format!("{} to {v} (simulated unit)", role.word()));
                }
                Ok((iface, f)) => match self.shared.talkers.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|t| t.0 == iface) {
                    Some(t) => match t.1.send(&f) {
                        Ok(()) => status(&self.tx, "climate-send", "sent", &format!("{} to {v} on {iface}", role.word())),
                        Err(e) => status(&self.tx, "climate-send", "error", &format!("{iface}: {e}")),
                    },
                    None => status(&self.tx, "climate-send", "error", &format!("{iface} is not up")),
                },
            }
        }
    }

    #[cfg(test)]
    #[allow(clippy::items_after_test_module)]
    mod tests {
        use super::*;

        #[test]
        fn the_example_profile_exists_only_in_the_simulator_and_is_reloaded_with_it() {
            let d = std::env::temp_dir().join(format!("oneauto-can-clim-{}", std::process::id()));
            std::fs::create_dir_all(d.join("dbc")).unwrap();
            assert!(load_climate(&d, "example", false).is_none());
            assert!(load_climate(&d, "example", true).is_some());
            // A multibyte character on the 1 MiB cut keeps the file.
            let mut t = "x".repeat(dbc::MAX_FILE - 1);
            t.push('\u{e9}');
            std::fs::write(d.join("dbc/big.dbc"), &t).unwrap();
            let files = dbc_files(&d);
            assert!(files.iter().any(|f| f.0 == "big.dbc" && f.1.len() >= dbc::MAX_FILE - 1), "kept, lossy");
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    pub fn main() -> ExitCode {
        let path = PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| SOCKET.into()));
        if let Err(e) = oneauto_data::sandbox::install_sockets(&[libc::AF_UNIX as u32, libc::AF_CAN as u32]) {
            log(&format!("no system-call filter: {e}"));
        }
        let _ = std::fs::remove_file(&path);
        let listener = match UnixListener::bind(&path) {
            Ok(l) => l,
            Err(e) => {
                log(&format!("{}: {e}", path.display()));
                return ExitCode::FAILURE;
            }
        };
        // Its directory (root's can:oneauto 0750) keeps others out.
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666));
        let (tx, rx) = channel::<Ev>();
        let conn_tx = tx.clone();
        std::thread::spawn(move || {
            for c in listener.incoming().flatten() {
                if conn_tx.send(Ev::Conn(c)).is_err() {
                    return;
                }
            }
        });
        let dir = path.parent().unwrap_or(Path::new("/")).to_path_buf();
        let mut run = Run { box_cmd: None, box_port: None, box_log: None, sim_bus: None, capture: None, dir, engine: Engine::new(), shared: Arc::new(Shared::default()), tx: tx.clone(), want: Vec::new(), sim: false, climate: None, loopback: Default::default() };
        log(&format!("ready at {}", path.display()));
        let mut out: Option<UnixStream> = None;
        // Each part's last state, sent first to each new connection.
        let mut last: Vec<Line> = Vec::new();
        let mut kernel_at = Instant::now();
        let mut climate_at = Instant::now();
        loop {
            let ev = match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(e) => Some(e),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                Err(_) => return ExitCode::FAILURE,
            };
            let now = Instant::now();
            let mut lines = Vec::new();
            match ev {
                Some(Ev::Frame(i, f)) => {
                    run.captured(&i, &f);
                    lines = run.engine.frame(&i, &f, now);
                }
                Some(Ev::Err(i, class, ctrl)) => run.engine.error(&i, class, ctrl),
                Some(Ev::Box(b)) => {
                    let (l, frames) = run.engine.canbox_bytes(&b);
                    lines = l;
                    if let Some(g) = run.box_log.as_mut() {
                        for f in &frames {
                            let line = format!("{}\n", canbox::log_line(g.start.elapsed().as_secs_f64(), f));
                            g.frames += 1;
                            g.bytes += line.len() as u64;
                            if g.out.write_all(line.as_bytes()).is_err() {
                                g.bytes = BOX_LOG_MAX;
                            }
                        }
                    }
                }
                Some(Ev::BoxPort(p)) => run.box_port = p,
                Some(Ev::Line(l)) => lines.push(l),
                Some(Ev::Cmd(c)) => run.command(c),
                Some(Ev::Gone) => {
                    // OneAuto gone: everything stops, the sniffer and a capture too.
                    run.capture(false);
                    lines.push(run.engine.sniff(None));
                    run.canbox(None, "auto".into(), false);
                    run.box_cmd = None;
                    run.reconfigure(Vec::new(), false);
                }
                Some(Ev::Conn(c)) => {
                    let _ = c.set_write_timeout(Some(Duration::from_secs(1)));
                    if let Ok(r) = c.try_clone() {
                        let tx = tx.clone();
                        std::thread::spawn(move || {
                            for l in BufReader::new(r.take(1 << 20)).split(b'\n').map_while(Result::ok).filter(|l| l.len() <= LINE) {
                                if let Some(c) = std::str::from_utf8(&l).ok().and_then(Cmd::decode)
                                    && tx.send(Ev::Cmd(c)).is_err()
                                {
                                    return;
                                }
                            }
                            let _ = tx.send(Ev::Gone);
                        });
                    }
                    out = Some(c);
                    lines.extend(last.iter().cloned());
                    lines.extend(run.engine.snapshot());
                }
                None => {}
            }
            if now.saturating_duration_since(kernel_at) >= Duration::from_secs(1) {
                kernel_at = now;
                run.canbox_status();
                for (name, ..) in &run.want {
                    if let Some((up, _, re, te)) = sock::sysfs(name) {
                        run.engine.kernel(name, up, re, te);
                    }
                }
            }
            lines.extend(run.engine.tick(now));
            if run.sim && run.climate.as_ref().is_some_and(|c| c.1.is_some()) && now.saturating_duration_since(climate_at) >= Duration::from_secs(1) {
                climate_at = now;
                lines.extend(run.loopback.values().map(|(chan, v)| Line::Value { src: oneauto_can::proto::Src::Can, chan, v }));
            }
            // vehnet 4: the announce requests the sensor bus allows, on its own socket (a Talker) or to the simulator.
            for (iface, f) in run.engine.outbox() {
                if iface == sim::BUS {
                    let _ = run.sim_bus.as_ref().map(|s| s.send(f));
                } else if let Some(t) = run.shared.talkers.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|t| t.0 == iface) {
                    let _ = t.1.send(&f);
                }
            }
            for l in lines {
                if let Line::Status { what, state, .. } = &l
                    && !["found", "none"].contains(&state.as_str())
                {
                    last.retain(|x| !matches!(x, Line::Status { what: w, .. } if w == what));
                    last.push(l.clone());
                }
                if let Some(o) = out.as_mut()
                    && o.write_all(format!("{}\n", l.encode()).as_bytes()).is_err()
                {
                    out = None;
                }
            }
        }
    }
}
