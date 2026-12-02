// SPDX-License-Identifier: GPL-3.0-or-later
//! The polling loop: picks the source (a USB adapter, else a bonded Bluetooth one, else the simulator), talks to the
//! car through it, and keeps the telemetry current. Hot-plug: on Bluetooth or the simulator it looks for a new USB
//! adapter every `Timing::rescan`, and on the simulator it takes a Bluetooth adapter as soon as BlueZ connects one;
//! a lost adapter falls back to the next source. A USB port that is not an ELM327 is probed once until it is unplugged.

use std::collections::BTreeSet;
use std::io;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use crate::Link;
use crate::elm::{Elm, Error, Which};
use crate::pid::{Ch, channel, decode};
use crate::sched::{Poll, Scheduler};
use crate::store::{CsvLog, LOG_CAP, load_trip, save_trip};
use crate::telemetry::{Logging, Shared, Source, Status, Trip};

/// What the oneauto crate provides: the USB serial ports, BlueZ's connected adapter, and the simulator.
pub trait Adapters {
    /// The USB serial ports there now (ttyUSB*, ttyACM*), by name. Cheap: called every rescan.
    fn usb_ports(&mut self) -> Vec<String>;
    fn open_usb(&mut self, port: &str, baud: u32) -> io::Result<Box<dyn Link>>;
    /// A bonded Bluetooth adapter's link, if BlueZ has connected one; never waits (connecting is done in the background).
    fn bluetooth(&mut self) -> Option<(String, Box<dyn Link>)>;
    fn simulator(&mut self) -> Box<dyn Link>;
}

/// The serial speeds tried, in order: the ELM327's default, then the fast and the slow clones'. A CDC-ACM adapter
/// takes the first.
pub const BAUDS: [u32; 3] = [38400, 115200, 9600];

/// What the Vehicle screen asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    ReadCodes,
    /// Mode 04. Only from the user's confirmed press.
    ClearCodes,
    /// The CSV log on or off.
    Log(bool),
    ResetTrip,
}

/// Where the trip and the CSV logs go; `None` keeps them in memory, or off.
#[derive(Clone, Debug, Default)]
pub struct Files {
    pub trip: Option<PathBuf>,
    pub log_dir: Option<PathBuf>,
    /// vehnet 6: the manufacturer values to read (UDS 0x22), from the maintainer's table; empty: none.
    pub dids: Vec<crate::did::Did>,
}

#[derive(Clone, Debug)]
pub struct Timing {
    /// How often a better source is looked for.
    pub rescan: Duration,
    /// How often a car that does not answer is asked again.
    pub car_retry: Duration,
    /// With no answer this long, the car is taken for off and searched for again.
    pub no_answer: Duration,
    /// How often a changed trip is written.
    pub persist: Duration,
    pub log_every: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        let s = Duration::from_secs;
        Timing { rescan: s(2), car_retry: s(5), no_answer: s(5), persist: s(30), log_every: s(1) }
    }
}

/// Timeouts in a row before the adapter is taken for gone.
const TIMEOUTS: u32 = 5;
/// The longest the loop sleeps, so a command is taken within it.
const NAP: Duration = Duration::from_millis(50);

type Adapter = (Source, Elm<Box<dyn Link>>);

enum End {
    /// The screen's side hung up.
    Quit,
    Lost,
    Switch(Adapter),
}

struct State<'a> {
    a: &'a mut dyn Adapters,
    shared: &'a Shared,
    commands: &'a Receiver<Command>,
    files: &'a Files,
    timing: &'a Timing,
    /// The real adapters' trip, as last written.
    trip: Trip,
    /// USB ports that did not answer as an ELM327, until they are unplugged.
    failed: BTreeSet<String>,
    log: Option<CsvLog>,
    log_at: Instant,
    rescan_at: Instant,
}

