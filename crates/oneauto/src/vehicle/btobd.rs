// SPDX-License-Identifier: GPL-3.0-or-later
//! A Bluetooth OBD-II adapter's find, pair and remember (Devices > OBD-II adapter): the BlueZ side of
//! `oneauto_obd::btdev`, which holds the logic (the name list, the PIN walk, the backoff, the plain-words status).
//!
//! - `scan`: discovery for a few seconds, then BlueZ's object list read into `Found` (`found_from`).
//! - `pair`: our own `org.bluez.Agent1` (`Agent`, on this connection, registered "KeyboardOnly") answers BlueZ's PIN
//!   request with the PIN the walk is trying; BlueZ asks the agent of whoever called `Device1.Pair`, so the phone-pairing
//!   agent of aa-wireless (the default one, which rejects legacy PINs) is not asked. It accepts nothing but the device it
//!   was told to pair with.
//! - `trust`: `Trusted = true`, so BlueZ reconnects it by itself.
//! The reconnect loop (the remembered adapter, `Backoff`) is `bluez::Bluetooth`'s; this file's `State` is what both share
//! with the Devices page.
//! shortcut: one connection to the system bus per command, dropped after; a scan is not a background service.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use oneauto_obd::btdev::{self, Bt as _, Found, Outcome, PairError, Status};
use zbus::blocking::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

pub const AGENT_PATH: &str = "/org/oneauto/obd_agent";
const BLUEZ: &str = "org.bluez";
const ADAPTER: &str = "/org/bluez/hci0";
/// How long a scan listens.
pub const SCAN_SECS: u64 = 10;

#[derive(zbus::DBusError, Debug)]
#[zbus(prefix = "org.bluez.Error")]
pub enum AgentError {
    #[zbus(error)]
    ZBus(zbus::Error),
    Rejected(String),
}

/// BlueZ's object tree: each object's interfaces and their properties.
pub type Objects = HashMap<OwnedObjectPath, HashMap<zbus::names::OwnedInterfaceName, HashMap<String, OwnedValue>>>;

pub fn objects(conn: &Connection) -> Result<Objects, String> {
    let p = zbus::blocking::fdo::ObjectManagerProxy::new(conn, BLUEZ, "/").map_err(|e| e.to_string())?;
    p.get_managed_objects().map_err(|e| e.to_string())
}

/// What the Devices page shows, and what a command's thread leaves for the display thread.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct View {
    pub scanning: bool,
    pub pairing: Option<String>,
    pub found: Vec<Found>,
    /// The last scan or pair's result in plain words ("" none yet).
    pub message: String,
    /// A pairing that worked, not yet remembered in the settings: address and name.
    pub paired: Option<(String, String)>,
    /// The remembered adapter's connection, from the reconnect loop.
    pub status: Option<Status>,
}

/// Shared by the command threads, the reconnect loop and the display thread.
#[derive(Clone, Default)]
pub struct State(Arc<Inner>);

#[derive(Default)]
struct Inner {
    view: Mutex<View>,
    busy: AtomicBool,
    /// The remembered adapter's address ("" none) and a request to try it now (the ignition came on).
    remembered: Mutex<String>,
    kick: AtomicBool,
}

