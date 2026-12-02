// SPDX-License-Identifier: GPL-3.0-or-later
//! USB link to a phone in accessory mode, using nusb's blocking API (`.wait()`).

use std::io::{Read, Write};
use std::thread::sleep;
use std::time::{Duration, Instant};

use nusb::descriptors::TransferType;
use nusb::io::{EndpointRead, EndpointWrite};
use nusb::transfer::{Bulk, ControlIn, ControlOut, ControlType, Direction, In, Out, Recipient};
use nusb::{DeviceInfo, MaybeFuture};

use crate::aoap::{
    ONEAUTO_STRINGS, PROBE_TIMEOUT, ProbeCache, REENUMERATE_TIMEOUT, REQ_GET_PROTOCOL, REQ_SEND_STRING,
    REQ_START, is_accessory, is_candidate, parse_protocol, string_requests,
};
use crate::error::{ProbeResult, TransportError, from_io, no_phone_error, retry_while_reenumerating};

pub(crate) const READ_SIZE: usize = 16 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Lets the session loop wake up to ping and to drain its outbox while the phone is quiet: a touch
/// waits at most this long (G4, R20). A timed-out read keeps its transfer queued, so no data is
/// lost (nusb 0.2.9 `set_read_timeout`).
pub const READ_TIMEOUT: Duration = Duration::from_millis(10);
/// A phone whose Android Auto app died can stay enumerated and stop reading; without this, a
/// write would wait forever (nusb's default is `Duration::MAX`). A timed-out write ends the session.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// A byte pipe to the phone. `read` returns whatever one bulk transfer delivered, or
/// `TransportError::TimedOut` when nothing arrived for a while.
pub trait Link {
    fn read(&mut self) -> Result<Vec<u8>, TransportError>;
    fn write(&mut self, bytes: &[u8]) -> Result<(), TransportError>;
    /// Over TCP 5277 rather than the cable; only the log line differs.
    fn wireless(&self) -> bool {
        false
    }
    /// The session got past the TLS handshake: from then on its errors are not a stale accessory's.
    fn established(&mut self) {}
    /// After a session error: resets the device if it is a stale accessory (`Stale`), so it re-enumerates and the
    /// next session starts clean. True if it did.
    fn reset_stale(&mut self) -> bool {
        false
    }
}

/// When a link resets its device so it re-enumerates (found on the Pi: OneAuto restarted while the phone, already in
/// accessory mode, still talked its earlier session, and every new session failed for ever; and a cable phone half
/// gone to wireless timed out every session for minutes). Only a phone found in accessory mode (not switched by this
/// connect), once per attach: at once when it sent data but its session never got past the TLS handshake (an earlier
/// session's), else at its second failed session in a row; and never within RESET_BACKOFF of the last reset.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stale {
    pub found: bool,
    pub data: bool,
    pub established: bool,
}

/// No reset within this of the last: one that brings the phone back at a new address is a new attach.
pub const RESET_BACKOFF: Duration = Duration::from_secs(60);

/// The attaches whose sessions failed, by bus and address: failed sessions in a row, and whether it was reset (at
/// most 16); and the last reset.
#[derive(Debug, Default)]
pub struct Attaches {
    list: Vec<(String, u32, bool)>,
    last: Option<Instant>,
}

impl Attaches {
    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }
}

impl Stale {
    /// After a failed session on this link: whether to reset its device now.
    pub fn should_reset(&self, key: &str, seen: &mut Attaches, now: Instant) -> bool {
        if !self.found {
            return false;
        }
        let recent = seen.last.is_some_and(|t| now.saturating_duration_since(t) < RESET_BACKOFF);
        let i = match seen.list.iter().position(|(k, ..)| k == key) {
            Some(i) => i,
            None => {
                if seen.list.len() >= 16 {
                    seen.list.remove(0);
                }
                seen.list.push((key.to_string(), 0, false));
                seen.list.len() - 1
            }
        };
        let (_, failures, reset) = &mut seen.list[i];
        *failures = if self.established { 1 } else { *failures + 1 };
        let stale = self.data && !self.established;
        if *reset || recent || !(stale || *failures >= 2) {
            return false;
        }
        *reset = true;
        seen.last = Some(now);
        true
    }
}

