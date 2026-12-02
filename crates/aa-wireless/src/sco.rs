// SPDX-License-Identifier: GPL-3.0-or-later
//! Call audio (docs/design/bluetooth-calls-and-music.md section 4, RB5–RB8): the SCO link, its codec, and the bridge to OneAuto's mixer and
//! mic. Tier 3: the listener opens at the first established SLC, the bridge runs only while a call's SCO link is up,
//! and libsbc is loaded only when mSBC is offered (the opt-in file, RB5).
//!
//! OneAuto's side is always 16 kHz mono S16: CVSD (8 kHz linear PCM from the controller) is resampled here, mSBC is
//! decoded here. The phone is untrusted: a codec never panics on what it reads, and holds less than one frame.

use std::collections::VecDeque;
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::time::Duration;

/// One H2-framed mSBC frame on the link: 2 header bytes, the 57-byte SBC frame, 1 pad byte. 7.5 ms.
pub const MSBC_FRAME: usize = 60;
pub const SBC_LEN: usize = 57;
pub const MSBC_SAMPLES: usize = 120;
/// The H2 header's second byte for sequence numbers 0–3.
const H2_SEQ: [u8; 4] = [0x08, 0x38, 0xc8, 0xf8];
const SBC_SYNC: u8 = 0xad;
/// The largest SCO packet read (HCI's length field is one byte).
pub const MAX_PACKET: usize = 255;
/// Mic samples that may wait for the phone (80 ms at 16 kHz); older ones go, so the uplink can't drift late.
const MIC_MAX: usize = 1280;
/// The mic periods (10 ms each) the tap holds for the bridge.
const MIC_PERIODS: usize = 16;

/// 16 kHz mono PCM on OneAuto's side, SCO packets on the phone's.
pub trait Codec: Send {
    /// One packet from the phone: its samples, at 16 kHz, appended to `pcm`.
    fn decode(&mut self, packet: &[u8], pcm: &mut Vec<i16>);
    /// One packet of exactly `len` bytes for the phone, from `mic` (16 kHz) as far as it goes, then silence.
    fn encode(&mut self, mic: &mut VecDeque<i16>, len: usize) -> Vec<u8>;
    /// Frames that didn't decode.
    fn errors(&self) -> u64 {
        0
    }
}

/// CVSD: the controller transcodes, so the link carries 16-bit little-endian PCM at 8 kHz (`BT_VOICE_CVSD_16BIT`).
#[derive(Default)]
pub struct Cvsd {
    odd: Option<u8>,
    last: i16,
}

impl Codec for Cvsd {
    /// Each 8 kHz sample becomes two: the midpoint from the one before, then itself.
    fn decode(&mut self, packet: &[u8], pcm: &mut Vec<i16>) {
        let joined: Vec<u8>;
        let bytes = match self.odd.take() {
            Some(b) => {
                joined = [&[b][..], packet].concat();
                &joined[..]
            }
            None => packet,
        };
        let (pairs, rest) = bytes.as_chunks::<2>();
        for &p in pairs {
            let s = i16::from_le_bytes(p);
            pcm.push(((i32::from(self.last) + i32::from(s)) / 2) as i16);
            pcm.push(s);
            self.last = s;
        }
        self.odd = rest.first().copied();
    }

    /// Each pair of 16 kHz samples becomes their average.
    fn encode(&mut self, mic: &mut VecDeque<i16>, len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        while out.len() + 2 <= len {
            let (a, b) = (mic.pop_front().unwrap_or(0), mic.pop_front().unwrap_or(0));
            out.extend_from_slice(&(((i32::from(a) + i32::from(b)) / 2) as i16).to_le_bytes());
        }
        out.resize(len, 0);
        out
    }
}

/// One mSBC frame and its 120 samples; libsbc behind it on the car (`LibSbc`).
pub trait Sbc: Send {
    fn decode(&mut self, frame: &[u8], pcm: &mut [i16; MSBC_SAMPLES]) -> bool;
    fn encode(&mut self, pcm: &[i16; MSBC_SAMPLES], frame: &mut [u8; SBC_LEN]) -> bool;
}

/// mSBC on a transparent link: H2 framing both ways around an `Sbc`.
pub struct Msbc<S: Sbc> {
    sbc: S,
    rx: Vec<u8>,
    tx: VecDeque<u8>,
    seq: usize,
    errors: u64,
}

