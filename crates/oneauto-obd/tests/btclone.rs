// SPDX-License-Identifier: GPL-3.0-or-later
//! The ELM327 engine against a recorded-style conversation (tests/fixtures/elm327-clone.txt), over both Bluetooth
//! transports' shapes: a stream (RFCOMM/SPP) and GATT notifications of at most 20 bytes (BLE).

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use oneauto_obd::Link;
use oneauto_obd::ble::{BleLink, CHUNK, Gatt};
use oneauto_obd::elm::{Elm, Error};

const FIXTURE: &str = include_str!("fixtures/elm327-clone.txt");

fn unescape(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < b.len() {
        if b[i] == b'\\' {
            match b[i + 1] {
                b'r' => out.push(b'\r'),
                b'n' => out.push(b'\n'),
                b'0' => out.push(0),
                b'x' => {
                    out.push(u8::from_str_radix(&s[i + 2..i + 4], 16).unwrap());
                    i += 2;
                }
                c => panic!("escape {c}"),
            }
            i += 2;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

/// The adapter: each CR-ended command must be the fixture's next one.
struct Adapter {
    script: VecDeque<(String, Vec<u8>)>,
    typed: Vec<u8>,
    out: VecDeque<u8>,
}

impl Adapter {
    fn new() -> Self {
        let mut script = VecDeque::new();
        for l in FIXTURE.lines().filter(|l| !l.starts_with('#') && !l.is_empty()) {
            if let Some(c) = l.strip_prefix('>') {
                script.push_back((c.to_string(), Vec::new()));
            } else if let Some(r) = l.strip_prefix('<') {
                script.back_mut().unwrap().1 = unescape(r);
            }
        }
        Adapter { script, typed: Vec::new(), out: VecDeque::new() }
    }

    fn write(&mut self, b: &[u8]) {
        self.typed.extend_from_slice(b);
        while let Some(i) = self.typed.iter().position(|&c| c == b'\r') {
            let cmd = String::from_utf8(self.typed.drain(..=i).collect()).unwrap();
            let cmd = cmd.trim_end_matches('\r').to_string();
            let (want, reply) = self.script.pop_front().unwrap_or_else(|| panic!("unexpected command {cmd:?}"));
            assert_eq!(cmd, want, "the engine's command");
            self.out.extend(reply);
        }
    }
}

struct Spp(Adapter);

impl Link for Spp {
    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.0.write(bytes);
        Ok(())
    }
    fn recv(&mut self, buf: &mut [u8], _t: Duration) -> io::Result<usize> {
        // A stream hands bytes over in small pieces.
        let n = buf.len().min(self.0.out.len()).min(7);
        buf.iter_mut().take(n).for_each(|b| *b = self.0.out.pop_front().unwrap());
        Ok(n)
    }
}

/// The adapter behind GATT: the test keeps a handle on it, to see afterwards that the whole script was consumed.
struct Notify(Arc<Mutex<Adapter>>);

impl Gatt for Notify {
    fn write(&mut self, chunk: &[u8]) -> io::Result<()> {
        assert!(chunk.len() <= CHUNK);
        self.0.lock().unwrap().write(chunk);
        Ok(())
    }
    fn notify(&mut self, _t: Duration) -> io::Result<Option<Vec<u8>>> {
        let mut a = self.0.lock().unwrap();
        let n = a.out.len().min(CHUNK);
        Ok((n > 0).then(|| a.out.drain(..n).collect()))
    }
}

/// Only records the sizes of the writes it is given, with the chunk size the link was negotiated to.
struct Sizes(usize, Arc<Mutex<Vec<usize>>>);

impl Gatt for Sizes {
    fn chunk(&self) -> usize {
        self.0
    }
    fn write(&mut self, chunk: &[u8]) -> io::Result<()> {
        assert!(chunk.len() <= self.0);
        self.1.lock().unwrap().push(chunk.len());
        Ok(())
    }
    fn notify(&mut self, _t: Duration) -> io::Result<Option<Vec<u8>>> {
        Ok(None)
    }
}

fn session<L: Link>(link: L) -> L {
    let mut elm = Elm::connect(link).expect("connect");
    assert_eq!(elm.version(), "ELM327 v1.5");
    assert!(elm.headers());
    assert_eq!(elm.discover().unwrap_err(), Error::NoCar, "UNABLE TO CONNECT is no car");
    assert_eq!(elm.discover().unwrap_err(), Error::NoCar, "BUS INIT: ERROR is no car");
    let support = elm.discover().expect("car now");
    assert!(support.has(0x0D) && support.has(0x0C));
    assert_eq!(elm.protocol_name(), "CAN 11-bit 500 kbit/s");
    assert_eq!(elm.pid(0x0D).unwrap(), [0x3C], "60 km/h");
    assert_eq!(elm.pid(0x05).unwrap_err(), Error::NoData);
    assert_eq!(elm.pid(0x0C).unwrap(), [0x1A, 0xF8]);
    elm.into_link()
}

#[test]
fn the_conversation_over_a_serial_stream() {
    let l = session(Spp(Adapter::new()));
    assert!(l.0.script.is_empty(), "every recorded command was used");
}

#[test]
fn the_conversation_over_gatt_notifications() {
    let a = Arc::new(Mutex::new(Adapter::new()));
    drop(session(BleLink::new(Notify(a.clone()))));
    let a = a.lock().unwrap();
    assert!(a.script.is_empty(), "every recorded command was used: {:?}", a.script.iter().map(|s| &s.0).collect::<Vec<_>>());
    assert!(a.typed.is_empty() && a.out.is_empty(), "nothing half-sent or unread");
}

#[test]
fn a_long_command_is_split_at_the_negotiated_write_size() {
    for (chunk, want) in [(CHUNK, vec![20, 20, 5]), (100, vec![45]), (30, vec![30, 15])] {
        let sizes = Arc::new(Mutex::new(Vec::new()));
        let mut l = BleLink::new(Sizes(chunk, sizes.clone()));
        l.send(&[b'A'; 45]).unwrap();
        assert_eq!(*sizes.lock().unwrap(), want, "chunk {chunk}");
    }
}
