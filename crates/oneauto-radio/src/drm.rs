// SPDX-License-Identifier: GPL-3.0-or-later
//! DRM30 (Digital Radio Mondiale on medium and short wave; docs/design/radio-hobby.md, "DRM"): the decoder is Dream
//! 2.1.1's console build (GPL-2.0+, no Qt, buildroot/package/dream) with faad2's DRM library for the AAC audio, run
//! as the radio process's child (uid `radio`, no network socket, the process's system-call filter and limits).
//!
//! - The radio feeds it 48 kHz stereo 16-bit I/Q (zero IF) through a FIFO (`-c 5 -f in.iq48`), reads the decoded
//!   audio from a second FIFO (`-w out.wav`: a WAV header, then stereo 16-bit 48 kHz) and its status screen from
//!   stdout (the console build's terminal display, written to `/dev/stdout` by a one-line patch of the package).
//! - [`parse_screen`] reads that screen (ANSI codes stripped): SNR, the mode and bandwidth, FAC/SDC/MSC lock, the
//!   service label and the text message. The screen's wording is Dream's own (ConsoleIO.cpp) and the no-signal screen
//!   in tests/fixtures is a real capture; a screen with a locked signal is built from the same format strings.
//! - [`Helper`] is the child and its threads; [`Feed`] turns the dongle's 240 kS/s I/Q into the FIFO's samples.
//!
//! Not verified: decoding a real or synthetic DRM signal (none was available), the audio's timing, xHE-AAC services
//! (Dream 2.1.1 decodes AAC-LC and the older codecs only; the Opus it loads is for DRM+ experiments).

use std::io::{self, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::time::{Duration, Instant};

use crate::dsp::{CDecim, lowpass};
use crate::engine::In;
use crate::rx::iq;
use crate::synth::Osc;

pub const DREAM: &str = "/usr/bin/dream";
pub const DIR: &str = "/run/oneauto-radio/drm";
pub const IN_RATE: u32 = 48_000;

/// What the screen says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub snr: Option<f32>,
    /// FAC, SDC and MSC decoded without errors.
    pub fac: bool,
    pub sdc: bool,
    pub msc: bool,
    /// "A / 10 kHz": the robustness mode and the bandwidth.
    pub mode: String,
    pub label: String,
    pub text: String,
    /// The service line's last columns (the audio coding, as Dream prints it): "Audio 18.20 kbps".
    pub codec: String,
}

impl Status {
    /// Dream reports an audio coding it cannot decode (xHE-AAC / USAC, or its own "unsupported"). Dream 2.1.1 decodes
    /// AAC-LC and the older codings only; the screen's wording for it is not verified against a real signal.
    pub fn unsupported(&self) -> bool {
        let c = self.codec.to_ascii_lowercase();
        ["xhe", "usac", "unsupported", "not supported", "no decoder"].iter().any(|w| c.contains(w))
    }
}

