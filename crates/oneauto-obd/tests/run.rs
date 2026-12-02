// SPDX-License-Identifier: GPL-3.0-or-later
//! The polling loop against fake adapters: the source order, hot-plug both ways, a port that is not an ELM327, a car
//! with the ignition off, the screen's commands, only standard requests on the bus, the trip file and the CSV log.

mod common;

use std::io;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use common::Script;
use oneauto_obd::Link;
use oneauto_obd::pid::Ch;
use oneauto_obd::run::{Adapters, BAUDS, Command, Files, Timing, run};
use oneauto_obd::sim::SimLink;
use oneauto_obd::store::load_trip;
use oneauto_obd::telemetry::{Logging, Shared, Source, Status};

/// Records each line sent, and fails like an unplugged adapter once `cut` is set.
struct Rec<L> {
    inner: L,
    sent: Arc<Mutex<Vec<String>>>,
    cut: Option<Arc<AtomicBool>>,
    line: Vec<u8>,
}

impl<L: Link> Link for Rec<L> {
    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.cut.as_ref().is_some_and(|c| c.load(Relaxed)) {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        for &b in bytes {
            if b == b'\r' {
                self.sent.lock().unwrap().push(String::from_utf8_lossy(&std::mem::take(&mut self.line)).into());
            } else {
                self.line.push(b);
            }
        }
        self.inner.send(bytes)
    }
    fn recv(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        if self.cut.as_ref().is_some_and(|c| c.load(Relaxed)) {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        self.inner.recv(buf, timeout)
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    /// An ELM327 on a car driving at 60 km/h.
    Elm,
    Gps,
    /// An ELM327 with the ignition off.
    CarOff,
}

#[derive(Clone, Default)]
struct World {
    usb: Arc<Mutex<Vec<(String, Kind)>>>,
    bt: Arc<Mutex<Option<Kind>>>,
    opens: Arc<Mutex<Vec<(String, u32)>>>,
    sent: Arc<Mutex<Vec<String>>>,
    cut: Arc<AtomicBool>,
}

fn driving() -> SimLink {
    let start = Instant::now();
    SimLink::with_clock(Box::new(move || 60.0 + start.elapsed().as_secs_f64()))
}

impl World {
    fn link(&self, kind: Kind) -> Box<dyn Link> {
        let rec = |inner: Box<dyn Link>| Box::new(Rec { inner, sent: self.sent.clone(), cut: Some(self.cut.clone()), line: Vec::new() });
        match kind {
            Kind::Elm => rec(Box::new(driving())),
            Kind::Gps => rec(Box::new(Script::new(|_| Some("$GPRMC,081836,A,3751.65,S,14507.36,E".into())))),
            Kind::CarOff => rec(Box::new(Script::table(&[("ATZ", "ELM327 v1.5"), ("0100", "SEARCHING...\nUNABLE TO CONNECT")]))),
        }
    }
    fn plug(&self, port: &str, kind: Kind) {
        self.usb.lock().unwrap().push((port.into(), kind));
    }
    fn unplug(&self, port: &str) {
        self.usb.lock().unwrap().retain(|(p, _)| p != port);
        self.cut.store(true, Relaxed);
    }
    fn opens(&self) -> usize {
        self.opens.lock().unwrap().len()
    }
}

impl Adapters for World {
    fn usb_ports(&mut self) -> Vec<String> {
        self.usb.lock().unwrap().iter().map(|(p, _)| p.clone()).collect()
    }
    fn open_usb(&mut self, port: &str, baud: u32) -> io::Result<Box<dyn Link>> {
        self.opens.lock().unwrap().push((port.into(), baud));
        let kind = self.usb.lock().unwrap().iter().find(|(p, _)| p == port).map(|(_, k)| *k).ok_or(io::ErrorKind::NotFound)?;
        self.cut.store(false, Relaxed);
        Ok(self.link(kind))
    }
    fn bluetooth(&mut self) -> Option<(String, Box<dyn Link>)> {
        let kind = self.bt.lock().unwrap().take()?;
        self.cut.store(false, Relaxed);
        Some(("AA:BB:CC:00:11:22".into(), self.link(kind)))
    }
    fn simulator(&mut self) -> Box<dyn Link> {
        Box::new(Rec { inner: SimLink::new(), sent: self.sent.clone(), cut: None, line: Vec::new() })
    }
}

fn timing() -> Timing {
    let ms = Duration::from_millis;
    Timing { rescan: ms(20), car_retry: ms(50), no_answer: ms(500), persist: ms(50), log_every: ms(20) }
}

struct Running {
    shared: Arc<Shared>,
    tx: Sender<Command>,
    thread: JoinHandle<()>,
}

fn start(world: &World, files: Files) -> Running {
    let shared = Arc::new(Shared::new());
    let (tx, rx) = mpsc::channel();
    let (mut w, s) = (world.clone(), shared.clone());
    let thread = std::thread::spawn(move || run(&mut w, &s, &rx, &files, &timing()));
    Running { shared, tx, thread }
}

impl Running {
    fn wait(&self, what: &str, ok: impl Fn(&oneauto_obd::telemetry::Telemetry) -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !self.shared.read(&ok) {
            assert!(Instant::now() < end, "timed out waiting for {what}: {:?} {:?}", self.shared.read(|t| t.source.clone()), self.shared.read(|t| t.status));
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    fn source(&self) -> Source {
        self.shared.read(|t| t.source.clone())
    }
    fn stop(self) {
        drop(self.tx);
        self.thread.join().unwrap();
    }
}

fn live(t: &oneauto_obd::telemetry::Telemetry) -> bool {
    t.status == Status::Live && t.fresh(Ch::Rpm, Instant::now()) && t.fresh(Ch::Speed, Instant::now())
}

#[test]
fn simulator_when_no_adapter() {
    let w = World::default();
    let r = start(&w, Files::default());
    r.wait("simulated data", |t| t.source == Source::Simulated && live(t));
    r.wait("a fuel estimate", |t| t.get(Ch::FuelRate).value.is_some() && t.get(Ch::FuelRate).estimate);
    assert_eq!(r.shared.read(|t| t.get(Ch::Boost).supported), Some(true));
    r.stop();
}

#[test]
fn usb_before_bluetooth_before_simulator() {
    let w = World::default();
    w.plug("ttyUSB0", Kind::Elm);
    *w.bt.lock().unwrap() = Some(Kind::Elm);
    let r = start(&w, Files::default());
    r.wait("USB", |t| t.source == Source::Usb("ttyUSB0".into()) && live(t));
    assert_eq!(w.opens.lock().unwrap()[0], ("ttyUSB0".to_string(), BAUDS[0]));
    r.stop();
    let w = World::default();
    *w.bt.lock().unwrap() = Some(Kind::Elm);
    let r = start(&w, Files::default());
    r.wait("Bluetooth", |t| t.source == Source::Bluetooth("AA:BB:CC:00:11:22".into()) && live(t));
    r.stop();
}

#[test]
fn hot_plug_in_and_out() {
    let w = World::default();
    let r = start(&w, Files::default());
    r.wait("simulated", |t| t.source == Source::Simulated && live(t));
    w.plug("ttyACM0", Kind::Elm);
    r.wait("USB plugged in", |t| t.source == Source::Usb("ttyACM0".into()) && live(t));
    w.unplug("ttyACM0");
    r.wait("back to simulated", |t| t.source == Source::Simulated && live(t));
    // A Bluetooth adapter BlueZ connects while simulating is taken at once.
    *w.bt.lock().unwrap() = Some(Kind::Elm);
    r.wait("Bluetooth", |t| matches!(t.source, Source::Bluetooth(_)) && live(t));
    w.plug("ttyUSB3", Kind::Elm);
    r.wait("USB over Bluetooth", |t| t.source == Source::Usb("ttyUSB3".into()));
    r.stop();
}

/// A GPS on a USB serial port: tried at each speed once, then left alone until it is unplugged and plugged in again.
#[test]
fn a_port_that_is_not_an_elm_is_probed_once() {
    let w = World::default();
    w.plug("ttyUSB0", Kind::Gps);
    let r = start(&w, Files::default());
    r.wait("simulated", |t| t.source == Source::Simulated && live(t));
    std::thread::sleep(Duration::from_millis(300)); // 15 rescans
    assert_eq!(w.opens(), BAUDS.len());
    w.unplug("ttyUSB0");
    std::thread::sleep(Duration::from_millis(100));
    w.plug("ttyUSB0", Kind::Gps);
    let end = Instant::now() + Duration::from_secs(5);
    while w.opens() < 2 * BAUDS.len() {
        assert!(Instant::now() < end, "not probed again");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(r.source(), Source::Simulated);
    r.stop();
}

/// An adapter on a parked car stays the source, saying the car does not answer; it is not swapped for the simulator.
#[test]
fn ignition_off_keeps_the_adapter() {
    let w = World::default();
    w.plug("ttyUSB0", Kind::CarOff);
    let r = start(&w, Files::default());
    r.wait("no car", |t| t.source == Source::Usb("ttyUSB0".into()) && t.status == Status::NoCar);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(r.shared.read(|t| (t.source.clone(), t.status)), (Source::Usb("ttyUSB0".into()), Status::NoCar));
    assert!(w.sent.lock().unwrap().iter().filter(|c| *c == "0100").count() >= 3, "asked again every car_retry");
    r.tx.send(Command::ReadCodes).unwrap();
    r.wait("a note", |t| t.codes.note == "The car is not answering");
    r.stop();
}

/// Mode 04 goes out only for the ClearCodes command; and everything sent is a standard request: modes 01, 03, 07 and
/// 04 and the setup's AT commands. Never mode 08, a header (ATSH), a CAN filter or monitor (ATCRA, ATMA), or a bare CR.
#[test]
fn codes_clear_on_request_only_and_only_standard_requests() {
    let w = World::default();
    let r = start(&w, Files::default());
    r.wait("codes read on connect", |t| t.codes.read && t.codes.stored == ["P0401"]);
    std::thread::sleep(Duration::from_millis(300));
    assert!(!w.sent.lock().unwrap().iter().any(|c| c == "04"), "nothing cleared unasked");
    r.tx.send(Command::ClearCodes).unwrap();
    r.wait("cleared", |t| t.codes.stored.is_empty() && t.codes.note == "Codes cleared");
    r.tx.send(Command::ReadCodes).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    r.stop();
    let sent = w.sent.lock().unwrap();
    assert_eq!(sent.iter().filter(|c| *c == "04").count(), 1);
    const AT: [&str; 10] = ["ATZ", "ATI", "ATE0", "ATL0", "ATH1", "ATAT1", "ATST32", "ATSP0", "ATDPN", "ATRV"];
    for c in sent.iter() {
        let mode01 = c.len() == 4 && c.starts_with("01") && c[2..].chars().all(|h| h.is_ascii_hexdigit());
        // vehnet 6: and the stored code's freeze frame (mode 02, frame 0).
        let mode02 = c.len() == 6 && c.starts_with("02") && c.ends_with("00") && c[2..4].chars().all(|h| h.is_ascii_hexdigit());
        assert!(AT.contains(&c.as_str()) || mode01 || mode02 || ["03", "07", "04"].contains(&c.as_str()), "{c:?} is not a standard request");
    }
    assert!(sent.iter().any(|c| c == "010C") && sent.iter().any(|c| c == "07") && sent.iter().any(|c| c == "020200"));
}

#[test]
fn trip_kept_for_a_real_adapter_only() {
    let dir = std::env::temp_dir().join(format!("oneauto-obd-run-trip-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("trip.txt");
    let files = || Files { trip: Some(path.clone()), log_dir: None, dids: Vec::new() };
    let w = World::default();
    w.plug("ttyUSB0", Kind::Elm);
    let r = start(&w, files());
    r.wait("driving", |t| t.trip.distance_km > 0.002);
    let end = Instant::now() + Duration::from_secs(5);
    while load_trip(&path).distance_km == 0.0 {
        assert!(Instant::now() < end, "the trip was not written");
        std::thread::sleep(Duration::from_millis(10));
    }
    r.stop();
    let kept = load_trip(&path);
    assert!(kept.distance_km > 0.002);
    // The next start carries on from it; the simulator's driving never reaches the file.
    let r = start(&World::default(), files());
    r.wait("simulated", |t| t.source == Source::Simulated && live(t));
    assert!(r.shared.read(|t| t.trip.distance_km) < kept.distance_km, "the simulator's trip is its own");
    std::thread::sleep(Duration::from_millis(200));
    r.stop();
    assert_eq!(load_trip(&path), kept);
    // Parked: the kept trip, until the user resets it.
    let w = World::default();
    w.plug("ttyUSB0", Kind::CarOff);
    let r = start(&w, files());
    r.wait("the kept trip", |t| t.status == Status::NoCar && t.trip == kept);
    r.tx.send(Command::ResetTrip).unwrap();
    r.wait("reset", |t| t.trip.distance_km == 0.0);
    r.stop();
    assert_eq!(load_trip(&path).distance_km, 0.0);
}

#[test]
fn csv_log_only_while_on() {
    let dir = std::env::temp_dir().join(format!("oneauto-obd-run-log-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let r = start(&World::default(), Files { trip: None, log_dir: Some(dir.clone()), dids: Vec::new() });
    r.wait("simulated", |t| t.source == Source::Simulated && live(t));
    std::thread::sleep(Duration::from_millis(100));
    assert!(!dir.exists(), "no log, not even its directory, until it is turned on");
    r.tx.send(Command::Log(true)).unwrap();
    r.wait("logging", |t| matches!(t.logging, Logging::On(_)));
    std::thread::sleep(Duration::from_millis(200));
    r.tx.send(Command::Log(false)).unwrap();
    r.wait("off", |t| t.logging == Logging::Off);
    r.stop();
    let text = std::fs::read_to_string(dir.join("obd-0001.csv")).unwrap();
    let rows = text.lines().skip(1).collect::<Vec<_>>();
    assert!(rows.len() >= 3 && rows.iter().all(|r| r.contains(",simulated,")), "{text}");
}

/// Bounded work even on an adapter that answers at once (the simulator): the fast channels' 250 ms periods hold the
/// loop to about 26 requests a second, so polling never spins.
#[test]
fn polling_is_bounded() {
    let w = World::default();
    let r = start(&w, Files::default());
    r.wait("simulated", |t| t.source == Source::Simulated && live(t));
    let before = w.sent.lock().unwrap().len();
    std::thread::sleep(Duration::from_secs(1));
    let n = w.sent.lock().unwrap().len() - before;
    r.stop();
    assert!((15..45).contains(&n), "{n} requests in a second");
}
