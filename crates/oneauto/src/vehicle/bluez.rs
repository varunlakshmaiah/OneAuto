// SPDX-License-Identifier: GPL-3.0-or-later
//! A Bluetooth ELM327 (tier 3): a bonded device offering the Serial Port profile. S-H2: OneAuto only finds it, through
//! BlueZ; the OBD broker (oneauto-obd, uid obd) connects its RFCOMM link itself and holds it, so OneAuto never has the
//! socket, and reaches the car through the broker's closed set of requests.
//! seam(m5-t9): the system bus and bluetoothd are oneauto-wireless's, started after ui-up, as for wireless Android Auto.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::Arc;
use std::time::{Duration, Instant};

use aa_wireless::bluez::{AA_UUID, HFP_AG_UUID};
use oneauto_obd::broker::BrokerLink;
use zbus::blocking::Connection;
use zbus::zvariant::Value;

pub const SPP_UUID: &str = "00001101-0000-1000-8000-00805f9b34fb";
const BLUEZ: &str = "org.bluez";
/// zbus has no timeout of its own.
const METHOD_TIMEOUT: Duration = Duration::from_secs(25);

/// Tries a bonded adapter every `every`, in the background; `poll` hands over a connected socket.
pub struct Bluetooth {
    /// `None`: the system bus.
    bus: Option<String>,
    /// The broker's socket.
    socket: PathBuf,
    conn: Option<Connection>,
    tx: Sender<(String, BrokerLink)>,
    rx: Receiver<(String, BrokerLink)>,
    busy: Arc<AtomicBool>,
    every: Duration,
    next: Instant,
    said: bool,
    /// The remembered adapter (Devices > OBD-II adapter): tried first and alone, with `Backoff` between attempts; its
    /// status in words for the page.
    state: super::btobd::State,
    backoff: oneauto_obd::btdev::Backoff,
    /// The last attempt's result, set by its thread: 1 connected, 2 not.
    result: Arc<std::sync::atomic::AtomicU8>,
    name: String,
}

impl Bluetooth {
    /// Nothing is done until the first `poll`.
    pub fn new(bus: Option<String>, socket: PathBuf, every: Duration) -> Self {
        let (tx, rx) = channel();
        Bluetooth { bus, socket, conn: None, tx, rx, busy: Arc::default(), every, next: Instant::now(), said: false, state: Default::default(), backoff: Default::default(), result: Arc::default(), name: String::new() }
    }

    /// With the page's shared state: the remembered adapter and the ignition's kick come from it, the status goes to it.
    pub fn with_state(mut self, state: super::btobd::State) -> Self {
        self.state = state;
        self
    }

    /// An adapter the broker connected since the last call, with its address; never waits. When an attempt is due
    /// and none runs, one starts on its own thread.
    pub fn poll(&mut self) -> Option<(String, BrokerLink)> {
        use oneauto_obd::btdev::Status;
        let remembered = self.state.remembered();
        if let Ok(got) = self.rx.try_recv() {
            if remembered.is_empty() || got.0.eq_ignore_ascii_case(&remembered) {
                self.backoff.ok();
                self.state.set_status(Some(Status::Connected { name: self.name.clone() }));
            }
            return Some(got);
        }
        let now = Instant::now();
        // The ignition came on: try the remembered adapter now, from the first backoff step.
        if self.state.take_kick() {
            self.backoff.ok();
            self.next = now;
        }
        if now < self.next || self.busy.load(Relaxed) {
            return None;
        }
        if !remembered.is_empty() {
            // A failed attempt (its thread set `result`) lengthens the wait: 2, 4 ... 60 s; the status says so.
            if self.result.swap(0, Relaxed) == 2 {
                let wait = self.backoff.fail();
                self.next = now + wait;
                self.state.set_status(Some(Status::Connecting { name: self.name.clone(), attempt: self.backoff.fails() }));
                return None;
            }
            if self.name.is_empty() {
                self.name = remembered.clone();
            }
        }
        self.next = now + self.every;
        let conn = self.conn();
        if remembered.is_empty() && conn.is_none() {
            return None;
        }
        let (busy, tx, socket) = (self.busy.clone(), self.tx.clone(), self.socket.clone());
        busy.store(true, Relaxed);
        if !remembered.is_empty() {
            self.state.set_status(Some(Status::Connecting { name: self.name.clone(), attempt: self.backoff.fails() }));
        }
        let result = self.result.clone();
        let attempt = move || {
            let r = match (&conn, remembered.is_empty()) {
                (Some(c), true) => attempt(c, &socket, &tx).map_err(|e| e.to_string()),
                (None, true) => Err("no D-Bus".to_string()),
                _ => try_remembered(&remembered, &socket, &tx),
            };
            if let Err(e) = &r {
                log::debug!("vehicle: Bluetooth: {e}");
            }
            result.store(if remembered.is_empty() { 0 } else if r.is_ok() { 1 } else { 2 }, Relaxed);
            busy.store(false, Relaxed);
        };
        if std::thread::Builder::new().name("obd-bt".into()).spawn(attempt).is_err() {
            self.busy.store(false, Relaxed);
        }
        None
    }

