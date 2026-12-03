// SPDX-License-Identifier: GPL-3.0-or-later
//! S-H2: the OBD broker. The adapter (a USB serial port or a Bluetooth RFCOMM link) is held by `oneauto-obd`, a small
//! process of its own uid (`obd`), which alone owns the ttyUSB and ttyACM nodes; OneAuto reaches the car only through
//! it, over one Unix socket, with a closed set of requests:
//! - `P`: the USB serial ports there; `U <port> <baud>`, `B <address>` and `L <address>` (Bluetooth Low Energy): an adapter, for the rest of the connection;
//! - `C <command>`: an ELM327 command, forwarded only if it is one of the few the dialogue (elm.rs) sends: its setup
//!   (ATZ, ATI, ATE0, ATL0, ATH1, ATAT1, ATST32, ATSP0, ATDPN, ATRV), mode 01 for the supported-PID maps and the PIDs
//!   OneAuto reads (pid.rs), mode 03 and mode 07. Anything else (another AT command, a header (ATSH), a monitor (ATMA),
//!   a raw frame, another mode, another PID) is answered `?`, as an ELM327 answers what it doesn't know, and never
//!   reaches the adapter;
//! - vehnet 6: mode 02 (the freeze frame, frame 0) for PID 02 and the PIDs OneAuto reads; and `I <DID>` (up to
//!   `MAX_DIDS` a connection) adds a manufacturer identifier from OneAuto's validated table, after which `22<DID>`
//!   (ReadDataByIdentifier) is forwarded for exactly those: a read, never a write (0x2E), a routine (0x31), a
//!   session (0x10), a security access (0x27) or a reset (0x11), and never a header change;
//! - `A`, then `X <token>`: mode 04 (clear the trouble codes), with a token the broker gave for this one clear, within
//!   `ARM_FOR`, and only with the car standing still by the broker's own last speed reading, at most once in
//!   `CLEAR_EVERY` and `CLEARS` times while the broker runs (a new connection resets none of it). The token comes
//!   through OneAuto, so a compromised OneAuto can forge the two presses; the rest it can't: a clear while driving, or
//!   one after another.
//!
//! Each request is rate-limited (`RATE`). The adapter's replies are passed back only as printable ASCII, CR, LF and
//! the prompt, at most `MAX_REPLY` bytes a command, and OneAuto's own parsers (elm.rs, reply.rs) decode them.
//! Replies, broker to OneAuto: `D <hex>` (adapter bytes), `OK`, `T <token>`, `P <port>...`, `E <why>`.
//!
//! Load tier 3: root starts the broker when OneAuto first asks (the Vehicle screen or "connect at start", after ui-up:
//! oneauto-power's request `o`), never at boot.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::Link;
use crate::elm::MAX_REPLY;
use crate::pid::channel;
use crate::run::BAUDS;

/// Where OneAuto connects: a directory root makes `obd:oneauto 0750`, so only the two can reach it.
pub const SOCKET: &str = "/run/oneauto-obd/sock";
/// The longest request line; a longer one is refused and skipped.
pub const LINE: usize = 128;
/// Requests: a burst of this many, then this many a second. The dialogue polls about ten a second.
pub const RATE: (f64, f64) = (40.0, 20.0);
pub const ARM_FOR: Duration = Duration::from_secs(30);
pub const CLEAR_EVERY: Duration = Duration::from_secs(600);
pub const CLEARS: usize = 3;
/// The car counts as standing still if the last speed reading, this recent, was 0 km/h.
pub const STILL_FOR: Duration = Duration::from_secs(10);

const SETUP: [&str; 10] = ["ATZ", "ATI", "ATE0", "ATL0", "ATH1", "ATAT1", "ATST32", "ATSP0", "ATDPN", "ATRV"];
/// Mode 01's maps of the supported PIDs.
const MAPS: [u8; 7] = [0x00, 0x20, 0x40, 0x60, 0x80, 0xA0, 0xC0];
/// What an ELM327 answers to a command it doesn't know: the dialogue reads it as `Error::Unknown`.
const UNKNOWN: &[u8] = b"?\r\r>";

