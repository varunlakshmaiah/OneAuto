// SPDX-License-Identifier: GPL-3.0-or-later
//! Finding, pairing and reconnecting a Bluetooth OBD-II adapter: the logic, apart from BlueZ (the oneauto crate's
//! `vehicle::btobd` implements [`Bt`] over D-Bus; the tests implement it with a fake adapter).
//!
//! Two kinds of cheap adapter exist. Classic ELM327 clones (Serial Port profile, RFCOMM channel 1) pair with a fixed
//! legacy PIN, almost always `1234` or `0000`; BLE ones (GATT services FFF0 or FFE0, [`crate::ble`]) need no pairing at
//! all. [`likely`] picks them out of a scan by name and by service; [`pair`] tries the PIN list; [`Backoff`] spaces the
//! reconnection attempts; [`Status`] says in plain words what the Devices page should show.

use std::time::Duration;

/// A device a scan found.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    /// AA:BB:CC:DD:EE:FF
    pub addr: String,
    pub name: String,
    pub rssi: Option<i16>,
    pub paired: bool,
    /// Offers the Serial Port profile (UUID 1101).
    pub spp: bool,
    /// Offers a BLE serial service (FFF0 or FFE0).
    pub ble: bool,
    /// Offers a phone's profiles (hands-free audio gateway or Android Auto): never an adapter.
    pub phone: bool,
}

/// The names these adapters advertise, matched anywhere in the name, ignoring case and `-`, `_` and spaces.
/// Sources: the products' own names (Veepeak OBDCheck, Vgate iCar/Pro, OBDLink MX/LX/CX, Vlink/iOS-Vlink, Viecar,
/// Konnwei, Carista-less generic "OBDII", "OBD2", "ELM327", "CHX", "FIXD", "Foseal" "Kobra", "ICAR", "Torque").
pub const NAMES: [&str; 13] = ["OBDII", "OBD2", "ELM327", "VEEPEAK", "VGATE", "ICAR", "OBDLINK", "VLINK", "VIECAR", "KONNWEI", "CHX", "FIXD", "OBDCHECK"];

/// A name that looks like an OBD adapter's.
pub fn name_matches(name: &str) -> bool {
    let n: String = name.chars().filter(|c| !matches!(c, '-' | '_' | ' ')).collect::<String>().to_ascii_uppercase();
    n.len() <= 64 && NAMES.iter().any(|p| n.contains(p))
}

/// Worth showing in the scan list: not a phone, and either named like an adapter or offering a BLE serial service.
/// A bare Serial Port device of any name is listed too, last (some clones are called "Android-Vlink" or by a code).
pub fn likely(f: &Found) -> bool {
    !f.phone && (name_matches(&f.name) || f.ble || f.spp)
}

/// The scan's list: adapters by name first, then the rest of the likely ones, the strongest signal first in each group.
pub fn list(found: &[Found]) -> Vec<Found> {
    let mut v: Vec<Found> = found.iter().filter(|f| likely(f)).cloned().collect();
    v.sort_by_key(|f| (!name_matches(&f.name), std::cmp::Reverse(f.rssi.unwrap_or(-127)), f.addr.clone()));
    v.dedup_by(|a, b| a.addr == b.addr);
    v
}

/// The legacy PINs to try, in order: what the clones ship with.
pub const PINS: [&str; 4] = ["1234", "0000", "6789", "1111"];

/// Why a pairing attempt failed.
#[derive(Clone, Debug, PartialEq)]
pub enum PairError {
    /// The adapter refused the PIN (BlueZ's AuthenticationFailed).
    WrongPin,
    /// Nothing answered in time: out of range, or asleep.
    Timeout,
    /// Anything else, in BlueZ's words.
    Other(String),
}

pub trait Bt {
    /// Looks for devices for `secs` seconds.
    fn scan(&mut self, secs: u64) -> Result<Vec<Found>, String>;
    /// One pairing attempt with `pin`.
    fn pair(&mut self, addr: &str, pin: &str) -> Result<(), PairError>;
    /// Marks the device trusted so BlueZ lets it reconnect by itself.
    fn trust(&mut self, addr: &str) -> Result<(), String>;
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// Paired (with `pin`, "" for a BLE adapter) and remembered.
    Paired { pin: String },
    Failed(String),
}