impl State {
    pub fn view(&self) -> View {
        self.0.view.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn with(&self, f: impl FnOnce(&mut View)) {
        f(&mut self.0.view.lock().unwrap_or_else(PoisonError::into_inner));
    }

    /// The remembered adapter's address from the settings.
    pub fn remember(&self, addr: &str) {
        *self.0.remembered.lock().unwrap_or_else(PoisonError::into_inner) = addr.to_string();
    }

    pub fn remembered(&self) -> String {
        self.0.remembered.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The ignition came on: the reconnect loop tries at once and starts its backoff again.
    pub fn kick(&self) {
        self.0.kick.store(true, SeqCst);
    }

    pub fn take_kick(&self) -> bool {
        self.0.kick.swap(false, SeqCst)
    }

    pub fn set_status(&self, s: Option<Status>) {
        self.with(|v| v.status = s);
    }

    /// A pairing that worked, once.
    pub fn take_paired(&self) -> Option<(String, String)> {
        self.0.view.lock().unwrap_or_else(PoisonError::into_inner).paired.take()
    }

    /// Scan, or pair with a device the scan listed. One at a time: a second request while one runs is dropped (the page
    /// shows "Scanning...").
    pub fn scan(&self, bus: Option<String>) {
        self.spawn("obd-bt-scan", move |me| {
            me.with(|v| (v.scanning, v.message) = (true, "Scanning for adapters: plug the adapter in and turn the ignition on".into()));
            let found = Zbus::new(bus.as_deref()).and_then(|mut z| z.scan(SCAN_SECS));
            me.with(|v| {
                v.scanning = false;
                match found {
                    Ok(f) => {
                        v.found = btdev::list(&f);
                        v.message = if v.found.is_empty() { "No adapter found: is it plugged in, with the ignition on? A phone connected to it hides it".into() } else { format!("{} found: tap one to pair", v.found.len()) };
                    }
                    Err(e) => v.message = format!("Bluetooth is not available: {e}"),
                }
            });
        });
    }

    pub fn pair(&self, addr: &str, bus: Option<String>) {
        let Some(f) = self.view().found.into_iter().find(|f| f.addr == addr) else { return };
        self.spawn("obd-bt-pair", move |me| {
            me.with(|v| (v.pairing, v.message) = (Some(f.addr.clone()), format!("Pairing with {}", f.name)));
            let out = Zbus::new(bus.as_deref()).map(|mut z| btdev::pair(&mut z, &f)).unwrap_or_else(|e| Outcome::Failed(format!("Bluetooth is not available: {e}")));
            me.with(|v| {
                v.pairing = None;
                match out {
                    Outcome::Paired { pin } => {
                        v.message = format!("Paired with {}{}; it is remembered and connects by itself", f.name, if pin.is_empty() { String::new() } else { format!(" (PIN {pin})") });
                        v.paired = Some((f.addr.clone(), f.name.clone()));
                    }
                    Outcome::Failed(why) => v.message = why,
                }
            });
        });
    }

    /// Forgets the adapter in BlueZ too (its bond), on its own thread.
    pub fn forget(&self, addr: &str, bus: Option<String>) {
        let addr = addr.to_string();
        self.with(|v| (v.status, v.message) = (None, "Forgotten".into()));
        self.spawn("obd-bt-forget", move |_| {
            if let Ok(z) = Zbus::new(bus.as_deref()) {
                let path = OwnedObjectPath::try_from(device_path(&addr)).ok();
                if let Some(p) = path {
                    let _ = z.conn.call_method(Some(BLUEZ), ADAPTER, Some("org.bluez.Adapter1"), "RemoveDevice", &(p,));
                }
            }
        });
    }

    fn spawn(&self, name: &str, f: impl FnOnce(&State) + Send + 'static) {
        if self.0.busy.swap(true, SeqCst) {
            return;
        }
        let me = self.clone();
        let run = move || {
            f(&me);
            me.0.busy.store(false, SeqCst);
        };
        if std::thread::Builder::new().name(name.into()).spawn(run).is_err() {
            self.0.busy.store(false, SeqCst);
        }
    }
}

pub fn device_path(addr: &str) -> String {
    format!("{ADAPTER}/dev_{}", addr.replace(':', "_"))
}

/// What the agent hands BlueZ while a pairing runs: the PIN being tried, and the one device it may be for.
#[derive(Clone, Default)]
pub struct Slot(Arc<Mutex<(String, String)>>);

impl Slot {
    pub fn set(&self, path: &str, pin: &str) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = (path.to_string(), pin.to_string());
    }
    fn pin_for(&self, device: &str) -> Option<String> {
        let g = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        (g.0 == device).then(|| g.1.clone())
    }
}

struct Agent(Slot);

#[zbus::interface(name = "org.bluez.Agent1")]
impl Agent {
    fn release(&self) {}

    fn request_pin_code(&self, device: OwnedObjectPath) -> Result<String, AgentError> {
        // An empty PIN (the BLE walk's step) is no answer: BlueZ would send nothing useful.
        self.0.pin_for(device.as_str()).filter(|p| !p.is_empty()).ok_or_else(|| AgentError::Rejected("no PIN for this device".into()))
    }

    fn request_passkey(&self, device: OwnedObjectPath) -> Result<u32, AgentError> {
        self.0.pin_for(device.as_str()).and_then(|p| p.parse().ok()).ok_or_else(|| AgentError::Rejected("no passkey for this device".into()))
    }

    /// Just Works and numeric comparison, for the device being paired only (it was chosen on the page).
    fn request_confirmation(&self, device: OwnedObjectPath, _passkey: u32) -> Result<(), AgentError> {
        self.0.pin_for(device.as_str()).map(drop).ok_or_else(|| AgentError::Rejected("not the device being paired".into()))
    }

    fn request_authorization(&self, device: OwnedObjectPath) -> Result<(), AgentError> {
        self.0.pin_for(device.as_str()).map(drop).ok_or_else(|| AgentError::Rejected("not the device being paired".into()))
    }

