// SPDX-License-Identifier: GPL-3.0-or-later
//! `AudioSink`: the session's audio on its way to the audio thread. The scheme of `PipelineSink`.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError, sync_channel};
use std::time::Duration;

use super::Stream;

#[derive(Debug, PartialEq)]
pub enum AudioMsg {
    Start(Stream),
    Data(Stream, Vec<u8>),
    Stop(Stream),
    /// An audio focus request's type, for the focus ducking rule (`ONEAUTO_DUCK=focus`).
    Focus(i32),
    /// The session is over: the audio thread drops what it holds (local music plays on).
    EndSession,
    /// R150: local music's next segment (a track) wants the device at `rate`. The same rate runs on gapless; another
    /// plays out what is queued, drains and reopens the device.
    LocalStart { rate: u32 },
    /// Interleaved stereo at that rate, 32-bit scale; `pts_us` is its first sample's.
    LocalData { pts_us: u64, samples: Vec<i32> },
    /// Drops what local music has queued (a seek, a stop).
    LocalFlush,
    LocalPause(bool),
    /// No more local music: what is queued plays out, then the media clock is `None`.
    LocalEnd,
    /// A session is up: the device runs at 48 kHz from now, and local music at another rate is dropped at once.
    SessionStart,
    /// R149: the phone's media stream is dropped while local music owns the output.
    PhoneMediaMuted(bool),
    /// pre2: the clean shutdown: the sound fades out, the device closes, and nothing opens it again.
    Shutdown,
    /// O-3: Bluetooth music's stream starts (its feed, which the mixer reads at its own rate) or ends.
    Bluetooth(Option<oneauto_btmusic::Feed>),
}

/// PCM messages that may wait for the audio thread. Past it, new ones are dropped.
const DATA_ROOM: usize = 512;
/// Room on top for starts, stops, focus requests and session ends, so waiting PCM never crowds them out.
const CONTROL_ROOM: usize = 64;
/// PCM bytes that may wait at most.
const MAX_BYTES: usize = 4 << 20;

#[derive(Default)]
struct Counts {
    /// PCM messages sent and not yet received.
    queued: AtomicUsize,
    /// Their bytes.
    bytes: AtomicUsize,
    /// PCM messages dropped because `DATA_ROOM` or `MAX_BYTES` were waiting (or the audio thread is gone).
    dropped: AtomicU64,
}

/// Sends the audio to the audio thread over a bounded channel. Never blocks the session.
#[derive(Clone)]
pub struct AudioSink {
    tx: SyncSender<AudioMsg>,
    counts: Arc<Counts>,
}

/// The audio thread's end of an `AudioSink`.
pub struct AudioRx {
    rx: Receiver<AudioMsg>,
    counts: Arc<Counts>,
}

impl AudioSink {
    pub fn new() -> (AudioSink, AudioRx) {
        let (tx, rx) = sync_channel(DATA_ROOM + CONTROL_ROOM);
        let counts = Arc::new(Counts::default());
        (AudioSink { tx, counts: counts.clone() }, AudioRx { rx, counts })
    }

    pub fn start(&self, s: Stream) {
        self.control(AudioMsg::Start(s));
    }

    pub fn data(&self, s: Stream, pcm: Vec<u8>) {
        let len = pcm.len();
        self.queue(AudioMsg::Data(s, pcm), len);
    }

    /// Local music's PCM: counted and bounded with the phone's.
    pub fn local_data(&self, pts_us: u64, samples: Vec<i32>) {
        let len = samples.len() * 4;
        self.queue(AudioMsg::LocalData { pts_us, samples }, len);
    }

    pub fn local_start(&self, rate: u32) {
        self.control(AudioMsg::LocalStart { rate });
    }

    pub fn local_flush(&self) {
        self.control(AudioMsg::LocalFlush);
    }

    pub fn local_pause(&self, paused: bool) {
        self.control(AudioMsg::LocalPause(paused));
    }

    pub fn local_end(&self) {
        self.control(AudioMsg::LocalEnd);
    }

    pub fn session_start(&self) {
        self.control(AudioMsg::SessionStart);
    }

    /// O-3: Bluetooth music's feed from now, or none.
    pub fn bluetooth(&self, feed: Option<oneauto_btmusic::Feed>) {
        self.control(AudioMsg::Bluetooth(feed));
    }

    pub fn phone_media_muted(&self, muted: bool) {
        self.control(AudioMsg::PhoneMediaMuted(muted));
    }

    /// A PCM message of `len` bytes, or dropped (and counted) past `DATA_ROOM` or `MAX_BYTES`.
    fn queue(&self, msg: AudioMsg, len: usize) {
        let c = &self.counts;
        if c.queued.fetch_add(1, Relaxed) < DATA_ROOM {
            if c.bytes.fetch_add(len, Relaxed) + len <= MAX_BYTES && self.tx.try_send(msg).is_ok() {
                return;
            }
            c.bytes.fetch_sub(len, Relaxed);
        }
        c.queued.fetch_sub(1, Relaxed);
        c.dropped.fetch_add(1, Relaxed);
    }

    pub fn stop(&self, s: Stream) {
        self.control(AudioMsg::Stop(s));
    }

    pub fn focus(&self, request: i32) {
        self.control(AudioMsg::Focus(request));
    }

    pub fn end_session(&self) {
        self.control(AudioMsg::EndSession);
    }

    pub fn shutdown(&self) {
        self.control(AudioMsg::Shutdown);
    }

    /// PCM messages dropped so far.
    pub fn dropped(&self) -> u64 {
        self.counts.dropped.load(Relaxed)
    }

    /// PCM messages waiting for the audio thread.
    pub fn queued(&self) -> usize {
        self.counts.queued.load(Relaxed)
    }

    fn control(&self, msg: AudioMsg) {
        // Full only with CONTROL_ROOM control messages waiting: the audio thread is stuck.
        // Disconnected: it is gone, and there is nothing to play the audio on.
        if let Err(TrySendError::Full(_)) = self.tx.try_send(msg) {
            log::error!("audio thread stuck: an audio start, stop, focus, session or local control message was lost");
        }
    }
}

impl AudioRx {
    pub fn try_recv(&self) -> Result<AudioMsg, TryRecvError> {
        self.rx.try_recv().inspect(|m| self.took(m))
    }

    /// `Duration::MAX` waits for ever.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<AudioMsg, RecvTimeoutError> {
        self.rx.recv_timeout(timeout).inspect(|m| self.took(m))
    }

    /// `AudioSink::dropped`, seen from this end.
    pub fn dropped(&self) -> u64 {
        self.counts.dropped.load(Relaxed)
    }

    fn took(&self, m: &AudioMsg) {
        let len = match m {
            AudioMsg::Data(_, pcm) => pcm.len(),
            AudioMsg::LocalData { samples, .. } => samples.len() * 4,
            _ => return,
        };
        self.counts.queued.fetch_sub(1, Relaxed);
        self.counts.bytes.fetch_sub(len, Relaxed);
    }
}
