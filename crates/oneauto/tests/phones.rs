// SPDX-License-Identifier: GPL-3.0-or-later
//! Session selection (R123): USB first each round, a TCP phone otherwise; a phone on the cable
//! ends a TCP session; one TCP phone at a time; the listener only on the address it is given.

use std::io::Read;
use std::net::{SocketAddrV4, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use aa_transport::error::TransportError;
use aa_transport::usb::Link;
use oneauto::phones::{AP_ADDR, Phones, UsbSide};

struct UsbPhone;

impl Link for UsbPhone {
    fn read(&mut self) -> Result<Vec<u8>, TransportError> {
        Err(TransportError::TimedOut)
    }
    fn write(&mut self, _: &[u8]) -> Result<(), TransportError> {
        Ok(())
    }
}

#[derive(Default)]
struct State {
    plugged: bool,
    new_phone: bool,
    asked: u32,
    /// connect() calls: the cable tries.
    tries: u32,
    /// A connect's switch to accessory mode: the phone is seen (its probe answers) at once, the link comes this late.
    switch: Duration,
    seen: Option<Arc<AtomicBool>>,
}

#[derive(Clone, Default)]
struct FakeUsb(Arc<Mutex<State>>);

impl UsbSide for FakeUsb {
    fn connect(&mut self) -> Result<Box<dyn Link>, TransportError> {
        let (plugged, switch) = {
            let mut s = self.0.lock().unwrap();
            s.tries += 1;
            if s.plugged {
                s.seen.iter().for_each(|f| f.store(true, Ordering::Relaxed)); // the AOAP probe answered
            }
            (s.plugged, s.switch)
        };
        std::thread::sleep(switch);
        if plugged { Ok(Box::new(UsbPhone)) } else { Err(TransportError::NoPhone) }
    }
    fn on_phone(&mut self, seen: Arc<AtomicBool>) {
        self.0.lock().unwrap().seen = Some(seen);
    }
    fn devices(&mut self) -> Vec<String> {
        vec!["1:1".into()]
    }
    fn new_phone_since(&mut self, before: &[String]) -> bool {
        assert_eq!(before, ["1:1"]);
        let mut s = self.0.lock().unwrap();
        s.asked += 1;
        s.new_phone
    }
}

fn loopback() -> SocketAddrV4 {
    "127.0.0.1:0".parse().unwrap()
}

/// Phones listening on loopback, its fake USB side, and the address phones connect to. No grace after a cable
/// session, so a TCP phone may follow it at once (`wired_holds_from_detection_through_retries_and_grace` has one).
fn phones() -> (Phones, FakeUsb, std::net::SocketAddr) {
    let usb = FakeUsb::default();
    let p = Phones::new(Box::new(usb.clone())).with_grace(Duration::ZERO);
    p.listen(loopback()).unwrap();
    let addr = p.local_addr().unwrap();
    (p, usb, addr)
}

/// Reads until `until` says stop or 4 s pass; returns the last error.
fn read_until(link: &mut dyn Link, until: impl Fn(&TransportError) -> bool) -> TransportError {
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        match link.read() {
            Err(e) if until(&e) || Instant::now() > deadline => return e,
            _ => {}
        }
    }
}

#[test]
fn usb_first_each_round() {
    let (mut p, usb, addr) = phones();
    let _phone = TcpStream::connect(addr).unwrap();
    usb.0.lock().unwrap().plugged = true;
    assert!(!p.connect().unwrap().wireless(), "USB wins while both are ready");
    usb.0.lock().unwrap().plugged = false;
    assert!(p.connect().unwrap().wireless(), "the waiting TCP phone next");
}

#[test]
fn no_listener_is_usb_only() {
    let usb = FakeUsb::default();
    let mut p = Phones::new(Box::new(usb.clone()));
    let t = Instant::now();
    assert!(matches!(p.connect(), Err(TransportError::NoPhone)));
    assert!(t.elapsed() < Duration::from_millis(100), "no Wi-Fi: no accept wait, as before M5");
    assert_eq!(usb.0.lock().unwrap().tries, 1, "no Wi-Fi: one cable try a round, as before M5");
}

/// Task 5's Minor 1 (carry 8): with Wi-Fi the round's accept window is its wait, so the cable is tried again as it
/// ends; with main's sleep after the round, a cable phone is found within about 1 s, as without Wi-Fi.
#[test]
fn cable_tried_again_as_the_accept_window_ends() {
    let (mut p, usb, _addr) = phones();
    let t = Instant::now();
    assert!(matches!(p.connect(), Err(TransportError::NoPhone)));
    assert!(t.elapsed() >= Duration::from_millis(900), "the accept window is the round's wait");
    assert_eq!(usb.0.lock().unwrap().tries, 2, "the cable at the start and at the end of the window");
    // A phone plugged in during the window is taken as it ends, as wired: not one round later.
    let plug = usb.clone();
    let plugger = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        plug.0.lock().unwrap().plugged = true;
    });
    let t = Instant::now();
    let link = p.connect().unwrap();
    plugger.join().unwrap();
    assert!(!link.wireless(), "the cable's phone");
    assert!(t.elapsed() < Duration::from_millis(1500), "found after {:?}", t.elapsed());
    assert!(p.wired_active().load(Ordering::Relaxed), "a USB session: no StartRequest over Wi-Fi (R123)");
}