    fn authorize_service(&self, device: OwnedObjectPath, _uuid: String) -> Result<(), AgentError> {
        self.0.pin_for(device.as_str()).map(drop).ok_or_else(|| AgentError::Rejected("not the device being paired".into()))
    }

    fn display_pin_code(&self, _device: OwnedObjectPath, _pin: String) {}

    fn display_passkey(&self, _device: OwnedObjectPath, _passkey: u32, _entered: u16) {}

    fn cancel(&self) {}
}

/// `btdev::Bt` over BlueZ's D-Bus.
pub struct Zbus {
    conn: Connection,
    slot: Slot,
}

impl Zbus {
    pub fn new(bus: Option<&str>) -> Result<Zbus, String> {
        let b = match bus {
            Some(a) => zbus::blocking::connection::Builder::address(a),
            None => zbus::blocking::connection::Builder::system(),
        };
        let conn = b.and_then(|b| b.method_timeout(Duration::from_secs(25)).build()).map_err(|e| e.to_string())?;
        let slot = Slot::default();
        conn.object_server().at(AGENT_PATH, Agent(slot.clone())).map_err(|e| e.to_string())?;
        let path = OwnedObjectPath::try_from(AGENT_PATH).map_err(|e| e.to_string())?;
        let am = Some("org.bluez.AgentManager1");
        // AlreadyExists is a leftover of this same connection's: fine.
        if let Err(e) = conn.call_method(Some(BLUEZ), "/org/bluez", am, "RegisterAgent", &(path, "KeyboardOnly")) {
            if !matches!(&e, zbus::Error::MethodError(n, _, _) if n.as_str() == "org.bluez.Error.AlreadyExists") {
                return Err(e.to_string());
            }
        }
        Ok(Zbus { conn, slot })
    }

    fn objects(&self) -> Result<Objects, String> {
        objects(&self.conn)
    }
}

/// The text of a property, if it is one.
fn text(p: &HashMap<String, OwnedValue>, k: &str) -> String {
    p.get(k).and_then(|v| String::try_from(v.clone()).ok()).unwrap_or_default()
}

fn flag(p: &HashMap<String, OwnedValue>, k: &str) -> bool {
    p.get(k).and_then(|v| bool::try_from(v).ok()).unwrap_or(false)
}

fn uuids(p: &HashMap<String, OwnedValue>) -> Vec<String> {
    match p.get("UUIDs").map(|v| &**v) {
        Some(Value::Array(a)) => a.iter().filter_map(|v| if let Value::Str(s) = v { Some(s.as_str().to_ascii_lowercase()) } else { None }).take(64).collect(),
        _ => Vec::new(),
    }
}

/// One `org.bluez.Device1`'s properties as a scan result. Bounded: a name is cut at 32 characters, at most 64 UUIDs read.
pub fn found_from(p: &HashMap<String, OwnedValue>) -> Option<Found> {
    let addr = text(p, "Address");
    if !crate::parts::addr_ok(&addr) {
        return None;
    }
    let u = uuids(p);
    let has = |x: &str| u.iter().any(|y| y == x);
    let name = Some(text(p, "Alias")).filter(|n| !n.trim().is_empty()).unwrap_or_else(|| text(p, "Name"));
    Some(Found {
        name: name.chars().filter(|c| !c.is_control()).take(32).collect(),
        rssi: p.get("RSSI").and_then(|v| i16::try_from(v).ok()),
        paired: flag(p, "Paired"),
        spp: has(super::bluez::SPP_UUID),
        ble: oneauto_obd::ble::SERVICES.iter().any(|s| has(&oneauto_obd::ble::uuid(s.0))),
        phone: has(aa_wireless::bluez::HFP_AG_UUID) || has(aa_wireless::bluez::AA_UUID),
        addr,
    })
}

/// A pairing's failure from BlueZ's error name.
pub fn pair_error(name: &str, text: &str) -> PairError {
    match name.rsplit('.').next().unwrap_or("") {
        "AuthenticationFailed" | "AuthenticationRejected" | "AuthenticationCanceled" => PairError::WrongPin,
        "AuthenticationTimeout" | "ConnectionAttemptFailed" | "Failed" if text.to_ascii_lowercase().contains("timeout") || name.ends_with("Timeout") || text.to_ascii_lowercase().contains("page") => PairError::Timeout,
        "InProgress" => PairError::Other("another pairing is running".into()),
        _ => PairError::Other(text.chars().take(80).collect()),
    }
}

impl btdev::Bt for Zbus {
    fn scan(&mut self, secs: u64) -> Result<Vec<Found>, String> {
        let a = Some("org.bluez.Adapter1");
        let filter: HashMap<&str, Value> = HashMap::from([("Transport", Value::from("auto"))]);
        let _ = self.conn.call_method(Some(BLUEZ), ADAPTER, a, "SetDiscoveryFilter", &(filter,));
        self.conn.call_method(Some(BLUEZ), ADAPTER, a, "StartDiscovery", &()).map_err(|e| e.to_string())?;
        std::thread::sleep(Duration::from_secs(secs));
        let objects = self.objects();
        let _ = self.conn.call_method(Some(BLUEZ), ADAPTER, a, "StopDiscovery", &());
        Ok(objects?.values().filter_map(|i| i.iter().find(|(n, _)| n.as_str() == "org.bluez.Device1").and_then(|(_, p)| found_from(p))).take(64).collect())
    }