/// Runs until `commands` hangs up. Each source's values replace the last one's; only a real adapter's trip is kept.
pub fn run(a: &mut dyn Adapters, shared: &Shared, commands: &Receiver<Command>, files: &Files, timing: &Timing) {
    let trip = files.trip.as_deref().map(load_trip).unwrap_or_default();
    let now = Instant::now();
    let mut st = State { a, shared, commands, files, timing, trip, failed: BTreeSet::new(), log: None, log_at: now, rescan_at: now };
    shared.update(|t| (t.trip, t.status) = (trip, Status::Connecting));
    let mut next = None;
    loop {
        let (source, elm) = next.take().unwrap_or_else(|| pick(&mut st));
        log::info!("vehicle: {source:?}, {}", elm.version());
        let real = source != Source::Simulated;
        st.shared.update(|t| {
            t.reset_readings();
            (t.source, t.status, t.adapter, t.protocol) = (source.clone(), Status::Connecting, elm.version().into(), String::new());
            t.trip = if real { st.trip } else { Trip::default() };
        });
        st.rescan_at = Instant::now() + st.timing.rescan;
        let end = session(&mut st, source, elm);
        if real {
            st.trip = st.shared.read(|t| t.trip);
            st.save_trip();
        }
        match end {
            End::Quit => return,
            End::Lost => log::info!("vehicle: adapter lost"),
            End::Switch(adapter) => next = Some(adapter),
        }
    }
}

/// A USB port not tried yet that answers as an ELM327 at one of `BAUDS`.
fn probe_usb(st: &mut State) -> Option<Adapter> {
    let ports = st.a.usb_ports();
    st.failed.retain(|p| ports.contains(p)); // unplugged: tried again when it comes back
    let new: Vec<String> = ports.into_iter().filter(|p| !st.failed.contains(p)).collect();
    for port in &new {
        for baud in BAUDS {
            match st.a.open_usb(port, baud).map_err(Error::from).and_then(Elm::connect) {
                Ok(elm) => return Some((Source::Usb(port.clone()), elm)),
                Err(e) => log::debug!("vehicle: {port} at {baud}: {e:?}"),
            }
        }
        log::info!("vehicle: {port} is not an ELM327; not tried again until it is plugged in again");
        st.failed.insert(port.clone());
    }
    None
}

fn probe_bluetooth(st: &mut State) -> Option<Adapter> {
    let (name, link) = st.a.bluetooth()?;
    match Elm::connect(link) {
        Ok(elm) => Some((Source::Bluetooth(name), elm)),
        Err(e) => {
            log::info!("vehicle: Bluetooth {name} is not an ELM327: {e:?}");
            None
        }
    }
}