impl<S: Sbc> Msbc<S> {
    pub fn new(sbc: S) -> Msbc<S> {
        Msbc { sbc, rx: Vec::with_capacity(MAX_PACKET + MSBC_FRAME), tx: VecDeque::with_capacity(MAX_PACKET + MSBC_FRAME), seq: 0, errors: 0 }
    }

    /// Bytes from the phone waiting to make a frame: always less than one.
    pub fn held(&self) -> usize {
        self.rx.len()
    }
}

impl<S: Sbc> Codec for Msbc<S> {
    /// A frame that won't decode plays as 7.5 ms of silence.
    fn decode(&mut self, packet: &[u8], pcm: &mut Vec<i16>) {
        self.rx.extend_from_slice(packet);
        loop {
            let sync = self.rx.windows(3).position(|w| w[0] == 0x01 && H2_SEQ.contains(&w[1]) && w[2] == SBC_SYNC);
            let Some(at) = sync else {
                // Keep what could be the start of a header split across packets.
                let keep = self.rx.len().min(2);
                self.rx.drain(..self.rx.len() - keep);
                return;
            };
            self.rx.drain(..at);
            if self.rx.len() < 2 + SBC_LEN {
                return;
            }
            let mut out = [0i16; MSBC_SAMPLES];
            if !self.sbc.decode(&self.rx[2..2 + SBC_LEN], &mut out) {
                self.errors += 1;
                out = [0; MSBC_SAMPLES];
            }
            pcm.extend_from_slice(&out);
            // The pad byte, if it came, is skipped by the next sync search.
            self.rx.drain(..2 + SBC_LEN);
        }
    }

    fn encode(&mut self, mic: &mut VecDeque<i16>, len: usize) -> Vec<u8> {
        while self.tx.len() < len {
            let mut pcm = [0i16; MSBC_SAMPLES];
            pcm.iter_mut().for_each(|s| *s = mic.pop_front().unwrap_or(0));
            let mut frame = [0u8; SBC_LEN];
            if !self.sbc.encode(&pcm, &mut frame) {
                frame = [0; SBC_LEN]; // the phone counts a bad frame and conceals it
            }
            self.tx.extend([0x01, H2_SEQ[self.seq % 4]]);
            self.seq = self.seq.wrapping_add(1);
            self.tx.extend(frame);
            self.tx.push_back(0);
        }
        self.tx.drain(..len).collect()
    }

    fn errors(&self) -> u64 {
        self.errors
    }
}

/// libsbc (LGPL-2.1+, BlueZ's SBC library) for mSBC, opened with `dlopen` at first use: never mapped at OneAuto's
/// start (tier 0), and absent on an image without `BR2_PACKAGE_SBC` (RB5).
pub struct LibSbc {
    lib: &'static lib::Lib,
    sbc: Box<lib::SbcT>,
}

// SAFETY: the sbc_t and its private state belong to this value alone (the Box is never shared or copied) and every call
// that touches them takes `&mut self`, so they are used from one thread at a time; the library handle is `&'static`.
unsafe impl Send for LibSbc {}

impl LibSbc {
    /// An mSBC codec, or `None` when libsbc.so.1 isn't on the system.
    pub fn new() -> Option<LibSbc> {
        let lib = lib::get()?;
        // SAFETY: sbc_t is plain data (integers and pointers libsbc fills); all zero is what libsbc's init expects.
        let mut sbc: Box<lib::SbcT> = Box::new(unsafe { std::mem::zeroed() });
        // SAFETY: sbc points to a valid sbc_t, owned by the box for the codec's life.
        if unsafe { (lib.init_msbc)(&mut *sbc, 0) } != 0 {
            return None;
        }
        sbc.endian = 0; // SBC_LE: i16 as this machine (arm64, x86_64) stores it
        Some(LibSbc { lib, sbc })
    }
}

impl Drop for LibSbc {
    fn drop(&mut self) {
        // SAFETY: initialised in new; finished once, here.
        unsafe { (self.lib.finish)(&mut *self.sbc) }
    }
}

impl Sbc for LibSbc {
    fn decode(&mut self, frame: &[u8], pcm: &mut [i16; MSBC_SAMPLES]) -> bool {
        if frame.len() != SBC_LEN || frame[0] != SBC_SYNC {
            return false;
        }
        let mut written = 0usize;
        // SAFETY: input is frame.len() readable bytes, output is 240 writable bytes (pcm); libsbc writes at most
        // output_len.
        let n = unsafe { (self.lib.decode)(&mut *self.sbc, frame.as_ptr().cast(), frame.len(), pcm.as_mut_ptr().cast(), MSBC_SAMPLES * 2, &mut written) };
        n == SBC_LEN as isize && written == MSBC_SAMPLES * 2
    }

