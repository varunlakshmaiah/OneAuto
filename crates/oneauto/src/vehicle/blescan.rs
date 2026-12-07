// SPDX-License-Identifier: GPL-3.0-or-later
//! BLE tyre sensors (docs/user/vehicle-bluetooth-and-climate.md): BlueZ discovery read into `oneauto_sensors::ble`'s
//! decoder, whose readings become the same `Line::Tpms` the 433 MHz path sends (so the pairing page, units, alerts and
//! the drive model apply unchanged). Starts only when the setting is on, after the first frame.
//!
//! **Active, not passive.** Passive scanning would use BlueZ's `AdvertisementMonitor1` (an object tree OneAuto would
//! export, `RegisterMonitor` on `AdvertisementMonitorManager1`), which `bluetoothd` offers only when started with its
//! experimental flag; this image does not start it that way. So: `StartDiscovery` with `Transport=le`, BlueZ's own
//! duplicate filtering left on (a device's `ManufacturerData` property changes only when its data does), and the object
//! list read every 2 s. The scan request goes out on the air at the sensors; it needs the adapter that also serves the
//! phone, which is why the setting is off by default.
//!
//! The input is bounded here before the decoder sees it: at most 128 devices a look, 64 addresses remembered, manufacturer
//! data cut at `MAX_DATA` bytes, and the decoder itself refuses anything out of range (its mutation tests cover that).
//! The decoder is 30 lines of fixed-offset reads with no allocation from the input, and D-Bus parsing of the message is
//! already in this process (aa-wireless, `bluez.rs`), so this does not add a helper process; docs/security says so.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oneauto_sensors::ble::{self, Adv, MAX_DATA};
use oneauto_sensors::chan::Line;
use zbus::zvariant::OwnedValue;

const BLUEZ: &str = "org.bluez";
const ADAPTER: &str = "/org/bluez/hci0";
pub const LOOK_EVERY: Duration = Duration::from_secs(2);
const MAX_DEVICES: usize = 128;
const MAX_REMEMBERED: usize = 64;
/// A sensor whose data has not changed is passed on again after this, so its reading stays fresh.
const REPEAT: Duration = Duration::from_secs(20);

/// One advertisement as read from BlueZ's object.
#[derive(Clone, Debug, PartialEq)]
pub struct Raw {
    pub addr: [u8; 6],
    pub name: String,
    /// The company id (little-endian) and then its data.
    pub data: Vec<u8>,
}

pub fn parse_addr(s: &str) -> Option<[u8; 6]> {
    let mut a = [0u8; 6];
    let mut n = 0;
    for p in s.split(':') {
        *a.get_mut(n)? = u8::from_str_radix(p, 16).ok().filter(|_| p.len() == 2)?;
        n += 1;
    }
    (n == 6).then_some(a)
}

/// The advertisements in one `Device1`'s properties: each manufacturer data entry, company id first.
pub fn raw_from(p: &HashMap<String, OwnedValue>) -> Vec<Raw> {
    let Some(addr) = p.get("Address").and_then(|v| String::try_from(v.clone()).ok()).and_then(|a| parse_addr(&a)) else { return Vec::new() };
    let name: String = p.get("Name").or_else(|| p.get("Alias")).and_then(|v| String::try_from(v.clone()).ok()).unwrap_or_default().chars().take(40).collect();
    let Some(m) = p.get("ManufacturerData").and_then(|v| HashMap::<u16, OwnedValue>::try_from(v.clone()).ok()) else { return Vec::new() };
    m.into_iter()
        .take(4)
        .filter_map(|(id, v)| {
            let mut data = id.to_le_bytes().to_vec();
            data.extend(Vec::<u8>::try_from(v).ok()?.into_iter().take(MAX_DATA));
            (data.len() <= MAX_DATA).then_some(Raw { addr, name: name.clone(), data })
        })
        .collect()
}

/// What the page says about the scan.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct View {
    pub line: String,
    /// Sensors heard in the last look.
    pub heard: usize,
}

/// The look's decoded lines: sensors only, a repeated unchanged reading held back (`REPEAT`).
#[derive(Default)]
pub struct Filter {
    seen: HashMap<[u8; 6], (Instant, Vec<u8>)>,
}

