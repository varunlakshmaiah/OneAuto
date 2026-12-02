// SPDX-License-Identifier: GPL-3.0-or-later
//! HDMI display control: the monitor's own brightness over DDC/CI (MCCS VCP 0x10, power mode 0xD6 on the connector's
//! I2C bus at 0x37) and its power over CEC (Standby, Image View On, Active Source on /dev/cec0). Pure std: the framing,
//! the checksums, the helper's request handling and OneAuto's side (change-only, rate-limited, back off for ten minutes
//! after any error and use the software dim meanwhile) all work through small traits, so they are tested with fakes.
//! The real devices are opened by the root-started helper (`src/bin/oneauto-hdmi.rs`), which then drops to its own uid.
//! Never verified on a monitor: that needs hardware.

use std::io;
use std::time::{Duration, Instant};

/// A monitor's DDC/CI address on the connector's I2C bus.
pub const DDC_ADDR: u16 = 0x37;
pub const VCP_BRIGHTNESS: u8 = 0x10;
pub const VCP_POWER: u8 = 0xD6;
/// VCP 0xD6 values: on, and standby (the monitor's soft off; the signal wakes it).
pub const POWER_ON: u16 = 1;
pub const POWER_STANDBY: u16 = 4;
/// The helper's socket, in root's `/run/oneauto-hdmi` (hdmi:oneauto 0750: OneAuto may connect and nobody else).
pub const SOCKET: &str = "/run/oneauto-hdmi/sock";
/// OneAuto's side stops using the monitor after an error for this long.
pub const BACKOFF: Duration = Duration::from_secs(600);
/// At most one brightness write this often (monitors' microcontrollers are slow, and some wear a flash).
pub const MIN_GAP: Duration = Duration::from_millis(1000);

const HOST: u8 = 0x51;
const DEST_WRITE: u8 = 0x6E;
const REPLY_SEED: u8 = 0x50;

/// The XOR checksum DDC/CI uses: `seed` and every byte.
pub fn checksum(seed: u8, bytes: &[u8]) -> u8 {
    bytes.iter().fold(seed, |a, b| a ^ b)
}

/// "Set VCP feature": what follows the address on the wire.
pub fn set_frame(code: u8, value: u16) -> [u8; 7] {
    let mut f = [HOST, 0x84, 0x03, code, (value >> 8) as u8, value as u8, 0];
    f[6] = checksum(DEST_WRITE, &f[..6]);
    f
}

/// "Get VCP feature".
pub fn get_frame(code: u8) -> [u8; 5] {
    let mut f = [HOST, 0x82, 0x01, code, 0];
    f[4] = checksum(DEST_WRITE, &f[..4]);
    f
}

/// A feature's reply: its maximum and current value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Vcp {
    pub code: u8,
    pub max: u16,
    pub cur: u16,
}

/// A "Get VCP feature" reply of 11 bytes: source 0x6E, length 0x88, opcode 0x02, result (0 ok, 1 unsupported), the code,
/// its type, max and current (high, low), and the checksum (seed 0x50).
pub fn parse_reply(code: u8, r: &[u8]) -> io::Result<Vcp> {
    let bad = |why: &str| io::Error::new(io::ErrorKind::InvalidData, why.to_string());
    if r.len() < 11 || r[0] != DEST_WRITE || r[1] != 0x88 || r[2] != 0x02 {
        return Err(bad("not a DDC/CI feature reply"));
    }
    if checksum(REPLY_SEED, &r[..10]) != r[10] {
        return Err(bad("DDC/CI checksum"));
    }
    if r[3] != 0 {
        return Err(bad("the monitor does not support that feature"));
    }
    if r[4] != code {
        return Err(bad("a reply for another feature"));
    }
    Ok(Vcp { code, max: u16::from_be_bytes([r[6], r[7]]), cur: u16::from_be_bytes([r[8], r[9]]) })
}

/// An I2C device at `DDC_ADDR`: plain writes and reads (the address set once with I2C_SLAVE), and a pause the real one sleeps.
pub trait Bus {
    fn write(&mut self, data: &[u8]) -> io::Result<()>;
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize>;
    fn pause(&mut self, ms: u64);
}