#[test]
fn tcp_phone_taken_without_the_no_phone_sleep() {
    let (mut p, _usb, addr) = phones();
    let client = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        let at = Instant::now();
        (TcpStream::connect(addr).unwrap(), at)
    });
    let link = p.connect().unwrap();
    let taken = Instant::now();
    let (_phone, at) = client.join().unwrap();
    assert!(link.wireless());
    assert!(taken.duration_since(at) < Duration::from_millis(50), "taken {:?} after the connect", taken.duration_since(at));
}

#[test]
fn new_usb_phone_preempts_tcp() {
    let (mut p, usb, addr) = phones();
    let _phone = TcpStream::connect(addr).unwrap();
    let mut link = p.connect().unwrap();
    assert!(link.wireless());
    usb.0.lock().unwrap().new_phone = true;
    assert!(matches!(read_until(&mut *link, |e| !matches!(e, TransportError::TimedOut)), TransportError::Preempted));
    drop(link);
    usb.0.lock().unwrap().plugged = true;
    assert!(!p.connect().unwrap().wireless(), "the next round is the cable's");
}

#[test]
fn non_phone_usb_device_does_not_preempt() {
    let (mut p, usb, addr) = phones();
    let _phone = TcpStream::connect(addr).unwrap();
    let mut link = p.connect().unwrap();
    let deadline = Instant::now() + Duration::from_millis(2500);
    while Instant::now() < deadline {
        assert!(matches!(link.read(), Err(TransportError::TimedOut)));
    }
    assert!(usb.0.lock().unwrap().asked >= 1, "the watcher looked");
}

#[test]
fn second_tcp_connection_closed() {
    let (mut p, _usb, addr) = phones();
    let _first = TcpStream::connect(addr).unwrap();
    let mut link = p.connect().unwrap();
    let mut second = TcpStream::connect(addr).unwrap();
    second.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let t = Instant::now();
    assert_eq!(second.read(&mut [0u8; 8]).unwrap(), 0, "closed by the head unit");
    assert!(t.elapsed() < Duration::from_secs(1));
    assert!(matches!(link.read(), Err(TransportError::TimedOut)), "the first session goes on");
}

#[test]
fn wired_active_set_during_usb_session() {
    let (mut p, usb, addr) = phones();
    let wired = p.wired_active();
    usb.0.lock().unwrap().plugged = true;
    let _usb_link = p.connect().unwrap();
    assert!(wired.load(Ordering::Relaxed));
    usb.0.lock().unwrap().plugged = false;
    let _phone = TcpStream::connect(addr).unwrap();
    assert!(p.connect().unwrap().wireless());
    assert!(!wired.load(Ordering::Relaxed));
}

#[test]
fn tcp_listener_binds_ap_address_only() {
    assert_eq!(AP_ADDR, "10.77.0.1:5277".parse::<SocketAddrV4>().unwrap());
    // Loopback stands in for 10.77.0.1, which this machine doesn't have.
    let p = Phones::new(Box::new(FakeUsb::default()));
    p.listen(loopback()).unwrap();
    let bound = p.local_addr().unwrap();
    assert_eq!(bound.ip(), *loopback().ip());
    assert!(!bound.ip().is_unspecified());
}

#[test]
fn session_active_while_a_link_is_out() {
    let (mut p, usb, addr) = phones();
    let session = p.session_active();
    assert!(!session.load(Ordering::Relaxed));
    usb.0.lock().unwrap().plugged = true;
    let _usb_link = p.connect().unwrap();
    assert!(session.load(Ordering::Relaxed), "no paging during a USB session (R115)");
    usb.0.lock().unwrap().plugged = false;
    let _phone = TcpStream::connect(addr).unwrap();
    let _tcp_link = p.connect().unwrap();
    assert!(session.load(Ordering::Relaxed), "nor a TCP one");
    let mut lone = Phones::new(Box::new(FakeUsb::default()));
    assert!(lone.connect().is_err());
    assert!(!lone.session_active().load(Ordering::Relaxed));
}

#[test]
fn wireless_side_opens_the_listener() {
    let mut p = Phones::new(Box::new(FakeUsb::default()));
    let side = p.wireless_side();
    assert!(p.local_addr().is_none());
    (side.listen)(loopback()).unwrap();
    let addr = p.local_addr().expect("listening after ap-ready");
    let _phone = TcpStream::connect(addr).unwrap();
    assert!(p.connect().unwrap().wireless());
    assert!(side.session.load(Ordering::Relaxed) && !side.wired.load(Ordering::Relaxed));
}