/// The attaches seen so far (`Stale`).
static RESET: std::sync::Mutex<Attaches> = std::sync::Mutex::new(Attaches { list: Vec::new(), last: None });

/// A given-up port seen empty this long after it was given up is free again: before, the gap may be its device's own
/// last re-enumeration (a switch to accessory mode, a reset); after it nothing here touches the device, so an empty port
/// is the device unplugged.
pub const GIVE_UP_SETTLE: Duration = Duration::from_secs(10);

/// Bug audit H4: the cable's ports whose device answers the accessory probe but never starts Android Auto (a charging
/// tablet, Android Auto off, its consent declined): two failed sessions in a row that never heard from it (a `Stale` reset
/// of a stuck phone comes first: the failure that resets it gives nothing up), or one switch to accessory mode it
/// ignored. A given-up port is left alone (not probed, switched or counted as a phone, so wireless
/// Android Auto goes on) until its device is unplugged. By port, not address: the device takes a new address at each
/// switch. At most 16 ports.
#[derive(Debug, Default)]
pub struct Silent {
    /// (port, silent sessions in a row, given up since)
    ports: Vec<(String, u32, Option<Instant>)>,
}

impl Silent {
    fn entry(&mut self, port: &str) -> &mut (String, u32, Option<Instant>) {
        let i = match self.ports.iter().position(|(p, ..)| p == port) {
            Some(i) => i,
            None => {
                if self.ports.len() >= 16 {
                    self.ports.remove(0);
                }
                self.ports.push((port.to_string(), 0, None));
                self.ports.len() - 1
            }
        };
        &mut self.ports[i]
    }

    /// A session on `port` failed; `heard`: its device sent something; `reset`: this failure reset the device (`Stale`),
    /// which gets its chance first. True when that gives the port up now.
    pub fn session_failed(&mut self, port: &str, heard: bool, reset: bool, now: Instant) -> bool {
        let (_, silent, given_up) = self.entry(port);
        if given_up.is_some() {
            return false;
        }
        *silent = if heard { 0 } else { *silent + 1 };
        if *silent < 2 || reset {
            return false;
        }
        *given_up = Some(now);
        true
    }

    /// The device on `port` ignored the switch to accessory mode: given up at once.
    pub fn ignored_switch(&mut self, port: &str, now: Instant) {
        self.entry(port).2.get_or_insert(now);
    }

    pub fn given_up(&self, port: &str) -> bool {
        self.ports.iter().any(|(p, _, g)| p == port && g.is_some())
    }

    /// The ports with a device on them now: each given-up port empty GIVE_UP_SETTLE after it was given up is free
    /// again (its device was unplugged). Returns the ports freed.
    pub fn present(&mut self, ports: &[String], now: Instant) -> Vec<String> {
        let gone = |(p, _, g): &(String, u32, Option<Instant>)| g.is_some_and(|t| now.saturating_duration_since(t) >= GIVE_UP_SETTLE) && !ports.contains(p);
        let freed = self.ports.iter().filter(|e| gone(e)).map(|(p, ..)| p.clone()).collect();
        self.ports.retain(|e| !gone(e));
        freed
    }

    pub fn len(&self) -> usize {
        self.ports.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ports.is_empty()
    }
}

/// The cable's given-up ports (`Silent`).
static SILENT: std::sync::Mutex<Silent> = std::sync::Mutex::new(Silent { ports: Vec::new() });

fn silent() -> std::sync::MutexGuard<'static, Silent> {
    SILENT.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl<L: Link + ?Sized> Link for Box<L> {
    fn read(&mut self) -> Result<Vec<u8>, TransportError> {
        (**self).read()
    }
    fn write(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
        (**self).write(bytes)
    }
    fn wireless(&self) -> bool {
        (**self).wireless()
    }
    fn established(&mut self) {
        (**self).established()
    }
    fn reset_stale(&mut self) -> bool {
        (**self).reset_stale()
    }
}