/// DDC/CI over a `Bus`: the brightness (as a percent of the monitor's own maximum) and the power mode.
pub struct Ddc<B: Bus> {
    bus: B,
    max: Option<u16>,
}

impl<B: Bus> Ddc<B> {
    pub fn new(bus: B) -> Self {
        Ddc { bus, max: None }
    }

    pub fn set(&mut self, code: u8, value: u16) -> io::Result<()> {
        self.bus.write(&set_frame(code, value))?;
        self.bus.pause(50); // the monitor needs 50 ms before the next command
        Ok(())
    }

    pub fn get(&mut self, code: u8) -> io::Result<Vcp> {
        self.bus.write(&get_frame(code))?;
        self.bus.pause(50);
        let mut r = [0u8; 12];
        let n = self.bus.read(&mut r)?;
        parse_reply(code, &r[..n])
    }

    /// The brightness now, in percent; also learns the monitor's maximum.
    pub fn brightness(&mut self) -> io::Result<u8> {
        let v = self.get(VCP_BRIGHTNESS)?;
        self.max = Some(v.max.max(1));
        Ok((u32::from(v.cur) * 100 / u32::from(v.max.max(1))).min(100) as u8)
    }

    pub fn set_brightness(&mut self, percent: u8) -> io::Result<()> {
        let max = match self.max {
            Some(m) => m,
            None => {
                self.brightness()?;
                self.max.unwrap_or(100)
            }
        };
        self.set(VCP_BRIGHTNESS, (u32::from(percent.min(100)) * u32::from(max) / 100) as u16)
    }

    pub fn set_power(&mut self, on: bool) -> io::Result<()> {
        self.set(VCP_POWER, if on { POWER_ON } else { POWER_STANDBY })
    }
}

/// The CEC opcodes used, and the TV's and the broadcast logical addresses.
pub const CEC_STANDBY: u8 = 0x36;
pub const CEC_IMAGE_VIEW_ON: u8 = 0x04;
pub const CEC_ACTIVE_SOURCE: u8 = 0x82;
pub const CEC_TV: u8 = 0;
pub const CEC_BROADCAST: u8 = 15;

/// /dev/cec0: one message to a logical address, and the adapter's physical address (0xFFFF: no sink connected).
pub trait Cec {
    fn transmit(&mut self, dest: u8, payload: &[u8]) -> io::Result<()>;
    fn phys_addr(&mut self) -> io::Result<u16>;
}

pub fn cec_standby(c: &mut dyn Cec) -> io::Result<()> {
    c.transmit(CEC_TV, &[CEC_STANDBY])
}

/// Wake the display and take its input: Image View On to the TV, then Active Source (our physical address) to all.
pub fn cec_wake(c: &mut dyn Cec) -> io::Result<()> {
    c.transmit(CEC_TV, &[CEC_IMAGE_VIEW_ON])?;
    let pa = c.phys_addr()?;
    c.transmit(CEC_BROADCAST, &[CEC_ACTIVE_SOURCE, (pa >> 8) as u8, pa as u8])
}

/// What the monitor can do, as the helper found it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Caps {
    pub ddc: bool,
    pub cec: bool,
}

impl Caps {
    /// "Not supported", "DDC/CI brightness", "CEC power" or both, for the Devices row.
    pub fn words(self) -> &'static str {
        match (self.ddc, self.cec) {
            (false, false) => "Not supported",
            (true, false) => "DDC/CI brightness",
            (false, true) => "CEC power",
            (true, true) => "DDC/CI brightness and CEC power",
        }
    }

    pub fn line(self) -> String {
        format!("caps ddc={} cec={}", u8::from(self.ddc), u8::from(self.cec))
    }

    pub fn parse(line: &str) -> Option<Caps> {
        let rest = line.strip_prefix("caps ")?;
        let flag = |k: &str| rest.split(' ').find_map(|p| p.strip_prefix(k)).map(|v| v == "1");
        Some(Caps { ddc: flag("ddc=")?, cec: flag("cec=")? })
    }
}

