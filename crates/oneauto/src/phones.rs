// SPDX-License-Identifier: GPL-3.0-or-later
//! Which phone the next session is with (R123): the cable's first each round, else one that
//! connects to TCP 5277 within the round. A phone plugged in during a TCP session ends it.

use std::net::{SocketAddr, SocketAddrV4, TcpListener};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, Weak};
use std::thread::sleep;
use std::time::{Duration, Instant};

use aa_transport::error::TransportError;
use aa_transport::tcp::TcpLink;
use aa_transport::usb::{Link, PhoneFinder};

use crate::session::RETRY_NO_PHONE;

/// The AP's own address: never 0.0.0.0, so 5277 is on no other interface (R121).
pub const AP_ADDR: SocketAddrV4 = SocketAddrV4::new(std::net::Ipv4Addr::new(10, 77, 0, 1), 5277);
/// How often the round looks for a TCP phone, and a TCP session's watcher for a second one.
const ACCEPT_POLL: Duration = Duration::from_millis(10);
const REFUSE_POLL: Duration = Duration::from_millis(100);
/// How often a TCP session's watcher lists USB devices (R123).
const USB_WATCH: Duration = Duration::from_secs(1);
/// The wired flag holds this long after the cable's phone was last seen (its session's end included): it re-enumerates
/// between its sessions, and the wireless side must not jump in meanwhile (the maintainer's Pi: AA juggled between the two).
pub const WIRED_GRACE: Duration = Duration::from_secs(10);

/// The cable's side, a trait so the tests can stand in for `PhoneFinder`.
pub trait UsbSide: Send {
    fn connect(&mut self) -> Result<Box<dyn Link>, TransportError>;
    fn devices(&mut self) -> Vec<String>;
    fn new_phone_since(&mut self, before: &[String]) -> bool;
    /// The flag to raise the moment a phone shows on the cable (its AOAP probe answers, or an accessory is listed),
    /// before its switch to accessory mode ends.
    fn on_phone(&mut self, _seen: Arc<AtomicBool>) {}
}

impl UsbSide for PhoneFinder {
    fn connect(&mut self) -> Result<Box<dyn Link>, TransportError> {
        PhoneFinder::connect(self).map(|l| Box::new(l) as Box<dyn Link>)
    }
    fn devices(&mut self) -> Vec<String> {
        PhoneFinder::devices(self)
    }
    fn new_phone_since(&mut self, before: &[String]) -> bool {
        PhoneFinder::new_phone_since(self, before)
    }
    fn on_phone(&mut self, seen: Arc<AtomicBool>) {
        self.seen = Some(seen);
    }
}

/// The wired flag (R123: no StartRequest, no paging): set from a cable phone's first sign (the AOAP probe, the TCP
/// session's watcher), held through its switch to accessory mode and its session's retries, and `grace` after its last
/// sign; cleared at once by a TCP session.
struct Presence {
    wired: Arc<AtomicBool>,
    until: Mutex<Option<Instant>>,
    grace: Duration,
}

impl Presence {
    fn seen(&self) {
        self.wired.store(true, Relaxed);
        *lock(&self.until) = Some(Instant::now() + self.grace);
    }

    /// Clears the flag once the grace since the last sign is over.
    fn expire(&self) {
        let mut until = lock(&self.until);
        if until.is_none_or(|u| Instant::now() >= u) {
            self.wired.store(false, Relaxed);
            *until = None;
        }
    }

    fn wireless(&self) {
        self.wired.store(false, Relaxed);
        *lock(&self.until) = None;
    }
}

pub struct Phones {
    usb: Arc<Mutex<Box<dyn UsbSide>>>,
    listener: Arc<Mutex<Option<TcpListener>>>,
    wired_active: Arc<AtomicBool>,
    presence: Arc<Presence>,
    /// The last round's link was the cable's: its session has just ended, a sign of the phone.
    wired_round: bool,
    /// A link is out, USB or TCP: the wireless side doesn't page meanwhile (R115).
    session_active: Arc<AtomicBool>,
    /// A cable session got past its handshake (`Cable`): the wireless side's `PhoneSide::cable_ran`.
    cable_ran: Arc<AtomicBool>,
}

/// A cable link that says when its session gets going (`Link::established`), for the wireless side's hold after the
/// cable: a phone that ran Android Auto leaving is the driver leaving; a device that never did (a charging tablet,
/// bug audit H4) is not.
struct Cable {
    link: Box<dyn Link>,
    ran: Arc<AtomicBool>,
}

impl Link for Cable {
    fn read(&mut self) -> Result<Vec<u8>, TransportError> {
        self.link.read()
    }
    fn write(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
        self.link.write(bytes)
    }
    fn established(&mut self) {
        self.ran.store(true, Relaxed);
        self.link.established();
    }
    fn reset_stale(&mut self) -> bool {
        self.link.reset_stale()
    }
}

impl Phones {
    pub fn new(mut usb: Box<dyn UsbSide>) -> Self {
        let wired_active = Arc::new(AtomicBool::new(false));
        usb.on_phone(wired_active.clone());
        let presence = Arc::new(Presence { wired: wired_active.clone(), until: Mutex::new(None), grace: WIRED_GRACE });
        Self { usb: Arc::new(Mutex::new(usb)), listener: Arc::default(), wired_active, presence, wired_round: false, session_active: Arc::default(), cable_ran: Arc::default() }
    }

    /// `WIRED_GRACE` in place of its default (the tests).
    pub fn with_grace(mut self, grace: Duration) -> Self {
        self.presence = Arc::new(Presence { wired: self.wired_active.clone(), until: Mutex::new(None), grace });
        self
    }

