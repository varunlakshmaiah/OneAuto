// SPDX-License-Identifier: GPL-3.0-or-later
//! The real `oneauto-speechd` process with the real espeak-ng library. Ignored by default: they need libespeak-ng and its
//! data (Debian: `apt install libespeak-ng1 espeak-ng-data`; or ONEAUTO_ESPEAK_LIB and ONEAUTO_ESPEAK_DATA, the
//! directory that holds `espeak-ng-data`). Run with `cargo test -p oneauto-speech -- --ignored`.
#![cfg(target_os = "linux")]

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oneauto_speech::proto::{self, Request};
use oneauto_speech::speaker::{HelperClient, Renderer};

fn library() -> String {
    if let Ok(l) = std::env::var("ONEAUTO_ESPEAK_LIB") {
        return l;
    }
    ["/usr/lib/libespeak-ng.so.1", "/usr/lib/aarch64-linux-gnu/libespeak-ng.so.1", "/usr/lib/x86_64-linux-gnu/libespeak-ng.so.1"]
        .into_iter()
        .find(|p| Path::new(p).exists())
        .expect("no libespeak-ng (set ONEAUTO_ESPEAK_LIB)")
        .into()
}

/// The process, killed and reaped when dropped.
struct Proc(Child);

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn(sock: &Path) -> Proc {
    let mut c = Command::new(env!("CARGO_BIN_EXE_oneauto-speechd"));
    c.arg(sock).arg(library());
    if let Ok(d) = std::env::var("ONEAUTO_ESPEAK_DATA") {
        c.arg(d);
    }
    let child = Proc(c.spawn().unwrap());
    // The socket is bound first, but the helper serves only once its engine is loaded and its filters are on: wait for
    // a connection that is answered.
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(mut s) = UnixStream::connect(sock) {
            s.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
            if proto::write_request(&mut s, &Request { lang: "en".into(), text: "ready".into() }).is_ok() && proto::read_reply(&mut s).is_ok() {
                return child;
            }
        }
        assert!(Instant::now() < end, "the helper never answered");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("oneauto-speechd-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn ask(sock: &Path, lang: &str, text: &str) -> Result<proto::Pcm, String> {
    HelperClient::new(sock.into(), Box::new(|| panic!("the helper is not running"))).render(lang, text)
}

#[test]
#[ignore = "needs libespeak-ng"]
fn renders_speech_in_every_carried_language() {
    let d = dir("render");
    let sock = d.join("sock");
    let _p = spawn(&sock);
    let texts = [
        ("en", "In 500 metres, turn left onto MG Road"),
        ("en", "At the roundabout, take the second exit"),
        ("en-US", "In 300 feet, keep right"),
        ("hi", "पाँच सौ मीटर के बाद बाएं मुड़ें"),
        ("kn", "ಐನೂರು ಮೀಟರ್ ನಂತರ ಎಡಕ್ಕೆ ತಿರುಗಿ"),
        ("ta", "ஐநூறு மீட்டர் பிறகு இடதுபுறம் திரும்பவும்"),
        ("te", "ఐదు వందల మీటర్ల తర్వాత ఎడమవైపు తిరగండి"),
    ];
    for (lang, text) in texts {
        let p = ask(&sock, lang, text).unwrap_or_else(|e| panic!("{lang}: {e}"));
        let ms = p.samples.len() as u32 * 1000 / p.rate;
        let peak = p.samples.iter().map(|s| s.unsigned_abs()).max().unwrap();
        assert!((8_000..=48_000).contains(&p.rate) && (500..10_000).contains(&ms) && peak > 1000, "{lang}: {} Hz, {ms} ms, peak {peak}", p.rate);
    }
    // A longer prompt takes longer to say.
    let short = ask(&sock, "en", "Turn left").unwrap().samples.len();
    let long = ask(&sock, "en", "In 500 metres, at the roundabout, take the third exit onto Outer Ring Road").unwrap().samples.len();
    assert!(long > short * 2, "{short} {long}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
#[ignore = "needs libespeak-ng"]
fn the_process_limits_itself_before_it_serves() {
    let d = dir("limits");
    let p = spawn(&d.join("sock"));
    let pid = p.0.id();
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let limits = std::fs::read_to_string(format!("/proc/{pid}/limits")).unwrap();
    let line = |s: &str, k: &str| s.lines().find(|l| l.starts_with(k)).unwrap_or_default().to_string();
    assert!(line(&status, "Seccomp:").ends_with('2'), "a system-call filter: {}", line(&status, "Seccomp:"));
    assert!(line(&status, "NoNewPrivs:").ends_with('1'));
    assert!(line(&limits, "Max file size").contains(" 0 "), "{}", line(&limits, "Max file size"));
    assert!(line(&limits, "Max address space").contains("268435456"), "{}", line(&limits, "Max address space"));
    assert!(line(&limits, "Max open files").contains(" 64 "));
    assert!(line(&limits, "Max core file size").contains(" 0 "));
    assert_eq!(std::fs::read_dir(format!("/proc/{pid}/task")).unwrap().count(), 1, "no thread besides the main one");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
#[ignore = "needs libespeak-ng"]
fn hostile_requests_are_refused_and_the_process_serves_the_next() {
    let d = dir("hostile");
    let sock = d.join("sock");
    let p = spawn(&sock);
    let raw = |bytes: &[u8], shut: bool| {
        let mut s = UnixStream::connect(&sock).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let _ = s.write_all(bytes);
        if shut {
            let _ = s.shutdown(std::net::Shutdown::Write);
        }
        proto::read_reply(&mut s)
    };
    let mut long = vec![2u8, b'e', b'n'];
    long.extend_from_slice(&60_000u16.to_le_bytes());
    long.extend(std::iter::repeat_n(b'a', 60_000));
    let mut nul = vec![2u8, b'e', b'n', 4, 0];
    nul.extend_from_slice(b"a\0bc");
    let mut markup = vec![2u8, b'e', b'n'];
    markup.extend_from_slice(&5u16.to_le_bytes());
    markup.extend_from_slice(b"\x1b[31m!");
    let hostile: Vec<Vec<u8>> = vec![vec![], vec![0xff; 4096], b"GET / HTTP/1.0\r\n\r\n".to_vec(), long, nul, markup, vec![2, b'f', b'r', 1, 0, b'x'], vec![8, 1, 2, 3], vec![0, 1, 0, b'x']];
    for h in &hostile {
        assert!(raw(h, true).is_err(), "{:?}", &h[..h.len().min(16)]);
        assert!(ask(&sock, "en", "still here").is_ok());
    }
    // Text that is allowed but strange: the engine speaks or declines, and the process stays up.
    for t in ["[[h@l'oU]]", "<speak>x</speak>", "../../etc/passwd", &"ab ".repeat(66), "ಅ", "\u{202e}text", "&&&&", "1234567890123456789012345"] {
        let _ = ask(&sock, "en", t);
    }
    assert!(ask(&sock, "en", "alive").is_ok());
    // A client that connects and says nothing, or one byte, holds the helper for its 2 s read timeout and no longer.
    let _idle = UnixStream::connect(&sock).unwrap();
    let t = Instant::now();
    assert!(ask(&sock, "en", "after the idle one").is_ok());
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    let mut slow = UnixStream::connect(&sock).unwrap();
    slow.write_all(&[2]).unwrap();
    let t = Instant::now();
    assert!(ask(&sock, "en", "after the slow one").is_ok());
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    let mut buf = [0u8; 9];
    let _ = slow.read(&mut buf); // it was refused and closed
    drop(p);
    let _ = std::fs::remove_dir_all(&d);
}

/// The helper killed: the client asks "root" (this test) once, which starts a new one, and the prompt is spoken.
#[test]
#[ignore = "needs libespeak-ng"]
fn a_killed_helper_is_started_again_and_the_prompt_is_spoken() {
    let d = dir("respawn");
    let sock = d.join("sock");
    let first = spawn(&sock);
    let kept: Arc<Mutex<Vec<Proc>>> = Arc::new(Mutex::new(Vec::new()));
    let (k2, s2, asked) = (kept.clone(), sock.clone(), Arc::new(Mutex::new(0)));
    let a2 = asked.clone();
    let mut client = HelperClient::new(
        sock.clone(),
        Box::new(move || {
            *a2.lock().unwrap() += 1;
            k2.lock().unwrap().push(spawn_unchecked(&s2));
        }),
    );
    assert!(client.render("en", "Turn left").is_ok());
    assert_eq!(*asked.lock().unwrap(), 0, "running: not asked");
    let mut first = first;
    first.0.kill().unwrap();
    first.0.wait().unwrap(); // its socket file stays behind, refusing connections
    let p = client.render("en", "Turn right").unwrap();
    assert!(!p.samples.is_empty());
    assert_eq!(*asked.lock().unwrap(), 1, "asked once");
    drop(client);
    kept.lock().unwrap().clear();
    let _ = std::fs::remove_dir_all(&d);
}

/// Starts the helper as root's start function does (no wait: the client waits for the socket).
fn spawn_unchecked(sock: &Path) -> Proc {
    let _ = std::fs::remove_file(sock);
    let mut c = Command::new(env!("CARGO_BIN_EXE_oneauto-speechd"));
    c.arg(sock).arg(library());
    if let Ok(d) = std::env::var("ONEAUTO_ESPEAK_DATA") {
        c.arg(d);
    }
    Proc(c.spawn().unwrap())
}

#[test]
fn without_the_library_the_helper_does_not_run() {
    let d = dir("nolib");
    let sock = d.join("sock");
    let out = Command::new(env!("CARGO_BIN_EXE_oneauto-speechd")).arg(&sock).arg("/nonexistent/libespeak-ng.so.1").output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no engine"), "{}", String::from_utf8_lossy(&out.stderr));
    let _ = std::fs::remove_dir_all(&d);
}