/// The helper's side: the requests OneAuto sends, one line each, one answer line each: `caps`, `brightness N` (0 to 100),
/// `screen on` and `screen off`. A brightness equal to the last, or within `MIN_GAP` of the last write, is not written.
pub struct Driver<B: Bus, C: Cec> {
    pub ddc: Option<Ddc<B>>,
    pub cec: Option<C>,
    last: Option<u8>,
    last_write: Option<Instant>,
}

impl<B: Bus, C: Cec> Driver<B, C> {
    pub fn new(ddc: Option<Ddc<B>>, cec: Option<C>) -> Self {
        Driver { ddc, cec, last: None, last_write: None }
    }

    /// Looks again: the DDC answers a brightness read, and the CEC adapter has a sink behind it.
    pub fn caps(&mut self) -> Caps {
        Caps {
            ddc: self.ddc.as_mut().is_some_and(|d| d.brightness().is_ok()),
            cec: self.cec.as_mut().is_some_and(|c| c.phys_addr().is_ok_and(|a| a != 0xFFFF)),
        }
    }

    pub fn handle(&mut self, now: Instant, line: &str) -> String {
        let err = |e: io::Error| format!("err {e}");
        match line.trim() {
            "caps" => self.caps().line(),
            l if l.starts_with("brightness ") => {
                let Some(p) = l[11..].parse::<u8>().ok().filter(|p| *p <= 100) else { return "err brightness is 0 to 100".into() };
                let Some(d) = self.ddc.as_mut() else { return "err no DDC/CI bus".into() };
                if self.last == Some(p) {
                    return "ok same".into();
                }
                if self.last_write.is_some_and(|t| now.saturating_duration_since(t) < MIN_GAP) {
                    return "err too soon".into();
                }
                match d.set_brightness(p) {
                    Ok(()) => {
                        (self.last, self.last_write) = (Some(p), Some(now));
                        "ok".into()
                    }
                    Err(e) => err(e),
                }
            }
            l @ ("screen on" | "screen off") => {
                let on = l == "screen on";
                // CEC first where there is a sink; DDC's power mode as well, or alone. One working path is a success.
                let mut tried = Vec::new();
                if let Some(c) = self.cec.as_mut() {
                    tried.push(if on { cec_wake(c) } else { cec_standby(c) });
                }
                if let Some(d) = self.ddc.as_mut() {
                    tried.push(d.set_power(on));
                    self.last = None; // a monitor that was off may have forgotten its brightness
                }
                match tried.into_iter().reduce(|a, b| a.or(b)) {
                    Some(Ok(())) => "ok".into(),
                    Some(Err(e)) => err(e),
                    None => "err no display control".into(),
                }
            }
            _ => "err unknown request".into(),
        }
    }
}

/// OneAuto's side of the helper: one request line, one answer line.
pub trait Link {
    fn ask(&mut self, line: &str) -> io::Result<String>;
}

/// The helper's socket, a connection for each request, with short timeouts: the power thread never waits long.
pub struct UnixLink(pub std::path::PathBuf);

impl Link for UnixLink {
    fn ask(&mut self, line: &str) -> io::Result<String> {
        use std::io::{BufRead, BufReader, Write};
        let s = std::os::unix::net::UnixStream::connect(&self.0)?;
        s.set_write_timeout(Some(Duration::from_millis(500)))?;
        s.set_read_timeout(Some(Duration::from_millis(1500)))?;
        (&s).write_all(format!("{line}\n").as_bytes())?;
        let mut r = String::new();
        BufReader::new(io::Read::take(&s, 256)).read_line(&mut r)?;
        if r.is_empty() { Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the display helper closed")) } else { Ok(r.trim_end().to_string()) }
    }
}

/// OneAuto's side of the logic: the brightness goes to the monitor when it can take it and has not failed lately, else
/// the caller's software dim does it; the screen's power only when asked, once per change.
#[derive(Debug, Default)]
pub struct Control {
    caps: Option<Caps>,
    off_until: Option<Instant>,
    /// The brightness the monitor has, and when it was last written.
    sent: Option<(u8, Instant)>,
    screen_off: bool,
}

impl Control {
    fn backing_off(&mut self, now: Instant) -> bool {
        match self.off_until {
            Some(t) if now < t => true,
            Some(_) => {
                (self.off_until, self.caps) = (None, None); // the ten minutes are over: look again
                false
            }
            None => false,
        }
    }

