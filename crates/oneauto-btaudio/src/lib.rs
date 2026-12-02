// SPDX-License-Identifier: GPL-3.0-or-later
//! M5 (security review 0.12.0): Bluetooth music's decoding, out of OneAuto's process. `oneauto-btaudio` runs as its own
//! uid (`btaudio`), with no network (a Unix-socket-only system-call filter), started by root on OneAuto's first stream
//! (oneauto-power's `u`). For each stream OneAuto connects to its socket and sends, in one message, a header line
//! (`sbc 44100\n`, `aac 48000\n`) with the A2DP transport's socket attached (`SCM_RIGHTS`): BlueZ handed that socket to
//! OneAuto (`TryAcquire`), so OneAuto passes it on rather than BlueZ talking to this process. The process reads the
//! transport's packets, depacketises and decodes them (SBC in safe Rust, AAC through GStreamer's FFmpeg decoder) and
//! writes interleaved S16LE stereo PCM back on the same connection; OneAuto only copies whole samples into its jitter
//! buffer. A crash of this process ends the connection: OneAuto's stream ends, and nothing else.

pub mod aac;

/// Where OneAuto finds it (root's `btaudio:oneauto 0750` directory).
pub const SOCKET: &str = "/run/oneauto-btaudio/sock";
/// The header's most bytes.
pub const HEADER_MAX: usize = 32;
/// The A2DP sample rates a stream may have.
pub const RATES: [u32; 4] = [16_000, 32_000, 44_100, 48_000];

/// A stream's codec.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Sbc,
    Aac,
}

/// The header line OneAuto sends.
pub fn header(kind: Kind, rate: u32) -> String {
    format!("{} {rate}\n", if kind == Kind::Aac { "aac" } else { "sbc" })
}

/// The header, checked: `sbc` or `aac` and an A2DP rate, nothing else.
pub fn parse_header(b: &[u8]) -> Option<(Kind, u32)> {
    let s = std::str::from_utf8(b).ok()?.strip_suffix('\n')?;
    let (k, r) = s.split_once(' ')?;
    let kind = match k {
        "sbc" => Kind::Sbc,
        "aac" => Kind::Aac,
        _ => return None,
    };
    let rate: u32 = r.parse().ok().filter(|r| RATES.contains(r))?;
    (r == rate.to_string()).then_some((kind, rate))
}

/// The PCM bytes OneAuto reads, as whole stereo frames: `carry` holds a partial frame between reads (bounded: under 4
/// bytes). OneAuto's only parsing of what this process sends.
pub fn frames(carry: &mut Vec<u8>, bytes: &[u8], out: &mut dyn FnMut(&[i16])) {
    let (mut samples, mut n) = ([0i16; 1024], 0);
    for &b in bytes {
        carry.push(b);
        if let &[l0, l1, r0, r1] = &carry[..] {
            samples[n] = i16::from_le_bytes([l0, l1]);
            samples[n + 1] = i16::from_le_bytes([r0, r1]);
            n += 2;
            carry.clear();
            if n == samples.len() {
                out(&samples);
                n = 0;
            }
        }
    }
    if n > 0 {
        out(&samples[..n]);
    }
}

#[cfg(target_os = "linux")]
pub mod stream {
    //! The two ends of one stream's connection: OneAuto's `send` (the header and the transport's socket), the helper's
    //! `receive` and `serve`.
    use std::io::{ErrorKind, IoSlice, IoSliceMut, Read, Write};
    use std::mem::MaybeUninit;
    use std::os::fd::{AsFd, OwnedFd};
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    use std::time::Duration;