/// Pairs with `f`: a BLE adapter needs nothing; a classic one is tried with each of [`PINS`] while the answer is
/// "wrong PIN" (anything else stops: the PIN is not the problem). An already paired adapter is only trusted.
pub fn pair(bt: &mut impl Bt, f: &Found) -> Outcome {
    if f.paired || (f.ble && !f.spp) {
        return match bt.trust(&f.addr) {
            Ok(()) => Outcome::Paired { pin: String::new() },
            Err(e) => Outcome::Failed(format!("Could not trust {}: {e}", f.name)),
        };
    }
    for pin in PINS {
        match bt.pair(&f.addr, pin) {
            Ok(()) => {
                return match bt.trust(&f.addr) {
                    Ok(()) => Outcome::Paired { pin: pin.into() },
                    Err(e) => Outcome::Failed(format!("Paired with {}, but could not trust it: {e}", f.name)),
                };
            }
            Err(PairError::WrongPin) => continue,
            Err(PairError::Timeout) => return Outcome::Failed(format!("{} did not answer: plug it in, turn the ignition on, and move the phone away from it", f.name)),
            Err(PairError::Other(e)) => return Outcome::Failed(format!("Pairing with {} failed: {e}", f.name)),
        }
    }
    Outcome::Failed(format!("{} refused every usual PIN ({}). Look for its PIN on the adapter or in its manual", f.name, PINS.join(", ")))
}

/// Seconds between reconnection attempts: 2, 4, 8, ... up to a minute; a success starts it again.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Backoff {
    fails: u32,
}

impl Backoff {
    pub const MAX: Duration = Duration::from_secs(60);

    /// The attempt failed: how long to wait before the next.
    pub fn fail(&mut self) -> Duration {
        self.fails = (self.fails + 1).min(16);
        Duration::from_secs(1u64 << self.fails.min(6)).min(Self::MAX)
    }

    pub fn ok(&mut self) {
        self.fails = 0;
    }

    pub fn fails(&self) -> u32 {
        self.fails
    }
}

/// What the Devices page says about the remembered adapter.
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    /// None remembered.
    None,
    /// Trying; `attempt` counts the failures so far.
    Connecting { name: String, attempt: u32 },
    Connected { name: String },
    /// Connected to the adapter, but the car does not answer: ignition off or a wrong protocol.
    NoCar { name: String },
    /// The adapter is not a working ELM327 (a GPS, a headset...).
    NotAdapter { name: String },
}

