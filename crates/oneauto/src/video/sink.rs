// SPDX-License-Identifier: GPL-3.0-or-later
//! Video sinks: the receiving end of the session's video events.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError, sync_channel};
use std::time::Duration;

use aa_channels::Projection;

pub trait VideoSink {
    /// `p` is the session's projection: the display crops the stream with it.
    fn start(&mut self, p: &Projection);
    fn config(&mut self, codec_config: &[u8]);
    fn frame(&mut self, pts_us: u64, h264: &[u8]);
    fn stop(&mut self);
    /// The phone took the screen back (native video focus, R40); its stream stays set up. A file has nothing to do.
    fn native(&mut self) {}
    /// The phone asked for the screen (projected video focus, R50).
    fn projected(&mut self) {}
}

/// The capture lives on /run, a tmpfs in RAM; stop writing long before it could fill it.
const MAX_CAPTURE: u64 = 64 << 20;

/// Writes the Annex-B stream to a file as it arrives: codec config, then frames.
pub struct FileSink {
    path: PathBuf,
    file: File,
    /// Bytes still allowed; 0 once full or after a write error.
    room: u64,
}

impl FileSink {
    /// Creates (or truncates) the file.
    pub fn new(path: &Path) -> std::io::Result<Self> {
        Ok(Self { path: path.to_path_buf(), file: File::create(path)?, room: MAX_CAPTURE })
    }

    fn append(&mut self, bytes: &[u8]) {
        if self.room == 0 {
            return;
        }
        if let Err(e) = self.file.write_all(bytes) {
            log::warn!("video capture {}: {e}; capture stopped", self.path.display());
            self.room = 0;
            return;
        }
        self.room = self.room.saturating_sub(bytes.len() as u64);
        if self.room == 0 {
            log::warn!("video capture {} reached {} MiB; capture stopped", self.path.display(), MAX_CAPTURE >> 20);
        }
    }
}

impl VideoSink for FileSink {
    fn start(&mut self, _: &Projection) {
        log::info!("capturing video to {}", self.path.display());
    }
    fn config(&mut self, codec_config: &[u8]) {
        self.append(codec_config);
    }
    fn frame(&mut self, _pts_us: u64, h264: &[u8]) {
        self.append(h264);
    }
    /// Unbuffered, so there is nothing to flush.
    fn stop(&mut self) {}
}

/// The session's video on its way to the display thread.
#[derive(Debug, PartialEq)]
pub enum VideoMsg {
    Start(Projection),
    Config(Vec<u8>),
    Frame(u64, Vec<u8>),
    Stop,
    /// Native video focus: Home, with the video plane cleared and the decoder kept.
    Native,
    /// Projected video focus asked for: the next config or frame ends Home.
    Projected,
}

/// Frames that may wait for the display thread: 1 s at 60 fps. Past it, new frames are dropped.
pub const FRAME_ROOM: usize = 60;
/// Room on top for Start, Config, Stop and the focus messages, so waiting frames never crowd them out.
const CONTROL_ROOM: usize = 64;
/// Bytes of frames and configs that may wait at most: a phone's messages can be 8 MiB each.
const MAX_BYTES: usize = 32 << 20;
/// Frames stop at less, so the room left still takes a config.
const FRAME_BYTES: usize = 24 << 20;

#[derive(Default)]
struct Counts {
    /// Frames sent and not yet received.
    queued: AtomicUsize,
    /// Bytes of frames and configs sent and not yet received.
    bytes: AtomicUsize,
    /// Frames dropped because `FRAME_ROOM` or `FRAME_BYTES` were waiting (or the display thread is gone).
    dropped: AtomicU64,
    /// Frames the session handed over, dropped or not: the session line's "video in".
    received: AtomicU64,
}

impl Counts {
    /// Counts `len` more bytes as waiting, unless that takes them past `max`.
    fn reserve(&self, len: usize, max: usize) -> bool {
        if self.bytes.fetch_add(len, Relaxed) + len > max {
            self.bytes.fetch_sub(len, Relaxed);
            return false;
        }
        true
    }
}

/// Sends the video to the display thread over a bounded channel. Never blocks the session.
#[derive(Clone)]
pub struct PipelineSink {
    tx: SyncSender<VideoMsg>,
    counts: Arc<Counts>,
}