/// A command line as the adapter gets it (spaces gone, upper case), and how long its answer may take; `None`: refused.
pub fn filter(cmd: &str) -> Option<(String, Duration)> {
    filter_with(cmd, &[])
}

/// `filter`, with the manufacturer identifiers this connection registered (`I`).
pub fn filter_with(cmd: &str, dids: &[u16]) -> Option<(String, Duration)> {
    let c = cmd.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_uppercase();
    let wait = match c.as_str() {
        "ATZ" => Duration::from_secs(3),
        a if SETUP.contains(&a) => Duration::from_millis(1500),
        "03" | "07" => Duration::from_secs(2),
        // vehnet 6: the freeze frame (frame 0 only) of PID 02 and the PIDs OneAuto reads.
        m if m.len() == 6 && m.starts_with("02") && m.ends_with("00") => {
            let pid = u8::from_str_radix(&m[2..4], 16).ok()?;
            if pid != 0x02 && channel(pid).is_none() {
                return None;
            }
            Duration::from_secs(2)
        }
        // vehnet 6: ReadDataByIdentifier, exactly the registered identifiers.
        m if m.len() == 6 && m.starts_with("22") && m.bytes().all(|b| b.is_ascii_hexdigit()) => {
            let did = u16::from_str_radix(&m[2..], 16).ok()?;
            if !dids.contains(&did) {
                return None;
            }
            Duration::from_secs(2)
        }
        m if m.len() == 4 && m.starts_with("01") => {
            let pid = u8::from_str_radix(&m[2..], 16).ok()?;
            if !MAPS.contains(&pid) && channel(pid).is_none() {
                return None;
            }
            // The first request searches the protocols (elm.rs SEARCH).
            Duration::from_secs(if pid == 0 { 15 } else { 2 })
        }
        _ => return None,
    };
    Some((c, wait))
}

/// A USB serial port's name, as the broker opens it: ttyUSB or ttyACM and a number.
pub fn port_ok(p: &str) -> bool {
    ["ttyUSB", "ttyACM"].iter().any(|pre| p.strip_prefix(pre).is_some_and(|d| !d.is_empty() && d.len() <= 3 && d.bytes().all(|b| b.is_ascii_digit())))
}

/// The USB serial ports in `dev` (`/dev`): ttyUSB<n> and ttyACM<n>, sorted.
pub fn usb_ports(dev: &Path) -> Vec<String> {
    let serial = |n: &str| ["ttyUSB", "ttyACM"].iter().any(|p| n.strip_prefix(p).is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit())));
    let mut ports: Vec<String> = std::fs::read_dir(dev).into_iter().flatten().flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| serial(n)).collect();
    ports.sort();
    ports
}

