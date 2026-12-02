// SPDX-License-Identifier: GPL-3.0-or-later
//! The ELM327 dialogue: reset, echo and linefeeds off, headers on, adaptive timing, protocol auto, then the car's
//! supported PIDs, values, trouble codes and the adapter's voltage. Clones are common and loose: echo that stays on,
//! "?" for commands their firmware lacks, NULs and noise after a reset, headers they ignore. Each is tolerated.

use std::io;
use std::time::Duration;

use crate::Link;
use crate::pid::Support;
use crate::reply::{Msg, classify, messages};

/// The most bytes kept of one reply before its prompt; more is an `Overflow`, the rest read and dropped.
pub const MAX_REPLY: usize = 4096;
/// ATZ: the reset takes about a second on a real chip, longer on some clones.
const RESET: Duration = Duration::from_secs(3);
const AT: Duration = Duration::from_millis(1500);
/// The first request searches the protocols: up to about 10 s with the K-line's slow init.
const SEARCH: Duration = Duration::from_secs(15);
/// A request on a known protocol; ATST's 200 ms per answer, a multi-frame answer, and the adapter's own time.
const REQUEST: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// The link failed: an unplugged adapter, a dropped Bluetooth link.
    Io(io::ErrorKind),
    /// No prompt in the time allowed.
    Timeout,
    /// More than `MAX_REPLY` bytes before the prompt.
    Overflow,
    /// Neither ATZ nor ATI named an ELM327.
    NotElm,
    /// "NO DATA": no ECU answered this request.
    NoData,
    /// "?": the adapter did not take the command.
    Unknown,
    /// "STOPPED": the adapter was interrupted.
    Stopped,
    /// "UNABLE TO CONNECT" or "BUS INIT: ...ERROR": the car does not answer (ignition off?).
    NoCar,
    /// Any other status line: "CAN ERROR", "BUS BUSY", "BUFFER FULL", "<DATA ERROR"...
    Adapter(String),
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e.kind())
    }
}

/// Which trouble codes: mode 03's stored (confirmed) ones, or mode 07's pending ones.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Which {
    Stored,
    Pending,
}

pub struct Elm<L> {
    link: L,
    version: String,
    headers: bool,
    protocol: Option<u8>,
}

/// The adapter's identity line in a reply, if it names an ELM327 (or a compatible's "ELM" emulation).
fn ident(raw: &str) -> Option<String> {
    raw.split(['\r', '\n']).map(str::trim).find(|l| l.to_ascii_uppercase().contains("ELM")).map(|l| l.chars().take(40).collect())
}

impl<L: Link> Elm<L> {
    /// Resets the adapter and sets it up; `NotElm` for anything that isn't one (a GPS on the same kind of port).
    pub fn connect(link: L) -> Result<Self, Error> {
        let mut e = Elm { link, version: String::new(), headers: false, protocol: None };
        // Never a bare CR to wake it: an ELM327 repeats the last command on one, and that could be a 04.
        // ATZ twice, as a busy adapter takes the first one's characters as an interruption and answers STOPPED, then
        // ATI. No prompt at all to the first is silence, or the wrong speed: not an ELM327 here.
        let mut id = None;
        for (i, (cmd, wait)) in [("ATZ", RESET), ("ATZ", RESET), ("ATI", AT)].into_iter().enumerate() {
            match e.read(cmd, wait) {
                Ok(raw) => id = ident(&raw),
                Err(Error::Timeout) if i == 0 => return Err(Error::NotElm),
                Err(Error::Io(k)) => return Err(Error::Io(k)),
                Err(_) => {}
            }
            if id.is_some() {
                break;
            }
        }
        e.version = id.ok_or(Error::NotElm)?;
        // Each may be "?" on a clone: echo is stripped anyway, and adaptive timing and the timeout are refinements.
        for cmd in ["ATE0", "ATL0"] {
            e.ok(cmd)?;
        }
        e.headers = e.ok("ATH1")?;
        // Adaptive timing on, and 200 ms (0x32 x 4 ms) for an ECU's first answer: a clone's reset may leave others.
        for cmd in ["ATAT1", "ATST32", "ATSP0"] {
            e.ok(cmd)?;
        }
        Ok(e)
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn headers(&self) -> bool {
        self.headers
    }

    /// ATDPN's protocol number, known after `discover`.
    pub fn protocol(&self) -> Option<u8> {
        self.protocol
    }

    pub fn protocol_name(&self) -> &'static str {
        match self.protocol {
            Some(1) => "SAE J1850 PWM",
            Some(2) => "SAE J1850 VPW",
            Some(3) => "ISO 9141-2",
            Some(4 | 5) => "ISO 14230-4 KWP",
            Some(6) => "CAN 11-bit 500 kbit/s",
            Some(7) => "CAN 29-bit 500 kbit/s",
            Some(8) => "CAN 11-bit 250 kbit/s",
            Some(9) => "CAN 29-bit 250 kbit/s",
            Some(_) => "CAN",
            None => "unknown",
        }
    }

