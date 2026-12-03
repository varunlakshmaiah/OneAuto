// SPDX-License-Identifier: GPL-3.0-or-later
//! Decoder isolation (docs/security/decoder-isolation.md): a local audio file decoded by `oneauto-mediad`, not by
//! GStreamer in this process. `RemoteTrack` is a `Track` whose samples come from the helper: the file is opened here,
//! read-only, and its descriptor handed over (`oneauto_mediad::fd`), the helper's frames (a small bounded binary
//! protocol, `oneauto_mediad`) become the pipeline's `PipeEvent`s and its S32LE samples, and the audio thread is fed as
//! before. A helper that dies, hangs (its own watchdog ends it) or sends anything malformed ends this one track with a
//! `PipeEvent::Error`: the player skips it, OneAuto goes on, and the next open asks root for a new helper (`start`).
//! Tier 3: nothing here runs until a file is played; videos and files without the helper on the image decode in process
//! (`isolating`). Seek, pause and end behave as the in-process pipeline's: a seek raises an epoch, and the samples of
//! the one before it, still in flight, are dropped.

use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use oneauto_mediad::{DEFAULT_TRACK, Msg, NATIVE_RATES, fd, read_msg, write_msg};

use super::pipeline::{MediaError, Opts, PipeEvent, Tags, TrackInfo};
use super::run::{Engine, Track};

/// The helper's reply to an open: it prerolls within 10 s itself.
const OPEN_WAIT: Duration = Duration::from_secs(15);
/// A command's write: a helper that takes none is dead or hung.
const WRITE_WAIT: Duration = Duration::from_secs(2);
/// PCM frames held between the socket and the audio thread (32 KiB each at most: under 400 ms of 192 kHz).
const QUEUED: usize = 8;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The helper's frames that are events, as the pipeline reports them.
fn event(m: Msg) -> Option<PipeEvent> {
    Some(match m {
        Msg::Format { codec, native_rate, bits, channels, out_rate } => PipeEvent::Format { codec, native_rate, bits, channels, out_rate },
        Msg::Tags { title, artist, album } => PipeEvent::Tags(Tags { title, artist, album }),
        Msg::Duration(ms) => PipeEvent::Duration(ms),
        Msg::Tracks { tracks, playing } => {
            let tracks = tracks.into_iter().map(|t| TrackInfo { codec: t.codec, language: t.language, channels: t.channels }).collect();
            PipeEvent::Tracks(tracks, playing as usize)
        }
        Msg::Error(e) => PipeEvent::Error(e),
        _ => return None,
    })
}

#[derive(Default)]
struct State {
    events: Vec<PipeEvent>,
    /// The epoch the helper said its samples ended at.
    eos: Option<u32>,
    eos_sent: bool,
    /// Why the connection ended, until it is reported.
    dead: Option<String>,
}

struct Pcm {
    epoch: u32,
    pts_us: u64,
    pcm: Vec<i32>,
}

pub struct RemoteTrack {
    conn: Mutex<UnixStream>,
    state: Arc<Mutex<State>>,
    rx: Mutex<Receiver<Pcm>>,
    /// PCM frames the reader counted in and `audio` has not taken out: the end waits for them.
    queued: Arc<AtomicUsize>,
    epoch: AtomicU32,
    closed: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
}

impl RemoteTrack {
    /// Opens `path` through the helper at `socket` (`start` asks root for one if none answers) and waits for it to
    /// preroll. Errors read as the pipeline's do.
    pub fn open(socket: &Path, start: &dyn Fn(), path: &Path, opts: Opts) -> Result<RemoteTrack, MediaError> {
        let Opts { out_rate_for, audio_track, start_ms, .. } = opts;
        let file = fd::open_regular(path).map_err(|e| MediaError(format!("{}: {e}", path.display())))?;
        // The rate rule is a closure here; the helper gets its answers for the rates a file can have.
        let rates = NATIVE_RATES.iter().map(|&n| (n, out_rate_for(n))).collect();
        let conn = fd::connect(socket, start).map_err(|e| MediaError(format!("no decoder process ({e})")))?;
        let open = Msg::Open { start_ms, track: audio_track.map_or(DEFAULT_TRACK, |t| u32::try_from(t).unwrap_or(DEFAULT_TRACK)), rates };
        fd::send_open(&conn, &file, &open).map_err(|e| MediaError(format!("the decoder process took no file ({e})")))?;
        drop(file); // the helper's now
        let gone = |why: &str| MediaError(format!("the decoder process {why}"));
        let mut r = conn.try_clone().map_err(|e| MediaError(e.to_string()))?;
        let (mut events, until) = (Vec::new(), Instant::now() + OPEN_WAIT);
        let _ = conn.set_write_timeout(Some(WRITE_WAIT));
        loop {
            // A read timeout per frame, but the whole wait is bounded too.
            let _ = r.set_read_timeout(Some(until.saturating_duration_since(Instant::now()).max(Duration::from_millis(1))));
            match read_msg(&mut r) {
                Ok(Some(Msg::Opened)) => break,
                Ok(Some(Msg::Error(e))) => return Err(MediaError(e)),
                Ok(Some(m)) => events.extend(event(m)),
                Ok(None) => return Err(gone("ended while opening the file")),
                Err(e) => return Err(gone(&format!("failed while opening the file ({e})"))),
            }
        }
        let _ = r.set_read_timeout(None);
        let state = Arc::new(Mutex::new(State { events, ..State::default() }));
        let (tx, rx) = sync_channel(QUEUED);
        let (queued, closed) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
        let (s, q, c) = (state.clone(), queued.clone(), closed.clone());
        let reader = std::thread::Builder::new().name("mediad-rx".into()).spawn(move || pump(r, &s, &tx, &q, &c)).map_err(|e| MediaError(e.to_string()))?;
        Ok(RemoteTrack { conn: Mutex::new(conn), state, rx: Mutex::new(rx), queued, epoch: AtomicU32::new(0), closed, reader: Some(reader) })
    }