fn pick(st: &mut State) -> Adapter {
    if let Some(a) = probe_usb(st).or_else(|| probe_bluetooth(st)) {
        return a;
    }
    loop {
        match Elm::connect(st.a.simulator()) {
            Ok(elm) => return (Source::Simulated, elm),
            Err(e) => {
                log::error!("vehicle: the simulator failed: {e:?}");
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }
}

impl State<'_> {
    fn save_trip(&mut self) {
        if let Some(path) = &self.files.trip
            && let Err(e) = save_trip(path, &self.trip)
        {
            log::warn!("vehicle: {}: {e}", path.display());
        }
    }

    /// A better source than `source`, looked for every rescan (USB) and every call (Bluetooth, from the simulator).
    fn better(&mut self, source: &Source) -> Option<Adapter> {
        if matches!(source, Source::Usb(_)) {
            return None;
        }
        let now = Instant::now();
        if now >= self.rescan_at {
            self.rescan_at = now + self.timing.rescan;
            if let Some(a) = probe_usb(self) {
                return Some(a);
            }
        }
        if *source == Source::Simulated { probe_bluetooth(self) } else { None }
    }

    /// The screen's commands, then the trip and log writes that are due. `false` once the screen's side hung up.
    fn service(&mut self, elm: &mut Elm<Box<dyn Link>>, live: bool, real: bool, due: &mut Instant) -> bool {
        loop {
            let c = match self.commands.try_recv() {
                Ok(c) => c,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return false,
            };
            log::info!("vehicle: {c:?}");
            match c {
                Command::ReadCodes if live => read_codes(elm, self.shared),
                Command::ClearCodes if live => {
                    let note = match elm.clear_codes() {
                        Ok(()) => "Codes cleared".to_string(),
                        Err(e) => format!("The car did not clear the codes ({e:?})"),
                    };
                    read_codes(elm, self.shared);
                    self.shared.update(|t| t.codes.note = note);
                }
                Command::ReadCodes | Command::ClearCodes => self.shared.update(|t| t.codes.note = "The car is not answering".into()),
                Command::Log(true) => self.start_log(),
                Command::Log(false) => {
                    self.log = None;
                    self.shared.update(|t| t.logging = Logging::Off);
                }
                Command::ResetTrip => {
                    self.shared.update(|t| t.trip = Trip::default());
                    if real {
                        self.trip = Trip::default();
                        self.save_trip();
                    }
                }
            }
        }
        let now = Instant::now();
        if real && now >= *due {
            *due = now + self.timing.persist;
            let trip = self.shared.read(|t| t.trip);
            if trip != self.trip {
                self.trip = trip;
                self.save_trip();
            }
        }
        if live && now >= self.log_at && let Some(log) = &mut self.log {
            self.log_at = now + self.timing.log_every;
            if let Err(e) = self.shared.read(|t| log.row(t, now)) {
                log::warn!("vehicle: CSV log stopped: {e}");
                self.log = None;
                self.shared.update(|t| t.logging = Logging::Stopped(e.to_string()));
            }
        }
        true
    }

    fn start_log(&mut self) {
        let Some(dir) = &self.files.log_dir else { return };
        let state = match CsvLog::start(dir, LOG_CAP, Instant::now()) {
            Ok(log) => {
                let s = Logging::On(log.path().display().to_string());
                self.log = Some(log);
                s
            }
            Err(e) => Logging::Stopped(e.to_string()),
        };
        self.shared.update(|t| t.logging = state);
    }
}

fn read_codes(elm: &mut Elm<Box<dyn Link>>, shared: &Shared) {
    let (stored, pending) = (elm.codes(Which::Stored), elm.codes(Which::Pending));
    // vehnet 6: with a stored code, its freeze frame: the code that froze it (PID 02), then each value OneAuto knows.
    let (mut code, mut frame) = (None, Vec::new());
    if stored.as_ref().is_ok_and(|s| !s.is_empty()) {
        code = elm.freeze(0x02).ok().filter(|b| b.len() >= 2 && b[..2] != [0, 0]).map(|b| crate::elm::dtc(b[0], b[1]));
        if code.is_some() {
            for info in crate::pid::CHANNELS.iter().filter(|c| c.pid.is_some_and(|p| p != 0x02)) {
                let Some(p) = info.pid else { continue };
                if let Some(v) = elm.freeze(p).ok().and_then(|b| crate::pid::decode(p, &b)) {
                    frame.push((info.name.to_string(), format!("{v:.*} {}", info.decimals, info.unit).trim_end().to_string()));
                }
            }
        }
    }
    shared.update(|t| {
        t.codes.read = true;
        t.codes.note = match (&stored, &pending) {
            (Ok(_), Ok(_)) => String::new(),
            (Err(e), _) | (_, Err(e)) => format!("The car did not answer ({e:?})"),
        };
        t.codes.stored = stored.unwrap_or_default();
        t.codes.pending = pending.unwrap_or_default();
        (t.codes.freeze_code, t.codes.freeze) = (code, frame);
    });
}

/// vehnet 6: how often one of the table's values is read (one at a time, in turn, between the PIDs).
const DID_EVERY: Duration = Duration::from_secs(2);

/// One of the table's values, read and kept (an identifier the car doesn't answer is simply not shown).
fn read_did(elm: &mut Elm<Box<dyn Link>>, shared: &Shared, d: &crate::did::Did) -> Result<(), Error> {
    let b = elm.did(d.id)?;
    let v = crate::did::eval(&d.formula, &b).ok_or(Error::NoData)?;
    shared.update(|t| {
        t.dids.retain(|x| x.0 != d.name);
        t.dids.push((d.name.clone(), v, d.unit.clone(), d.channel.clone(), Instant::now()));
    });
    Ok(())
}

/// One adapter until it is lost, a better one comes, or the screen's side hangs up.
fn session(st: &mut State, source: Source, mut elm: Elm<Box<dyn Link>>) -> End {
    let real = source != Source::Simulated;
    let mut persist_at = Instant::now() + st.timing.persist;
    loop {
        // The car: asked until it answers (the ignition may be off), commands and hot-plug looked after meanwhile.
        let support = loop {
            match elm.discover() {
                Ok(s) => break s,
                Err(Error::Io(k)) => {
                    log::info!("vehicle: {source:?}: {k:?}");
                    return End::Lost;
                }
                Err(e) => log::debug!("vehicle: no car yet: {e:?}"),
            }
            st.shared.update(|t| t.status = Status::NoCar);
            let until = Instant::now() + st.timing.car_retry;
            while Instant::now() < until {
                if !st.service(&mut elm, false, real, &mut persist_at) {
                    return End::Quit;
                }
                if let Some(a) = st.better(&source) {
                    return End::Switch(a);
                }
                std::thread::sleep(NAP);
            }
        };
        let has = |ch: Ch| ch.info().pid.is_some_and(|p| support.has(p));
        st.shared.update(|t| {
            t.set_supported(has);
            (t.status, t.protocol) = (Status::Live, elm.protocol_name().into());
        });
        let mut sched = Scheduler::new(&support);
        read_codes(&mut elm, st.shared);
        let (mut answered, mut timeouts) = (Instant::now(), 0);
        let (mut did_at, mut did_next) = (Instant::now(), 0usize);
        while answered.elapsed() < st.timing.no_answer {
            if !st.service(&mut elm, true, real, &mut persist_at) {
                return End::Quit;
            }
            if let Some(a) = st.better(&source) {
                return End::Switch(a);
            }
            let now = Instant::now();
            if !st.files.dids.is_empty() && now >= did_at {
                did_at = now + DID_EVERY;
                let d = st.files.dids[did_next % st.files.dids.len()].clone();
                did_next += 1;
                if let Err(Error::Io(k)) = read_did(&mut elm, st.shared, &d) {
                    log::info!("vehicle: {source:?}: {k:?}");
                    return End::Lost;
                }
            }
            let poll = match sched.next(now) {
                Ok(p) => p,
                Err(at) => {
                    std::thread::sleep(at.saturating_duration_since(now).min(NAP));
                    continue;
                }
            };
            let got = match poll {
                Poll::Pid(p) => elm.pid(p).and_then(|b| decode(p, &b).ok_or(Error::NoData)).map(|v| (channel(p), v)),
                Poll::Voltage => elm.voltage().map(|v| (Some(Ch::Voltage), v)),
            };
            match got {
                Ok((ch, v)) => {
                    (answered, timeouts) = (Instant::now(), 0);
                    sched.answered(poll);
                    if let Some(ch) = ch {
                        st.shared.update(|t| t.sample(ch, v, Instant::now()));
                    }
                }
                Err(Error::Io(k)) => {
                    log::info!("vehicle: {source:?}: {k:?}");
                    return End::Lost;
                }
                Err(Error::Timeout) => {
                    timeouts += 1;
                    if timeouts >= TIMEOUTS {
                        log::info!("vehicle: {source:?} stopped answering");
                        return End::Lost;
                    }
                }
                Err(Error::NoData) => {
                    if sched.missed(poll)
                        && let Poll::Pid(p) = poll
                        && let Some(ch) = channel(p)
                    {
                        log::info!("vehicle: PID {p:02X} listed but never answered; no longer asked");
                        st.shared.update(|t| t.unsupported(ch));
                    }
                }
                Err(e) => log::debug!("vehicle: {poll:?}: {e:?}"),
            }
        }
        log::info!("vehicle: no answer for {:?}; the car is off?", st.timing.no_answer);
    }
}