    use oneauto_btmusic::sbc::SbcPayload;
    use oneauto_btmusic::{Codec, PcmOut, Receiver};
    use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer, SendAncillaryMessage, SendFlags, recvmsg, sendmsg};

    use super::{HEADER_MAX, Kind, header, parse_header};

    /// OneAuto's end: the header and `transport` in one message.
    pub fn send(conn: &UnixStream, transport: impl AsFd, kind: Kind, rate: u32) -> std::io::Result<()> {
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut anc = SendAncillaryBuffer::new(&mut space);
        let fds = [transport.as_fd()];
        if !anc.push(SendAncillaryMessage::ScmRights(&fds)) {
            return Err(ErrorKind::InvalidInput.into());
        }
        let h = header(kind, rate);
        let n = sendmsg(conn, &[IoSlice::new(h.as_bytes())], &mut anc, SendFlags::empty())?;
        if n != h.len() { Err(ErrorKind::WriteZero.into()) } else { Ok(()) }
    }

    /// The helper's end: the header (checked) and the one socket with it; anything else is refused.
    pub fn receive(conn: &UnixStream) -> std::io::Result<(Kind, u32, OwnedFd)> {
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut anc = RecvAncillaryBuffer::new(&mut space);
        let mut data = [0u8; HEADER_MAX];
        let r = recvmsg(conn, &mut [IoSliceMut::new(&mut data)], &mut anc, RecvFlags::CMSG_CLOEXEC)?;
        let mut fd = None;
        let mut extra = false;
        for m in anc.drain() {
            if let RecvAncillaryMessage::ScmRights(fds) = m {
                for f in fds {
                    if fd.is_none() { fd = Some(f) } else { extra = true }
                }
            }
        }
        let (kind, rate) = parse_header(&data[..r.bytes]).ok_or(ErrorKind::InvalidData)?;
        match (fd, extra) {
            (Some(fd), false) => Ok((kind, rate, fd)),
            _ => Err(ErrorKind::InvalidData.into()),
        }
    }

    /// The decoded PCM back to OneAuto; a failed write marks the connection gone.
    struct Out {
        conn: Arc<UnixStream>,
        rate: u32,
        gone: Arc<AtomicBool>,
    }

    impl Out {
        fn write(&self, pcm: impl Iterator<Item = i16>) {
            let mut b = [0u8; 4096];
            let mut n = 0;
            for s in pcm {
                b[n..n + 2].copy_from_slice(&s.to_le_bytes());
                n += 2;
                if n == b.len() {
                    self.flush(&b[..n]);
                    n = 0;
                }
            }
            if n > 0 {
                self.flush(&b[..n]);
            }
        }
        fn flush(&self, b: &[u8]) {
            if !self.gone.load(Relaxed) && (&*self.conn).write_all(b).is_err() {
                self.gone.store(true, Relaxed);
            }
        }
    }

    impl PcmOut for Out {
        fn rate(&self) -> u32 {
            self.rate
        }
        fn push(&self, pcm: &[i16]) {
            self.write(pcm.iter().copied());
        }
        fn conceal(&self, frames: usize) {
            self.write(std::iter::repeat_n(0, frames.min(48_000) * 2));
        }
        /// shortcut: OneAuto's feed doesn't count packets lost past concealing (its loss counter stays 0), add a
        /// count to the PCM stream if Now Playing's diagnostics need it.
        fn lost(&self, _packets: u64) {}
    }

    /// The watchdog: a stream whose loop hasn't come round for this long (a decoder stuck on a crafted packet; AAC's
    /// appsrc blocks once its queue is full) ends the process (SIGALRM), and with it OneAuto's stream. The next stream
    /// starts a new one.
    pub const WATCHDOG_S: u32 = 10;

    /// One stream: `transport`'s packets decoded with `codec` and written to `conn`, until the transport ends or
    /// OneAuto hangs up. Returns the bad packets and the undecodable ones.
    pub fn serve(conn: UnixStream, transport: OwnedFd, codec: Box<dyn Codec>, rate: u32) -> (u64, u64) {
        let (conn, gone) = (Arc::new(conn), Arc::new(AtomicBool::new(false)));
        let mut rx = Receiver::new(codec, Out { conn: conn.clone(), rate, gone: gone.clone() });
        let mut t = UnixStream::from(transport);
        let _ = t.set_nonblocking(false);
        let _ = t.set_read_timeout(Some(Duration::from_millis(100)));
        let mut buf = [0u8; 4096];
        while !gone.load(Relaxed) {
            // SAFETY: alarm only sets this process's timer; SIGALRM's default action ends the process.
            unsafe { libc::alarm(WATCHDOG_S) };
            match t.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => rx.packet(&buf[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {
                    // Idle: has OneAuto hung up? (It sends nothing after the header.)
                    let _ = conn.set_nonblocking(true);
                    if matches!((&*conn).read(&mut [0u8; 1]), Ok(0)) {
                        gone.store(true, Relaxed);
                    }
                    let _ = conn.set_nonblocking(false);
                }
                Err(_) => break,
            }
        }
        // SAFETY: as above; the timer off between streams.
        unsafe { libc::alarm(0) };
        let stats = (rx.bad, rx.codec().errors());
        let _ = conn.shutdown(std::net::Shutdown::Both);
        stats
    }

    /// The codec for `kind`: SBC here, AAC through GStreamer.
    pub fn codec(kind: Kind, rate: u32) -> Result<Box<dyn Codec>, String> {
        match kind {
            Kind::Sbc => Ok(Box::new(SbcPayload::default())),
            Kind::Aac => super::aac::GstAac::new(rate).map(|c| Box::new(c) as Box<dyn Codec>),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_header_is_exact() {
        assert_eq!(parse_header(header(Kind::Sbc, 44_100).as_bytes()), Some((Kind::Sbc, 44_100)));
        assert_eq!(parse_header(b"aac 48000\n"), Some((Kind::Aac, 48_000)));
        for bad in [&b"sbc 44100"[..], b"sbc 44101\n", b"opus 48000\n", b"sbc  44100\n", b"sbc 044100\n", b"sbc 44100\nx", b"", b"\xff\n"] {
            assert_eq!(parse_header(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn whole_frames_only_whatever_the_chunking() {
        let pcm: Vec<i16> = (0..2000).map(|i| (i * 7) as i16).collect();
        let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
        let (mut got, mut carry) = (Vec::new(), Vec::new());
        for chunk in bytes.chunks(333) {
            frames(&mut carry, chunk, &mut |s| got.extend_from_slice(s));
            assert!(carry.len() < 4 && got.len() % 2 == 0);
        }
        assert_eq!(got, pcm);
    }
}