/// The display thread's end of a `PipelineSink`.
pub struct VideoRx {
    rx: Receiver<VideoMsg>,
    counts: Arc<Counts>,
}

impl PipelineSink {
    pub fn new() -> (Self, VideoRx) {
        let (tx, rx) = sync_channel(FRAME_ROOM + CONTROL_ROOM);
        let counts = Arc::new(Counts::default());
        (Self { tx, counts: counts.clone() }, VideoRx { rx, counts })
    }

    /// Frames dropped so far.
    pub fn dropped(&self) -> u64 {
        self.counts.dropped.load(Relaxed)
    }

    /// False if the message was lost.
    fn control(&mut self, msg: VideoMsg) -> bool {
        // Full only with CONTROL_ROOM control messages waiting: the display thread is stuck.
        // Disconnected: it is gone, and there is nothing to show the video on.
        let sent = self.tx.try_send(msg);
        if let Err(TrySendError::Full(_)) = sent {
            log::error!("display thread stuck: a video start, config, stop or focus change was lost");
        }
        sent.is_ok()
    }
}

impl VideoSink for PipelineSink {
    fn start(&mut self, p: &Projection) {
        self.control(VideoMsg::Start(*p));
    }
    fn config(&mut self, codec_config: &[u8]) {
        if !self.counts.reserve(codec_config.len(), MAX_BYTES) {
            log::error!("{} MiB of video waiting for the display thread: a video config was lost", MAX_BYTES >> 20);
            return;
        }
        if !self.control(VideoMsg::Config(codec_config.to_vec())) {
            self.counts.bytes.fetch_sub(codec_config.len(), Relaxed);
        }
    }
    fn frame(&mut self, pts_us: u64, h264: &[u8]) {
        let c = &self.counts;
        c.received.fetch_add(1, Relaxed);
        if c.queued.fetch_add(1, Relaxed) < FRAME_ROOM && c.reserve(h264.len(), FRAME_BYTES) {
            if self.tx.try_send(VideoMsg::Frame(pts_us, h264.to_vec())).is_ok() {
                return;
            }
            c.bytes.fetch_sub(h264.len(), Relaxed);
        }
        c.queued.fetch_sub(1, Relaxed);
        c.dropped.fetch_add(1, Relaxed);
    }
    fn stop(&mut self) {
        self.control(VideoMsg::Stop);
    }
    fn native(&mut self) {
        self.control(VideoMsg::Native);
    }
    fn projected(&mut self) {
        self.control(VideoMsg::Projected);
    }
}

impl VideoRx {
    pub fn try_recv(&self) -> Result<VideoMsg, TryRecvError> {
        self.rx.try_recv().inspect(|m| self.took(m))
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Result<VideoMsg, RecvTimeoutError> {
        self.rx.recv_timeout(timeout).inspect(|m| self.took(m))
    }

    /// Frames the sink has dropped so far.
    pub fn dropped(&self) -> u64 {
        self.counts.dropped.load(Relaxed)
    }

    /// Frames the session has handed over so far.
    pub fn received(&self) -> u64 {
        self.counts.received.load(Relaxed)
    }

    /// Frames waiting for the display thread now.
    pub fn queued(&self) -> usize {
        self.counts.queued.load(Relaxed)
    }

    fn took(&self, m: &VideoMsg) {
        let bytes = match m {
            VideoMsg::Frame(_, au) => {
                self.counts.queued.fetch_sub(1, Relaxed);
                au.len()
            }
            VideoMsg::Config(config) => config.len(),
            _ => 0,
        };
        self.counts.bytes.fetch_sub(bytes, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_stops_at_the_limit() {
        let path = std::env::temp_dir().join(format!("oneauto_capture_limit_{}.h264", std::process::id()));
        let mut sink = FileSink::new(&path).unwrap();
        sink.room = 5;
        sink.config(&[1, 2, 3]);
        sink.frame(0, &[4, 5, 6]);
        sink.frame(1, &[7]);
        assert_eq!(std::fs::read(&path).unwrap(), [1, 2, 3, 4, 5, 6]);
        std::fs::remove_file(&path).unwrap();
    }
}