    fn send(&self, m: &Msg) {
        if let Err(e) = write_msg(&mut &*lock(&self.conn), m) {
            // The reader sees the connection's end and reports it; this only keeps the line.
            log::warn!("media: the decoder process took no command: {e}");
        }
    }
}

/// The reader thread: frames in, PCM to the channel (bounded: the socket backs up to the helper, which waits),
/// everything else into the state. Ends at the connection's end or the first malformed frame.
fn pump(mut r: UnixStream, state: &Mutex<State>, tx: &SyncSender<Pcm>, queued: &AtomicUsize, closed: &AtomicBool) {
    let why = loop {
        match read_msg(&mut r) {
            Ok(Some(Msg::Pcm { epoch, pts_us, pcm })) => {
                queued.fetch_add(1, Relaxed);
                let mut item = Pcm { epoch, pts_us, pcm };
                loop {
                    match tx.try_send(item) {
                        Ok(()) => break,
                        Err(TrySendError::Full(i)) if !closed.load(Relaxed) => {
                            item = i;
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => return,
                    }
                }
            }
            Ok(Some(Msg::Eos { epoch })) => lock(state).eos = Some(epoch),
            Ok(Some(m @ (Msg::Format { .. } | Msg::Tags { .. } | Msg::Duration(_) | Msg::Tracks { .. } | Msg::Error(_)))) => lock(state).events.extend(event(m)),
            Ok(Some(_)) => break "sent a frame it must not".to_string(),
            Ok(None) => break "ended".to_string(),
            Err(e) => break format!("failed ({e})"),
        }
    };
    if !closed.load(Relaxed) {
        lock(state).dead = Some(format!("the decoder process {why}"));
    }
}

impl Track for RemoteTrack {
    fn play(&self) {
        self.send(&Msg::Play);
    }

    fn pause(&self) {
        self.send(&Msg::Pause);
    }

    fn seek(&self, ms: u64) {
        // The epoch first: samples the helper sent before it saw the seek are dropped as they arrive.
        self.epoch.fetch_add(1, Relaxed);
        {
            let mut s = lock(&self.state);
            s.eos = None;
            s.eos_sent = false;
        }
        self.send(&Msg::Seek(ms));
    }

    fn audio(&self, timeout: Duration) -> Option<(u64, Vec<i32>)> {
        let until = Instant::now() + timeout;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let got = lock(&self.rx).recv_timeout(left);
            match got {
                Ok(p) => {
                    self.queued.fetch_sub(1, Relaxed);
                    if p.epoch == self.epoch.load(Relaxed) {
                        return Some((p.pts_us, p.pcm));
                    }
                }
                Err(RecvTimeoutError::Timeout) => return None,
                // The helper is gone and everything it sent is taken: as a pipeline with no sample, wait the time out.
                Err(RecvTimeoutError::Disconnected) => {
                    std::thread::sleep(left);
                    return None;
                }
            }
        }
    }

    fn events(&self) -> Vec<PipeEvent> {
        let mut s = lock(&self.state);
        let mut out = std::mem::take(&mut s.events);
        // After the last sample is taken: the end the helper reached, else the death it ended in (once).
        if self.queued.load(Relaxed) == 0 {
            let sent = s.eos_sent;
            if s.eos == Some(self.epoch.load(Relaxed)) && !sent {
                s.eos_sent = true;
                out.push(PipeEvent::Eos);
            } else if let Some(why) = s.dead.take().filter(|_| !sent) {
                out.push(PipeEvent::Error(why));
            }
        }
        out
    }
}

impl Drop for RemoteTrack {
    fn drop(&mut self) {
        self.closed.store(true, Relaxed);
        let _ = lock(&self.conn).shutdown(std::net::Shutdown::Both);
        if let Some(t) = self.reader.take() {
            let _ = t.join();
        }
    }
}

/// What `isolating` needs: where the helper listens, its binary (none: no isolation), and how to ask root for one.
pub struct Helper {
    pub socket: PathBuf,
    pub binary: PathBuf,
    pub start: Arc<dyn Fn() + Send + Sync>,
}

