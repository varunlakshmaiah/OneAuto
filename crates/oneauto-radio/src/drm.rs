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
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};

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

/// The decoder process and its threads.
pub struct Helper {
    child: std::process::Child,
}

#[cfg(unix)]
fn mkfifo(path: &std::path::Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
    let _ = std::fs::remove_file(path);
    // SAFETY: a valid NUL-terminated path.
    if unsafe { libc::mkfifo(c.as_ptr(), 0o600) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

impl Helper {
    /// Starts `bin` (Dream) in `dir`; its threads feed the engine (`In::DrmAudio`, `In::DrmStatus`) and write what
    /// `rx` gives them. `Err` when the program is not there or does not start.
    #[cfg(unix)]
    pub fn start(bin: &str, dir: &std::path::Path, me: SyncSender<In>, gen_: u64) -> io::Result<(Helper, SyncSender<Vec<u8>>)> {
        use std::process::{Command, Stdio};
        if !std::path::Path::new(bin).exists() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "dream is not installed"));
        }
        std::fs::create_dir_all(dir)?;
        let (inp, wav) = (dir.join("in.iq48"), dir.join("out.wav"));
        mkfifo(&inp)?;
        mkfifo(&wav)?;
        let mut cmd = Command::new(bin);
        // The memory limit (a watchdog on a runaway decoder: the address space, 384 MB) is the child's own, set before exec.
        // SAFETY: only async-signal-safe calls (setrlimit) run between fork and exec.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut cmd, || {
                let l = libc::rlimit { rlim_cur: 384 << 20, rlim_max: 384 << 20 };
                libc::setrlimit(libc::RLIMIT_AS, &l);
                Ok(())
            });
        }
        let mut child = cmd.args(["-c", "5", "-f"]).arg(&inp).arg("-w").arg(&wav).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let stdout = child.stdout.take();
        // The I/Q writer: opening a FIFO blocks until Dream has it open; a vanished Dream ends the thread (EPIPE).
        let (tx, rx): (SyncSender<Vec<u8>>, Receiver<Vec<u8>>) = sync_channel(64);
        std::thread::spawn(move || {
            let Ok(mut f) = std::fs::OpenOptions::new().write(true).open(&inp) else { return };
            while let Ok(b) = rx.recv() {
                if f.write_all(&b).is_err() {
                    return;
                }
            }
        });
        let m = me.clone();
        std::thread::spawn(move || {
            let Ok(mut f) = std::fs::File::open(&wav) else { return };
            let mut hdr = [0u8; 44];
            if f.read_exact(&mut hdr).is_err() {
                return;
            }
            let mut b = [0u8; 4096];
            loop {
                let n = match f.read(&mut b) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => n & !3,
                };
                let pcm: Vec<i16> = b[..n].as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes(*c)).collect();
                let _ = m.try_send(In::DrmAudio(gen_, pcm));
            }
        });
        if let Some(mut so) = stdout {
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
                        if screen.contains("IO:") && me.try_send(In::DrmStatus(gen_, screen)).is_err() {
                            // The engine is busy or gone: this one is dropped.
                        }
                    }
                    if acc.len() > 16_384 {
                        acc.clear();
                    }
                }
            });
        }
        Ok((Helper { child }, tx))
    }

    /// The watchdog's question: is the decoder still running?
    pub fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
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
        // Arguments as the radio gives them: -c 5 -f IN -w WAV. Reads some I/Q, answers a locked screen and 2 audio frames.
        std::fs::write(
            &fake,
            "#!/bin/sh\nIN=$4; WAV=$6\nprintf '\\033[H        IO:O  Time:O  Frame:O  FAC:O  SDC:O  MSC:O\\033[K\\n                        SNR: 12.5 dB\\033[K\\n       DRM Mode / Bandwidth: A / 10 kHz\\033[K\\n\\nService:\\n>1 | 4001 | FAKE FM | EEP | Audio 20 kbps\\n\\nHello\\033[J'\n( head -c 44 /dev/zero; printf '\\001\\000\\002\\000\\003\\000\\004\\000' ) > \"$WAV\" &\nhead -c 1000 \"$IN\" > /dev/null\nsleep 30\n",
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
}