impl Status {
    pub fn words(&self) -> String {
        match self {
            Status::None => "No Bluetooth adapter yet: plug it into the car's OBD socket, turn the ignition on, then Scan".into(),
            Status::Connecting { name, attempt: 0 } => format!("Connecting to {name}"),
            Status::Connecting { name, attempt } => format!("{name} is not answering (try {attempt}): is it plugged in and the ignition on? Trying again"),
            Status::Connected { name } => format!("Connected to {name}"),
            Status::NoCar { name } => format!("{name} is connected, but the car does not answer: turn the ignition on"),
            Status::NotAdapter { name } => format!("{name} is not an OBD-II adapter: remove it and Scan again"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(addr: &str, name: &str, rssi: i16) -> Found {
        Found { addr: addr.into(), name: name.into(), rssi: Some(rssi), paired: false, spp: false, ble: false, phone: false }
    }

    #[test]
    fn names_of_the_common_adapters_match() {
        for n in ["OBDII", "OBD II", "obdii-2", "ELM327 v1.5", "Veepeak OBDCheck BLE", "VEEPEAK", "V-GATE iCar Pro", "Vgate", "OBDLink MX+", "IOS-Vlink", "V-LINK", "Viecar", "KONNWEI", "OBD2", "FIXD"] {
            assert!(name_matches(n), "{n}");
        }
        for n in ["", "JBL Flip 5", "Pixel 8", "Galaxy Buds", "MyCar Audio"] {
            assert!(!name_matches(n), "{n}");
        }
        assert!(!name_matches(&"OBD2".repeat(100)), "a name that long is not one");
    }

    #[test]
    fn list_puts_named_adapters_first_drops_phones_and_unknowns() {
        let mut spp = dev("00:00:00:00:00:03", "Mystery", -80);
        spp.spp = true;
        let mut phone = dev("00:00:00:00:00:04", "OBDII Phone", -30);
        phone.phone = true;
        let mut ble = dev("00:00:00:00:00:05", "", -50);
        ble.ble = true;
        let found = [dev("00:00:00:00:00:01", "OBDII", -70), dev("00:00:00:00:00:02", "VEEPEAK", -60), spp, phone, ble, dev("00:00:00:00:00:06", "Speaker", -20), dev("00:00:00:00:00:02", "VEEPEAK", -60)];
        let l: Vec<_> = list(&found).into_iter().map(|f| f.addr.chars().last().unwrap()).collect();
        assert_eq!(l, ['2', '1', '5', '3'], "named by signal, then the BLE one, then the bare SPP one");
    }

    struct Fake {
        pin: &'static str,
        tried: Vec<String>,
        mode: Option<PairError>,
        trusted: bool,
    }

    impl Bt for Fake {
        fn scan(&mut self, _s: u64) -> Result<Vec<Found>, String> {
            Ok(Vec::new())
        }
        fn pair(&mut self, _a: &str, pin: &str) -> Result<(), PairError> {
            self.tried.push(pin.into());
            if let Some(e) = &self.mode {
                return Err(e.clone());
            }
            if pin == self.pin { Ok(()) } else { Err(PairError::WrongPin) }
        }
        fn trust(&mut self, _a: &str) -> Result<(), String> {
            self.trusted = true;
            Ok(())
        }
    }

    fn fake(pin: &'static str) -> Fake {
        Fake { pin, tried: Vec::new(), mode: None, trusted: false }
    }

    #[test]
    fn the_pin_list_is_walked_until_one_fits() {
        let mut bt = fake("0000");
        assert_eq!(pair(&mut bt, &dev("A", "OBDII", -50)), Outcome::Paired { pin: "0000".into() });
        assert_eq!(bt.tried, ["1234", "0000"]);
        assert!(bt.trusted);
        let mut bt = fake("4321");
        let Outcome::Failed(why) = pair(&mut bt, &dev("A", "OBDII", -50)) else { panic!() };
        assert!(why.contains("refused every usual PIN") && why.contains("1234"), "{why}");
        assert_eq!(bt.tried.len(), PINS.len());
        assert!(!bt.trusted);
    }

    #[test]
    fn a_timeout_or_other_error_stops_the_walk_and_says_why() {
        let mut bt = fake("1234");
        bt.mode = Some(PairError::Timeout);
        let Outcome::Failed(why) = pair(&mut bt, &dev("A", "OBDII", -50)) else { panic!() };
        assert!(why.contains("did not answer") && why.contains("ignition"), "{why}");
        assert_eq!(bt.tried, ["1234"]);
        bt.mode = Some(PairError::Other("Page Timeout".into()));
        let Outcome::Failed(why) = pair(&mut bt, &dev("A", "OBDII", -50)) else { panic!() };
        assert!(why.contains("Page Timeout"));
    }

    #[test]
    fn ble_and_already_paired_adapters_are_only_trusted() {
        let mut bt = fake("none");
        let mut f = dev("A", "VEEPEAK", -50);
        f.ble = true;
        assert_eq!(pair(&mut bt, &f), Outcome::Paired { pin: String::new() });
        assert!(bt.tried.is_empty() && bt.trusted);
        let mut f = dev("B", "OBDII", -50);
        f.paired = true;
        f.spp = true;
        assert_eq!(pair(&mut fake("none"), &f), Outcome::Paired { pin: String::new() });
    }

    #[test]
    fn backoff_doubles_to_a_minute_and_starts_over() {
        let mut b = Backoff::default();
        let waits: Vec<u64> = (0..9).map(|_| b.fail().as_secs()).collect();
        assert_eq!(waits, [2, 4, 8, 16, 32, 60, 60, 60, 60]);
        b.ok();
        assert_eq!(b.fail().as_secs(), 2);
        for _ in 0..100 {
            assert!(b.fail() <= Backoff::MAX);
        }
    }

    #[test]
    fn status_words_are_plain() {
        assert!(Status::None.words().contains("Scan"));
        assert_eq!(Status::Connected { name: "OBDII".into() }.words(), "Connected to OBDII");
        assert!(Status::Connecting { name: "OBDII".into(), attempt: 3 }.words().contains("not answering"));
        assert!(Status::NoCar { name: "OBDII".into() }.words().contains("ignition"));
        assert!(Status::NotAdapter { name: "GPS".into() }.words().contains("not an OBD-II adapter"));
    }
}