    fn fail(&mut self, now: Instant, why: &str) {
        log::warn!("hdmi: {why}; the software dim and no retry for {} minutes", BACKOFF.as_secs() / 60);
        (self.off_until, self.sent) = (Some(now + BACKOFF), None);
    }

    /// Asks the helper what the monitor can do (again).
    pub fn probe(&mut self, link: &mut dyn Link, now: Instant) -> Caps {
        match link.ask("caps").map(|a| Caps::parse(&a)) {
            Ok(Some(c)) => {
                self.caps = Some(c);
                c
            }
            Ok(None) | Err(_) => {
                self.fail(now, "the display helper did not answer");
                Caps::default()
            }
        }
    }

    pub fn caps(&self) -> Option<Caps> {
        self.caps
    }

    /// True when the monitor holds `percent`: the caller then leaves its own dim off. False: use the software dim.
    pub fn brightness(&mut self, link: &mut dyn Link, now: Instant, percent: u8) -> bool {
        if self.backing_off(now) {
            return false;
        }
        let caps = match self.caps {
            Some(c) => c,
            None => self.probe(link, now),
        };
        if !caps.ddc || self.off_until.is_some() {
            return false;
        }
        match self.sent {
            Some((p, _)) if p == percent => return true,
            Some((_, at)) if now.saturating_duration_since(at) < MIN_GAP => return true, // soon; the monitor has the last
            _ => {}
        }
        match link.ask(&format!("brightness {percent}")) {
            Ok(a) if a.starts_with("ok") => {
                self.sent = Some((percent, now));
                true
            }
            Ok(a) => {
                self.fail(now, &a);
                false
            }
            Err(e) => {
                self.fail(now, &e.to_string());
                false
            }
        }
    }