/// A Bluetooth address, AA:BB:CC:DD:EE:FF.
pub fn address_ok(a: &str) -> bool {
    a.len() == 17 && a.split(':').count() == 6 && a.split(':').all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The speed in a mode 01 PID 0D answer, with or without headers ("7E8 03 41 0D 00", "410D00").
pub fn speed(reply: &str) -> Option<u8> {
    let hex: String = reply.split(['\r', '\n']).find(|l| l.to_ascii_uppercase().replace(' ', "").contains("410D"))?.to_ascii_uppercase().replace(' ', "");
    let at = hex.find("410D")? + 4;
    u8::from_str_radix(hex.get(at..at + 2)?, 16).ok()
}

/// The adapter end of the broker: what `oneauto-obd` opens (a tty, an RFCOMM socket), and the tests' fakes.
pub trait Opener {
    fn ports(&mut self) -> Vec<String>;
    fn usb(&mut self, port: &str, baud: u32) -> io::Result<Box<dyn Link>>;
    fn bluetooth(&mut self, address: &str) -> io::Result<Box<dyn Link>>;
    /// A Bluetooth Low Energy adapter (FFF0/FFE0 GATT, crate::ble); the real opener does it over BlueZ (bluez_gatt).
    fn ble(&mut self, _address: &str) -> io::Result<Box<dyn Link>> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// The token bucket.
struct Rate {
    tokens: f64,
    at: Instant,
}

impl Rate {
    fn take(&mut self, now: Instant) -> bool {
        self.tokens = (self.tokens + now.saturating_duration_since(self.at).as_secs_f64() * RATE.1).min(RATE.0);
        self.at = now;
        let ok = self.tokens >= 1.0;
        if ok {
            self.tokens -= 1.0;
        }
        ok
    }
}

/// One OneAuto connection's state.
struct Conn {
    adapter: Option<Box<dyn Link>>,
    /// vehnet 6: the manufacturer identifiers OneAuto registered.
    dids: Vec<u16>,
    armed: Option<(String, Instant)>,
    speed: Option<(u8, Instant)>,
}

/// Serves connections one at a time. `token` makes a clear's token (the binary's reads /dev/urandom). The clears and
/// the rate are the broker's, not a connection's: reconnecting resets neither.
pub struct Server<O> {
    pub open: O,
    pub token: Box<dyn FnMut() -> String + Send>,
    /// What went to the adapter, for the tests.
    pub sent: Vec<String>,
    clears: Vec<Instant>,
    rate: Rate,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

impl<O: Opener> Server<O> {
    pub fn new(open: O, token: Box<dyn FnMut() -> String + Send>) -> Self {
        Server { open, token, sent: Vec::new(), clears: Vec::new(), rate: Rate { tokens: RATE.0, at: Instant::now() } }
    }

    /// One connection, until OneAuto hangs up (or the stream fails).
    pub fn serve(&mut self, s: &mut (impl Read + Write)) -> io::Result<()> {
        let mut c = Conn { adapter: None, dids: Vec::new(), armed: None, speed: None };
        let (mut buf, mut line, mut skip) = ([0u8; 512], Vec::with_capacity(LINE), false);
        loop {
            let n = s.read(&mut buf)?;
            if n == 0 {
                return Ok(());
            }
            for &b in &buf[..n] {
                if b != b'\n' {
                    if line.len() < LINE { line.push(b) } else { skip = true }
                    continue;
                }
                let req = std::mem::take(&mut line);
                if std::mem::replace(&mut skip, false) {
                    s.write_all(b"E long\n")?;
                    continue;
                }
                let out = self.request(&mut c, &String::from_utf8_lossy(&req));
                s.write_all(&out)?;
            }
        }
    }

    /// One request's answer.
    fn request(&mut self, c: &mut Conn, req: &str) -> Vec<u8> {
        let now = Instant::now();
        if !self.rate.take(now) {
            return format!("D {}\n", hex(UNKNOWN)).into_bytes();
        }
        let (op, arg) = req.trim_end_matches('\r').split_once(' ').unwrap_or((req.trim_end_matches('\r'), ""));
        match op {
            "P" => format!("P {}\n", self.open.ports().into_iter().filter(|p| port_ok(p)).collect::<Vec<_>>().join(" ")).into_bytes(),
            "U" | "B" | "L" => {
                let link = match (op, arg.split_once(' ')) {
                    ("U", Some((port, baud))) if port_ok(port) && baud.parse().is_ok_and(|b: u32| BAUDS.contains(&b)) => self.open.usb(port, baud.parse().unwrap_or(BAUDS[0])),
                    ("B", None) if address_ok(arg) => self.open.bluetooth(arg),
                    ("L", None) if address_ok(arg) => self.open.ble(arg),
                    _ => return b"E bad\n".to_vec(),
                };
                match link {
                    Ok(l) => {
                        c.adapter = Some(l);
                        b"OK\n".to_vec()
                    }
                    Err(e) => format!("E open {:?}\n", e.kind()).into_bytes(),
                }
            }
            "I" => match u16::from_str_radix(arg, 16) {
                Ok(d) if arg.len() == 4 && (c.dids.contains(&d) || c.dids.len() < crate::did::MAX_DIDS) => {
                    if !c.dids.contains(&d) {
                        c.dids.push(d);
                    }
                    b"OK\n".to_vec()
                }
                _ => b"E bad\n".to_vec(),
            },
            "C" => match filter_with(arg, &c.dids) {
                Some((cmd, wait)) => self.forward(c, &cmd, wait),
                None => format!("D {}\n", hex(UNKNOWN)).into_bytes(),
            },
            "A" => {
                let t = (self.token)();
                c.armed = Some((t.clone(), now));
                format!("T {t}\n").into_bytes()
            }
            "X" => {
                let armed = c.armed.take();
                let why = if !armed.as_ref().is_some_and(|(t, at)| t == arg && !t.is_empty() && now.saturating_duration_since(*at) <= ARM_FOR) {
                    Some("no confirmation")
                } else if !c.speed.is_some_and(|(v, at)| v == 0 && now.saturating_duration_since(at) <= STILL_FOR) {
                    Some("the car is not standing still")
                } else if self.clears.iter().any(|&t| now.saturating_duration_since(t) < CLEAR_EVERY) {
                    Some("one clear in ten minutes")
                } else if self.clears.len() >= CLEARS {
                    Some("too many clears")
                } else {
                    None
                };
                match why {
                    Some(w) => format!("D {}\n", hex(format!("REFUSED: {w}\r\r>").as_bytes())).into_bytes(),
                    None => {
                        self.clears.push(now);
                        self.forward(c, "04", Duration::from_secs(2))
                    }
                }
            }
            _ => b"E bad\n".to_vec(),
        }
    }

    /// `cmd` to the adapter, and its answer back as `D` lines, up to the prompt, `wait` or `MAX_REPLY` bytes.
    fn forward(&mut self, c: &mut Conn, cmd: &str, wait: Duration) -> Vec<u8> {
        let Some(link) = c.adapter.as_mut() else { return b"E no adapter\n".to_vec() };
        self.sent.push(cmd.to_string());
        if link.send(format!("{cmd}\r").as_bytes()).is_err() {
            c.adapter = None;
            return b"E io\n".to_vec();
        }
        let end = Instant::now() + wait;
        let (mut out, mut text, mut chunk) = (Vec::new(), Vec::new(), [0u8; 256]);
        while text.len() < MAX_REPLY {
            let left = end.saturating_duration_since(Instant::now());
            let n = match if left.is_zero() { Ok(0) } else { link.recv(&mut chunk, left) } {
                Ok(n) => n,
                Err(_) => {
                    c.adapter = None;
                    out.extend_from_slice(b"E io\n");
                    return out;
                }
            };
            if n == 0 {
                break;
            }
            let clean: Vec<u8> = chunk[..n].iter().copied().filter(|&b| matches!(b, b'\r' | b'\n' | b' '..=b'~')).collect();
            text.extend_from_slice(&clean);
            if !clean.is_empty() {
                out.extend_from_slice(format!("D {}\n", hex(&clean)).as_bytes());
            }
            if clean.contains(&b'>') {
                break;
            }
        }
        if cmd == "010D"
            && let Some(v) = speed(&String::from_utf8_lossy(&text))
        {
            c.speed = Some((v, Instant::now()));
        }
        out
    }
}

/// OneAuto's end: an adapter through the broker, as the dialogue's `Link`. Mode 04 goes as `A`, then `X` with the token.
pub struct BrokerLink<S = UnixStream> {
    s: S,
    got: VecDeque<u8>,
    line: Vec<u8>,
    cmd: Vec<u8>,
}

/// A stream the link can wait on: a timeout, or none at all for a zero one.
pub trait Stream: Read + Write {
    fn wait(&mut self, timeout: Duration) -> io::Result<()>;
}

impl Stream for UnixStream {
    fn wait(&mut self, timeout: Duration) -> io::Result<()> {
        if timeout.is_zero() {
            self.set_nonblocking(true)
        } else {
            self.set_nonblocking(false)?;
            self.set_read_timeout(Some(timeout))
        }
    }
}

impl BrokerLink<UnixStream> {
    /// Connects to the broker at `socket` and opens an adapter with `open` (`U <port> <baud>` or `B <address>`).
    pub fn open(socket: &Path, open: &str) -> io::Result<Self> {
        let s = UnixStream::connect(socket)?;
        s.set_write_timeout(Some(Duration::from_secs(5)))?;
        let mut l = BrokerLink::new(s);
        l.s.write_all(format!("{open}\n").as_bytes())?;
        match l.reply(Duration::from_secs(20))?.as_str() {
            "OK" => Ok(l),
            r => Err(io::Error::other(format!("the OBD broker: {r}"))),
        }
    }

    /// The USB serial ports the broker sees.
    pub fn ports(socket: &Path) -> io::Result<Vec<String>> {
        let mut l = BrokerLink::new(UnixStream::connect(socket)?);
        l.s.write_all(b"P\n")?;
        let r = l.reply(Duration::from_secs(2))?;
        Ok(r.strip_prefix("P").unwrap_or("").split_whitespace().map(String::from).collect())
    }
}

impl<S: Stream> BrokerLink<S> {
    pub fn new(s: S) -> Self {
        BrokerLink { s, got: VecDeque::new(), line: Vec::new(), cmd: Vec::new() }
    }

    /// vehnet 6: the table's identifiers, so the broker forwards their reads (`22<DID>`) on this connection.
    pub fn register(&mut self, dids: &[u16]) -> io::Result<()> {
        for d in dids {
            self.s.write_all(format!("I {d:04X}\n").as_bytes())?;
            match self.reply(Duration::from_secs(2))?.as_str() {
                "OK" => {}
                r => return Err(io::Error::other(format!("the OBD broker: {r}"))),
            }
        }
        Ok(())
    }

    /// The stream to the broker (the tests open an adapter on it by hand).
    pub fn stream(&mut self) -> &mut S {
        &mut self.s
    }

    /// The next whole line from the broker within `timeout`; `Ok("")` if none came.
    fn reply(&mut self, timeout: Duration) -> io::Result<String> {
        let end = Instant::now() + timeout;
        loop {
            if let Some(i) = self.line.iter().position(|&b| b == b'\n') {
                let l: Vec<u8> = self.line.drain(..=i).collect();
                return Ok(String::from_utf8_lossy(&l[..i]).trim_end().to_string());
            }
            let left = end.saturating_duration_since(Instant::now());
            self.s.wait(if left.is_zero() { Duration::ZERO } else { left })?;
            let mut buf = [0u8; 1024];
            match self.s.read(&mut buf) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => self.line.extend_from_slice(&buf[..n]),
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => return Ok(String::new()),
                Err(e) => return Err(e),
            }
            if self.line.len() > 64 * 1024 {
                return Err(io::Error::other("the OBD broker's line is too long"));
            }
        }
    }

    fn clear(&mut self) -> io::Result<()> {
        self.s.write_all(b"A\n")?;
        let r = self.reply(Duration::from_secs(2))?;
        let token = r.strip_prefix("T ").ok_or_else(|| io::Error::other(format!("the OBD broker: {r}")))?.to_string();
        self.s.write_all(format!("X {token}\n").as_bytes())
    }
}

impl<S: Stream + Send> Link for BrokerLink<S> {
    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        for &b in bytes {
            if b != b'\r' {
                self.cmd.push(b);
                continue;
            }
            let cmd = String::from_utf8_lossy(&std::mem::take(&mut self.cmd)).trim().to_string();
            if cmd.is_empty() {
                continue; // never a bare CR: an ELM327 repeats its last command on one
            }
            if cmd.eq_ignore_ascii_case("04") {
                self.clear()?;
            } else {
                self.s.write_all(format!("C {cmd}\n").as_bytes())?;
            }
        }
        Ok(())
    }

    fn recv(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        let end = Instant::now() + timeout;
        while self.got.is_empty() {
            let r = self.reply(end.saturating_duration_since(Instant::now()))?;
            if r.is_empty() {
                return Ok(0);
            }
            match r.split_once(' ') {
                Some(("D", h)) if h.len() % 2 == 0 => {
                    self.got.extend((0..h.len()).step_by(2).filter_map(|i| u8::from_str_radix(&h[i..i + 2], 16).ok()));
                }
                _ if r.starts_with("E io") || r.starts_with("E no adapter") => return Err(io::ErrorKind::BrokenPipe.into()),
                _ => {} // a reply line it doesn't know: not the adapter's bytes
            }
            if Instant::now() >= end && self.got.is_empty() {
                return Ok(0);
            }
        }
        let n = buf.len().min(self.got.len());
        for (d, s) in buf.iter_mut().zip(self.got.drain(..n)) {
            *d = s;
        }
        Ok(n)
    }
}
