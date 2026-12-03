// SPDX-License-Identifier: GPL-3.0-or-later
//! `oneauto-sensors`, the sensor process (tier 3): the one process that touches the cheap sensors' hardware, so
//! OneAuto never opens an I2C, GPIO, 1-Wire or serial GNSS device itself. Root starts it on OneAuto's request
//! (oneauto-power's `s`, when a Drive view is first opened, after ui-up) as uid and gid `sensors`, with no new
//! privileges, no capabilities and only Unix and netlink sockets (oneauto-data's filter). It finds each sensor itself
//! and looks again every 10 s, so one plugged in later works with no setting:
//! - the IMU: an MPU-6050 at 0x69 or 0x68 on /dev/i2c-1 (mdev gives that node, and only it, to group sensors);
//! - GNSS: NMEA on the header's UART (ttyAMA1 to ttyAMA5; ttyAMA0 is Bluetooth's) or a u-blox USB receiver (ttyACM,
//!   given to group sensors by oneauto-ttyperm), at 9600, 38400 or 115200 baud;
//! - temperature: a DS18B20 on the kernel's 1-Wire bus (sysfs);
//! - (the tyres' RTL-SDR moved to oneauto-radio, the radio process, with the radio arbiter, when FM arrived);
//! - devices: an ADS1115's four inputs at 0x48, and the GPIO inputs root set up (ignition, reverse, lights).
//!
//! Each runs only while OneAuto says it is added (`use imu gnss temp adc`, the Devices page's list; nothing
//! before the first `use`, and nothing once OneAuto is gone); the GPIO inputs are read whenever root has set them up.
//! `detect` probes every device once with reads alone (no write to an address before its device is added; a running
//! one reports its own state) and answers `@<sensor> found|none <why>` for each, then `@detect data`.
//! It serves one OneAuto connection at a time on its socket with `chan::Line`s, one a line. Its GNSS clock file (`clock`: the fix's Unix time and the uptime it was read at) is what root reads
//! when OneAuto asks it to set the clock (`g`). Its log lines go to stderr, which root points at the kernel log.
//! Usage: oneauto-sensors [SOCKET]

use std::process::ExitCode;