/// The text with its ANSI escape sequences taken out.
fn strip(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\x1b' {
            if it.peek() == Some(&'[') {
                it.next();
                while it.next_if(|c| !c.is_ascii_alphabetic()).is_some() {}
                it.next();
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn safe(s: &str, max: usize) -> String {
    crate::proto::clean(s.trim(), max)
}

/// One screen's worth of the console display to a [`Status`]; `None` if it is not Dream's status screen.
pub fn parse_screen(raw: &str) -> Option<Status> {
    if raw.len() > 8192 {
        return None;
    }
    let text = strip(raw);
    let mut st = Status::default();
    let mut seen = false;
    let mut after_services = false;
    let mut msg: Vec<String> = Vec::new();
    for line in text.lines() {
        if line.contains("IO:") && line.contains("FAC:") {
            seen = true;
            let at = |k: &str| line.find(k).and_then(|i| line.get(i + k.len()..)?.chars().next());
            (st.fac, st.sdc, st.msc) = (at("FAC:") == Some('O'), at("SDC:") == Some('O'), at("MSC:") == Some('O'));
        } else if let Some(v) = line.trim_start().strip_prefix("SNR:") {
            st.snr = v.trim().strip_suffix("dB").and_then(|n| n.trim().parse::<f32>().ok()).filter(|n| (-50.0..=150.0).contains(n));
        } else if let Some(v) = line.split_once("DRM Mode / Bandwidth:").map(|x| x.1) {
            let v = v.trim();
            st.mode = if v.contains("---") { String::new() } else { safe(v, 16) };
        } else if line.trim() == "Service:" {
            after_services = true;
        } else if after_services {
            let l = line.trim_end();
            let f: Vec<&str> = l.split('|').collect();
            let is_service = f.len() >= 3 && f[0].trim_start_matches(['>', ' ']).trim().chars().all(|c| c.is_ascii_digit()) && !f[0].trim().is_empty();
            if is_service {
                if st.label.is_empty() || f[0].trim_start().starts_with('>') {
                    st.label = safe(f[2], 16);
                    st.codec = safe(&f[3..].iter().map(|x| x.trim()).collect::<Vec<_>>().join(" "), 24);
                }
            } else if !l.trim().is_empty() {
                msg.push(l.trim().to_string());
            }
        }
    }
    st.text = safe(&msg.join(" "), crate::proto::TEXT_MAX);
    seen.then_some(st)
}

/// The mode's status line for the radio's protocol: `drm <snr|-> <fac><sdc><msc> <mode> <label> <text>`, the words'
/// spaces `_`, "-" for none.
pub fn encode(s: &Status) -> String {
    let w = |v: &str| if v.is_empty() { "-".to_string() } else { v.replace(' ', "_") };
    format!("drm {} {}{}{} {} {} {} {}", s.snr.map_or("-".into(), |v| format!("{v:.1}")), u8::from(s.fac), u8::from(s.sdc), u8::from(s.msc), w(&s.mode), w(&s.label), w(&s.text), w(&s.codec))
}

pub fn decode(l: &str) -> Option<Status> {
    let mut p = l.strip_prefix("drm ")?.split(' ');
    let snr = match p.next()? {
        "-" => None,
        v => Some(v.parse::<f32>().ok().filter(|n| (-50.0..=150.0).contains(n))?),
    };
    let flags = p.next()?;
    if flags.len() != 3 || !flags.bytes().all(|b| b == b'0' || b == b'1') {
        return None;
    }
    let w = |s: Option<&str>, max: usize| -> Option<String> {
        let s = s?;
        (s.len() <= max * 3).then(|| if s == "-" { String::new() } else { safe(&s.replace('_', " "), max) })
    };
    let (mode, label, text, codec) = (w(p.next(), 16)?, w(p.next(), 16)?, w(p.next(), crate::proto::TEXT_MAX)?, w(p.next(), 24)?);
    let b = flags.as_bytes();
    p.next().is_none().then_some(Status { snr, fac: b[0] == b'1', sdc: b[1] == b'1', msc: b[2] == b'1', mode, label, text, codec })
}

/// 240 kS/s 8-bit I/Q at `offset` Hz from the centre to 48 kS/s stereo S16LE (I, Q) at 0 Hz IF, on a channel.
pub struct Feed {
    nco: Osc,
    dec: CDecim,
    tx: SyncSender<Vec<u8>>,
}

impl Feed {
    pub fn new(offset: f64, tx: SyncSender<Vec<u8>>) -> Feed {
        let rate = f64::from(crate::arbiter::NARROW_RATE);
        Feed { nco: Osc::new(-offset, rate), dec: CDecim::new(lowpass(63, 11_000.0, rate), 5), tx }
    }

    /// One chunk; what the FIFO's writer cannot take is dropped (the decoder loses a moment, the radio never waits).
    pub fn push(&mut self, buf: &[u8]) {
        let mut out = Vec::with_capacity(buf.len() / 5 * 2 + 4);
        for s in buf.as_chunks::<2>().0 {
            let (i, q) = iq(s);
            let (c, sn) = self.nco.sample();
            if let Some((a, b)) = self.dec.push(i * c - q * sn, i * sn + q * c) {
                // About a quarter of full scale: Dream's own gain control does the rest.
                out.extend(((a * 8000.0) as i16).to_le_bytes());
                out.extend(((b * 8000.0) as i16).to_le_bytes());
            }
        }
        let _ = self.tx.try_send(out);
    }
}

/// The decoder process and its threads. Dropping it kills Dream and stops every thread (they poll `stop`).
pub struct Helper {
    child: std::process::Child,
    stop: Arc<AtomicBool>,
    t0: Instant,
    /// Milliseconds after `t0` of the last status screen: Dream draws one about every half second, so none for
    /// `stall` (a hang, a busy loop) is as dead as a crash.
    screen: Arc<AtomicU64>,
    pub stall: Duration,
}

/// Dream's address space (the watchdog on a runaway decoder), set before exec. Measured: docs/design/radio-hobby.md.
pub const AS_LIMIT: u64 = 256 << 20;
/// No screen for this long (the first one included) and Dream is killed.
pub const STALL: Duration = Duration::from_secs(20);

#[cfg(unix)]
fn mkfifo(path: &std::path::Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
    let _ = std::fs::remove_file(path);
    // SAFETY: a valid NUL-terminated path.
    if unsafe { libc::mkfifo(c.as_ptr(), 0o600) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// Both ends of a FIFO are opened here, read-write and non-blocking: the open never waits for Dream (which may have
/// died), and every wait below can see `stop`.
#[cfg(unix)]
fn open_fifo(path: &std::path::Path) -> io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK).open(path)
}

/// A non-blocking FIFO read as a blocking one that gives up (end of file) when `stop` is set.
struct Wait<'a>(std::fs::File, &'a AtomicBool);

impl Read for Wait<'_> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.0.read(b) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if self.1.load(Relaxed) {
                        return Ok(0);
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                r => return r,
            }
        }
    }
}

