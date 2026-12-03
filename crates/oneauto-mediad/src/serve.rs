// SPDX-License-Identifier: GPL-3.0-or-later
//! One track's connection, helper side: the `Open` frame and the file's descriptor, the decoder opened on it, then two
//! loops: commands in (a thread: play, pause, seek) and decoded PCM, metadata and the end out (this thread). A seek
//! raises the epoch under a lock the pump holds while it pulls, so every `Pcm` and `Eos` says which side of the flush
//! it is on. A connection that ends, or sends anything malformed, ends this track and nothing else.

use std::io::Write;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::decode::Decoder;
use super::fd::recv_open;
use super::{DEFAULT_TRACK, Msg, PCM_CHUNK, read_msg};

/// A connection that makes no progress for this long (a decoder stuck on a crafted file) ends the process; the next
/// track starts a new one (root's `e` request). A write blocked on OneAuto (it isn't reading: paused, full) is not stuck.
pub const WATCHDOG: Duration = Duration::from_secs(20);

/// The watchdog's view of one connection.
pub struct Beat {
    at: AtomicU64,
    blocked: AtomicBool,
    start: Instant,
}

impl Default for Beat {
    fn default() -> Self {
        Beat { at: AtomicU64::new(0), blocked: AtomicBool::new(false), start: Instant::now() }
    }
}

impl Beat {
    fn beat(&self) {
        self.at.store(self.start.elapsed().as_millis() as u64, Relaxed);
    }
    /// Stuck: not blocked on a write, and no beat for `limit`.
    pub fn stuck(&self, limit: Duration) -> bool {
        !self.blocked.load(Relaxed) && self.start.elapsed().as_millis() as u64 > self.at.load(Relaxed) + limit.as_millis() as u64
    }
}

struct Shared {
    dec: Decoder,
    epoch: AtomicU32,
    /// Held to pull (with the epoch it belongs to) and to seek (with the epoch's raise).
    flush: Mutex<()>,
    gone: AtomicBool,
}

/// `conn`'s track, until it ends. Errors it can tell OneAuto are sent as `Msg::Error` first.
/// `released` is called once the connection is over, before its pipeline is torn down (which can take a moment): the
/// caller's count of connections is of live ones.
pub fn serve(conn: UnixStream, beat: Arc<Beat>, released: impl FnOnce()) {
    let mut released = Some(released);
    let mut release = move || released.take().map(|f| f());
    beat.beat();
    let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
    let send = |m: &Msg| -> bool {
        beat.blocked.store(true, Relaxed);
        let ok = (&conn).write_all(&m.encode()).is_ok();
        beat.blocked.store(false, Relaxed);
        beat.beat();
        ok
    };
    let (open, file) = match recv_open(&conn) {
        Ok(x) => x,
        Err(e) => {
            send(&Msg::Error(format!("refused: {e}")));
            release();
            return;
        }
    };
    let Msg::Open { start_ms, track, rates } = open else {
        release();
        return;
    };
    let dec = match Decoder::open(file, start_ms, (track != DEFAULT_TRACK).then_some(track as usize), rates) {
        Ok(d) => d,
        Err(e) => {
            send(&Msg::Error(e));
            release();
            return;
        }
    };
    let sh = Arc::new(Shared { dec, epoch: AtomicU32::new(0), flush: Mutex::new(()), gone: AtomicBool::new(false) });
    let mut rate = 0u32;
    for m in sh.dec.events().into_iter().chain([Msg::Opened]) {
        if let Msg::Format { out_rate, .. } = &m {
            rate = *out_rate;
        }
        if !send(&m) {
            release();
            return;
        }
    }
    let _ = conn.set_read_timeout(None);
    let reader = {
        let (sh, conn) = (sh.clone(), conn.try_clone().expect("a socket clones"));
        std::thread::spawn(move || commands(&sh, &conn))
    };
    while !sh.gone.load(Relaxed) {
        beat.beat();
        let (epoch, got, ended) = {
            let _g = sh.flush.lock().unwrap_or_else(PoisonError::into_inner);
            let epoch = sh.epoch.load(Relaxed);
            let got = sh.dec.pull(Duration::from_millis(50));
            let ended = got.is_none() && sh.dec.ended();
            (epoch, got, ended)
        };
        let mut ok = true;
        if let Some((pts_us, pcm)) = got {
            let frames = PCM_CHUNK / 8;
            for (i, c) in pcm.chunks(frames * 2).enumerate() {
                let pts = pts_us + (i * frames) as u64 * 1_000_000 / u64::from(rate.max(1));
                ok &= send(&Msg::Pcm { epoch, pts_us: pts, pcm: c.to_vec() });
            }
        }
        for m in sh.dec.events() {
            if let Msg::Format { out_rate, .. } = &m {
                rate = *out_rate;
            }
            ok &= send(&m);
        }
        if ended {
            ok &= send(&Msg::Eos { epoch });
        }
        if !ok {
            break;
        }
    }
    sh.gone.store(true, Relaxed);
    let _ = conn.shutdown(std::net::Shutdown::Both);
    let _ = reader.join();
    release();
}

/// The command loop: any violation ends the connection.
fn commands(sh: &Shared, mut conn: &UnixStream) {
    loop {
        match read_msg(&mut conn) {
            Ok(Some(Msg::Play)) => sh.dec.play(),
            Ok(Some(Msg::Pause)) => sh.dec.pause(),
            Ok(Some(Msg::Seek(ms))) if ms < 1 << 40 => {
                let _g = sh.flush.lock().unwrap_or_else(PoisonError::into_inner);
                sh.dec.seek(ms);
                sh.epoch.fetch_add(1, Relaxed);
            }
            _ => break,
        }
    }
    sh.gone.store(true, Relaxed);
    let _ = conn.shutdown(std::net::Shutdown::Both);
}