fn main() -> ExitCode {
    #[cfg(target_os = "linux")]
    return linux::main();
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("oneauto-sensors runs on Linux only");
        ExitCode::FAILURE
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::io::{self, BufRead, BufReader, Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    use std::path::{Path, PathBuf};
    use std::process::ExitCode;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
    use std::sync::mpsc::{Sender, sync_channel, SyncSender};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use oneauto_sensors::chan::{Chan, LINE, Line};
    use oneauto_sensors::{ident, imu, nmea, w1};

    const SOCKET: &str = "/run/oneauto-sensors/sock";
    const AGAIN: Duration = Duration::from_secs(10);

    fn log(s: &str) {
        let _ = io::stderr().write_all(format!("oneauto-sensors: {s}\n").as_bytes());
    }

    /// Each loop's last state and line, for Detect.
    static LAST: std::sync::Mutex<Vec<(String, String, String)>> = std::sync::Mutex::new(Vec::new());

    fn status(tx: &Sender<Line>, sensor: &str, state: &str, text: &str) {
        if let Ok(mut l) = LAST.lock() {
            l.retain(|x| x.0 != sensor);
            l.push((sensor.into(), state.into(), text.into()));
        }
        let _ = tx.send(Line::Status { sensor: sensor.into(), state: state.into(), text: text.into() });
    }

    /// The devices OneAuto has added (`use`), one bit each.
    const IMU: u32 = 1;
    const GNSS: u32 = 2;
    const TEMP: u32 = 4;
    const ADC: u32 = 16;
    const KINDS: [(&str, u32); 4] = [("imu", IMU), ("gnss", GNSS), ("temp", TEMP), ("adc", ADC)];
    type Wanted = Arc<AtomicU32>;

    fn on(w: &Wanted, bit: u32) -> bool {
        w.load(SeqCst) & bit != 0
    }

    /// A loop's device not added: wait a second and look again.
    fn idle(w: &Wanted, bit: u32) -> bool {
        if on(w, bit) {
            return false;
        }
        std::thread::sleep(Duration::from_secs(1));
        true
    }

    // --- IMU ---

    fn i2c(addr: u16) -> io::Result<std::fs::File> {
        let f = std::fs::OpenOptions::new().read(true).write(true).open("/dev/i2c-1")?;
        // SAFETY: I2C_SLAVE takes the address as its argument; the fd is ours.
        if unsafe { libc::ioctl(std::os::fd::AsRawFd::as_raw_fd(&f), 0x0703, libc::c_ulong::from(addr)) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(f)
    }

    fn reg(f: &mut std::fs::File, r: u8, buf: &mut [u8]) -> io::Result<()> {
        f.write_all(&[r])?;
        f.read_exact(buf)
    }

    fn probe_imu() -> Result<(std::fs::File, imu::Chip, u16), String> {
        if !Path::new("/dev/i2c-1").exists() {
            return Err("no I2C bus 1 (config.txt's dtparam=i2c_arm=on, and the i2c-dev module)".into());
        }
        for addr in imu::ADDRESSES {
            let Ok(mut f) = i2c(addr) else { continue };
            let mut who = [0u8];
            if reg(&mut f, imu::Chip::WHO_AM_I, &mut who).is_ok()
                && let Some(chip) = imu::Chip::from_who_am_i(who[0])
            {
                for &(r, v) in chip.setup() {
                    f.write_all(&[r, v]).map_err(|e| format!("{} at {addr:#x}: set-up: {e}", chip.name()))?;
                }
                return Ok((f, chip, addr));
            }
        }
        Err("nothing answers as an MPU-6050 at 0x69 or 0x68 on I2C bus 1".into())
    }

    /// Read-only: WHO_AM_I at 0x69, then 0x68.
    fn who_imu() -> Result<(imu::Chip, u16), String> {
        if !Path::new("/dev/i2c-1").exists() {
            return Err("no I2C bus 1 (config.txt's dtparam=i2c_arm=on, and the i2c-dev module)".into());
        }
        for addr in imu::ADDRESSES {
            let Ok(mut f) = i2c(addr) else { continue };
            let mut who = [0u8];
            if reg(&mut f, imu::Chip::WHO_AM_I, &mut who).is_ok()
                && let Some(chip) = imu::Chip::from_who_am_i(who[0])
            {
                return Ok((chip, addr));
            }
        }
        Err("nothing answers as an MPU-6050 at 0x69 or 0x68 on I2C bus 1 (pins 3 and 5)".into())
    }

    fn imu_loop(tx: Sender<Line>, w: Wanted) {
        loop {
            if idle(&w, IMU) {
                continue;
            }
            match probe_imu() {
                Err(why) => status(&tx, "imu", "absent", &why),
                Ok((mut f, chip, addr)) => {
                    status(&tx, "imu", "data", &format!("{} at {addr:#x} on I2C bus 1, {} Hz", chip.name(), imu::HZ));
                    let (mut lp, mut n, period) = (imu::LowPass::default(), 0u64, Duration::from_secs(1) / imu::HZ);
                    let (start, len) = chip.sample();
                    let mut buf = vec![0u8; len];
                    let mut next = Instant::now();
                    while on(&w, IMU) && reg(&mut f, start, &mut buf).is_ok() {
                        if let Some(s) = chip.decode(&buf) {
                            let y = lp.feed(s);
                            n += 1;
                            // 50 a second to OneAuto: enough for the views, half the lines.
                            if n % 2 == 0 && tx.send(Line::Imu(y)).is_err() {
                                return;
                            }
                        }
                        next += period;
                        std::thread::sleep(next.saturating_duration_since(Instant::now()));
                    }
                    status(&tx, "imu", "absent", &format!("{} at {addr:#x} stopped answering", chip.name()));
                }
            }
            std::thread::sleep(AGAIN);
        }
    }

    // --- GNSS ---

    fn open_tty(path: &Path, baud: u32) -> io::Result<std::fs::File> {
        use rustix::termios::{ControlModes, OptionalActions, SpecialCodeIndex, tcgetattr, tcsetattr};
        let f = std::fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY).open(path)?;
        let mut t = tcgetattr(&f)?;
        t.make_raw();
        t.control_modes |= ControlModes::CLOCAL | ControlModes::CREAD;
        t.special_codes[SpecialCodeIndex::VMIN] = 0;
        t.special_codes[SpecialCodeIndex::VTIME] = 5; // a read returns after 0.5 s of silence
        t.set_speed(baud)?;
        tcsetattr(&f, OptionalActions::Now, &t)?;
        Ok(f)
    }

    use std::os::unix::fs::OpenOptionsExt;

    /// The ports a receiver may be on: the header's extra UARTs, and USB ones this uid may open.
    fn gnss_ports() -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = (1..=5).map(|i| PathBuf::from(format!("/dev/ttyAMA{i}"))).filter(|p| p.exists()).collect();
        let acm = std::fs::read_dir("/dev").into_iter().flatten().flatten().map(|e| e.path());
        v.extend(acm.filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("ttyACM"))));
        v
    }

    fn probe_gnss() -> Result<(std::fs::File, PathBuf, u32), String> {
        let ports = gnss_ports();
        if ports.is_empty() {
            return Err("no UART for it (config.txt's dtoverlay=uart5) and no USB receiver".into());
        }
        for port in &ports {
            for baud in nmea::BAUDS {
                let Ok(mut f) = open_tty(port, baud) else { break }; // not ours (an OBD adapter's ttyACM)
                let (mut got, end) = (Vec::new(), Instant::now() + Duration::from_millis(1500));
                let mut buf = [0u8; 512];
                while Instant::now() < end && got.len() < 4096 {
                    match f.read(&mut buf) {
                        Ok(n) => got.extend_from_slice(&buf[..n]),
                        Err(_) => break,
                    }
                }
                if nmea::count(&got) >= 2 {
                    return Ok((f, port.clone(), baud));
                }
            }
        }
        Err(format!("no NMEA at 9600, 38400 or 115200 baud on {}", ports.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")))
    }

    fn uptime() -> Option<u64> {
        std::fs::read_to_string("/proc/uptime").ok()?.split('.').next()?.parse().ok()
    }

    fn gnss_loop(tx: Sender<Line>, dir: PathBuf, w: Wanted) {
        loop {
            if idle(&w, GNSS) {
                continue;
            }
            match probe_gnss() {
                Err(why) => status(&tx, "gnss", "absent", &why),
                Ok((mut f, port, baud)) => {
                    let rate = if baud >= 38400 {
                        let _ = f.write_all(&nmea::ubx_rate(100));
                        "10 Hz asked (u-blox)"
                    } else {
                        "1 Hz (38400 baud or more for 10 Hz)"
                    };
                    let what = format!("NMEA on {} at {baud} baud, {rate}", port.display());
                    status(&tx, "gnss", "detected", &format!("{what}: no fix yet"));
                    let (mut fix, mut line, mut good, mut clock) = (nmea::Fix::default(), Vec::new(), false, false);
                    let mut byte = [0u8; 256];
                    let mut silent = Instant::now();
                    while let Ok(n) = f.read(&mut byte) {
                        if !on(&w, GNSS) {
                            break;
                        }
                        if n == 0 {
                            if silent.elapsed() > Duration::from_secs(5) {
                                break;
                            }
                            continue;
                        }
                        silent = Instant::now();
                        for &b in &byte[..n] {
                            if b == b'\n' {
                                let s = String::from_utf8_lossy(&line).into_owned();
                                line.clear();
                                if fix.feed(&s) && s.get(3..6) == Some("GGA") {
                                    for l in fix.lines() {
                                        if tx.send(l).is_err() {
                                            return;
                                        }
                                    }
                                    // The clock file root reads for `g`: once a run, the first good fix's time, before the
                                    // status that makes OneAuto ask.
                                    if fix.good() && !clock
                                        && let (Some(t), Some(up)) = (fix.utc, uptime())
                                    {
                                        clock = std::fs::write(dir.join("clock.tmp"), format!("{} {up}\n", t as u64)).and_then(|_| std::fs::rename(dir.join("clock.tmp"), dir.join("clock"))).is_ok();
                                    }
                                    if fix.good() != good {
                                        good = fix.good();
                                        let st = if good { format!("{what}: fix, {} satellites", fix.sats) } else { format!("{what}: no fix ({} satellites)", fix.sats) };
                                        status(&tx, "gnss", if good { "data" } else { "detected" }, &st);
                                    }
                                }
                            } else if line.len() < nmea::MAX {
                                line.push(b);
                            } else {
                                line.clear(); // too long: not NMEA
                            }
                        }
                    }
                    status(&tx, "gnss", "absent", &format!("{} went quiet", port.display()));
                }
            }
            std::thread::sleep(AGAIN);
        }
    }

    // --- 1-Wire temperature ---

    fn probes() -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir("/sys/bus/w1/devices").into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| w1::is_probe(n)).collect();
        v.sort();
        v.truncate(8);
        v
    }

    /// Every DS18B20 on the bus, each as its own `Line::Probe` (OneAuto names them Outside or Cabin).
    fn temp_loop(tx: Sender<Line>, w: Wanted) {
        let bus = Path::new("/sys/bus/w1/devices");
        loop {
            if idle(&w, TEMP) {
                continue;
            }
            let ids = probes();
            if ids.is_empty() {
                let why = if bus.exists() { "no DS18B20 on the 1-Wire bus (GPIO 4, pin 7)" } else { "no 1-Wire bus (config.txt's dtoverlay=w1-gpio)" };
                status(&tx, "temp", "absent", why);
            }
            let mut good = Vec::new();
            for id in &ids {
                let read = |f: &str| std::fs::File::open(bus.join(id).join(f)).and_then(|f| {
                    let mut s = String::new();
                    f.take(256).read_to_string(&mut s).map(|_| s)
                });
                if let Some(c) = read("temperature").or_else(|_| read("w1_slave")).ok().as_deref().and_then(w1::parse) {
                    good.push(format!("{id} {c:.1} °C"));
                    if tx.send(Line::Probe { id: id.clone(), c }).is_err() {
                        return;
                    }
                }
            }
            if !ids.is_empty() {
                let (state, text) = if good.is_empty() { ("detected", format!("DS18B20 {}: no good reading (CRC or power-on value)", ids.join(", "))) } else { ("data", format!("DS18B20 {}", good.join(", "))) };
                status(&tx, "temp", state, &text);
            }
            std::thread::sleep(Duration::from_secs(5));
        }
    }

    // --- devices: the ADS1115, the GPIO inputs, Detect ---

    fn word(f: &mut std::fs::File, r: u8) -> io::Result<u16> {
        let mut b = [0u8; 2];
        reg(f, r, &mut b)?;
        Ok(u16::from_be_bytes(b))
    }

    /// Read-only: the threshold registers' power-on values.
    fn who_adc() -> Result<(), String> {
        let mut f = i2c(ident::ADC).map_err(|e| format!("I2C bus 1: {e}"))?;
        match (word(&mut f, 2), word(&mut f, 3)) {
            (Ok(lo), Ok(hi)) if ident::is_ads1x15(lo, hi) => Ok(()),
            (Ok(_), Ok(_)) => Err("something at 0x48 answers, but not as an ADS1115".into()),
            _ => Err("nothing answers at 0x48 on I2C bus 1 (ADDR to GND)".into()),
        }
    }

    /// The four inputs, each a single-shot conversion, five times a second, in volts (OneAuto scales them).
    fn adc_loop(tx: Sender<Line>, w: Wanted) {
        loop {
            if idle(&w, ADC) {
                continue;
            }
            if let Err(why) = who_adc() {
                status(&tx, "adc", "absent", &why);
                std::thread::sleep(AGAIN);
                continue;
            }
            let Ok(mut f) = i2c(ident::ADC) else { continue };
            status(&tx, "adc", "data", "ADS1115 at 0x48 on I2C bus 1, 4 inputs, 5 a second");
            'run: while on(&w, ADC) {
                for ch in 0..4u8 {
                    let c = ident::ads_config(ch).to_be_bytes();
                    if f.write_all(&[1, c[0], c[1]]).is_err() {
                        break 'run;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                    let Ok(raw) = word(&mut f, 0) else { break 'run };
                    if tx.send(Line::Value(Chan::analog(ch.into()), ident::ads_volts(raw as i16))).is_err() {
                        return;
                    }
                }
                std::thread::sleep(Duration::from_millis(160));
            }
            if on(&w, ADC) {
                status(&tx, "adc", "absent", "the ADS1115 at 0x48 stopped answering");
            }
        }
    }

    /// Root's GPIO inputs file (oneauto-power, from the Devices page's pins).
    const GPIO_FILE: &str = "/run/oneauto-power/gpio";

    fn gpio_levels() -> Result<Vec<(String, u8, bool)>, String> {
        let mut text = String::new();
        std::fs::File::open(GPIO_FILE).and_then(|f| f.take(512).read_to_string(&mut text)).map_err(|_| "no GPIO input is set up (root sets them up after the first frame)".to_string())?;
        Ok(ident::gpio_inputs(&text)
            .into_iter()
            .filter_map(|(role, pin, n)| {
                let v = std::fs::read(format!("/sys/class/gpio/gpio{n}/value")).ok()?;
                Some((role.to_string(), pin, v.first() == Some(&b'1')))
            })
            .collect())
    }

    fn gpio_text(l: &[(String, u8, bool)]) -> String {
        l.iter().map(|(r, p, v)| format!("{r} GPIO {p} {}", if *v { "high" } else { "low" })).collect::<Vec<_>>().join(", ")
    }

    /// The inputs as channels (1 high, 0 low), four times a second, and at once when one changes (read every 40 ms:
    /// reverse shows the camera within 200 ms, f-install); OneAuto applies each one's polarity.
    fn gpio_loop(tx: Sender<Line>) {
        let mut said = String::new();
        let (mut last, mut sent) = (Vec::new(), std::time::Instant::now());
        loop {
            std::thread::sleep(Duration::from_millis(40));
            let levels = gpio_levels();
            if let Ok(l) = &levels {
                let changed = l.iter().map(|x| x.2).ne(last.iter().copied());
                if !changed && sent.elapsed() < Duration::from_millis(250) {
                    continue;
                }
                (last, sent) = (l.iter().map(|x| x.2).collect(), std::time::Instant::now());
            }
            let (state, text) = match levels {
                Ok(l) if !l.is_empty() => {
                    for (role, _, v) in &l {
                        let c = match role.as_str() {
                            "ignition" => Chan::Ignition,
                            "reverse" => Chan::Reverse,
                            "button" => Chan::Button,
                            _ => Chan::Lights,
                        };
                        if tx.send(Line::Value(c, if *v { 1.0 } else { 0.0 })).is_err() {
                            return;
                        }
                    }
                    ("data", gpio_text(&l))
                }
                Ok(_) => ("absent", "no GPIO input is set up".to_string()),
                Err(why) => ("absent", why),
            };
            // The levels in the line too, but a new line only when one changes.
            if text != said {
                status(&tx, "gpio", state, &text);
                said = text;
            }
            if state != "data" {
                std::thread::sleep(Duration::from_millis(210)); // nothing to watch: four times a second, as before
            }
        }
    }

    /// One Detect run: each device in the Devices page's order, by reads alone; a device running reports its own state.
    fn detect(tx: &Sender<Line>, w: &Wanted) {
        let say = |sensor: &str, r: Result<String, String>| {
            let (state, text) = match r {
                Ok(t) => ("found", t),
                Err(t) => ("none", t),
            };
            let _ = tx.send(Line::Status { sensor: sensor.into(), state: state.into(), text });
        };
        let running = |sensor: &str| -> Option<Result<String, String>> {
            let bit = KINDS.iter().find(|k| k.0 == sensor)?.1;
            if !on(w, bit) {
                return None;
            }
            let l = LAST.lock().ok()?;
            let (_, state, text) = l.iter().find(|x| x.0 == sensor)?.clone();
            Some(if state == "absent" { Err(text) } else { Ok(text) })
        };
        let rtc_driver = std::fs::read_to_string("/sys/bus/i2c/devices/1-0068/name").ok().map(|n| n.trim().to_string());
        say("imu", running("imu").unwrap_or_else(|| match who_imu() {
            Ok((chip, 0x69)) => Ok(format!("{} at 0x69 on I2C bus 1", chip.name())),
            Ok((chip, addr)) => Ok(format!("{} at {addr:#x}. A clock module needs 0x68 too: move the motion sensor to 0x69 (tie AD0 to 3.3 V)", chip.name())),
            Err(e) if rtc_driver.is_some() => Err(format!("{e}; 0x68 is the clock module's")),
            Err(e) => Err(e),
        }));
        say("gnss", running("gnss").unwrap_or_else(|| probe_gnss().map(|(_, port, baud)| format!("NMEA on {} at {baud} baud", port.display()))));
        say("temp", running("temp").unwrap_or_else(|| {
            let ids = probes();
            if ids.is_empty() { Err(if Path::new("/sys/bus/w1/devices").exists() { "no DS18B20 on the 1-Wire bus (GPIO 4, pin 7)".into() } else { "no 1-Wire bus (config.txt's dtoverlay=w1-gpio)".into() }) } else { Ok(format!("DS18B20 {}", ids.join(", "))) }
        }));
        say("rtc", match rtc_driver {
            Some(name) => Ok(format!("{} at 0x68: the kernel's clock driver has it", name.to_uppercase())),
            None if !Path::new("/dev/i2c-1").exists() => Err("no I2C bus 1".into()),
            None => match i2c(ident::RTC) {
                Err(e) => Err(format!("0x68: {e}")),
                Ok(mut f) => {
                    let mut who = [0u8];
                    let mut r = [0u8; 0x13];
                    if reg(&mut f, imu::Chip::WHO_AM_I, &mut who).is_ok() && who[0] == 0x68 {
                        Err("0x68 is a motion sensor, not a clock: move the motion sensor to 0x69 (tie AD0 to 3.3 V)".into())
                    } else if reg(&mut f, 0, &mut r).is_err() {
                        Err("nothing answers at 0x68 on I2C bus 1".into())
                    } else {
                        ident::rtc_kind(&r).map(|k| format!("{k} at 0x68")).ok_or_else(|| "something at 0x68 answers, but not with a time".into())
                    }
                }
            },
        });
        say("adc", running("adc").unwrap_or_else(|| who_adc().map(|()| "ADS1115 at 0x48 on I2C bus 1".into())));
        say("gpio", gpio_levels().and_then(|l| if l.is_empty() { Err("no GPIO input is set up".into()) } else { Ok(gpio_text(&l)) }));
        let _ = tx.send(Line::Status { sensor: "detect".into(), state: "data".into(), text: String::new() });
    }

    pub fn main() -> ExitCode {
        let path = PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| SOCKET.into()));
        // M4 (security review 0.12.0): I2C_SLAVE only (0x0703, which refuses an address a kernel driver holds): never
        // I2C_SLAVE_FORCE (0x0706) or I2C_RDWR (0x0707), which would reach the clock module's registers past its driver.
        if let Err(e) = oneauto_data::sandbox::install_sockets_no_ioctls(&[libc::AF_UNIX as u32, libc::AF_NETLINK as u32], &[0x0706, 0x0707]) {
            log(&format!("no system-call filter: {e}"));
        }
        let _ = std::fs::remove_file(&path);
        let listener = match UnixListener::bind(&path) {
            Ok(l) => l,
            Err(e) => {
                log(&format!("{}: {e}", path.display()));
                return ExitCode::FAILURE;
            }
        };
        // Its directory (root's sensors:oneauto 0750) keeps others out.
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666));
        let dir = path.parent().unwrap_or(Path::new("/")).to_path_buf();
        // The main loop below takes every line at once and drops it while no OneAuto is connected: nothing queues up.
        let (tx, rx) = std::sync::mpsc::channel::<Line>();
        let wanted: Wanted = Arc::new(AtomicU32::new(0));
        let detecting = Arc::new(AtomicBool::new(false));
        let spawn = |name: &str, f: Box<dyn FnOnce() + Send>| {
            let _ = std::thread::Builder::new().name(name.into()).spawn(f);
        };
        let (t, w) = (tx.clone(), wanted.clone());
        spawn("imu", Box::new(move || imu_loop(t, w)));
        let (t, d, w) = (tx.clone(), dir.clone(), wanted.clone());
        spawn("gnss", Box::new(move || gnss_loop(t, d, w)));
        let (t, w) = (tx.clone(), wanted.clone());
        spawn("temp", Box::new(move || temp_loop(t, w)));
        let (t, w) = (tx.clone(), wanted.clone());
        spawn("adc", Box::new(move || adc_loop(t, w)));
        let t = tx.clone();
        spawn("gpio", Box::new(move || gpio_loop(t)));
        let det_tx = tx.clone();
        drop(tx);
        log(&format!("ready at {}", path.display()));
        // The last status of each sensor, sent first to each new connection.
        let mut last: Vec<Line> = Vec::new();
        let (conn_tx, conn_rx): (SyncSender<std::os::unix::net::UnixStream>, _) = sync_channel(1);
        std::thread::spawn(move || {
            for c in listener.incoming().flatten() {
                if conn_tx.send(c).is_err() {
                    return;
                }
            }
        });
        let mut out: Option<std::os::unix::net::UnixStream> = None;
        loop {
            let line = match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(l) => Some(l),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                Err(_) => return ExitCode::FAILURE,
            };
            if let Ok(c) = conn_rx.try_recv() {
                let _ = c.set_write_timeout(Some(Duration::from_secs(1)));
                // Its commands: `use <devices>` and `detect`, lines of at most LINE bytes; anything else is ignored.
                if let Ok(r) = c.try_clone() {
                    let (w, busy, t) = (wanted.clone(), detecting.clone(), det_tx.clone());
                    std::thread::spawn(move || {
                        for l in BufReader::new(r.take(1 << 20)).split(b'\n').flatten().filter(|l| l.len() <= LINE) {
                            let l = String::from_utf8_lossy(&l).into_owned();
                            if let Some(list) = l.strip_prefix("use") {
                                w.store(list.split(' ').filter_map(|n| KINDS.iter().find(|k| k.0 == n)).fold(0, |m, k| m | k.1), SeqCst);
                            } else if l == "detect" && !busy.swap(true, SeqCst) {
                                let (w, busy, t) = (w.clone(), busy.clone(), t.clone());
                                std::thread::spawn(move || {
                                    detect(&t, &w);
                                    busy.store(false, SeqCst);
                                });
                            }
                        }
                        w.store(0, SeqCst); // OneAuto gone: every device stops
                    });
                }
                out = Some(c);
                for l in &last {
                    let ok = out.as_mut().is_some_and(|o| o.write_all(format!("{}\n", l.encode()).as_bytes()).is_ok());
                    if !ok {
                        out = None;
                    }
                }
            }
            let Some(line) = line else { continue };
            // A loop's state, not Detect's answers, goes to each new connection.
            if let Line::Status { sensor, state, .. } = &line
                && !["found", "none"].contains(&state.as_str())
            {
                last.retain(|l| !matches!(l, Line::Status { sensor: s, .. } if s == sensor));
                last.push(line.clone());
            }
            if let Some(o) = out.as_mut()
                && o.write_all(format!("{}\n", line.encode()).as_bytes()).is_err()
            {
                out = None;
            }
        }
    }
}
