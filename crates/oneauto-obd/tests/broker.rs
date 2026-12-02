// SPDX-License-Identifier: GPL-3.0-or-later
//! S-H2: the OBD broker. Its request filter (everything outside the closed set refused), a compromised client (raw
//! bytes, an oversized line, a flood), the clear's interlocks, and the dialogue and the polling loop through it, on
//! the simulator.
#![cfg(unix)]

use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use oneauto_obd::Link;
use oneauto_obd::broker::{BrokerLink, Opener, RATE, Server, filter, filter_with, speed};
use oneauto_obd::elm::{Elm, Error, Which};
use oneauto_obd::pid::CHANNELS;
use oneauto_obd::run::{Adapters, Files, Timing, run};
use oneauto_obd::sim::SimLink;
use oneauto_obd::telemetry::{Shared, Source, Status};

struct Sim;
impl Opener for Sim {
    fn ports(&mut self) -> Vec<String> {
        vec!["ttyUSB0".into(), "ttyS0".into(), "../sda".into()]
    }
    fn usb(&mut self, _: &str, _: u32) -> io::Result<Box<dyn Link>> {
        Ok(Box::new(SimLink::new()))
    }
    fn bluetooth(&mut self, _: &str) -> io::Result<Box<dyn Link>> {
        Err(io::ErrorKind::NotFound.into())
    }
}

/// A broker on one end of a socket pair, serving one connection; joined, it gives back what reached the adapter.
fn broker() -> (UnixStream, JoinHandle<Vec<String>>) {
    let (a, mut b) = UnixStream::pair().unwrap();
    let t = std::thread::spawn(move || {
        let mut n = 0u32;
        let mut s = Server::new(Sim, Box::new(move || {
            n += 1;
            format!("{n:016x}")
        }));
        let _ = s.serve(&mut b);
        s.sent
    });
    (a, t)
}

#[test]
fn the_filter_takes_the_dialogue_and_refuses_everything_else() {
    for ok in ["ATZ", "ATI", "ATE0", "ATL0", "ATH1", "ATAT1", "ATST32", "ATSP0", "ATDPN", "ATRV", "03", "07", "0100", "0120", "01C0", "010C", "010D", "0142", "atz", "01 0c", " 0 1 0 D "] {
        assert!(filter(ok).is_some(), "{ok} refused");
    }
    for pid in CHANNELS.iter().filter_map(|i| i.pid) {
        assert!(filter(&format!("01{pid:02X}")).is_some(), "PID {pid:02X} refused");
    }
    for bad in [
        "ATSH7E0", "AT SH 7E0", "ATSH 7DF", "ATMA", "ATCRA7E8", "ATCAF0", "ATCM7FF", "ATCF7E8", "ATBRD23", "ATPP0CSV", "ATWS", "ATD",
        "ATSP6", "ATTP0", "ATCV1250", "ATFCSH7E0", "STFAC", "7DF020100", "02010C", "04", "0400", "08", "0902", "0A", "1101", "1003",
        "2EF190", "3101", "3E00", "27", "01FF", "0101", "011C", "01", "010C0D", "010C1", "", "\u{0}", "ATZ\rATSH7E0",
    ] {
        assert!(filter(bad).is_none(), "{bad:?} let through");
    }
}

/// The dialogue (connect, discover, a PID, the codes, the voltage) works through the broker as on the adapter, and
/// only the filter's commands reached it.
#[test]
fn the_dialogue_runs_through_the_broker() {
    let (a, t) = broker();
    let mut elm = Elm::connect(open_usb(BrokerLink::new(a))).expect("an ELM327 through the broker");
    assert!(elm.version().contains("ELM327"), "{}", elm.version());
    let support = elm.discover().unwrap();
    assert!(support.has(0x0C));
    assert!(elm.pid(0x0C).is_ok());
    assert!(elm.codes(Which::Stored).is_ok() && elm.codes(Which::Pending).is_ok());
    assert!(elm.voltage().is_ok());
    drop(elm);
    let sent = t.join().unwrap();
    assert!(sent.iter().all(|c| filter(c).is_some()), "{sent:?}");
    assert!(sent.contains(&"ATZ".to_string()) && sent.contains(&"010C".to_string()));
}