    /// Finds the car's protocol (0100, which searches), then reads every supported range's bitmap. `NoCar` with the
    /// ignition off. A later range that does not answer ends the search with what is known.
    pub fn discover(&mut self) -> Result<Support, Error> {
        let first = self.lines("0100", SEARCH)?;
        self.protocol = self.lines("ATDPN", AT).ok().and_then(|l| {
            let p = l.first()?.trim_start_matches('A');
            u8::from_str_radix(p, 16).ok().filter(|p| (1..=12).contains(p))
        });
        let mut support = Support::default();
        let mut range = Some((0u8, first));
        while let Some((base, lines)) = range.take() {
            for m in messages(&lines, self.protocol, self.headers) {
                if m.data.len() >= 6 && m.data[0] == 0x41 && m.data[1] == base {
                    support.add(base, &m.data[2..6]);
                }
            }
            let next = base.wrapping_add(0x20);
            if next != 0 && support.has(next) {
                range = self.lines(&format!("01{next:02X}"), REQUEST).ok().map(|l| (next, l));
            }
        }
        // An answer with no bitmap in it is no answer.
        if support == Support::default() { Err(Error::NoData) } else { Ok(support) }
    }

    fn request(&mut self, cmd: &str) -> Result<Vec<Msg>, Error> {
        let lines = self.lines(cmd, REQUEST)?;
        Ok(messages(&lines, self.protocol, self.headers))
    }

    /// PID `pid`'s data bytes (after `41 pid`), the engine's when several ECUs answer: the lowest address (7E8,
    /// K-line 10). A reply for another PID (a late one) is never taken for this one.
    pub fn pid(&mut self, pid: u8) -> Result<Vec<u8>, Error> {
        let msgs = self.request(&format!("01{pid:02X}"))?;
        msgs.iter()
            .filter(|m| m.data.len() > 2 && m.data[0] == 0x41 && m.data[1] == pid)
            .min_by_key(|m| m.ecu)
            .map(|m| m.data[2..].to_vec())
            .ok_or(Error::NoData)
    }

    /// vehnet 6: mode 02, the freeze frame's PID `pid` (frame 0): its data after `42 pid 00`, the engine's.
    pub fn freeze(&mut self, pid: u8) -> Result<Vec<u8>, Error> {
        let msgs = self.request(&format!("02{pid:02X}00"))?;
        msgs.iter().filter(|m| m.data.len() > 3 && m.data[0] == 0x42 && m.data[1] == pid).min_by_key(|m| m.ecu).map(|m| m.data[3..].to_vec()).ok_or(Error::NoData)
    }

    /// vehnet 6: UDS ReadDataByIdentifier (0x22) on the default header: the data after `62 hi lo`, the engine's. Only
    /// a read: the broker forwards exactly the table's identifiers.
    pub fn did(&mut self, did: u16) -> Result<Vec<u8>, Error> {
        let msgs = self.request(&format!("22{did:04X}"))?;
        let [hi, lo] = did.to_be_bytes();
        msgs.iter().filter(|m| m.data.len() > 3 && m.data[..3] == [0x62, hi, lo]).min_by_key(|m| m.ecu).map(|m| m.data[3..].to_vec()).ok_or(Error::NoData)
    }