pub struct UsbLink {
    name: String,
    reader: EndpointRead<Bulk>,
    writer: EndpointWrite<Bulk>,
    /// For `reset_stale`: the device, its bus and address, and what the session has seen; and its port (`Silent`).
    device: nusb::Device,
    key: String,
    stale: Stale,
    port: String,
}

impl Link for UsbLink {
    fn read(&mut self) -> Result<Vec<u8>, TransportError> {
        let mut buf = vec![0u8; READ_SIZE];
        let n = self.reader.read(&mut buf).map_err(|e| from_io(&e, &self.name))?;
        if n == 0 {
            return Err(TransportError::Disconnected);
        }
        buf.truncate(n);
        self.stale.data = true;
        Ok(buf)
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
        send(&mut self.writer, bytes).map_err(|e| from_io(&e, &self.name))
    }

    fn established(&mut self) {
        self.stale.established = true;
    }

    fn reset_stale(&mut self) -> bool {
        let now = Instant::now();
        let reset = self.stale.should_reset(&self.key, &mut RESET.lock().unwrap_or_else(std::sync::PoisonError::into_inner), now)
            && match self.device.reset().wait() {
                Ok(()) => true,
                Err(e) => {
                    log::warn!("{}: USB reset: {e}", self.name);
                    false
                }
            };
        if silent().session_failed(&self.port, self.stale.data, reset, now) {
            log::warn!("{}: two sessions in a row with no answer: it doesn't start Android Auto (a tablet charging, or Android Auto off on it); its USB port {} is left alone until it is unplugged", self.name, self.port);
        }
        reset
    }
}

/// The bulk OUT operations a message needs; lets the end-of-transfer rule be tested.
pub trait BulkOut {
    fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()>;
    /// Submits buffered data and terminates the transfer with a short or zero-length packet.
    fn flush_end(&mut self) -> std::io::Result<()>;
}

impl BulkOut for EndpointWrite<Bulk> {
    fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        Write::write_all(self, bytes)
    }
    fn flush_end(&mut self) -> std::io::Result<()> {
        EndpointWrite::flush_end(self).map_err(Into::into)
    }
}

/// Writes one message and ends the transfer. A message that is an exact multiple of the
/// packet size needs the zero-length packet, or the phone keeps waiting for more data.
pub fn send(out: &mut impl BulkOut, bytes: &[u8]) -> std::io::Result<()> {
    out.write_all(bytes)?;
    out.flush_end()
}

fn name(info: &DeviceInfo) -> String {
    format!("{}:{:03} ({:04x}:{:04x})", info.bus_id(), info.device_address(), info.vendor_id(), info.product_id())
}

fn list() -> Result<Vec<DeviceInfo>, TransportError> {
    nusb::list_devices()
        .wait()
        .map(|devices| devices.collect())
        .map_err(|e| from_io(&e.into(), "device list"))
}

/// S-M2: root offers OneAuto only the devices that may be phones (the image's oneauto-usbperm: never storage, audio, HID
/// or a serial chip) and accessories; another device's node stays root's, which makes it no candidate, not a permission
/// problem to report at every scan.
#[cfg(target_os = "linux")]
fn offered(info: &DeviceInfo) -> bool {
    use rustix::fs::{Access, access};
    access(format!("/dev/bus/usb/{:03}/{:03}", info.busnum(), info.device_address()).as_str(), Access::READ_OK | Access::WRITE_OK).is_ok()
}
#[cfg(not(target_os = "linux"))]
fn offered(_: &DeviceInfo) -> bool {
    true
}

/// An accessory-mode device on a port that isn't given up (`Silent`).
fn find_accessory() -> Result<Option<DeviceInfo>, TransportError> {
    Ok(list()?.into_iter().find(free_accessory))
}

fn free_accessory(d: &DeviceInfo) -> bool {
    is_accessory(d.vendor_id(), d.product_id()) && !silent().given_up(&port_key(d))
}