/// vehnet 6: the freeze frame (frame 0, PID 02 and OneAuto's PIDs), and UDS 0x22 for exactly the registered
/// identifiers: never another service, another identifier or a header.
#[test]
fn freeze_frames_and_only_the_registered_identifiers() {
    assert!(filter("020200").is_some() && filter("020C00").is_some() && filter("02 0c 00").is_some());
    for bad in ["020C01", "02FF00", "0202", "22F40C"] {
        assert!(filter(bad).is_none(), "{bad}");
    }
    assert_eq!(filter_with("22 f4 0c", &[0xF40C]).map(|x| x.0).as_deref(), Some("22F40C"));
    for bad in ["22F40D", "22F40C00", "22F4", "2EF40C00", "31010203", "1003", "2701", "1101", "ATSH7E0", "22G40C"] {
        assert!(filter_with(bad, &[0xF40C]).is_none(), "{bad}");
    }
    let (a, t) = broker();
    let mut link = open_usb(BrokerLink::new(a));
    link.register(&[0xF40C]).unwrap();
    let mut elm = Elm::connect(link).unwrap();
    elm.discover().unwrap();
    let code = elm.freeze(0x02).unwrap();
    assert_eq!(oneauto_obd::elm::dtc(code[0], code[1]), "P0401");
    assert!(elm.freeze(0x0C).is_ok());
    assert!(elm.did(0xF40C).is_err(), "the simulator has no such identifier, but the read was forwarded");
    assert!(elm.did(0xF40D).is_err());
    drop(elm);
    let sent = t.join().unwrap();
    assert!(sent.contains(&"22F40C".to_string()) && !sent.contains(&"22F40D".to_string()), "{sent:?}");
}

// The pair's client end, opened as BrokerLink::open does: the `U` line, then its OK.
fn open_usb(mut l: BrokerLink) -> BrokerLink {
    l_stream(&mut l).write_all(b"U ttyUSB0 38400\n").unwrap();
    let mut buf = [0u8; 3];
    std::io::Read::read_exact(l_stream(&mut l), &mut buf).unwrap();
    assert_eq!(&buf, b"OK\n");
    l
}

fn l_stream(l: &mut BrokerLink) -> &mut UnixStream {
    l.stream()
}

/// Mode 04: refused without the car standing still by the broker's own reading, or with a forged or reused token,
/// or a second time within ten minutes; then the adapter never got a 04.
#[test]
fn clearing_codes_needs_the_interlocks() {
    let (a, t) = broker();
    let mut elm = Elm::connect(open_usb(BrokerLink::new(a))).unwrap();
    elm.discover().unwrap();
    match elm.clear_codes() {
        Err(Error::Adapter(why)) => assert!(why.contains("STANDING STILL"), "{why}"),
        r => panic!("a clear with no speed reading: {r:?}"),
    }
    elm.pid(0x0D).unwrap(); // the simulator stands still for its first 20 s
    assert!(elm.clear_codes().is_ok(), "standing still, confirmed");
    elm.pid(0x0D).unwrap();
    match elm.clear_codes() {
        Err(Error::Adapter(why)) => assert!(why.contains("TEN MINUTES"), "{why}"),
        r => panic!("a second clear at once: {r:?}"),
    }
    drop(elm);
    let sent = t.join().unwrap();
    assert_eq!(sent.iter().filter(|c| *c == "04").count(), 1, "{sent:?}");
    // A forged token, or one used twice.
    let (mut a, t) = broker();
    a.write_all(b"U ttyUSB0 38400\nC 010D\nX 0000000000000001\nA\nX nope\n").unwrap();
    a.shutdown(std::net::Shutdown::Write).unwrap();
    let replies: Vec<String> = BufReader::new(a).lines().map_while(Result::ok).collect();
    let refused = replies.iter().filter(|l| l.starts_with("D ") && unhex(&l[2..]).contains("REFUSED")).count();
    assert_eq!(refused, 2, "{replies:?}");
    assert!(!t.join().unwrap().contains(&"04".to_string()));
}

