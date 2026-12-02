// SPDX-License-Identifier: GPL-3.0-or-later
//! M5 (security review 0.12.0): the real `oneauto-btaudio` process. OneAuto's side hands it a transport socket (a
//! SEQPACKET pair standing in for BlueZ's L2CAP one) with the header; the phone's side sends SBC in RTP as a phone does;
//! PCM comes back on the connection. Killed with SIGKILL, the connection ends: OneAuto's stream sees the end.
#![cfg(target_os = "linux")]

use std::io::Read;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use oneauto_btaudio::{Kind, frames, stream};
use oneauto_btmusic::rtp::packet;
use oneauto_btmusic::sbc::{MAX_SAMPLES, SbcDecoder};
use rustix::net::{AddressFamily, SocketFlags, SocketType, socketpair};

const SBC: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../oneauto-btmusic/tests/fixtures/j44.sbc");

/// The process, killed and reaped when dropped (a failing assert included): it serves until killed, as under root.
struct Proc(Child);

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(dir: &std::path::Path) -> Proc {
    let sock = dir.join("sock");
    let child = Proc(Command::new(env!("CARGO_BIN_EXE_oneauto-btaudio")).arg(&sock).spawn().unwrap());
    let end = Instant::now() + Duration::from_secs(5);
    while !sock.exists() {
        assert!(Instant::now() < end, "no socket");
        std::thread::sleep(Duration::from_millis(20));
    }
    child
}

/// The fixture's frames, five a packet, as RTP.
fn packets() -> (Vec<Vec<u8>>, usize) {
    let sbc = std::fs::read(SBC).unwrap();
    let (mut dec, mut pcm, mut lens, mut at, mut samples) = (SbcDecoder::new(), [0i16; MAX_SAMPLES], Vec::new(), 0, 0);
    while at < sbc.len() {
        let (h, len) = dec.frame(&sbc[at..], &mut pcm).unwrap();
        samples += h.frames();
        lens.push(len);
        at += len;
    }
    let (mut at, mut out) = (0, Vec::new());
    for (i, chunk) in lens.chunks(5).enumerate() {
        let len: usize = chunk.iter().sum();
        let payload = [&[chunk.len() as u8][..], &sbc[at..at + len]].concat();
        let mut pkt = Vec::new();
        packet(i as u16, (i * 5 * 128) as u32, &payload, &mut pkt); // (the stride only spaces timestamps)
        out.push(pkt);
        at += len;
    }
    (out, samples)
}

#[test]
fn decodes_a_stream_and_a_kill_ends_only_that_connection() {
    let dir = std::env::temp_dir().join(format!("oneauto-btaudio-proc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut child = start(&dir);

    // A header it refuses (no socket with it): that connection is closed, and the process serves the next.
    let bad = UnixStream::connect(dir.join("sock")).unwrap();
    std::io::Write::write_all(&mut &bad, b"sbc 44100\n").unwrap();
    bad.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    assert_eq!((&bad).read(&mut [0u8; 8]).unwrap(), 0, "a stream without its socket is refused");

    let (phone, transport) = socketpair(AddressFamily::UNIX, SocketType::SEQPACKET, SocketFlags::CLOEXEC, None).unwrap();
    let conn = UnixStream::connect(dir.join("sock")).unwrap();
    stream::send(&conn, &transport, Kind::Sbc, 44_100).unwrap();
    drop(transport);
    let (pkts, samples) = packets();
    for p in &pkts {
        rustix::io::write(&phone, p).unwrap();
    }
    // Every frame's samples, stereo: all of it back as PCM.
    conn.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let (mut got, mut carry, mut buf) = (Vec::new(), Vec::new(), [0u8; 4096]);
    while got.len() < samples * 2 {
        let n = (&conn).read(&mut buf).unwrap_or_else(|e| panic!("{} samples, then {e}", got.len()));
        assert!(n > 0, "the connection ended early");
        frames(&mut carry, &buf[..n], &mut |s| got.extend_from_slice(s));
    }
    assert!(got.iter().any(|&s| s.abs() > 1000), "a tone, not silence");

    // Killed mid-stream: OneAuto's read ends, at once.
    child.0.kill().unwrap();
    child.0.wait().unwrap();
    let t = Instant::now();
    loop {
        match (&conn).read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => assert!(t.elapsed() < Duration::from_secs(2), "still sending after the kill"),
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

const LOAS: &[u8] = include_bytes!("../../oneauto-btmusic/tests/fixtures/aac44.loas");

/// M5: AAC through the real process, its limits and both filters on: GStreamer and FFmpeg's decoder run under them,
/// and the tone comes back as PCM.
#[test]
fn aac_decodes_under_the_limits() {
    let dir = std::env::temp_dir().join(format!("oneauto-btaudio-aac-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut child = start(&dir);
    let (phone, transport) = socketpair(AddressFamily::UNIX, SocketType::SEQPACKET, SocketFlags::CLOEXEC, None).unwrap();
    let conn = UnixStream::connect(dir.join("sock")).unwrap();
    stream::send(&conn, &transport, Kind::Aac, 44_100).unwrap();
    drop(transport);
    // The LOAS stream's AudioMuxElements, one an RTP packet, as a phone sends them.
    let (mut b, mut i, mut pkt) = (LOAS, 0u16, Vec::new());
    while b.len() >= 3 && b[0] == 0x56 && b[1] & 0xe0 == 0xe0 {
        let n = (usize::from(b[1] & 0x1f) << 8) | usize::from(b[2]);
        packet(i, u32::from(i) * 1024, &b[3..3 + n], &mut pkt);
        rustix::io::write(&phone, &pkt).unwrap();
        std::thread::sleep(Duration::from_millis(5));
        (b, i) = (&b[3 + n..], i + 1);
    }
    conn.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let (mut got, mut carry, mut buf) = (Vec::new(), Vec::new(), [0u8; 4096]);
    // A third of a second of it, at least (the decoder runs a packet behind).
    while got.len() < 44_100 * 2 / 3 {
        let n = (&conn).read(&mut buf).unwrap_or_else(|e| panic!("{} samples, then {e}", got.len()));
        assert!(n > 0, "the connection ended after {} samples (the process died under its limits?)", got.len());
        frames(&mut carry, &buf[..n], &mut |s| got.extend_from_slice(s));
    }
    assert!(got.iter().any(|&s| s.abs() > 1000), "a tone, not silence");
    child.0.kill().unwrap();
    child.0.wait().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