impl Helper {
    /// The image's: root starts it on request (`power::Request::StartMedia`).
    pub fn image() -> Helper {
        Helper {
            socket: oneauto_mediad::SOCKET.into(),
            binary: oneauto_mediad::BINARY.into(),
            start: Arc::new(|| {
                let _ = crate::power::request(Path::new(crate::power::REQUEST_PATH), crate::power::Request::StartMedia);
            }),
        }
    }
}

/// `inner` (GStreamer in this process) for videos and where the image has no helper; the helper for local audio.
/// A helper that fails a file does not send it to `inner`: that would undo the isolation for the hostile file.
pub fn isolating(mut inner: Engine, helper: Helper) -> Engine {
    Box::new(move |path, opts| {
        if opts.video || !helper.binary.exists() {
            return inner(path, opts);
        }
        Ok(Box::new(RemoteTrack::open(&helper.socket, &*helper.start, path, opts)?) as Box<dyn Track>)
    })
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::os::unix::net::UnixListener;

    use oneauto_mediad::{Kind, MAX_PAYLOAD};

    use super::*;

    fn opts() -> Opts {
        Opts { out_rate_for: Box::new(|r| r), audio_track: None, video: false, subtitle: None, start_ms: 0 }
    }

    /// A stand-in helper: takes the open, says `Opened`, sends `then` and hangs up.
    fn track_after(then: Vec<u8>) -> Result<RemoteTrack, MediaError> {
        let dir = std::env::temp_dir().join(format!("oneauto-remote-{}-{}", std::process::id(), then.len()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (sock, file) = (dir.join("sock"), dir.join("a.mp3"));
        std::fs::write(&file, b"x").unwrap();
        let l = UnixListener::bind(&sock).unwrap();
        let h = std::thread::spawn(move || {
            let (c, _) = l.accept().unwrap();
            oneauto_mediad::fd::recv_open(&c).unwrap();
            (&c).write_all(&Msg::Opened.encode()).unwrap();
            (&c).write_all(&then).unwrap();
        });
        let t = RemoteTrack::open(&sock, &|| {}, &file, opts());
        h.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        t
    }

    fn error_of(t: &RemoteTrack) -> String {
        for _ in 0..200 {
            while t.audio(Duration::from_millis(5)).is_some() {}
            if let Some(PipeEvent::Error(e)) = t.events().into_iter().find(|e| matches!(e, PipeEvent::Error(_))) {
                return e;
            }
        }
        panic!("no error");
    }

    /// A helper that sends a malformed, oversized or unexpected frame, or just dies, ends its track with an error: no
    /// panic, no hang, and the samples sent before it are still played.
    #[test]
    fn a_misbehaving_helper_ends_its_track_with_an_error() {
        let pcm = Msg::Pcm { epoch: 0, pts_us: 7, pcm: vec![1, 2, 3, 4] }.encode();
        let oversized = [&[Kind::Pcm as u8][..], &(MAX_PAYLOAD as u32 + 1).to_le_bytes()].concat();
        let torn_pcm = [&[Kind::Pcm as u8][..], &13u32.to_le_bytes(), &[0u8; 13]].concat();
        let cases = [(pcm.clone(), true), ([pcm.clone(), oversized].concat(), true), (torn_pcm, false), (vec![0x55, 0, 0, 0, 0], false), (Msg::Opened.encode(), false), (Msg::Play.encode(), false)];
        for (bytes, expect_pcm) in cases {
            let t = track_after(bytes.clone()).unwrap();
            let first = t.audio(Duration::from_secs(2));
            assert_eq!(first.map(|(pts, s)| (pts, s.len())), expect_pcm.then_some((7, 4)), "{bytes:?}");
            assert!(error_of(&t).contains("decoder process"), "{bytes:?}");
        }
    }

    /// A refused open (the helper sent an error) is an error at the open, as the pipeline's; so is no helper at all
    /// (after one request for it) and a file that is not a regular one (before any request).
    #[test]
    fn an_open_the_helper_refuses_is_an_error() {
        let dir = std::env::temp_dir().join(format!("oneauto-remote-refuse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (sock, file) = (dir.join("sock"), dir.join("a.mp3"));
        std::fs::write(&file, b"x").unwrap();
        let l = UnixListener::bind(&sock).unwrap();
        let h = std::thread::spawn(move || {
            let (c, _) = l.accept().unwrap();
            oneauto_mediad::fd::recv_open(&c).unwrap();
            (&c).write_all(&Msg::Error("no decoder".into()).encode()).unwrap();
        });
        let e = RemoteTrack::open(&sock, &|| {}, &file, opts()).err().expect("an error");
        assert_eq!(e.0, "no decoder");
        h.join().unwrap();
        let asked = AtomicBool::new(false);
        let e = RemoteTrack::open(&dir.join("none"), &|| asked.store(true, Relaxed), &file, opts()).err().expect("an error");
        assert!(asked.load(Relaxed) && e.0.contains("no decoder process"), "{}", e.0);
        assert!(RemoteTrack::open(&sock, &|| panic!("asked"), &dir, opts()).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