/// The physical port, which stays the same across the device's re-enumerations: bus and port chain ("1-1.3").
fn port_key(info: &DeviceInfo) -> String {
    let chain: Vec<String> = info.port_chain().iter().map(u8::to_string).collect();
    format!("{}-{}", info.bus_id(), chain.join("."))
}

/// The list's ports, for `Silent::present`; each port freed is logged.
fn free_unplugged(devices: &[DeviceInfo]) {
    let ports: Vec<String> = devices.iter().map(port_key).collect();
    for p in silent().present(&ports, Instant::now()) {
        log::info!("USB port {p}: its device was unplugged; a device plugged in there is tried again");
    }
}

fn probe(info: &DeviceInfo) -> (ProbeResult, Option<nusb::Device>) {
    let label = name(info);
    let device = match info.open().wait() {
        Ok(device) => device,
        Err(e) => {
            return match from_io(&e.into(), &label) {
                TransportError::PermissionDenied(_) => (ProbeResult::Refused(label), None),
                _ => (ProbeResult::NotPhone, None),
            };
        }
    };
    let request = ControlIn {
        control_type: ControlType::Vendor,
        recipient: Recipient::Device,
        request: REQ_GET_PROTOCOL,
        value: 0,
        index: 0,
        length: 2,
    };
    match device.control_in(request, PROBE_TIMEOUT).wait().ok().as_deref().and_then(parse_protocol) {
        Some(version) => {
            log::info!("{label} speaks AOAP v{version}");
            (ProbeResult::Phone, Some(device))
        }
        None => (ProbeResult::NotPhone, None),
    }
}

fn switch_to_accessory(device: &nusb::Device, label: &str) -> Result<(), TransportError> {
    let out = |request: u8, index: u16, data: &[u8]| {
        let transfer = ControlOut { control_type: ControlType::Vendor, recipient: Recipient::Device, request, value: 0, index, data };
        device.control_out(transfer, PROBE_TIMEOUT).wait().map_err(|e| from_io(&e.into(), label))
    };
    for (index, bytes) in string_requests(&ONEAUTO_STRINGS) {
        out(REQ_SEND_STRING, index, &bytes)?;
    }
    out(REQ_START, 0, &[])
}

/// Polls until the phone reappears in accessory mode and its node can be opened. Opening is
/// retried inside the window because udev applies the rule's group just after the node appears.
fn wait_for_accessory() -> Result<UsbLink, TransportError> {
    let deadline = Instant::now() + REENUMERATE_TIMEOUT;
    let mut last = TransportError::NoAccessory(REENUMERATE_TIMEOUT);
    while Instant::now() < deadline {
        if let Some(info) = find_accessory()? {
            match open_link(&info, false) {
                Ok(link) => return Ok(link),
                Err(e) if retry_while_reenumerating(&e) => last = e,
                Err(e) => return Err(e),
            }
        }
        sleep(POLL_INTERVAL);
    }
    Err(last)
}

/// `found`: the phone was in accessory mode already, not switched by this connect (`Stale`).
fn open_link(info: &DeviceInfo, found: bool) -> Result<UsbLink, TransportError> {
    let label = name(info);
    let device = info.open().wait().map_err(|e| from_io(&e.into(), &label))?;
    let interface = device.detach_and_claim_interface(0).wait().map_err(|e| from_io(&e.into(), &label))?;
    let descriptor = interface
        .descriptor()
        .ok_or_else(|| TransportError::Usb(format!("{label}: interface 0 has no descriptor")))?;
    let bulk = |dir: Direction| {
        descriptor
            .endpoints()
            .find(|ep| ep.transfer_type() == TransferType::Bulk && ep.direction() == dir)
            .map(|ep| ep.address())
            .ok_or_else(|| TransportError::Usb(format!("{label}: no bulk {dir:?} endpoint")))
    };
    let (in_addr, out_addr) = (bulk(Direction::In)?, bulk(Direction::Out)?);
    let reader = interface.endpoint::<Bulk, In>(in_addr).map_err(|e| from_io(&e.into(), &label))?.reader(READ_SIZE).with_read_timeout(READ_TIMEOUT);
    let writer = interface.endpoint::<Bulk, Out>(out_addr).map_err(|e| from_io(&e.into(), &label))?.writer(READ_SIZE).with_write_timeout(WRITE_TIMEOUT);
    Ok(UsbLink { name: label, reader, writer, device, key: cache_key(info), stale: Stale { found, ..Stale::default() }, port: port_key(info) })
}

