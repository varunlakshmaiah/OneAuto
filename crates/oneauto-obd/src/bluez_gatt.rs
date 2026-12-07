// SPDX-License-Identifier: GPL-3.0-or-later
//! The BLE ELM327's GATT link over BlueZ (the broker's `L <address>`): [`BluezGatt`] is [`crate::ble::Gatt`] on top of
//! [`GattBus`], the few BlueZ D-Bus calls it needs (`Device1.Connect`, the object tree's `GattCharacteristic1`s,
//! `WriteValue`, `StartNotify`, the `Value` property changing). [`ZbusBus`] (Linux) is the real bus; the tests use a fake
//! that models a clone's FFF0 service. UNVERIFIED against a real adapter or a real bluetoothd.
//!
//! The write size follows the characteristic's `MTU` property (ATT MTU minus the 3-byte header, at most 244) and is 20
//! (the default MTU of 23) when BlueZ does not say; a write goes without response when the characteristic offers that.

use std::io;
use std::time::Duration;

use crate::ble::{CHUNK, Gatt, SERVICES, uuid};

/// A characteristic BlueZ knows under a device.
#[derive(Clone, Debug, PartialEq)]
pub struct Char {
    pub path: String,
    /// 16-bit service and characteristic UUIDs (from the Bluetooth base UUID); others are not listed.
    pub service: u16,
    pub uuid: u16,
    pub flags: Vec<String>,
    pub mtu: Option<u16>,
}

pub trait GattBus: Send {
    /// Connects the device and waits (up to `timeout`) for its services to resolve.
    fn connect(&mut self, device: &str, timeout: Duration) -> io::Result<()>;
    fn characteristics(&mut self, device: &str) -> io::Result<Vec<Char>>;
    fn write(&mut self, c: &Char, data: &[u8], no_response: bool) -> io::Result<()>;
    fn start_notify(&mut self, c: &Char) -> io::Result<()>;
    /// The next value notification of `c`, waiting up to `timeout`; a lost connection is an error.
    fn value(&mut self, c: &Char, timeout: Duration) -> io::Result<Option<Vec<u8>>>;
}

/// "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF" for an address.
pub fn device_path(address: &str) -> String {
    format!("/org/bluez/hci0/dev_{}", address.replace(':', "_").to_ascii_uppercase())
}

/// The 16-bit form of a 128-bit Bluetooth base UUID.
pub fn short(u: &str) -> Option<u16> {
    let u = u.to_ascii_lowercase();
    let rest = u.strip_prefix("0000")?;
    let (s, tail) = rest.split_at(4);
    (tail == "-0000-1000-8000-00805f9b34fb").then(|| u16::from_str_radix(s, 16).ok()).flatten()
}

pub struct BluezGatt<B: GattBus> {
    bus: B,
    notify: Char,
    write: Char,
    no_response: bool,
    chunk: usize,
}

impl<B: GattBus> BluezGatt<B> {
    /// Connects `address`, finds the first of [`SERVICES`] it offers whole and subscribes to its notifications.
    pub fn open(mut bus: B, address: &str, timeout: Duration) -> io::Result<Self> {
        let dev = device_path(address);
        bus.connect(&dev, timeout)?;
        let chars = bus.characteristics(&dev)?;
        let have: Vec<(u16, u16)> = chars.iter().map(|c| (c.service, c.uuid)).collect();
        let (svc, n, w) = crate::ble::pick(&have).ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "no FFF0 or FFE0 serial service"))?;
        let find = |u: u16| chars.iter().find(|c| c.service == svc && c.uuid == u).cloned();
        let (notify, write) = (find(n).ok_or(io::ErrorKind::NotFound)?, find(w).ok_or(io::ErrorKind::NotFound)?);
        if !notify.flags.iter().any(|f| f == "notify" || f == "indicate") || !write.flags.iter().any(|f| f.starts_with("write")) {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "the serial characteristics cannot notify and write"));
        }
        bus.start_notify(&notify)?;
        let no_response = write.flags.iter().any(|f| f == "write-without-response");
        // ATT MTU minus the 3-byte header; a missing or silly figure is the default MTU's 20.
        let chunk = write.mtu.map_or(CHUNK, |m| usize::from(m).saturating_sub(3).clamp(CHUNK, 244));
        Ok(BluezGatt { bus, notify, write, no_response, chunk })
    }
}