/// Dream's WAV header: RIFF/WAVE, a `fmt ` chunk of 48 kHz 16-bit stereo PCM, then `data` (other chunks skipped).
pub fn wav_header(r: &mut impl Read) -> Result<(), &'static str> {
    let mut h = [0u8; 12];
    r.read_exact(&mut h).map_err(|_| "no WAV header")?;
    if &h[..4] != b"RIFF" || &h[8..] != b"WAVE" {
        return Err("not a WAV stream");
    }
    let mut fmt = false;
    for _ in 0..8 {
        let mut c = [0u8; 8];
        r.read_exact(&mut c).map_err(|_| "short WAV header")?;
        let len = u32::from_le_bytes([c[4], c[5], c[6], c[7]]) as usize;
        if &c[..4] == b"data" {
            return if fmt { Ok(()) } else { Err("no fmt chunk before the audio") };
        }
        if len > 4096 {
            return Err("oversized WAV chunk");
        }
        let mut body = vec![0u8; len + (len & 1)];
        r.read_exact(&mut body).map_err(|_| "short WAV header")?;
        if &c[..4] == b"fmt " && len >= 16 {
            let u = |i: usize| u32::from(u16::from_le_bytes([body[i], body[i + 1]]));
            let rate = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
            if (u(0), u(2), rate, u(14)) != (1, 2, IN_RATE, 16) {
                return Err("audio is not 48 kHz 16-bit stereo");
            }
            fmt = true;
        }
    }
    Err("no audio chunk in the WAV header")
}

/// Dream shares the radio's uid (hostile off-air data is parsed in its legacy C++): the radio is made not dumpable, so
/// Dream cannot read `/proc/<radio>/mem` or ptrace it. It can still signal it (docs/security/decoder-isolation.md).
#[cfg(target_os = "linux")]
pub fn protect_process() -> bool {
    // SAFETY: prctl with integer arguments only.
    unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) == 0 }
}

#[cfg(not(target_os = "linux"))]
pub fn protect_process() -> bool {
    true
}

/// The 44-byte WAV header of 48 kHz 16-bit stereo (the stand-in decoders of the tests write it).
#[doc(hidden)]
pub fn test_wav_header() -> Vec<u8> {
    let mut h = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
    for v in [16u32, 0x0002_0001, IN_RATE, IN_RATE * 4, 0x0010_0004] {
        h.extend(v.to_le_bytes());
    }
    h.extend(b"data\0\0\0\0");
    h
}

/// Whole stereo frames (4 bytes) out of `buf`; a partial frame at the end stays in it for the next read.
pub fn take_frames(buf: &mut Vec<u8>) -> Vec<i16> {
    let n = buf.len() & !3;
    let pcm = buf[..n].as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes(*c)).collect();
    buf.drain(..n);
    pcm
}