    fn encode(&mut self, pcm: &[i16; MSBC_SAMPLES], frame: &mut [u8; SBC_LEN]) -> bool {
        let mut written = 0isize;
        // SAFETY: input is 240 readable bytes, output is 57 writable bytes; libsbc writes at most output_len.
        let n = unsafe { (self.lib.encode)(&mut *self.sbc, pcm.as_ptr().cast(), MSBC_SAMPLES * 2, frame.as_mut_ptr().cast(), SBC_LEN, &mut written) };
        n == (MSBC_SAMPLES * 2) as isize && written == SBC_LEN as isize
    }
}

mod lib {
    use std::ffi::{CStr, c_int, c_ulong, c_void};
    use std::sync::OnceLock;

    /// libsbc's `sbc_t` (sbc.h, 2.0 and 2.1).
    #[repr(C)]
    pub struct SbcT {
        pub flags: c_ulong,
        pub frequency: u8,
        pub blocks: u8,
        pub subbands: u8,
        pub mode: u8,
        pub allocation: u8,
        pub bitpool: u8,
        pub endian: u8,
        pub private: *mut c_void,
        pub alloc_base: *mut c_void,
    }

    type InitMsbc = unsafe extern "C" fn(*mut SbcT, c_ulong) -> c_int;
    type Decode = unsafe extern "C" fn(*mut SbcT, *const c_void, usize, *mut c_void, usize, *mut usize) -> isize;
    type Encode = unsafe extern "C" fn(*mut SbcT, *const c_void, usize, *mut c_void, usize, *mut isize) -> isize;
    type Finish = unsafe extern "C" fn(*mut SbcT);

    pub struct Lib {
        pub init_msbc: InitMsbc,
        pub decode: Decode,
        pub encode: Encode,
        pub finish: Finish,
    }

    static LIB: OnceLock<Option<Lib>> = OnceLock::new();