impl<B: GattBus> Gatt for BluezGatt<B> {
    fn chunk(&self) -> usize {
        self.chunk
    }

    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        self.bus.write(&self.write, data, self.no_response)
    }

    fn notify(&mut self, timeout: Duration) -> io::Result<Option<Vec<u8>>> {
        self.bus.value(&self.notify, timeout)
    }
}

/// A service's 128-bit UUID as BlueZ writes it (for the callers that print it).
pub fn service_uuid(i: usize) -> String {
    uuid(SERVICES[i.min(SERVICES.len() - 1)].0)
}

#[cfg(target_os = "linux")]
pub use zbus_bus::ZbusBus;

#[cfg(target_os = "linux")]
mod zbus_bus {
    use super::*;
    use std::collections::HashMap;
    use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
    use std::time::Instant;
    use zbus::blocking::{Connection, Proxy};
    use zbus::zvariant::{OwnedValue, Value};

    const BLUEZ: &str = "org.bluez";

    fn io_err(e: impl std::fmt::Display) -> io::Error {
        io::Error::other(e.to_string())
    }

    pub struct ZbusBus {
        conn: Connection,
        values: Option<Receiver<Vec<u8>>>,
        /// The thread that carries the characteristic's notifications to `values`.
        pump: Option<std::thread::JoinHandle<()>>,
    }

    /// The link ends with the bus: closing the connection wakes the notification thread (which waits for the signal stream and
    /// holds a clone of the connection, so the stream alone never ends) and it returns, instead of living on after every
    /// disconnect.
    impl Drop for ZbusBus {
        fn drop(&mut self) {
            let _ = self.conn.clone().close();
        }
    }

    impl ZbusBus {
        /// The system bus (or `address`, for tests with a private dbus-daemon).
        pub fn new(address: Option<&str>) -> io::Result<Self> {
            let b = match address {
                Some(a) => zbus::blocking::connection::Builder::address(a),
                None => zbus::blocking::connection::Builder::system(),
            };
            let conn = b.and_then(|b| b.method_timeout(Duration::from_secs(20)).build()).map_err(io_err)?;
            Ok(ZbusBus { conn, values: None, pump: None })
        }

        /// The notification thread: the stream's values to `values`, until the stream ends (the bus closed) or nobody reads.
        fn pump(&mut self, mut changes: zbus::proxy::PropertyStream<'static, Vec<u8>>) -> io::Result<()> {
            use futures_lite::{StreamExt, future::or};
            let (tx, rx) = channel();
            self.values = Some(rx);
            let conn = self.conn.inner().clone();
            self.pump = Some(
                std::thread::Builder::new()
                    .name("obd-gatt".into())
                    .spawn(move || {
                        zbus::block_on(async move {
                            loop {
                                let next = or(changes.next(), async {
                                    conn.closed().await;
                                    None
                                })
                                .await;
                                let Some(ch) = next else { return };
                                let Ok(v) = ch.get().await else { continue };
                                if tx.send(v).is_err() {
                                    return;
                                }
                            }
                        })
                    })
                    .map_err(io_err)?,
            );
            Ok(())
        }

        fn proxy(&self, path: &str, iface: &'static str) -> io::Result<Proxy<'static>> {
            Proxy::new(&self.conn, BLUEZ, path.to_string(), iface).map_err(io_err)
        }
    }