    /// The stored or pending trouble codes of every ECU that answered, engine first, each once. No codes is
    /// `Ok(vec![])`, as is NO DATA (some ECUs say nothing when they have none).
    pub fn codes(&mut self, which: Which) -> Result<Vec<String>, Error> {
        let (cmd, sid) = match which {
            Which::Stored => ("03", 0x43),
            Which::Pending => ("07", 0x47),
        };
        let mut msgs = match self.request(cmd) {
            Err(Error::NoData) => return Ok(Vec::new()),
            r => r?,
        };
        msgs.sort_by_key(|m| m.ecu); // stable: an ECU's K-line frames stay in order
        // CAN's answer has a count byte after the service byte; the K-line's has three codes a frame, padded with 0000.
        let can = !matches!(self.protocol, Some(1..=5));
        let mut codes: Vec<String> = Vec::new();
        for m in msgs.iter().filter(|m| m.data.first() == Some(&sid)) {
            let (pairs, limit) = match (can, m.data.get(1)) {
                (true, Some(&n)) => (&m.data[2..], n as usize),
                (true, None) => continue,
                (false, _) => (&m.data[1..], usize::MAX),
            };
            for &[a, b] in pairs.as_chunks::<2>().0.iter().take(limit).filter(|p| **p != [0, 0]) {
                let code = dtc(a, b);
                if !codes.contains(&code) {
                    codes.push(code);
                }
            }
        }
        Ok(codes)
    }

    /// Mode 04: clears the stored codes and the freeze frame, and resets the readiness monitors. Only on the user's
    /// explicit action (the Vehicle screen asks twice).
    pub fn clear_codes(&mut self) -> Result<(), Error> {
        let msgs = self.request("04")?;
        if msgs.iter().any(|m| m.data.first() == Some(&0x44)) { Ok(()) } else { Err(Error::Adapter("clear refused".into())) }
    }

    /// The supply voltage at the OBD socket, as the adapter measures it (ATRV: "12.6V").
    pub fn voltage(&mut self) -> Result<f32, Error> {
        let raw = self.read("ATRV", AT)?;
        raw.split(['\r', '\n'])
            .filter_map(|l| l.trim().trim_end_matches(['V', 'v']).trim().parse::<f32>().ok())
            .find(|v| v.is_finite() && (0.0..=40.0).contains(v))
            .ok_or(Error::Adapter("bad voltage".into()))
    }

    pub fn into_link(self) -> L {
        self.link
    }

    /// True if the adapter answered OK; "?" and silence are false.
    fn ok(&mut self, cmd: &str) -> Result<bool, Error> {
        match self.read(cmd, AT) {
            Ok(raw) => Ok(raw.split(['\r', '\n']).any(|l| l.trim().eq_ignore_ascii_case("OK"))),
            Err(Error::Io(k)) => Err(Error::Io(k)),
            Err(_) => Ok(false),
        }
    }

    fn lines(&mut self, cmd: &str, wait: Duration) -> Result<Vec<String>, Error> {
        let raw = self.read(cmd, wait)?;
        classify(&raw, cmd)
    }

    /// Sends `cmd` and reads up to the prompt, at most `MAX_REPLY` bytes of it, control bytes and non-ASCII noise dropped.
    fn read(&mut self, cmd: &str, wait: Duration) -> Result<String, Error> {
        let mut chunk = [0u8; 256];
        // A late reply to an earlier command, still on the way, must not pass for this one's (bounded: a flood ends it).
        for _ in 0..MAX_REPLY / chunk.len() {
            if self.link.recv(&mut chunk, Duration::ZERO)? == 0 {
                break;
            }
        }
        self.link.send(format!("{cmd}\r").as_bytes())?;
        let end = std::time::Instant::now() + wait;
        let (mut out, mut over) = (Vec::with_capacity(64), false);
        loop {
            let left = end.saturating_duration_since(std::time::Instant::now());
            let n = if left.is_zero() { 0 } else { self.link.recv(&mut chunk, left)? };
            if n == 0 {
                return Err(Error::Timeout);
            }
            for &b in &chunk[..n] {
                match b {
                    b'>' if over => return Err(Error::Overflow),
                    b'>' => return Ok(String::from_utf8_lossy(&out).into_owned()),
                    b'\r' | b'\n' | b' '..=b'~' if out.len() < MAX_REPLY => out.push(b),
                    b'\r' | b'\n' | b' '..=b'~' => over = true,
                    _ => {} // NULs, other control bytes and non-ASCII: clone noise
                }
            }
        }
    }
}

/// A trouble code's two bytes as SAE J2012 text: P (powertrain), C (chassis), B (body) or U (network), then four digits.
pub fn dtc(a: u8, b: u8) -> String {
    let hex = |n: u8| char::from_digit(n as u32, 16).unwrap_or('0').to_ascii_uppercase();
    let system = ['P', 'C', 'B', 'U'][(a >> 6) as usize];
    format!("{system}{}{}{}{}", (a >> 4) & 3, hex(a & 0xF), hex(b >> 4), hex(b & 0xF))
}