    /// Turns the display off or on, when that is not what was last asked. Nothing for a monitor with neither path.
    pub fn screen(&mut self, link: &mut dyn Link, now: Instant, on: bool) {
        if self.backing_off(now) || self.screen_off == !on {
            return;
        }
        let caps = match self.caps {
            Some(c) => c,
            None => self.probe(link, now),
        };
        if !(caps.ddc || caps.cec) || self.off_until.is_some() {
            return;
        }
        match link.ask(if on { "screen on" } else { "screen off" }) {
            Ok(a) if a.starts_with("ok") => {
                self.screen_off = !on;
                self.sent = None;
            }
            Ok(a) => self.fail(now, &a),
            Err(e) => self.fail(now, &e.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    /// A monitor on a fake bus: records the writes, answers a brightness read with its maximum and current value.
    #[derive(Clone, Default)]
    struct FakeBus {
        writes: Rc<RefCell<Vec<Vec<u8>>>>,
        reply: Rc<RefCell<VecDeque<Vec<u8>>>>,
        fail: Rc<RefCell<bool>>,
        pauses: Rc<RefCell<u64>>,
    }

    impl Bus for FakeBus {
        fn write(&mut self, data: &[u8]) -> io::Result<()> {
            if *self.fail.borrow() {
                return Err(io::Error::other("nack"));
            }
            self.writes.borrow_mut().push(data.to_vec());
            Ok(())
        }
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let r = self.reply.borrow_mut().pop_front().ok_or_else(|| io::Error::other("no reply"))?;
            buf[..r.len()].copy_from_slice(&r);
            Ok(r.len())
        }
        fn pause(&mut self, ms: u64) {
            *self.pauses.borrow_mut() += ms;
        }
    }

    fn reply(code: u8, max: u16, cur: u16) -> Vec<u8> {
        let mut r = vec![0x6E, 0x88, 0x02, 0, code, 0, (max >> 8) as u8, max as u8, (cur >> 8) as u8, cur as u8, 0];
        r[10] = checksum(0x50, &r[..10]);
        r
    }

    type Sent = Rc<RefCell<Vec<(u8, Vec<u8>)>>>;

    #[derive(Clone, Default)]
    struct FakeCec {
        sent: Sent,
        pa: u16,
    }

    impl Cec for FakeCec {
        fn transmit(&mut self, dest: u8, payload: &[u8]) -> io::Result<()> {
            self.sent.borrow_mut().push((dest, payload.to_vec()));
            Ok(())
        }
        fn phys_addr(&mut self) -> io::Result<u16> {
            Ok(self.pa)
        }
    }

    #[test]
    fn frames_and_checksums_match_the_standard() {
        // Set brightness 50: 51 84 03 10 00 32, checksum 6E ^ ... (the well-known "6E 51 84 03 10 00 32 .." frame).
        assert_eq!(set_frame(0x10, 50), [0x51, 0x84, 0x03, 0x10, 0x00, 0x32, 0x6E ^ 0x51 ^ 0x84 ^ 0x03 ^ 0x10 ^ 0x32]);
        assert_eq!(get_frame(0x10), [0x51, 0x82, 0x01, 0x10, 0xAC]);
        assert_eq!(set_frame(VCP_POWER, POWER_STANDBY)[3..6], [0xD6, 0x00, 0x04]);
        let r = reply(0x10, 100, 35);
        assert_eq!(parse_reply(0x10, &r).unwrap(), Vcp { code: 0x10, max: 100, cur: 35 });
        let mut bad = r.clone();
        bad[10] ^= 1;
        assert!(parse_reply(0x10, &bad).is_err(), "a wrong checksum");
        assert!(parse_reply(0x12, &r).is_err(), "another feature");
        let mut unsupported = r.clone();
        unsupported[3] = 1;
        unsupported[10] = checksum(0x50, &unsupported[..10]);
        assert!(parse_reply(0x10, &unsupported).is_err());
        assert!(parse_reply(0x10, &r[..5]).is_err(), "short");
    }

    #[test]
    fn brightness_scales_to_the_monitors_maximum() {
        let bus = FakeBus::default();
        bus.reply.borrow_mut().push_back(reply(0x10, 200, 100));
        let mut d = Ddc::new(bus.clone());
        d.set_brightness(50).unwrap();
        let w = bus.writes.borrow();
        assert_eq!(w[0], get_frame(0x10), "the maximum first");
        assert_eq!(w[1], set_frame(0x10, 100), "50 % of 200");
        assert!(*bus.pauses.borrow() >= 100, "it waits between commands");
        drop(w);
        d.set_power(false).unwrap();
        assert_eq!(*bus.writes.borrow().last().unwrap(), set_frame(0xD6, 4));
    }

    #[test]
    fn the_helper_writes_only_changes_and_not_too_often() {
        let bus = FakeBus::default();
        bus.reply.borrow_mut().push_back(reply(0x10, 100, 100));
        let mut h = Driver::new(Some(Ddc::new(bus.clone())), None::<FakeCec>);
        let t = Instant::now();
        assert_eq!(h.handle(t, "brightness 40"), "ok");
        let n = bus.writes.borrow().len();
        assert_eq!(h.handle(t + Duration::from_secs(5), "brightness 40"), "ok same");
        assert_eq!(bus.writes.borrow().len(), n, "no write for no change");
        assert_eq!(h.handle(t + Duration::from_millis(100), "brightness 60"), "err too soon");
        assert_eq!(h.handle(t + Duration::from_secs(2), "brightness 60"), "ok");
        assert_eq!(h.handle(t, "brightness 101"), "err brightness is 0 to 100");
        assert_eq!(h.handle(t, "reboot"), "err unknown request");
        *bus.fail.borrow_mut() = true;
        assert!(h.handle(t + Duration::from_secs(9), "brightness 10").starts_with("err"));
    }

    #[test]
    fn cec_standby_and_wake_send_the_standard_messages() {
        let cec = FakeCec { pa: 0x2100, ..Default::default() };
        let mut h = Driver::new(None::<Ddc<FakeBus>>, Some(cec.clone()));
        assert_eq!(h.handle(Instant::now(), "screen off"), "ok");
        assert_eq!(h.handle(Instant::now(), "screen on"), "ok");
        assert_eq!(*cec.sent.borrow(), [(0, vec![0x36]), (0, vec![0x04]), (15, vec![0x82, 0x21, 0x00])]);
        assert_eq!(h.caps(), Caps { ddc: false, cec: true });
        assert_eq!(Driver::new(None::<Ddc<FakeBus>>, Some(FakeCec { pa: 0xFFFF, ..Default::default() })).caps(), Caps::default(), "no sink: not supported");
        assert_eq!(Driver::<FakeBus, FakeCec>::new(None, None).handle(Instant::now(), "screen off"), "err no display control");
    }

    /// A link that answers from a script and counts the requests.
    struct Script {
        answers: VecDeque<io::Result<String>>,
        asked: Vec<String>,
    }

    impl Link for Script {
        fn ask(&mut self, line: &str) -> io::Result<String> {
            self.asked.push(line.into());
            self.answers.pop_front().unwrap_or_else(|| Ok("ok".into()))
        }
    }

    fn script(a: Vec<io::Result<String>>) -> Script {
        Script { answers: a.into(), asked: Vec::new() }
    }

    #[test]
    fn control_sends_changes_only_and_falls_back_for_ten_minutes_after_an_error() {
        let t = Instant::now();
        let mut c = Control::default();
        let mut l = script(vec![Ok(Caps { ddc: true, cec: false }.line())]);
        assert!(c.brightness(&mut l, t, 50), "the monitor took it");
        assert!(c.brightness(&mut l, t + Duration::from_secs(5), 50), "the same: nothing sent");
        assert_eq!(l.asked, ["caps", "brightness 50"]);
        assert!(c.brightness(&mut l, t + Duration::from_millis(200), 40), "within the gap: held, the monitor has the last");
        assert_eq!(l.asked.len(), 2);
        l.answers.push_back(Err(io::Error::other("gone")));
        assert!(!c.brightness(&mut l, t + Duration::from_secs(10), 30), "an error: the software dim");
        let n = l.asked.len();
        assert!(!c.brightness(&mut l, t + Duration::from_secs(300), 30), "backing off");
        assert_eq!(l.asked.len(), n, "and no retry during the ten minutes");
        l.answers.push_back(Ok(Caps { ddc: true, cec: false }.line()));
        assert!(c.brightness(&mut l, t + Duration::from_secs(10) + BACKOFF, 30), "then it looks again");
        assert_eq!(l.asked[n], "caps");
        // A monitor with no DDC: always the software dim, asked about once.
        let mut none = script(vec![Ok(Caps::default().line())]);
        let mut c = Control::default();
        assert!(!c.brightness(&mut none, t, 50) && !c.brightness(&mut none, t, 60));
        assert_eq!(none.asked, ["caps"]);
        assert_eq!(c.caps().map(Caps::words), Some("Not supported"));
    }

    #[test]
    fn control_turns_the_screen_off_and_on_once_per_change() {
        let t = Instant::now();
        let mut c = Control::default();
        let mut l = script(vec![Ok(Caps { ddc: false, cec: true }.line())]);
        c.screen(&mut l, t, true);
        assert!(l.asked.is_empty(), "never turned off: nothing to turn on");
        c.screen(&mut l, t, false);
        c.screen(&mut l, t + Duration::from_secs(1), false);
        c.screen(&mut l, t + Duration::from_secs(2), true);
        c.screen(&mut l, t + Duration::from_secs(3), true);
        assert_eq!(l.asked, ["caps", "screen off", "screen on"]);
        let mut l = script(vec![Ok(Caps { ddc: true, cec: false }.line()), Err(io::Error::other("nack"))]);
        let mut c = Control::default();
        c.screen(&mut l, t, false);
        c.screen(&mut l, t + Duration::from_secs(60), false);
        assert_eq!(l.asked.len(), 2, "an error: no retry for ten minutes");
    }

    #[test]
    fn the_capability_line_round_trips() {
        for c in [Caps::default(), Caps { ddc: true, cec: true }, Caps { ddc: false, cec: true }] {
            assert_eq!(Caps::parse(&c.line()), Some(c));
        }
        assert_eq!(Caps::parse("ok"), None);
        assert_eq!(Caps { ddc: true, cec: false }.words(), "DDC/CI brightness");
        assert_eq!(Caps { ddc: false, cec: true }.words(), "CEC power");
    }
}