/// True if `flag` is set every 10 ms while `f` runs (from 50 ms in), and `f`'s result.
fn held<T>(flag: &Arc<AtomicBool>, f: impl FnOnce() -> T) -> (bool, T) {
    let (flag, done) = (flag.clone(), Arc::new(AtomicBool::new(false)));
    let d = done.clone();
    let watch = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        let mut all = true;
        while !d.load(Ordering::Relaxed) {
            all &= flag.load(Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(10));
        }
        all
    });
    let out = f();
    done.store(true, Ordering::Relaxed);
    (watch.join().unwrap(), out)
}

/// The maintainer's Pi: wireless AA, then the cable, and Android Auto juggled between the two. A StartRequest went out in
/// the gap between the cable phone's detection and its session. The wired flag (no StartRequest, no paging) now holds
/// from the detection, through its switch to accessory mode and its session's retries, and for a grace after the
/// cable's last sign; then a TCP phone may come again.
#[test]
fn wired_holds_from_detection_through_retries_and_grace() {
    let usb = FakeUsb::default();
    let mut p = Phones::new(Box::new(usb.clone())).with_grace(Duration::from_millis(1500));
    p.listen(loopback()).unwrap();
    let (addr, wired) = (p.local_addr().unwrap(), p.wired_active());
    let _phone = TcpStream::connect(addr).unwrap();
    let mut link = p.connect().unwrap();
    assert!(link.wireless() && !wired.load(Ordering::Relaxed), "a TCP session is not wired");
    usb.0.lock().unwrap().new_phone = true;
    assert!(matches!(read_until(&mut *link, |e| !matches!(e, TransportError::TimedOut)), TransportError::Preempted));
    assert!(wired.load(Ordering::Relaxed), "wired from the detection, before the cable's session");
    drop(link);
    // The race: the switch to accessory mode takes 300 ms, and an RFCOMM link arriving then must see the cable.
    {
        let mut s = usb.0.lock().unwrap();
        (s.plugged, s.switch) = (true, Duration::from_millis(300));
    }
    let (all, link) = held(&wired, || p.connect());
    assert!(all && !link.unwrap().wireless(), "wired all through the switch");
    let (all, link) = held(&wired, || p.connect());
    assert!(all && link.is_ok(), "and through the session's retries");
    // Unplugged: wired through the grace (no TCP phone taken meanwhile), then not.
    usb.0.lock().unwrap().plugged = false;
    let _again = TcpStream::connect(addr).unwrap();
    assert!(matches!(p.connect(), Err(TransportError::NoPhone)), "the grace: no TCP phone yet");
    assert!(wired.load(Ordering::Relaxed));
    std::thread::sleep(Duration::from_millis(1600));
    assert!(p.connect().unwrap().wireless(), "after the grace, wireless again");
    assert!(!wired.load(Ordering::Relaxed));
}

/// The cold case: no session yet. The flag is set when the cable's phone answers the AOAP probe, before its switch to
/// accessory mode ends.
#[test]
fn wired_set_at_the_probe() {
    let usb = FakeUsb::default();
    let mut p = Phones::new(Box::new(usb.clone()));
    let wired = p.wired_active();
    {
        let mut s = usb.0.lock().unwrap();
        (s.plugged, s.switch) = (true, Duration::from_millis(300));
    }
    let (all, link) = held(&wired, || p.connect());
    assert!(all && link.is_ok(), "wired from the probe on");
}

/// Bug audit H4: the wireless side's hold after the cable ("wait for Connect") is for a phone that ran Android Auto on
/// it. `cable_ran` is raised only once a cable session gets past its handshake (`Link::established`): never by a cable
/// device whose sessions never start (a charging tablet), nor by a TCP session.
#[test]
fn cable_ran_only_once_a_cable_session_gets_going() {
    let (mut p, usb, addr) = phones();
    let ran = p.wireless_side().cable_ran;
    usb.0.lock().unwrap().plugged = true;
    drop(p.connect().unwrap()); // a session that never got going
    assert!(!ran.load(Ordering::Relaxed), "a cable link whose session never started");
    let mut link = p.connect().unwrap();
    link.established();
    assert!(ran.load(Ordering::Relaxed), "a cable session past its handshake");
    drop(link);
    ran.store(false, Ordering::Relaxed);
    usb.0.lock().unwrap().plugged = false;
    let _phone = TcpStream::connect(addr).unwrap();
    let mut link = p.connect().unwrap();
    assert!(link.wireless());
    link.established();
    assert!(!ran.load(Ordering::Relaxed), "a TCP session is no cable session");
}
