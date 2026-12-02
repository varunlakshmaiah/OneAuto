// SPDX-License-Identifier: GPL-3.0-or-later
//! The vehicle module (tier 3): nothing runs before the screen opens and ui-up, the polling thread's priority, a pty
//! standing in for a USB serial ELM327 (with hot-plug both ways), and a Bluetooth adapter found through a fake BlueZ.
//! S-H2: both reach the adapter through an OBD broker (oneauto_obd::broker's server, here in the test).
#![cfg(target_os = "linux")]

#[path = "../../aa-wireless/tests/common/mod.rs"]
mod common;

use std::io::{Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oneauto::vehicle::bluez::{Bluetooth, SPP_UUID, adapters};
use oneauto::vehicle::{NICE, Vehicle, VehicleConfig, lower_priority};
use oneauto_obd::Link;
use oneauto_obd::broker::{BrokerLink, Opener, Server, usb_ports};
use oneauto_obd::transport::{FdLink, open};
use oneauto_obd::elm::Elm;
use oneauto_obd::pid::Ch;
use oneauto_obd::run::{Files, Timing};
use oneauto_obd::sim::SimLink;
use oneauto_obd::telemetry::{Source, Status, Telemetry};

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("oneauto-vehicle-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn until(what: &str, mut ok: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !ok() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn config(dir: &Path) -> VehicleConfig {
    let ms = Duration::from_millis;
    VehicleConfig {
        dev: dir.join("dev"),
        bus: Some(format!("unix:path={}/no-bus", dir.display())),
        files: Files { trip: Some(dir.join("trip.txt")), log_dir: Some(dir.join("logs")), dids: Vec::new() },
        timing: Timing { rescan: ms(20), car_retry: ms(50), no_answer: ms(500), persist: ms(50), log_every: ms(20) },
        bluetooth_every: ms(50),
        socket: dir.join("obd.sock"),
        request: dir.join("no-power-helper"),
    }
}

/// The broker's adapters in the test: the dev directory's ports, and for a Bluetooth address one end of a socket pair.
struct TestOpen {
    dev: PathBuf,
    asked: Arc<Mutex<Vec<String>>>,
    peer: Arc<Mutex<Option<UnixStream>>>,
}

impl Opener for TestOpen {
    fn ports(&mut self) -> Vec<String> {
        usb_ports(&self.dev)
    }
    fn usb(&mut self, port: &str, baud: u32) -> std::io::Result<Box<dyn Link>> {
        Ok(Box::new(open(&self.dev.join(port), baud)?))
    }
    fn bluetooth(&mut self, address: &str) -> std::io::Result<Box<dyn Link>> {
        self.asked.lock().unwrap().push(address.into());
        let (ours, theirs) = UnixStream::pair().unwrap();
        *self.peer.lock().unwrap() = Some(theirs);
        Ok(Box::new(FdLink::new(OwnedFd::from(ours))?))
    }
}

/// An OBD broker at `socket`, serving connections one at a time, as oneauto-obd does.
fn broker(socket: &Path, open: TestOpen) {
    let l = UnixListener::bind(socket).unwrap();
    std::thread::spawn(move || {
        let mut s = Server::new(open, Box::new(|| "0123456789abcdef".into()));
        for c in l.incoming().flatten() {
            let mut c = c;
            let _ = s.serve(&mut c);
        }
    });
}

fn read<R>(v: &Vehicle, f: impl FnOnce(&Telemetry) -> R) -> R {
    v.shared().read(f)
}

/// The tier 3 rule: no thread until the screen opens (or connect-at-start), and none before ui-up either way.
#[test]
fn nothing_runs_before_the_screen_opens_and_ui_up() {
    let dir = tmp("lazy");
    let v = Vehicle::new(config(&dir));
    v.send(oneauto_obd::run::Command::Log(true)); // dropped: nothing runs
    assert!(!v.running());
    v.open();
    std::thread::sleep(Duration::from_millis(100));
    assert!(!v.running(), "opened before ui-up");
    assert_eq!(v.shared().version(), 0, "nothing was written");
    v.ui_up(false);
    assert!(v.running());
    until("simulated data", || read(&v, |t| t.source == Source::Simulated && t.status == Status::Live));
    assert!(!dir.join("logs").exists(), "the log command sent before the start was not kept");

    let v = Vehicle::new(config(&tmp("lazy2")));
    v.ui_up(false);
    std::thread::sleep(Duration::from_millis(100));
    assert!(!v.running(), "ui-up alone, connect-at-start off");
    assert_eq!(v.shared().version(), 0);
    v.open();
    assert!(v.running());

    let v = Vehicle::new(config(&tmp("lazy3")));
    v.ui_up(true);
    assert!(v.running(), "connect at start");
}

#[test]
fn polling_thread_runs_at_the_lowest_priority() {
    // The test's own nice: 0 on the Mac, 19 under the server's `nice -n 19` (tools/ci.sh's ONEAUTO_NICE).
    let before = rustix::process::getpriority_process(Some(rustix::thread::gettid())).unwrap();
    let nice = std::thread::spawn(|| {
        lower_priority();
        rustix::process::getpriority_process(Some(rustix::thread::gettid())).unwrap()
    });
    assert_eq!(nice.join().unwrap(), NICE);
    assert_eq!(rustix::process::getpriority_process(Some(rustix::thread::gettid())).unwrap(), before, "only that thread");
}

#[test]
fn usb_serial_ports_only() {
    let d = tmp("ports");
    for n in ["ttyUSB1", "ttyUSB0", "ttyACM0", "ttyS0", "ttyUSB", "ttyAMA0", "ttyUSBx", "tty1", "video10"] {
        std::fs::write(d.join(n), "").unwrap();
    }
    assert_eq!(usb_ports(&d), ["ttyACM0", "ttyUSB0", "ttyUSB1"]);
    assert!(usb_ports(&d.join("missing")).is_empty());
}

/// A pty's master side played by the simulator: the adapter at the far end of a serial port.
struct Pty {
    slave: PathBuf,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Pty {
    fn new() -> Pty {
        use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
        let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        grantpt(&master).unwrap();
        unlockpt(&master).unwrap();
        let slave = PathBuf::from(ptsname(&master, Vec::new()).unwrap().into_string().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let thread = std::thread::spawn(move || adapter(master, &s));
        Pty { slave, stop, thread: Some(thread) }
    }

    /// Pulls the plug: the master closes.
    fn unplug(&mut self) {
        self.stop.store(true, Relaxed);
        self.thread.take().unwrap().join().unwrap();
    }
}

fn adapter(master: OwnedFd, stop: &AtomicBool) {
    let start = Instant::now();
    let mut sim = SimLink::with_clock(Box::new(move || 60.0 + start.elapsed().as_secs_f64()));
    let mut buf = [0u8; 256];
    while !stop.load(Relaxed) {
        let mut fds = [rustix::event::PollFd::new(&master, rustix::event::PollFlags::IN)];
        let ts = rustix::event::Timespec { tv_sec: 0, tv_nsec: 10_000_000 };
        if rustix::event::poll(&mut fds, Some(&ts)).unwrap_or(0) == 0 {
            continue;
        }
        let Ok(n) = rustix::io::read(master.as_fd(), &mut buf) else { continue };
        sim.send(&buf[..n]).unwrap();
        while let Ok(n @ 1..) = sim.recv(&mut buf, Duration::ZERO) {
            let _ = rustix::io::write(master.as_fd(), &buf[..n]);
        }
    }
}

#[test]
fn serial_port_link_to_an_adapter() {
    let mut pty = Pty::new();
    let mut elm = Elm::connect(open(&pty.slave, 38400).unwrap()).unwrap();
    assert_eq!(elm.version(), "ELM327 v1.5");
    elm.discover().unwrap();
    assert_eq!(elm.pid(0x0D).unwrap(), [60]);
    pty.unplug();
    let mut link = elm.into_link();
    let mut buf = [0u8; 16];
    assert!(link.send(b"010C\r").is_err() || link.recv(&mut buf, Duration::from_secs(1)).is_err(), "a closed port is an error, not silence");
}

/// The whole module: simulated with no adapter, a USB adapter plugged in, then pulled out again.
#[test]
fn usb_adapter_hot_plug() {
    let dir = tmp("hotplug");
    std::fs::create_dir_all(dir.join("dev")).unwrap();
    broker(&dir.join("obd.sock"), TestOpen { dev: dir.join("dev"), asked: Arc::default(), peer: Arc::default() });
    let v = Vehicle::new(config(&dir));
    v.ui_up(true);
    until("simulated", || read(&v, |t| t.source == Source::Simulated && t.status == Status::Live));
    let mut pty = Pty::new();
    std::os::unix::fs::symlink(&pty.slave, dir.join("dev/ttyUSB0")).unwrap();
    until("USB", || read(&v, |t| t.source == Source::Usb("ttyUSB0".into()) && t.status == Status::Live && t.fresh(Ch::Speed, Instant::now())));
    assert_eq!(read(&v, |t| t.get(Ch::Speed).value), Some(60.0));
    until("some distance", || read(&v, |t| t.trip.distance_km > 0.0));
    pty.unplug();
    std::fs::remove_file(dir.join("dev/ttyUSB0")).unwrap();
    until("simulated again", || read(&v, |t| t.source == Source::Simulated && t.status == Status::Live));
    until("the USB trip kept", || oneauto_obd::store::load_trip(&dir.join("trip.txt")).distance_km > 0.0);
}

use common::{R, bus, dev_path, fake_bluez, tmpdir};

const PHONE: &str = "AA:AA:AA:AA:AA:01";
const DONGLE: &str = "11:22:33:44:55:66";
const LONELY: &str = "77:88:99:AA:BB:CC";

/// A BlueZ device with its UUIDs. S-H2: OneAuto only finds an adapter through BlueZ; a page (ConnectProfile) would
/// hand OneAuto the socket, so none may come.
struct Dev {
    address: String,
    paired: bool,
    uuids: Vec<String>,
    pages: Arc<Mutex<Vec<String>>>,
}

#[zbus::interface(name = "org.bluez.Device1")]
impl Dev {
    #[zbus(property)]
    fn address(&self) -> String {
        self.address.clone()
    }
    #[zbus(property)]
    fn paired(&self) -> bool {
        self.paired
    }
    #[zbus(property, name = "UUIDs")]
    fn uuids(&self) -> Vec<String> {
        self.uuids.clone()
    }
    fn connect_profile(&self, _uuid: String) {
        self.pages.lock().unwrap().push(self.address.clone());
    }
}

struct Fake {
    _bus: common::Bus,
    addr: String,
    _fake: zbus::blocking::Connection,
    _rec: R,
    pages: Arc<Mutex<Vec<String>>>,
}

/// The fake BlueZ with a phone (an HFP audio gateway that also lists SPP), a bonded dongle, and an unbonded one.
fn fake(with_dongle: bool) -> Fake {
    let dir = tmpdir("obd");
    let b = bus(&dir);
    let rec = R::default();
    let fake = fake_bluez(&b.addr, &rec, true, false);
    let pages = Arc::default();
    let mut devices = vec![(PHONE, vec![aa_wireless::bluez::HFP_AG_UUID, SPP_UUID], true), (LONELY, vec![SPP_UUID], false)];
    if with_dongle {
        devices.push((DONGLE, vec!["00001101-0000-1000-8000-00805F9B34FB"], true)); // as some stacks write it
    }
    for (address, uuids, paired) in devices {
        let d = Dev { address: address.into(), paired, uuids: uuids.into_iter().map(String::from).collect(), pages: Arc::clone(&pages) };
        fake.object_server().at(dev_path(address), d).unwrap();
    }
    Fake { addr: b.addr.clone(), _bus: b, _fake: fake, _rec: rec, pages }
}

fn connected(bt: &mut Bluetooth) -> (String, BrokerLink) {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(c) = bt.poll() {
            return c;
        }
        assert!(Instant::now() < end, "no connection");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// S-H2: the bonded dongle is found through BlueZ and connected by the broker, which holds the link: BlueZ pages
/// nothing, OneAuto gets no socket, the dialogue's commands pass and anything else doesn't.
#[test]
fn bluetooth_adapter_through_the_broker() {
    let f = fake(true);
    let conn = zbus::blocking::connection::Builder::address(f.addr.as_str()).unwrap().build().unwrap();
    assert_eq!(adapters(&conn).unwrap(), [dev_path(DONGLE)], "bonded, SPP, not a phone");
    let dir = tmp("bt");
    let (asked, peer) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(None)));
    broker(&dir.join("obd.sock"), TestOpen { dev: dir.clone(), asked: Arc::clone(&asked), peer: Arc::clone(&peer) });
    let mut bt = Bluetooth::new(Some(f.addr.clone()), dir.join("obd.sock"), Duration::from_millis(50));
    let (name, mut link) = connected(&mut bt);
    assert_eq!(name, DONGLE);
    assert_eq!(*asked.lock().unwrap(), [DONGLE], "the broker connected only the dongle");
    assert!(f.pages.lock().unwrap().is_empty(), "no ConnectProfile: OneAuto never holds the adapter's socket");
    let mut peer = peer.lock().unwrap().take().unwrap();
    link.send(b"ATZ\r").unwrap();
    let mut got = [0u8; 4];
    peer.read_exact(&mut got).unwrap();
    assert_eq!(&got, b"ATZ\r");
    peer.write_all(b"ELM327 v2.1\r\r>").unwrap();
    let mut buf = [0u8; 64];
    let n = link.recv(&mut buf, Duration::from_secs(2)).unwrap();
    assert!(buf[..n].starts_with(b"ELM327"));
    // A header change: answered "?", and never on the link.
    link.send(b"ATSH7E0\r").unwrap();
    let n = link.recv(&mut buf, Duration::from_secs(2)).unwrap();
    assert_eq!(&buf[..n], b"?\r\r>");
    peer.set_nonblocking(true).unwrap();
    assert!(peer.read(&mut buf).is_err(), "the refused command reached the adapter");
    drop(peer);
    link.send(b"0100\r").unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    let closed = loop {
        match link.recv(&mut buf, Duration::from_millis(100)) {
            Err(_) => break true,
            Ok(_) if Instant::now() > end => break false,
            Ok(_) => {}
        }
    };
    assert!(closed, "a dropped link is an error");
}

/// No bonded adapter: the broker is asked for nothing (not the phone, not the unbonded dongle).
#[test]
fn bluetooth_asks_for_no_phone_and_no_stranger() {
    let f = fake(false);
    let dir = tmp("bt-none");
    let asked = Arc::new(Mutex::new(Vec::new()));
    broker(&dir.join("obd.sock"), TestOpen { dev: dir.clone(), asked: Arc::clone(&asked), peer: Arc::default() });
    let mut bt = Bluetooth::new(Some(f.addr.clone()), dir.join("obd.sock"), Duration::from_millis(30));
    let end = Instant::now() + Duration::from_millis(500);
    while Instant::now() < end {
        assert!(bt.poll().is_none(), "an adapter from nowhere");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(asked.lock().unwrap().is_empty() && f.pages.lock().unwrap().is_empty());
}