    // shortcut: the bus connection is made once; a dbus-daemon restart needs a OneAuto restart (as aa-wireless's).
    fn conn(&mut self) -> Option<Connection> {
        if self.conn.is_none() {
            let built = match &self.bus {
                Some(a) => zbus::blocking::connection::Builder::address(a.as_str()),
                None => zbus::blocking::connection::Builder::system(),
            }
            .and_then(|b| b.method_timeout(METHOD_TIMEOUT).build());
            match built {
                Ok(c) => self.conn = Some(c),
                Err(e) => {
                    if !std::mem::replace(&mut self.said, true) {
                        log::info!("vehicle: no D-Bus for Bluetooth adapters ({e}); trying again every {:?}", self.every);
                    }
                    return None;
                }
            }
        }
        self.conn.clone()
    }
}

/// The transport (the broker's "B" classic or "L" BLE) that last connected, per address: tried first next time, so a BLE
/// adapter does not wait out the classic link's 10 s timeout at every reconnect.
static LAST_KIND: std::sync::Mutex<Option<(String, &'static str)>> = std::sync::Mutex::new(None);

fn kinds_for(addr: &str) -> [&'static str; 2] {
    match &*LAST_KIND.lock().unwrap_or_else(std::sync::PoisonError::into_inner) {
        Some((a, "L")) if a.eq_ignore_ascii_case(addr) => ["L", "B"],
        _ => ["B", "L"],
    }
}

/// The remembered adapter alone: the transport that worked last time, else the other. A failure is the backoff's.
fn try_remembered(addr: &str, socket: &std::path::Path, tx: &Sender<(String, BrokerLink)>) -> Result<(), String> {
    let mut why = String::new();
    for open in kinds_for(addr) {
        match BrokerLink::open(socket, &format!("{open} {addr}")) {
            Ok(link) => {
                *LAST_KIND.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((addr.to_string(), open));
                log::info!("vehicle: Bluetooth adapter {addr} connected by the OBD broker");
                let _ = tx.send((addr.to_string(), link));
                return Ok(());
            }
            Err(e) => why = e.to_string(),
        }
    }
    Err(why)
}

/// Each bonded adapter in turn, until the broker connects one.
fn attempt(conn: &Connection, socket: &std::path::Path, tx: &Sender<(String, BrokerLink)>) -> zbus::Result<()> {
    for device in adapters(conn)? {
        let addr = address(&device);
        match BrokerLink::open(socket, &format!("B {addr}")) {
            Ok(link) => {
                log::info!("vehicle: Bluetooth adapter {addr} connected by the OBD broker");
                let _ = tx.send((addr, link));
                return Ok(());
            }
            Err(e) => log::debug!("vehicle: {device}: {e}"),
        }
    }
    // A BLE clone (FFF0/FFE0 serial service): the broker's `L`, which says unsupported until its GATT seam is written.
    for device in ble_adapters(conn)? {
        let addr = address(&device);
        match BrokerLink::open(socket, &format!("L {addr}")) {
            Ok(link) => {
                log::info!("vehicle: Bluetooth LE adapter {addr} connected by the OBD broker");
                let _ = tx.send((addr, link));
                return Ok(());
            }
            Err(e) => log::debug!("vehicle: {device}: {e}"),
        }
    }
    Ok(())
}

/// Bonded devices that offer the Serial Port profile and are not phones (no HFP audio gateway, no Android Auto).
pub fn adapters(conn: &Connection) -> zbus::Result<Vec<String>> {
    let objects = zbus::blocking::fdo::ObjectManagerProxy::new(conn, BLUEZ, "/")?.get_managed_objects()?;
    let mut found: Vec<String> = objects
        .iter()
        .filter_map(|(path, ifaces)| {
            let d = ifaces.iter().find(|(n, _)| n.as_str() == "org.bluez.Device1").map(|(_, p)| p)?;
            let paired = d.get("Paired").and_then(|v| bool::try_from(v).ok()).unwrap_or(false);
            let uuids: Vec<String> = match d.get("UUIDs").map(|v| &**v) {
                Some(Value::Array(a)) => a.iter().filter_map(|v| if let Value::Str(s) = v { Some(s.as_str().to_ascii_lowercase()) } else { None }).collect(),
                _ => Vec::new(),
            };
            let has = |u: &str| uuids.iter().any(|x| x == u);
            (paired && has(SPP_UUID) && !has(HFP_AG_UUID) && !has(AA_UUID)).then(|| path.to_string())
        })
        .collect();
    found.sort();
    Ok(found)
}

/// Known devices offering a BLE serial service (oneauto_obd::ble::SERVICES) and not a phone or an SPP adapter; no bonding.
pub fn ble_adapters(conn: &Connection) -> zbus::Result<Vec<String>> {
    let objects = zbus::blocking::fdo::ObjectManagerProxy::new(conn, BLUEZ, "/")?.get_managed_objects()?;
    let want: Vec<String> = oneauto_obd::ble::SERVICES.iter().map(|s| oneauto_obd::ble::uuid(s.0)).collect();
    let mut found: Vec<String> = objects
        .iter()
        .filter_map(|(path, ifaces)| {
            let d = ifaces.iter().find(|(n, _)| n.as_str() == "org.bluez.Device1").map(|(_, p)| p)?;
            let uuids: Vec<String> = match d.get("UUIDs").map(|v| &**v) {
                Some(Value::Array(a)) => a.iter().filter_map(|v| if let Value::Str(s) = v { Some(s.as_str().to_ascii_lowercase()) } else { None }).collect(),
                _ => Vec::new(),
            };
            let has = |u: &str| uuids.iter().any(|x| x == u);
            (uuids.iter().any(|u| want.contains(u)) && !has(HFP_AG_UUID) && !has(AA_UUID) && !has(SPP_UUID)).then(|| path.to_string())
        })
        .collect();
    found.sort();
    Ok(found)
}

/// "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF" as "AA:BB:CC:DD:EE:FF".
fn address(device: &str) -> String {
    device.rsplit('/').next().unwrap_or("").trim_start_matches("dev_").replace('_', ":")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_transport_that_worked_is_tried_first() {
        assert_eq!(kinds_for("AA:BB:CC:DD:EE:01"), ["B", "L"], "nothing known: classic first");
        *LAST_KIND.lock().unwrap() = Some(("AA:BB:CC:DD:EE:01".into(), "L"));
        assert_eq!(kinds_for("aa:bb:cc:dd:ee:01"), ["L", "B"]);
        assert_eq!(kinds_for("AA:BB:CC:DD:EE:02"), ["B", "L"], "another adapter");
        *LAST_KIND.lock().unwrap() = Some(("AA:BB:CC:DD:EE:01".into(), "B"));
        assert_eq!(kinds_for("AA:BB:CC:DD:EE:01"), ["B", "L"]);
    }
}