/// `BLE-` and 12 hex digits (the id the settings keep) to the address.
fn addr_of_id(id: &str) -> Option<[u8; 6]> {
    let h = id.strip_prefix("BLE-").filter(|h| h.len() == 12)?;
    let mut a = [0u8; 6];
    for (i, b) in a.iter_mut().enumerate() {
        *b = u8::from_str_radix(h.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(a)
}

impl Filter {
    /// `paired`: the sensors the owner paired; with room short, a paired sensor takes the place of the oldest other one, so a
    /// neighbour's sensors can never fill the memory and starve the car's.
    pub fn look(&mut self, advs: &[Raw], now: Instant, paired: &[[u8; 6]]) -> Vec<Line> {
        let mut out = Vec::new();
        for a in advs.iter().take(MAX_DEVICES) {
            let Some(r) = ble::decode(&Adv { addr: a.addr, name: &a.name, data: &a.data }) else { continue };
            if self.seen.get(&a.addr).is_some_and(|(at, d)| *d == a.data && now.saturating_duration_since(*at) < REPEAT) {
                continue;
            }
            if self.seen.len() >= MAX_REMEMBERED && !self.seen.contains_key(&a.addr) {
                self.seen.retain(|_, (at, _)| now.saturating_duration_since(*at) < REPEAT * 3);
                if self.seen.len() >= MAX_REMEMBERED && paired.contains(&a.addr) {
                    let oldest = self.seen.iter().filter(|(k, _)| !paired.contains(k)).min_by_key(|(_, (at, _))| *at).map(|(k, _)| *k);
                    oldest.into_iter().for_each(|k| drop(self.seen.remove(&k)));
                }
                if self.seen.len() >= MAX_REMEMBERED {
                    continue;
                }
            }
            self.seen.insert(a.addr, (now, a.data.clone()));
            out.push(r.line());
        }
        out
    }
}

/// The scanner's thread, stopped by `stop`.
#[derive(Clone, Default)]
pub struct Scan {
    view: Arc<Mutex<View>>,
    stop: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    paired: Arc<Mutex<Vec<[u8; 6]>>>,
}

impl Scan {
    /// The paired sensors' ids (`BLE-` and the address), as the settings keep them; what is not one is left out.
    pub fn set_paired(&self, ids: &[String]) {
        *self.paired.lock().unwrap_or_else(PoisonError::into_inner) = ids.iter().filter_map(|i| addr_of_id(i)).collect();
    }

    pub fn view(&self) -> View {
        self.view.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn running(&self) -> bool {
        self.running.load(Relaxed)
    }

    fn say(&self, line: &str, heard: usize) {
        *self.view.lock().unwrap_or_else(PoisonError::into_inner) = View { line: line.into(), heard };
    }

    pub fn stop(&self) {
        self.stop.store(true, Relaxed);
    }

    /// Starts the scan on its own thread; a running one is left alone. `sink` takes each decoded reading.
    pub fn start(&self, bus: Option<String>, sink: impl Fn(Line) + Send + 'static) {
        // A stop followed at once by a start: the thread still winding down must not find the stop and end for good.
        self.stop.store(false, Relaxed);
        if self.running.swap(true, Relaxed) {
            return;
        }
        let me = self.clone();
        let run = move || {
            me.run(bus.as_deref(), &sink);
            me.running.store(false, Relaxed);
        };
        if std::thread::Builder::new().name("ble-tpms".into()).spawn(run).is_err() {
            self.running.store(false, Relaxed);
        }
    }

    fn run(&self, bus: Option<&str>, sink: &dyn Fn(Line)) {
        let built = match bus {
            Some(a) => zbus::blocking::connection::Builder::address(a),
            None => zbus::blocking::connection::Builder::system(),
        }
        .and_then(|b| b.method_timeout(Duration::from_secs(10)).build());
        let conn = match built {
            Ok(c) => c,
            Err(e) => return self.say(&format!("Bluetooth is not available ({e}); turn the setting off and on to try again"), 0),
        };
        let a = Some("org.bluez.Adapter1");
        let filter = HashMap::from([("Transport", zbus::zvariant::Value::from("le"))]);
        let _ = conn.call_method(Some(BLUEZ), ADAPTER, a, "SetDiscoveryFilter", &(filter,));
        if let Err(e) = conn.call_method(Some(BLUEZ), ADAPTER, a, "StartDiscovery", &()) {
            let busy = matches!(&e, zbus::Error::MethodError(n, _, _) if n.as_str() == "org.bluez.Error.InProgress");
            if !busy {
                return self.say(&format!("Cannot scan: {e}"), 0);
            }
        }
        let mut filter = Filter::default();
        let mut heard_total = 0usize;
        while !self.stop.load(Relaxed) {
            let objects = super::btobd::objects(&conn);
            match objects {
                Ok(o) => {
                    let advs: Vec<Raw> = o.values().filter_map(|i| i.iter().find(|(n, _): &(&zbus::names::OwnedInterfaceName, _)| n.as_str() == "org.bluez.Device1").map(|(_, p)| raw_from(p))).flatten().take(MAX_DEVICES).collect();
                    let paired = self.paired.lock().unwrap_or_else(PoisonError::into_inner).clone();
                    let lines = filter.look(&advs, Instant::now(), &paired);
                    heard_total += lines.len();
                    let n = lines.len();
                    lines.into_iter().for_each(sink);
                    self.say(&if heard_total == 0 { "Scanning: no tyre sensor heard yet (they send every few seconds, more often when the pressure changes)".to_string() } else { format!("Scanning: {heard_total} readings heard, {n} just now") }, n);
                }
                Err(e) => self.say(&format!("Bluetooth is not answering ({e}); trying again"), 0),
            }
            for _ in 0..20 {
                if self.stop.load(Relaxed) {
                    break;
                }
                std::thread::sleep(LOOK_EVERY / 20);
            }
        }
        let _ = conn.call_method(Some(BLUEZ), ADAPTER, a, "StopDiscovery", &());
        self.say("Off", 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oneauto_sensors::ble::encode;
    use zbus::zvariant::Value;

    fn adv(addr: [u8; 6], name: &str, data: Vec<u8>) -> Raw {
        Raw { addr, name: name.into(), data }
    }

    const A: [u8; 6] = [0x81, 0xe9, 0x00, 0x00, 0x00, 0x11];

    #[test]
    fn a_sensor_is_decoded_once_then_held_until_it_changes_or_ages() {
        let mut f = Filter::default();
        let t0 = Instant::now();
        let d = encode(A, 1, 230.0, 25.0, 90, false);
        let first = f.look(&[adv(A, "TPMS1_11", d.clone())], t0, &[]);
        assert!(matches!(first.as_slice(), [Line::Tpms { id, kpa, .. }] if id == "BLE-81e900000011" && (*kpa - 230.0).abs() < 0.2), "{first:?}");
        assert!(f.look(&[adv(A, "TPMS1_11", d.clone())], t0 + Duration::from_secs(2), &[]).is_empty(), "the same data again");
        assert_eq!(f.look(&[adv(A, "TPMS1_11", encode(A, 1, 190.0, 25.0, 90, true))], t0 + Duration::from_secs(4), &[]).len(), 1, "new data");
        assert_eq!(f.look(&[adv(A, "TPMS1_11", encode(A, 1, 190.0, 25.0, 90, true))], t0 + Duration::from_secs(30), &[]).len(), 1, "old enough to say again");
    }

    #[test]
    fn what_is_not_a_sensor_is_dropped_and_the_work_is_bounded() {
        let mut f = Filter::default();
        let now = Instant::now();
        let mut advs: Vec<Raw> = (0..1000u32).map(|i| adv([0, 0, 0, 0, (i >> 8) as u8, i as u8], "Speaker", vec![0x4c, 0, 2, 21, 0, 0, 0])).collect();
        advs.push(adv(A, "TPMS", vec![0; 500]));
        advs.push(adv(A, &"N".repeat(500), encode(A, 1, 230.0, 25.0, 90, false)));
        assert!(f.look(&advs, now, &[]).is_empty());
        // 200 sensors with distinct addresses in one look: at most 128 devices are read and 64 remembered.
        let many: Vec<Raw> = (0..200u32).map(|i| { let a = [0x81, 0xe9, 0, 0, (i >> 8) as u8, i as u8]; adv(a, "TPMS", encode(a, 1, 230.0, 25.0, 90, false)) }).collect();
        let got = f.look(&many, now, &[]).len();
        assert!(got <= MAX_REMEMBERED, "{got}");
    }

    #[test]
    fn a_neighbours_sensors_cannot_starve_the_paired_ones() {
        let mut f = Filter::default();
        let t0 = Instant::now();
        let mine = [0x81, 0xe9, 0, 0, 0xff, 0xfe];
        let neighbours: Vec<Raw> = (0..200u32).map(|i| { let a = [0x81, 0xe9, 0, 0, (i >> 8) as u8, i as u8]; adv(a, "TPMS", encode(a, 1, 230.0, 25.0, 90, false)) }).collect();
        // The neighbour's 200 sensors come first and fill the memory; mine, paired, is heard in the same look and after it.
        let mut look = neighbours.clone();
        look.insert(100, adv(mine, "TPMS", encode(mine, 1, 220.0, 25.0, 90, false))); // after 64 others, inside the 128 a look reads
        let out = f.look(&look, t0, &[mine]);
        assert!(out.iter().any(|l| matches!(l, Line::Tpms { id, .. } if id == "BLE-81e90000fffe")), "the paired sensor is heard though the memory was full");
        assert_eq!(f.seen.len(), MAX_REMEMBERED);
        assert!(f.look(&[adv(mine, "TPMS", encode(mine, 1, 220.0, 25.0, 90, false))], t0 + Duration::from_secs(2), &[mine]).is_empty(), "and remembered: held back like any");
        // Unpaired with the memory full (nothing paired): as before, skipped.
        let mut g = Filter::default();
        g.look(&neighbours, t0, &[]);
        assert!(g.look(&[adv(mine, "TPMS", encode(mine, 1, 220.0, 25.0, 90, false))], t0, &[]).is_empty());
        assert_eq!(addr_of_id("BLE-81e90000fffe"), Some(mine));
        assert_eq!((addr_of_id("BLE-81e90000ff"), addr_of_id("TPMS-1"), addr_of_id("BLE-81e90000fffg")), (None, None, None));
    }

    #[test]
    fn a_stop_then_a_quick_start_does_not_leave_a_dead_scan() {
        let s = Scan::default();
        s.running.store(true, Relaxed); // the old thread has not noticed the stop yet
        s.stop();
        s.start(None, |_| {});
        assert!(!s.stop.load(Relaxed), "the stop was cleared: the old thread goes on");
        assert!(s.running());
    }

    #[test]
    fn bluez_properties_become_advertisements_company_id_first() {
        let d = encode(A, 1, 230.0, 25.0, 90, false);
        // encode() puts the company id's two bytes first already; BlueZ keys the dict by the id.
        let (id, payload) = (u16::from_le_bytes([d[0], d[1]]), d[2..].to_vec());
        let mut m: HashMap<u16, Value> = HashMap::new();
        m.insert(id, Value::new(payload));
        let p: HashMap<String, OwnedValue> = HashMap::from([
            ("Address".to_string(), OwnedValue::try_from(Value::from("81:E9:00:00:00:11")).unwrap()),
            ("Name".to_string(), OwnedValue::try_from(Value::from("TPMS1_11")).unwrap()),
            ("ManufacturerData".to_string(), OwnedValue::try_from(Value::from(m)).unwrap()),
        ]);
        let raw = raw_from(&p);
        assert_eq!(raw, [Raw { addr: A, name: "TPMS1_11".into(), data: d }]);
        assert!(raw_from(&HashMap::new()).is_empty());
        assert_eq!(parse_addr("81:e9:00:00:00:11"), Some(A));
        for bad in ["", "81:e9", "81:e9:00:00:00:11:22", "8:e9:00:00:00:11", "zz:e9:00:00:00:11"] {
            assert_eq!(parse_addr(bad), None, "{bad}");
        }
    }

    #[test]
    fn no_bus_is_said_in_words() {
        let s = Scan::default();
        s.start(Some("unix:path=/nonexistent/bus".into()), |_| {});
        for _ in 0..100 {
            std::thread::sleep(Duration::from_millis(50));
            if !s.running() && s.view().line.starts_with("Bluetooth is not available") {
                return;
            }
        }
        panic!("{:?}", s.view());
    }
}