fn cache_key(info: &DeviceInfo) -> String {
    format!("{}:{}", info.bus_id(), info.device_address())
}

/// Finds a phone, switches it into accessory mode if needed, and opens the bulk link.
/// Keeps a short memory of devices that are not phones between calls.
#[derive(Debug, Default)]
pub struct PhoneFinder {
    cache: ProbeCache,
    /// Raised the moment a phone shows on the cable (an accessory listed, or a probe that answers), before its switch
    /// ends: the session loop's wired flag (R123).
    pub seen: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl PhoneFinder {
    fn saw_phone(&self) {
        self.seen.iter().for_each(|f| f.store(true, std::sync::atomic::Ordering::Relaxed));
    }

    pub fn connect(&mut self) -> Result<UsbLink, TransportError> {
        let devices = list()?;
        free_unplugged(&devices);
        if let Some(info) = devices.iter().find(|d| free_accessory(d)) {
            self.saw_phone();
            return open_link(info, true);
        }
        self.cache.forget_missing(&devices.iter().map(cache_key).collect::<Vec<_>>());
        let now = Instant::now();
        let mut results = Vec::new();
        let mut phone = None;
        // A given-up port's device is never probed, switched or counted as a phone (H4); one root doesn't offer is no
        // candidate (S-M2).
        for info in devices.into_iter().filter(|d| is_candidate(d.class()) && offered(d) && !silent().given_up(&port_key(d))) {
            let key = cache_key(&info);
            if !self.cache.should_probe(&key, now) {
                continue;
            }
            let (result, device) = probe(&info);
            if result == ProbeResult::NotPhone {
                self.cache.not_a_phone(&key, now);
            }
            results.push(result);
            if let Some(device) = device {
                phone = Some((info, device));
                break;
            }
        }
        let Some((info, device)) = phone else {
            return Err(no_phone_error(&results));
        };
        self.saw_phone();
        let label = name(&info);
        switch_to_accessory(&device, &label)?;
        log::info!("{label} asked to switch to accessory mode");
        drop(device);
        let link = wait_for_accessory();
        if let Err(TransportError::NoAccessory(_)) = &link {
            let port = port_key(&info);
            silent().ignored_switch(&port, Instant::now());
            log::warn!("{label} ignored the switch to accessory mode: it doesn't start Android Auto; its USB port {port} is left alone until it is unplugged");
        }
        link
    }
    /// The USB devices there now, to give `new_phone_since` when a TCP session starts.
    pub fn devices(&mut self) -> Vec<String> {
        list().map(|ds| ds.iter().map(cache_key).collect()).unwrap_or_default()
    }

    /// Whether a phone appeared on the cable since `before` (R123): an accessory, or a new candidate
    /// that answers the AOAP probe. Probes only; the next `connect` switches it.
    pub fn new_phone_since(&mut self, before: &[String]) -> bool {
        let Ok(devices) = list() else { return false };
        free_unplugged(&devices);
        self.cache.forget_missing(&devices.iter().map(cache_key).collect::<Vec<_>>());
        let now = Instant::now();
        for info in devices.into_iter().filter(|d| !before.contains(&cache_key(d)) && !silent().given_up(&port_key(d))) {
            if is_accessory(info.vendor_id(), info.product_id()) {
                return true;
            }
            let key = cache_key(&info);
            if !is_candidate(info.class()) || !offered(&info) || !self.cache.should_probe(&key, now) {
                continue;
            }
            match probe(&info).0 {
                ProbeResult::Phone => return true,
                ProbeResult::NotPhone => self.cache.not_a_phone(&key, now),
                ProbeResult::Refused(_) => {}
            }
        }
        false
    }
}