    impl GattBus for ZbusBus {
        fn connect(&mut self, device: &str, timeout: Duration) -> io::Result<()> {
            let p = self.proxy(device, "org.bluez.Device1")?;
            p.call_method("Connect", &()).map_err(io_err)?;
            let end = Instant::now() + timeout;
            while Instant::now() < end {
                if p.get_property::<bool>("ServicesResolved").unwrap_or(false) {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(io::ErrorKind::TimedOut.into())
        }

        fn characteristics(&mut self, device: &str) -> io::Result<Vec<Char>> {
            let om = zbus::blocking::fdo::ObjectManagerProxy::new(&self.conn, BLUEZ, "/").map_err(io_err)?;
            let objects = om.get_managed_objects().map_err(io_err)?;
            // Services under this device: their path to their UUID; then the characteristics under those.
            let services: HashMap<String, u16> = objects
                .iter()
                .filter(|(p, _)| p.as_str().starts_with(device))
                .filter_map(|(p, i)| {
                    let s = i.get("org.bluez.GattService1")?;
                    let u: String = s.get("UUID").and_then(|v| v.try_to_owned().ok()).and_then(|v: OwnedValue| String::try_from(v).ok())?;
                    Some((p.to_string(), short(&u)?))
                })
                .collect();
            let mut out = Vec::new();
            for (p, i) in &objects {
                let Some(c) = i.get("org.bluez.GattCharacteristic1") else { continue };
                let Some(Value::ObjectPath(sp)) = c.get("Service").map(|v| &**v) else { continue };
                let (Some(&service), Some(u)) = (services.get(sp.as_str()), c.get("UUID").and_then(|v| String::try_from(v.try_to_owned().ok()?).ok())) else { continue };
                let Some(uuid) = short(&u) else { continue };
                let flags = match c.get("Flags").map(|v| &**v) {
                    Some(Value::Array(a)) => a.iter().filter_map(|v| if let Value::Str(s) = v { Some(s.to_string()) } else { None }).collect(),
                    _ => Vec::new(),
                };
                let mtu = c.get("MTU").and_then(|v| u16::try_from(v.try_to_owned().ok()?).ok());
                out.push(Char { path: p.to_string(), service, uuid, flags, mtu });
            }
            out.sort_by(|a, b| a.path.cmp(&b.path));
            Ok(out)
        }

        fn write(&mut self, c: &Char, data: &[u8], no_response: bool) -> io::Result<()> {
            let p = self.proxy(&c.path, "org.bluez.GattCharacteristic1")?;
            let mut opts: HashMap<&str, Value> = HashMap::new();
            opts.insert("type", Value::from(if no_response { "command" } else { "request" }));
            p.call_method("WriteValue", &(data.to_vec(), opts)).map(|_| ()).map_err(io_err)
        }

        fn start_notify(&mut self, c: &Char) -> io::Result<()> {
            let p = self.proxy(&c.path, "org.bluez.GattCharacteristic1")?;
            let changes = zbus::block_on(p.inner().receive_property_changed::<Vec<u8>>("Value"));
            p.call_method("StartNotify", &()).map_err(io_err)?;
            self.pump(changes)
        }

        fn value(&mut self, _c: &Char, timeout: Duration) -> io::Result<Option<Vec<u8>>> {
            let Some(rx) = &self.values else { return Err(io::ErrorKind::NotConnected.into()) };
            match rx.recv_timeout(timeout) {
                Ok(v) => Ok(Some(v)),
                Err(RecvTimeoutError::Timeout) => Ok(None),
                Err(RecvTimeoutError::Disconnected) => Err(io::ErrorKind::BrokenPipe.into()),
            }
        }
    }

    /// A private dbus-daemon: the notification thread of a bus that is dropped (a disconnect) must end.
    #[cfg(test)]
    mod tests {
        use super::*;
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};

        #[test]
        fn the_notification_thread_ends_with_the_bus() {
            let dir = std::env::temp_dir().join(format!("oneauto-obd-gatt-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let conf = dir.join("bus.conf");
            std::fs::write(&conf, r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig><type>session</type><listen>unix:tmpdir=/tmp</listen><auth>EXTERNAL</auth>
<policy context="default"><allow user="*"/><allow own="*"/><allow send_destination="*"/><allow receive_sender="*"/></policy></busconfig>"#).unwrap();
            let Ok(mut child) = Command::new("dbus-daemon").args(["--nofork", "--print-address", &format!("--config-file={}", conf.display())]).stdout(Stdio::piped()).spawn() else {
                eprintln!("no dbus-daemon here: the thread-leak test is skipped");
                return;
            };
            let mut addr = String::new();
            BufReader::new(child.stdout.take().unwrap()).read_line(&mut addr).unwrap();
            let mut bus = ZbusBus::new(Some(addr.trim())).unwrap();
            let p = bus.proxy("/org/bluez/hci0/dev_AA/service0001/char0002", "org.bluez.GattCharacteristic1").unwrap();
            let changes = zbus::block_on(p.inner().receive_property_changed::<Vec<u8>>("Value"));
            bus.pump(changes).unwrap();
            let h = bus.pump.take().unwrap();
            std::thread::sleep(Duration::from_millis(200));
            assert!(!h.is_finished(), "the thread waits for notifications while the bus is up");
            drop(bus);
            let end = Instant::now() + Duration::from_secs(5);
            while !h.is_finished() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(50));
            }
            let ended = h.is_finished();
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_dir_all(&dir);
            assert!(ended, "the obd-gatt thread outlived its bus (one leaked per reconnect)");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ble::BleLink;
    use crate::elm::Elm;
    use crate::sim::SimLink;
    use crate::Link;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    /// A clone's GATT tree behind the bus, the simulated ELM327 behind the characteristics.
    struct Fake {
        chars: Vec<Char>,
        sim: SimLink,
        out: VecDeque<Vec<u8>>,
        writes: Arc<Mutex<Vec<(usize, bool)>>>,
        connected: bool,
        notifying: bool,
        chunk: usize,
    }

    fn c(path: &str, service: u16, uuid: u16, flags: &[&str], mtu: Option<u16>) -> Char {
        Char { path: path.into(), service, uuid, flags: flags.iter().map(|s| s.to_string()).collect(), mtu }
    }

    fn fake(chars: Vec<Char>) -> Fake {
        Fake { chars, sim: SimLink::new(), out: VecDeque::new(), writes: Arc::default(), connected: false, notifying: false, chunk: 20 }
    }

    impl GattBus for Fake {
        fn connect(&mut self, device: &str, _t: Duration) -> io::Result<()> {
            assert_eq!(device, "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF");
            self.connected = true;
            Ok(())
        }
        fn characteristics(&mut self, _d: &str) -> io::Result<Vec<Char>> {
            Ok(self.chars.clone())
        }
        fn write(&mut self, ch: &Char, data: &[u8], no_response: bool) -> io::Result<()> {
            assert!(self.notifying && ch.flags.iter().any(|f| f.starts_with("write")));
            self.writes.lock().unwrap().push((data.len(), no_response));
            self.sim.send(data)
        }
        fn start_notify(&mut self, ch: &Char) -> io::Result<()> {
            assert!(ch.flags.contains(&"notify".to_string()));
            self.notifying = true;
            Ok(())
        }
        fn value(&mut self, _c: &Char, timeout: Duration) -> io::Result<Option<Vec<u8>>> {
            if self.out.is_empty() {
                let mut b = [0u8; 256];
                let n = self.sim.recv(&mut b, timeout)?;
                self.out.extend(b[..n].chunks(self.chunk).map(<[u8]>::to_vec));
            }
            Ok(self.out.pop_front())
        }
    }

    fn tree(mtu: Option<u16>) -> Vec<Char> {
        vec![c("/s/c1", 0xFFF0, 0xFFF1, &["notify"], None), c("/s/c2", 0xFFF0, 0xFFF2, &["write-without-response", "write"], mtu), c("/s/c3", 0x180A, 0x2A29, &["read"], None)]
    }

    #[test]
    fn the_engine_runs_over_bluez_gatt_with_20_byte_chunks() {
        let g = BluezGatt::open(fake(tree(None)), "aa:bb:cc:dd:ee:ff", Duration::from_secs(1)).unwrap();
        assert_eq!(g.chunk(), 20);
        let mut elm = Elm::connect(BleLink::new(g)).unwrap();
        elm.discover().unwrap();
        assert_eq!(elm.pid(0x0D).unwrap().len(), 1);
    }

    #[test]
    fn a_negotiated_mtu_sets_the_write_size_and_is_bounded() {
        assert_eq!(BluezGatt::open(fake(tree(Some(185))), "AA:BB:CC:DD:EE:FF", Duration::ZERO).unwrap().chunk(), 182);
        assert_eq!(BluezGatt::open(fake(tree(Some(23))), "AA:BB:CC:DD:EE:FF", Duration::ZERO).unwrap().chunk(), 20);
        assert_eq!(BluezGatt::open(fake(tree(Some(1))), "AA:BB:CC:DD:EE:FF", Duration::ZERO).unwrap().chunk(), 20);
        assert_eq!(BluezGatt::open(fake(tree(Some(65535))), "AA:BB:CC:DD:EE:FF", Duration::ZERO).unwrap().chunk(), 244);
    }

    #[test]
    fn writes_go_without_response_when_offered_and_long_commands_are_split() {
        let f = fake(tree(None));
        let writes = f.writes.clone();
        let mut l = BleLink::new(BluezGatt::open(f, "AA:BB:CC:DD:EE:FF", Duration::ZERO).unwrap());
        l.send(&[b'A'; 45]).unwrap();
        assert_eq!(*writes.lock().unwrap(), [(20, true), (20, true), (5, true)]);
        let f = fake(tree(Some(100)));
        let writes = f.writes.clone();
        let mut l = BleLink::new(BluezGatt::open(f, "AA:BB:CC:DD:EE:FF", Duration::ZERO).unwrap());
        l.send(&[b'A'; 120]).unwrap();
        assert_eq!(*writes.lock().unwrap(), [(97, true), (23, true)], "MTU 100 less the header");
    }

    #[test]
    fn a_device_without_the_serial_service_or_with_the_wrong_flags_is_refused() {
        let no_service = vec![c("/s/c3", 0x180A, 0x2A29, &["read"], None)];
        assert_eq!(BluezGatt::open(fake(no_service), "AA:BB:CC:DD:EE:FF", Duration::ZERO).err().unwrap().kind(), io::ErrorKind::Unsupported);
        let read_only = vec![c("/s/c1", 0xFFF0, 0xFFF1, &["read"], None), c("/s/c2", 0xFFF0, 0xFFF2, &["write"], None)];
        assert_eq!(BluezGatt::open(fake(read_only), "AA:BB:CC:DD:EE:FF", Duration::ZERO).err().unwrap().kind(), io::ErrorKind::Unsupported);
        // FFE0's one characteristic both notifies and writes; with response when it does not offer the other.
        let ffe0 = vec![c("/s/c1", 0xFFE0, 0xFFE1, &["notify", "write"], None)];
        assert!(BluezGatt::open(fake(ffe0), "AA:BB:CC:DD:EE:FF", Duration::ZERO).is_ok());
    }

    #[test]
    fn uuids() {
        assert_eq!(short("0000fff1-0000-1000-8000-00805f9b34fb"), Some(0xFFF1));
        assert_eq!(short("0000FFF1-0000-1000-8000-00805F9B34FB"), Some(0xFFF1));
        assert_eq!(short("6e400001-b5a3-f393-e0a9-e50e24dcca9e"), None);
        assert_eq!(short(""), None);
        assert_eq!(device_path("aa:bb:cc:dd:ee:ff"), "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF");
        assert_eq!(service_uuid(0), "0000fff0-0000-1000-8000-00805f9b34fb");
    }
}