fn unhex(h: &str) -> String {
    String::from_utf8_lossy(&(0..h.len()).step_by(2).filter_map(|i| u8::from_str_radix(h.get(i..i + 2)?, 16).ok()).collect::<Vec<u8>>()).into_owned()
}

/// A compromised OneAuto: random bytes, a 1 MiB line with no end, a flood of requests. The broker stays up, answers
/// within its line cap, forwards nothing outside the filter and no more than its rate, and still serves after it.
#[test]
fn a_compromised_client_gets_nothing_past_the_filter() {
    let (mut a, t) = broker();
    let r = BufReader::new(a.try_clone().unwrap());
    let reader = std::thread::spawn(move || r.lines().map_while(Result::ok).count());
    a.write_all(b"U ttyUSB0 38400\n").unwrap();
    let mut x = 0x2545_f491_4f6c_dd1d_u64;
    let mut junk = Vec::new();
    for _ in 0..20_000 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        junk.push(if x.is_multiple_of(9) { b'\n' } else { (x >> 8) as u8 });
    }
    a.write_all(&junk).unwrap();
    a.write_all(b"\nC ATSH7E0\nC ATMA\nC 7DF 02 01 0C\nC 0902\nC 04\nX\n").unwrap();
    a.write_all(&vec![b'C'; 1 << 20]).unwrap();
    a.write_all(b"\n").unwrap();
    let start = Instant::now();
    for _ in 0..5_000 {
        a.write_all(b"C 010C\n").unwrap();
    }
    a.write_all(b"C ATI\n").unwrap();
    a.shutdown(std::net::Shutdown::Write).unwrap();
    let lines = reader.join().unwrap();
    let sent = t.join().unwrap();
    let secs = start.elapsed().as_secs_f64();
    assert!(lines > 0);
    assert!(sent.iter().all(|c| filter(c).is_some()), "past the filter: {:?}", sent.iter().filter(|c| filter(c).is_none()).collect::<Vec<_>>());
    let polls = sent.iter().filter(|c| *c == "010C").count() as f64;
    assert!(polls <= RATE.0 + RATE.1 * (secs + 1.0), "{polls} polls in {secs:.1} s: past the rate");
}

#[test]
fn speed_in_a_reply() {
    assert_eq!(speed("7E8 03 41 0D 00 \r\r"), Some(0));
    assert_eq!(speed("410D3C"), Some(60));
    assert_eq!(speed("41 0C 1A F8"), None);
    assert_eq!(speed("NO DATA"), None);
    assert_eq!(speed("41 0D"), None);
}

/// The polling loop itself, with its USB adapter through the broker: live values from the simulator behind it.
#[test]
fn the_polling_loop_runs_through_the_broker() {
    struct Through;
    impl Adapters for Through {
        fn usb_ports(&mut self) -> Vec<String> {
            vec!["ttyUSB0".into()]
        }
        fn open_usb(&mut self, _: &str, _: u32) -> io::Result<Box<dyn Link>> {
            let (a, _t) = broker();
            Ok(Box::new(open_usb(BrokerLink::new(a))))
        }
        fn bluetooth(&mut self) -> Option<(String, Box<dyn Link>)> {
            None
        }
        fn simulator(&mut self) -> Box<dyn Link> {
            Box::new(SimLink::new())
        }
    }
    let shared = std::sync::Arc::new(Shared::new());
    let (tx, rx) = mpsc::channel();
    let s2 = shared.clone();
    let t = std::thread::spawn(move || run(&mut Through, &s2, &rx, &Files::default(), &Timing::default()));
    let end = Instant::now() + Duration::from_secs(20);
    while !(shared.read(|t| t.status == Status::Live && t.source == Source::Usb("ttyUSB0".into()))) {
        assert!(Instant::now() < end, "never live through the broker");
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(tx);
    t.join().unwrap();
}