impl Helper {
    /// Starts `bin` (Dream) in `dir`; its threads feed the engine (`In::DrmAudio`, `In::DrmStatus`, all tagged
    /// `id`, this helper's own) and write what `rx` gives them. `Err` when the program is not there or does not start.
    #[cfg(unix)]
    pub fn start(bin: &str, dir: &std::path::Path, me: SyncSender<In>, id: u64) -> io::Result<(Helper, SyncSender<Vec<u8>>)> {
        use std::process::{Command, Stdio};
        if !std::path::Path::new(bin).exists() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "dream is not installed"));
        }
        std::fs::create_dir_all(dir)?;
        let (inp, wav) = (dir.join("in.iq48"), dir.join("out.wav"));
        mkfifo(&inp)?;
        mkfifo(&wav)?;
        let (fin, fwav) = (open_fifo(&inp)?, open_fifo(&wav)?);
        let mut cmd = Command::new(bin);
        // The child's own limits, set before exec: the address space, and the lowest CPU priority (a decoder in a
        // busy loop must not starve the UI or Android Auto; the stall watchdog ends it). No RLIMIT_CPU: listening
        // for hours is its job. glibc's per-thread arenas would count against the address space: two.
        // SAFETY: only async-signal-safe calls (setrlimit, setpriority) run between fork and exec.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut cmd, || {
                let l = libc::rlimit { rlim_cur: AS_LIMIT, rlim_max: AS_LIMIT };
                libc::setrlimit(libc::RLIMIT_AS, &l);
                libc::setpriority(libc::PRIO_PROCESS as _, 0, 19);
                Ok(())
            });
        }
        let mut child = cmd.env("MALLOC_ARENA_MAX", "2").args(["-c", "5", "-f"]).arg(&inp).arg("-w").arg(&wav).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let stdout = child.stdout.take();
        let (stop, screen) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
        let t0 = Instant::now();
        // The I/Q writer: what Dream cannot take yet waits (or is dropped by the feed's full queue), until `stop`.
        let (tx, rx): (SyncSender<Vec<u8>>, Receiver<Vec<u8>>) = sync_channel(64);
        let s = stop.clone();
        std::thread::spawn(move || {
            let mut f = fin;
            while !s.load(Relaxed) {
                let b = match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(b) => b,
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => return,
                };
                let mut at = 0;
                while at < b.len() {
                    match f.write(&b[at..]) {
                        Ok(n) => at += n,
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            if s.load(Relaxed) {
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                        Err(_) => return,
                    }
                }
            }
        });
        let (m, s) = (me.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut f = Wait(fwav, &s);
            if let Err(why) = wav_header(&mut f) {
                if !s.load(Relaxed) {
                    let _ = m.send(In::DrmFault(id, why));
                }
                return;
            }
            let (mut b, mut keep) = ([0u8; 4096], Vec::new());
            loop {
                match f.read(&mut b) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => keep.extend_from_slice(&b[..n]),
                }
                let pcm = take_frames(&mut keep);
                if !pcm.is_empty() {
                    let _ = m.try_send(In::DrmAudio(id, pcm));
                }
            }
        });
        if let Some(mut so) = stdout {
            let seen = screen.clone();
            std::thread::spawn(move || {
                // A screen ends at its "clear to the end" code; the pieces in between are parsed whole.
                let (mut acc, mut b) = (String::new(), [0u8; 2048]);
                loop {
                    match so.read(&mut b) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => acc.push_str(&String::from_utf8_lossy(&b[..n])),
                    }
                    while let Some(i) = acc.find("\x1b[J") {
                        let screen: String = acc.drain(..i + 3).collect();
                        if screen.contains("IO:") {
                            seen.store(t0.elapsed().as_millis() as u64, Relaxed);
                            // The engine is busy or gone: this one is dropped.
                            let _ = me.try_send(In::DrmStatus(id, screen));
                        }
                    }
                    if acc.len() > 16_384 {
                        acc.clear();
                    }
                }
            });
        }
        Ok((Helper { child, stop, t0, screen, stall: STALL }, tx))
    }

    /// The watchdog's question: is the decoder running and drawing its screen?
    pub fn alive(&mut self) -> bool {
        let quiet = self.t0.elapsed().saturating_sub(Duration::from_millis(self.screen.load(Relaxed)));
        matches!(self.child.try_wait(), Ok(None)) && quiet < self.stall
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_real_no_signal_screen_parses_to_nothing_locked() {
        let raw = include_str!("../tests/fixtures/dream-screen-nosignal.txt");
        let first = raw.split("\x1b[J").next().unwrap();
        let s = parse_screen(first).expect("a status screen");
        assert_eq!(s, Status::default());
        assert!(parse_screen("garbage").is_none() && parse_screen("").is_none());
        assert!(parse_screen(&"x".repeat(9000)).is_none());
    }

    #[test]
    fn a_locked_screen_gives_snr_mode_label_and_text() {
        // The format strings of ConsoleIO.cpp, filled in.
        let raw = "\x1b[H        IO:O  Time:O  Frame:O  FAC:O  SDC:O  MSC:O\x1b[K\n                   IF Level: -12.0 dB\x1b[K\n                        SNR: 17.4 dB\x1b[K\n       DRM Mode / Bandwidth: B / 10 kHz\x1b[K\n         Number of Services: Audio: 1 / Data: 0\x1b[K\n\x1b[K\nService:\x1b[K\n>1 | 4001 | AIR Delhi  | EEP | Audio 18.20 kbps\x1b[K\n\x1b[K\nNews at nine\r\x1b[K\n\x1b[J";
        let s = parse_screen(raw).unwrap();
        assert_eq!((s.snr, s.fac, s.sdc, s.msc), (Some(17.4), true, true, true));
        assert_eq!((s.mode.as_str(), s.label.as_str(), s.text.as_str()), ("B / 10 kHz", "AIR Delhi", "News at nine"));
        assert_eq!((s.codec.as_str(), s.unsupported()), ("EEP Audio 18.20 kbps", false));
        assert_eq!(decode(&encode(&s)), Some(s));
        let xhe = parse_screen(&raw.replace("Audio 18.20 kbps", "Audio xHE-AAC 24 kbps")).unwrap();
        assert!(xhe.unsupported() && decode(&encode(&xhe)).is_some_and(|d| d.unsupported()));
        // Hostile text: control characters and a huge label are made safe and short.
        let evil = raw.replace("AIR Delhi", &format!("\u{7}{}", "Z".repeat(200)));
        let s = parse_screen(&evil).unwrap();
        assert!(s.label.len() <= 16 && !s.label.contains('\u{7}'));
        for bad in ["drm", "drm 1 2 3", "drm x 111 - - - -", "drm 1.0 11 - - - -", "drm 1.0 111 - - -", "drm 1.0 111 - - - - extra", "drm 999 111 - - - -"] {
            assert_eq!(decode(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_feed_makes_48k_stereo_and_never_blocks() {
        let (tx, rx) = sync_channel(2);
        let mut f = Feed::new(30_000.0, tx);
        let buf = vec![200u8; 16_384];
        for _ in 0..10 {
            f.push(&buf); // 3 full queue slots' worth: the rest is dropped, not waited for
        }
        let first = rx.try_recv().unwrap();
        assert_eq!(first.len(), 16_384 / 2 / 5 * 4, "5:1, two 16-bit values a sample");
    }

    /// A stand-in for Dream (a shell script) exercises the real plumbing: the FIFOs, the audio's WAV header, the
    /// status screen on stdout, the kill on drop.
    #[cfg(unix)]
    #[test]
    fn the_helper_plumbs_audio_status_and_stops() {
        let dir = std::env::temp_dir().join(format!("oneauto-drm-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("fake-dream.sh");
        std::fs::write(dir.join("hdr"), test_wav_header()).unwrap();
        // Arguments as the radio gives them: -c 5 -f IN -w WAV. Reads some I/Q, answers a locked screen and 2 audio frames.
        std::fs::write(
            &fake,
            "#!/bin/sh\nIN=$4; WAV=$6\nprintf '\\033[H        IO:O  Time:O  Frame:O  FAC:O  SDC:O  MSC:O\\033[K\\n                        SNR: 12.5 dB\\033[K\\n       DRM Mode / Bandwidth: A / 10 kHz\\033[K\\n\\nService:\\n>1 | 4001 | FAKE FM | EEP | Audio 20 kbps\\n\\nHello\\033[J'\n( cat \"$(dirname \"$0\")/hdr\"; printf '\\001\\000\\002\\000\\003\\000\\004\\000' ) > \"$WAV\" &\nhead -c 1000 \"$IN\" > /dev/null\nsleep 30\n",
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let (me, from) = sync_channel(16);
        let (h, tx) = Helper::start(fake.to_str().unwrap(), &dir, me, 7).unwrap();
        tx.send(vec![0u8; 4096]).unwrap();
        let (mut audio, mut status) = (None, None);
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < end && (audio.is_none() || status.is_none()) {
            match from.recv_timeout(std::time::Duration::from_millis(200)) {
                Ok(In::DrmAudio(7, p)) => audio = Some(p),
                Ok(In::DrmStatus(7, s)) => status = parse_screen(&s),
                _ => {}
            }
        }
        assert_eq!(audio, Some(vec![1, 2, 3, 4]));
        let s = status.expect("status");
        assert_eq!((s.snr, s.label.as_str(), s.text.as_str(), s.msc), (Some(12.5), "FAKE FM", "Hello", true));
        let pid = h.id();
        drop(h);
        // The child is gone (killed and reaped).
        // SAFETY: signal 0 only tests for the pid's existence.
        assert_ne!(unsafe { libc::kill(pid as libc::pid_t, 0) }, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_short_read_keeps_its_partial_frame_for_the_next() {
        let mut keep = vec![1, 0, 2, 0, 3, 0]; // a frame and a half
        assert_eq!(take_frames(&mut keep), vec![1, 2]);
        keep.extend([4, 0]);
        assert_eq!(take_frames(&mut keep), vec![3, 4], "left and right stay paired");
        assert!(keep.is_empty());
    }

    #[test]
    fn the_wav_header_is_parsed_and_checked() {
        let good = test_wav_header();
        assert!(wav_header(&mut &good[..]).is_ok());
        // An extra chunk before the data is skipped.
        let mut extra = good[..36].to_vec();
        extra.extend(b"LIST\x03\0\0\0abc\0");
        extra.extend(b"data\0\0\0\0");
        assert!(wav_header(&mut &extra[..]).is_ok());
        let mut mono = good.clone();
        mono[22] = 1;
        let mut slow = good.clone();
        slow[24..28].copy_from_slice(&44_100u32.to_le_bytes());
        let mut bits = good.clone();
        bits[34] = 8;
        for (bad, what) in [(mono, "mono"), (slow, "44.1 kHz"), (bits, "8 bit"), (good[..30].to_vec(), "short"), (b"x".repeat(60), "garbage"), (good[..36].to_vec(), "no data")] {
            assert!(wav_header(&mut &bad[..]).is_err(), "{what}");
        }
        let mut nofmt = good[..12].to_vec();
        nofmt.extend(b"data\0\0\0\0");
        assert!(wav_header(&mut &nofmt[..]).is_err());
    }

    /// Writes a stand-in decoder script (`body`) and its WAV header file in a fresh directory.
    #[cfg(unix)]
    fn script(tag: &str, body: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("oneauto-drm-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("hdr"), test_wav_header()).unwrap();
        let fake = dir.join("dream");
        std::fs::write(&fake, format!("#!/bin/sh\n{body}")).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        (fake, dir)
    }

    /// Dream that dies before it opens either FIFO: no thread may be left waiting for it (they held engine senders
    /// and used to block in open() for ever, one pair per retune).
    #[cfg(unix)]
    #[test]
    fn a_decoder_that_never_opens_its_fifos_leaks_no_threads() {
        let (fake, dir) = script("noopen", "exit 0\n");
        let (me, from) = sync_channel(16);
        let (h, tx) = Helper::start(fake.to_str().unwrap(), &dir, me, 1).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        drop(h);
        drop(tx);
        assert!(matches!(from.recv_timeout(Duration::from_secs(5)), Err(RecvTimeoutError::Disconnected)), "the helper's threads ended");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A decoder that draws no screen (hung, or in a busy loop) is as dead as a crashed one.
    #[cfg(unix)]
    #[test]
    fn a_silent_decoder_is_not_alive() {
        let (fake, dir) = script("silent", "sleep 30\n");
        let (me, _from) = sync_channel(16);
        let (mut h, _tx) = Helper::start(fake.to_str().unwrap(), &dir, me, 1).unwrap();
        assert!(h.alive(), "within its start-up time");
        h.stall = Duration::from_millis(300);
        std::thread::sleep(Duration::from_millis(500));
        assert!(!h.alive());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Audio that is not 48 kHz stereo is reported, not played as noise.
    #[cfg(unix)]
    #[test]
    fn unusable_audio_is_a_fault() {
        let (fake, dir) = script("badwav", "head -c 44 /dev/zero > \"$6\" &\nsleep 30\n");
        let (me, from) = sync_channel(16);
        let (_h, _tx) = Helper::start(fake.to_str().unwrap(), &dir, me, 9).unwrap();
        match from.recv_timeout(Duration::from_secs(5)) {
            Ok(In::DrmFault(9, why)) => assert!(why.contains("WAV")),
            _ => panic!("no fault"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_radio_process_can_be_made_undumpable() {
        assert!(protect_process());
        // SAFETY: prctl with integer arguments only.
        assert_eq!(unsafe { libc::prctl(libc::PR_GET_DUMPABLE) }, 0);
    }
}