    fn pair(&mut self, addr: &str, pin: &str) -> Result<(), PairError> {
        let path = device_path(addr);
        self.slot.set(&path, pin);
        match self.conn.call_method(Some(BLUEZ), path.as_str(), Some("org.bluez.Device1"), "Pair", &()) {
            Ok(_) => Ok(()),
            Err(zbus::Error::MethodError(n, d, _)) if n.as_str() == "org.bluez.Error.AlreadyExists" => {
                let _ = d;
                Ok(())
            }
            Err(zbus::Error::MethodError(n, d, _)) => Err(pair_error(n.as_str(), d.as_deref().unwrap_or(""))),
            Err(e) => Err(PairError::Other(e.to_string())),
        }
    }

    fn trust(&mut self, addr: &str) -> Result<(), String> {
        let props = Some("org.freedesktop.DBus.Properties");
        self.conn.call_method(Some(BLUEZ), device_path(addr).as_str(), props, "Set", &("org.bluez.Device1", "Trusted", Value::from(true))).map(drop).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props(items: &[(&str, Value<'static>)]) -> HashMap<String, OwnedValue> {
        items.iter().map(|(k, v)| (k.to_string(), OwnedValue::try_from(v.clone()).unwrap())).collect()
    }

    fn strs(v: &[&str]) -> Value<'static> {
        Value::new(v.iter().map(|s| s.to_string()).collect::<Vec<String>>())
    }

    #[test]
    fn a_device_becomes_a_found_entry() {
        let p = props(&[
            ("Address", Value::from("AA:BB:CC:DD:EE:01")),
            ("Alias", Value::from("OBDII")),
            ("RSSI", Value::from(-61i16)),
            ("Paired", Value::from(false)),
            ("UUIDs", strs(&["00001101-0000-1000-8000-00805f9b34fb"])),
        ]);
        let f = found_from(&p).unwrap();
        assert_eq!((f.addr.as_str(), f.name.as_str(), f.rssi, f.spp, f.ble, f.phone, f.paired), ("AA:BB:CC:DD:EE:01", "OBDII", Some(-61), true, false, false, false));
        let ble = found_from(&props(&[("Address", Value::from("AA:BB:CC:DD:EE:02")), ("Name", Value::from("Veepeak")), ("UUIDs", strs(&["0000fff0-0000-1000-8000-00805f9b34fb"]))])).unwrap();
        assert!(ble.ble && !ble.spp && ble.name == "Veepeak");
        let phone = found_from(&props(&[("Address", Value::from("AA:BB:CC:DD:EE:03")), ("UUIDs", strs(&["0000111f-0000-1000-8000-00805f9b34fb"]))])).unwrap();
        assert!(phone.phone);
        // Junk: no address, a bad one, an enormous name.
        assert!(found_from(&props(&[("Alias", Value::from("x"))])).is_none());
        assert!(found_from(&props(&[("Address", Value::from("nonsense"))])).is_none());
        let long = found_from(&props(&[("Address", Value::from("AA:BB:CC:DD:EE:04")), ("Alias", Value::from("N".repeat(5000)))])).unwrap();
        assert_eq!(long.name.len(), 32);
    }

    #[test]
    fn bluez_errors_become_the_walks_answers() {
        assert_eq!(pair_error("org.bluez.Error.AuthenticationFailed", ""), PairError::WrongPin);
        assert_eq!(pair_error("org.bluez.Error.AuthenticationRejected", ""), PairError::WrongPin);
        assert_eq!(pair_error("org.bluez.Error.AuthenticationTimeout", ""), PairError::Timeout);
        assert_eq!(pair_error("org.bluez.Error.Failed", "Page Timeout"), PairError::Timeout);
        assert!(matches!(pair_error("org.bluez.Error.InProgress", ""), PairError::Other(_)));
        assert!(matches!(pair_error("org.bluez.Error.Failed", "x".repeat(500).as_str()), PairError::Other(m) if m.len() == 80));
    }

    /// The agent answers only for the device being paired, with the PIN being tried.
    #[test]
    fn the_agent_gives_the_walks_pin_to_its_device_only() {
        let slot = Slot::default();
        let a = Agent(slot.clone());
        let dev = OwnedObjectPath::try_from(device_path("AA:BB:CC:DD:EE:01")).unwrap();
        let other = OwnedObjectPath::try_from(device_path("AA:BB:CC:DD:EE:99")).unwrap();
        assert!(a.request_pin_code(dev.clone()).is_err(), "nothing is being paired");
        slot.set(dev.as_str(), "1234");
        assert_eq!(a.request_pin_code(dev.clone()).unwrap(), "1234");
        assert_eq!(a.request_passkey(dev.clone()).unwrap(), 1234);
        assert!(a.request_pin_code(other.clone()).is_err() && a.request_authorization(other).is_err());
        assert!(a.request_confirmation(dev.clone(), 123456).is_ok() && a.authorize_service(dev.clone(), "x".into()).is_ok());
        slot.set(dev.as_str(), "");
        assert!(a.request_pin_code(dev).is_err(), "a BLE adapter has no PIN");
    }

    /// The walk against a fake adapter that wants 6789: the agent sees 1234, 0000, then 6789, in that order, and the
    /// result is remembered; and one that refuses everything ends with the plain-words failure.
    #[test]
    fn the_pin_walk_reaches_the_agent_in_order() {
        struct Fake {
            slot: Slot,
            want: &'static str,
            seen: Vec<String>,
            trusted: bool,
        }
        impl btdev::Bt for Fake {
            fn scan(&mut self, _: u64) -> Result<Vec<Found>, String> {
                Ok(Vec::new())
            }
            fn pair(&mut self, addr: &str, pin: &str) -> Result<(), PairError> {
                let path = device_path(addr);
                self.slot.set(&path, pin);
                let asked = Agent(self.slot.clone()).request_pin_code(OwnedObjectPath::try_from(path).unwrap()).unwrap();
                self.seen.push(asked.clone());
                if asked == self.want { Ok(()) } else { Err(PairError::WrongPin) }
            }
            fn trust(&mut self, _: &str) -> Result<(), String> {
                self.trusted = true;
                Ok(())
            }
        }
        let f = Found { addr: "AA:BB:CC:DD:EE:01".into(), name: "OBDII".into(), rssi: Some(-50), paired: false, spp: true, ble: false, phone: false };
        let mut ok = Fake { slot: Slot::default(), want: "6789", seen: Vec::new(), trusted: false };
        assert_eq!(btdev::pair(&mut ok, &f), Outcome::Paired { pin: "6789".into() });
        assert_eq!(ok.seen, ["1234", "0000", "6789"]);
        assert!(ok.trusted);
        let mut no = Fake { slot: Slot::default(), want: "nope", seen: Vec::new(), trusted: false };
        assert!(matches!(btdev::pair(&mut no, &f), Outcome::Failed(m) if m.contains("refused every usual PIN")));
        assert_eq!(no.seen.len(), btdev::PINS.len());
        assert!(!no.trusted);
    }

    #[test]
    fn the_state_keeps_one_command_at_a_time_and_hands_over_a_pairing_once() {
        let s = State::default();
        s.0.busy.store(true, SeqCst);
        s.scan(Some("unix:path=/nonexistent".into()));
        assert!(!s.view().scanning, "a second command while one runs is dropped");
        s.0.busy.store(false, SeqCst);
        s.with(|v| v.paired = Some(("AA:BB:CC:DD:EE:01".into(), "OBDII".into())));
        assert!(s.take_paired().is_some() && s.take_paired().is_none());
        s.kick();
        assert!(s.take_kick() && !s.take_kick());
        s.remember("AA:BB:CC:DD:EE:01");
        assert_eq!(s.remembered(), "AA:BB:CC:DD:EE:01");
    }

    /// With no bus at all (a bench, a desktop) a scan says so in words instead of hanging.
    #[test]
    fn no_bus_is_a_message() {
        let s = State::default();
        s.scan(Some("unix:path=/nonexistent/bus".into()));
        for _ in 0..100 {
            std::thread::sleep(Duration::from_millis(50));
            if !s.view().scanning && s.view().message.starts_with("Bluetooth is not available") {
                return;
            }
        }
        panic!("{:?}", s.view());
    }
}