    /// What the wireless thread needs: the listener to open at ap-ready, and the session flags.
    pub fn wireless_side(&self) -> aa_wireless::PhoneSide {
        let listener = self.listener.clone();
        aa_wireless::PhoneSide { listen: Box::new(move |addr| bind(&listener, addr)), wired: self.wired_active.clone(), session: self.session_active.clone(), cable_ran: self.cable_ran.clone() }
    }

    /// USB first. Without a listener (no Wi-Fi) that is all, as before M5; with one, a failed USB
    /// round waits up to RETRY_NO_PHONE for a TCP phone, then tries the cable once more.
    pub fn connect(&mut self) -> Result<Box<dyn Link>, TransportError> {
        self.session_active.store(false, Relaxed);
        if std::mem::take(&mut self.wired_round) {
            self.presence.seen(); // the cable's session just ended: the phone is re-enumerating, or still there
        }
        self.presence.expire();
        let ran = self.cable_ran.clone();
        let link = self.find().map(|l| if l.wireless() { l } else { Box::new(Cable { link: l, ran }) as Box<dyn Link> });
        match &link {
            Ok(l) if l.wireless() => self.presence.wireless(),
            Ok(_) => {
                self.presence.seen();
                self.wired_round = true;
            }
            Err(TransportError::NoPhone) => self.presence.expire(),
            // A phone on the cable that failed to come up (its probe raised the flag): it is there.
            Err(_) if self.wired_active.load(Relaxed) => self.presence.seen(),
            Err(_) => {}
        }
        self.session_active.store(link.is_ok(), Relaxed);
        link
    }

    fn find(&mut self) -> Result<Box<dyn Link>, TransportError> {
        let wifi = lock(&self.listener).is_some();
        let (before, usb) = {
            let mut usb = lock(&self.usb);
            // Listed before the USB try: a phone plugged in after it is new to the watcher.
            (if wifi { usb.devices() } else { vec![] }, usb.connect())
        };
        let err = match usb {
            Ok(link) => return Ok(link),
            Err(e) if !wifi => return Err(e),
            // A cable phone is there, or was within the grace: no TCP phone meanwhile (R123).
            Err(e) if self.wired_active.load(Relaxed) => return Err(e),
            Err(e) => e,
        };
        let deadline = Instant::now() + RETRY_NO_PHONE;
        while Instant::now() < deadline {
            let accepted = lock(&self.listener).as_ref().and_then(|l| l.accept().ok());
            if let Some((stream, peer)) = accepted {
                if !matches!(err, TransportError::NoPhone) {
                    log::warn!("{err}");
                }
                let preempt = Arc::new(AtomicBool::new(false));
                match stream.set_nonblocking(false).and_then(|()| TcpLink::new(stream, preempt.clone())) {
                    Ok(link) => {
                        log::info!("{peer} accepted on 5277");
                        match crate::boot::since_boot() {
                            Some(t) => log::info!("wireless: tcp {:.2}s", t.as_secs_f64()),
                            None => log::info!("wireless: tcp ?s"),
                        }
                        self.watch(Arc::downgrade(&preempt), before);
                        return Ok(Box::new(link));
                    }
                    Err(e) => log::warn!("phone {peer}: {e}"),
                }
            }
            sleep(ACCEPT_POLL);
        }
        // Carry 8 (Task 5's Minor 1): the window was this round's wait, and main sleeps after it too, so the cable is
        // tried again here: a phone plugged in meanwhile is found within about 1 s, as without Wi-Fi.
        lock(&self.usb).connect()
    }

    /// While the TCP session's link lives: closes any other TCP phone, and preempts on a phone
    /// on the cable that wasn't there at the start (R123).
    fn watch(&self, preempt: Weak<AtomicBool>, before: Vec<String>) {
        let (usb, listener, presence) = (self.usb.clone(), self.listener.clone(), self.presence.clone());
        let mut looked = Instant::now();
        let run = move || {
            while let Some(flag) = preempt.upgrade() {
                while let Some((_, peer)) = lock(&listener).as_ref().and_then(|l| l.accept().ok()) {
                    log::info!("phone {peer} over wifi closed: a session is running");
                }
                if looked.elapsed() >= USB_WATCH {
                    looked = Instant::now();
                    if lock(&usb).new_phone_since(&before) {
                        log::info!("a phone on the cable takes over from wifi");
                        presence.seen(); // before the TCP session ends: no StartRequest in the gap
                        flag.store(true, Relaxed);
                        return;
                    }
                }
                drop(flag);
                sleep(REFUSE_POLL);
            }
        };
        if let Err(e) = std::thread::Builder::new().name("usb-watch".into()).spawn(run) {
            log::warn!("no usb watcher, wired can't preempt this session: {e}");
        }
    }

    /// Opens TCP 5277 on `addr` (the wireless side calls it with AP_ADDR once the AP is up).
    pub fn listen(&self, addr: SocketAddrV4) -> std::io::Result<()> {
        bind(&self.listener, addr)
    }

    pub fn local_addr(&self) -> Option<SocketAddr> {
        lock(&self.listener).as_ref().and_then(|l| l.local_addr().ok())
    }

    /// True while a phone is on the cable (`Presence`): WPP then sends no StartRequest and nothing is paged (R123).
    pub fn wired_active(&self) -> Arc<AtomicBool> {
        self.wired_active.clone()
    }

    /// True while a session (USB or TCP) runs.
    pub fn session_active(&self) -> Arc<AtomicBool> {
        self.session_active.clone()
    }
}

fn bind(slot: &Mutex<Option<TcpListener>>, addr: SocketAddrV4) -> std::io::Result<()> {
    let l = TcpListener::bind(addr)?;
    l.set_nonblocking(true)?;
    *lock(slot) = Some(l);
    Ok(())
}

/// A panicked holder leaves nothing half-done here: the data is a listener or a finder.
fn lock<T: ?Sized>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