    pub fn get() -> Option<&'static Lib> {
        LIB.get_or_init(open).as_ref()
    }

    fn open() -> Option<Lib> {
        // SAFETY: a constant library name; the handle is never closed, so the symbols stay valid.
        let h = unsafe { libc::dlopen(c"libsbc.so.1".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if h.is_null() {
            log::info!("call audio: no libsbc.so.1, so no mSBC");
            return None;
        }
        // SAFETY: h is a live handle and the names are constants.
        let sym = |n: &CStr| Some(unsafe { libc::dlsym(h, n.as_ptr()) }).filter(|p| !p.is_null());
        // SAFETY: each symbol has the C signature given in sbc.h, which these fn pointer types spell out.
        unsafe {
            Some(Lib {
                init_msbc: std::mem::transmute::<*mut c_void, InitMsbc>(sym(c"sbc_init_msbc")?),
                decode: std::mem::transmute::<*mut c_void, Decode>(sym(c"sbc_decode")?),
                encode: std::mem::transmute::<*mut c_void, Encode>(sym(c"sbc_encode")?),
                finish: std::mem::transmute::<*mut c_void, Finish>(sym(c"sbc_finish")?),
            })
        }
    }
}

/// An accepted SCO link: one packet per read.
pub trait ScoLink: Send {
    /// One packet from the phone; 0 when the link is gone; `WouldBlock` or `TimedOut` on a quiet tick.
    fn recv(&mut self, buf: &mut [u8]) -> io::Result<usize>;
    fn send(&mut self, packet: &[u8]) -> io::Result<usize>;
}

/// How long a read waits for the phone's next packet.
const LINK_WAIT_MS: libc::c_int = 100;

/// The kernel's SCO socket is a SEQPACKET socket: read and write keep packet boundaries, as on this type. A read waits
/// up to `LINK_WAIT_MS` for a packet whether the socket blocks or not, so a non-blocking one can't spin the bridge.
impl ScoLink for UnixStream {
    fn recv(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut p = libc::pollfd { fd: std::os::fd::AsRawFd::as_raw_fd(self), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd, for the length of the call.
        if unsafe { libc::poll(&mut p, 1, LINK_WAIT_MS) } == 0 {
            return Err(ErrorKind::TimedOut.into());
        }
        self.read(buf)
    }
    fn send(&mut self, packet: &[u8]) -> io::Result<usize> {
        self.write(packet)
    }
}

/// Where SCO links come from: the kernel's listener on the car, a fake in tests.
pub trait ScoSide: Send {
    /// Waits up to `wait` for the phone's next SCO connection. `pick` gets the phone's address and gives the codec to
    /// accept it with, or `None`, which refuses it before the link is accepted.
    fn next(&mut self, wait: Duration, pick: &mut dyn FnMut(&str) -> Option<u8>) -> io::Result<Option<Box<dyn ScoLink>>>;
}

/// Where a call's audio goes and where its mic comes from: OneAuto's mixer and mic thread.
pub trait CallAudio: Send + Sync {
    /// The call's audio starts; 16 kHz mono from here on.
    fn start(&self);
    fn play(&self, pcm: &[i16]);
    fn stop(&self);
    /// While `Some`, the mic's 16 kHz periods go to the call and none to Android Auto.
    fn mic(&self, tap: Option<SyncSender<Vec<i16>>>);
}

/// What the HFP link and the user set while a call plays.
pub struct Controls {
    /// The phone's `+VGS`, 0–15.
    pub gain: AtomicU8,
    pub muted: AtomicBool,
    /// The HFP link is gone: end the call's audio too.
    pub stop: AtomicBool,
    /// w1-calls: the user moved the call's audio to the handset: this SCO link is released (the call goes on on the
    /// phone, which may route it back later); taken by the bridge.
    pub release: AtomicBool,
}

impl Default for Controls {
    fn default() -> Self {
        Controls { gain: AtomicU8::new(15), muted: AtomicBool::new(false), stop: AtomicBool::new(false), release: AtomicBool::new(false) }
    }
}

/// Runs one call's audio until the link goes or `stop`; returns the packets read and written.
///
/// Each packet read is decoded to the mixer, and answered with one packet of the same size from the mic, so the
/// controller's own clock paces the uplink (RB7).
pub fn bridge(link: &mut dyn ScoLink, codec: &mut dyn Codec, audio: &dyn CallAudio, ctl: &Controls) -> (u64, u64) {
    let (tap, periods) = sync_channel(MIC_PERIODS);
    audio.mic(Some(tap));
    audio.start();
    let (mut buf, mut pcm, mut mic) = ([0u8; MAX_PACKET], Vec::new(), VecDeque::with_capacity(MIC_MAX + 160));
    let (mut read, mut written) = (0u64, 0u64);
    // Releasing the link (HFP's audio transfer to the AG) is closing it: the phone keeps the call on its handset.
    while !ctl.stop.load(Relaxed) && !ctl.release.swap(false, Relaxed) {
        let n = match link.recv(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => continue,
            Err(e) => {
                log::info!("call audio: read: {e}");
                break;
            }
        };
        read += 1;
        pcm.clear();
        codec.decode(&buf[..n], &mut pcm);
        let g = f32::from(ctl.gain.load(Relaxed).min(15)) / 15.0;
        if g < 1.0 {
            // The square of n/15, as the master volume maps its steps (R54).
            pcm.iter_mut().for_each(|s| *s = (f32::from(*s) * g * g).round() as i16);
        }
        audio.play(&pcm);
        mic.extend(periods.try_iter().flatten());
        if mic.len() > MIC_MAX {
            mic.drain(..mic.len() - MIC_MAX);
        }
        if ctl.muted.load(Relaxed) {
            mic.clear();
        }
        match link.send(&codec.encode(&mut mic, n)) {
            Ok(_) => written += 1,
            Err(e) => {
                log::info!("call audio: write: {e}");
                break;
            }
        }
    }
    audio.stop();
    audio.mic(None);
    (read, written)
}

#[cfg(target_os = "linux")]
pub use kernel::KernelSco;

#[cfg(target_os = "linux")]
mod kernel {
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    use super::{ScoLink, ScoSide};
    use crate::hfp::CODEC_MSBC;

    // linux/include/net/bluetooth: bluetooth.h and sco.h (docs/design/bluetooth-calls-and-music.md, Sources).
    const BTPROTO_SCO: libc::c_int = 2;
    const SOL_BLUETOOTH: libc::c_int = 274;
    const BT_DEFER_SETUP: libc::c_int = 7;
    const BT_VOICE: libc::c_int = 11;
    const BT_VOICE_TRANSPARENT: u16 = 0x0003;
    const BT_VOICE_CVSD_16BIT: u16 = 0x0060;
    const TICK: Duration = Duration::from_millis(100);

    #[repr(C)]
    struct SockaddrSco {
        family: libc::sa_family_t,
        bdaddr: [u8; 6],
    }

    fn check(rc: libc::c_int) -> io::Result<libc::c_int> {
        if rc < 0 { Err(io::Error::last_os_error()) } else { Ok(rc) }
    }

    fn set<T>(fd: &OwnedFd, level: libc::c_int, name: libc::c_int, value: &T) -> io::Result<()> {
        // SAFETY: fd is open; value points to size_of::<T>() readable bytes.
        check(unsafe { libc::setsockopt(fd.as_raw_fd(), level, name, (value as *const T).cast(), size_of::<T>() as libc::socklen_t) }).map(drop)
    }

    /// A kernel SCO listener with deferred setup (RB6): unprivileged, as `sco_sock_create` checks no capability.
    pub struct KernelSco {
        fd: OwnedFd,
    }

    impl KernelSco {
        pub fn listen() -> io::Result<KernelSco> {
            // SAFETY: plain socket call; the fd is owned at once.
            let fd = unsafe { OwnedFd::from_raw_fd(check(libc::socket(libc::AF_BLUETOOTH, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, BTPROTO_SCO))?) };
            let any = SockaddrSco { family: libc::AF_BLUETOOTH as libc::sa_family_t, bdaddr: [0; 6] };
            // SAFETY: any is a sockaddr_sco, and the length is its size.
            check(unsafe { libc::bind(fd.as_raw_fd(), (&any as *const SockaddrSco).cast(), size_of::<SockaddrSco>() as libc::socklen_t) })?;
            set(&fd, SOL_BLUETOOTH, BT_DEFER_SETUP, &1u32)?;
            // SAFETY: fd is a bound socket.
            check(unsafe { libc::listen(fd.as_raw_fd(), 1) })?;
            Ok(KernelSco { fd })
        }
    }

    impl ScoSide for KernelSco {
        fn next(&mut self, wait: Duration, pick: &mut dyn FnMut(&str) -> Option<u8>) -> io::Result<Option<Box<dyn ScoLink>>> {
            let mut p = libc::pollfd { fd: self.fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            let ms = libc::c_int::try_from(wait.as_millis()).unwrap_or(libc::c_int::MAX);
            // SAFETY: one valid pollfd.
            match unsafe { libc::poll(&mut p, 1, ms) } {
                0 => return Ok(None),
                n if n < 0 => {
                    let e = io::Error::last_os_error();
                    return if e.kind() == io::ErrorKind::Interrupted { Ok(None) } else { Err(e) };
                }
                _ => {}
            }
            let mut peer = SockaddrSco { family: 0, bdaddr: [0; 6] };
            let mut len = size_of::<SockaddrSco>() as libc::socklen_t;
            // SAFETY: peer and len describe a writable sockaddr_sco.
            let raw = check(unsafe { libc::accept4(self.fd.as_raw_fd(), (&mut peer as *mut SockaddrSco).cast(), &mut len, libc::SOCK_CLOEXEC) })?;
            // SAFETY: a fresh fd from accept4, owned by nothing else.
            let fd = unsafe { OwnedFd::from_raw_fd(raw) };
            let b = peer.bdaddr; // little-endian: the last octet first
            let address = format!("{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", b[5], b[4], b[3], b[2], b[1], b[0]);
            let Some(codec) = pick(&address) else {
                return Ok(None); // closed unaccepted: the kernel rejects the link
            };
            let voice = if codec == CODEC_MSBC { BT_VOICE_TRANSPARENT } else { BT_VOICE_CVSD_16BIT };
            set(&fd, SOL_BLUETOOTH, BT_VOICE, &voice)?;
            // With deferred setup, the first read accepts the link with that voice setting (sco.c, sco_sock_recvmsg).
            let mut one = [0u8; 1];
            // SAFETY: one is a writable byte.
            if unsafe { libc::read(fd.as_raw_fd(), one.as_mut_ptr().cast(), 1) } < 0 {
                return Err(io::Error::last_os_error());
            }
            let s = UnixStream::from(fd);
            s.set_nonblocking(false)?; // as the RFCOMM links: a timeout does nothing on a non-blocking socket
            s.set_read_timeout(Some(TICK))?;
            s.set_write_timeout(Some(TICK))?;
            Ok(Some(Box::new(s)))
        }
    }
}
