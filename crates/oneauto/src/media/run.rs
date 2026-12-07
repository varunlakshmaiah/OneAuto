// SPDX-License-Identifier: GPL-3.0-or-later
//! The media thread (Task 13): the sources (`MountWatch`), the player and the arbiter, the pipeline, and resume at
//! start (R157). Nothing of it runs before the first frame: `run` waits for it (G1). GStreamer and the codecs load at
//! the first play, or when a resume is due (R158), never at start: the maintainer's lazy-loading rule.
//!
//! A local video (R151, R154, R155) is a file whose pipeline decodes a video stream: its frames go to the display
//! thread (`LocalVideo::Start`), which paces them by the audio's clock (or, with no sound, a wall clock this thread
//! drives). It never joins the file before it gaplessly, so its clock is its own pts. A track or embedded subtitle
//! switch reopens it where it was; a subtitle file's cues are read here. Tier 3: none of it exists until one plays.
//!
//! The library (R156, Task 23), tier 3 too: the scan thread starts when the media screens are first opened
//! (`Cmd::Library`), reads each mounted drive into its index on the data partition, and builds the `Library` the screens browse and
//! search; it scans again when the drives change. Saving the queue and the saved playlists (R161) are this thread's.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, channel};
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aa_channels::{audio_focus_loss_message, key_message};
use aa_wireless::{MusicCmd, MusicView};

use super::arbiter::{ArbIn, ArbOut, Arbiter, MEDIA_PAUSE_KEY, MusicOwner, Owner};
use super::browse::{Kind, display_name, list};
use super::library::{Index, Library};
use super::pipeline::{MediaError, Opts, PipeEvent, Pipeline, Tags, TrackInfo, track_label};
use super::player::{Cmd, Effect, Player, State, is_video};
use super::playlist::{load_saved, save_m3u8, saved, saved_path};
use super::queue::QItem;
use super::resume::{BAD_PATH, BadFiles, RESUME_PATH, RUN_DIR, Resume, clear_crash_marker, load_resume, save_resume, take_crash_marker, write_crash_marker};
use super::scan::scan;
use super::sources::{MountWatch, Source, notes, sources};
use super::subs::{Cues, external_for, parse_srt};
use crate::audio::{AudioSink, MediaClock, OutShared, device_rate};
use crate::boot::monotonic_us;
use crate::outbox::Outbox;
use crate::panics::restarting;
use crate::screen::{FirstCommit, SPLASH_WAIT};
use crate::ui::{MediaStatus, MediaView, NowPlaying, VideoView, format_line};
use crate::video::local::{Feed, LocalFrames, LocalVideo, LocalVideoLink, VideoClock, WallClock};

/// R157: a resume waits this long for its source to mount.
pub const RESUME_WAIT: Duration = Duration::from_secs(10);
/// Decoded audio sent ahead of the speaker: the mixer holds 1 s, and drops the oldest past it.
const LEAD_US: u64 = 500_000;
const TICK: Duration = Duration::from_millis(100);
/// The sources and the storage helper's notes are read again this often too: a note changes no mount.
const RESCAN: Duration = Duration::from_secs(2);
/// R115: a skipped file's reason stays on the media screens this long.
const ERROR_FOR: Duration = Duration::from_secs(6);

/// Where the media thread reads and writes; `Default` is the image's.
#[derive(Clone, Debug)]
pub struct Paths {
    pub resume: PathBuf,
    pub bad: PathBuf,
    /// The crash marker's directory (R148).
    pub run: PathBuf,
    pub mountinfo: PathBuf,
    pub sys_block: PathBuf,
    /// The storage helper's notes (R144).
    pub notes: PathBuf,
    /// The library's indexes and the saved playlists (`playlists/`): `MEDIA_DIR` on the data partition.
    pub media: PathBuf,
}

impl Default for Paths {
    fn default() -> Self {
        Paths {
            resume: RESUME_PATH.into(),
            bad: BAD_PATH.into(),
            run: RUN_DIR.into(),
            mountinfo: "/proc/self/mountinfo".into(),
            sys_block: "/sys/block".into(),
            notes: "/run/oneauto-late/storage".into(),
            media: super::MEDIA_DIR.into(),
        }
    }
}

/// An open file: the GStreamer pipeline, or a test's stand-in.
pub trait Track {
    fn play(&self);
    fn pause(&self);
    fn seek(&self, ms: u64);
    fn audio(&self, timeout: Duration) -> Option<(u64, Vec<i32>)>;
    fn events(&self) -> Vec<PipeEvent>;
    /// A video's frames and embedded cues, for the display thread; None: no video stream is decoded (music).
    fn video_out(&self) -> Option<Box<dyn LocalFrames>> {
        None
    }
    /// An audio stream plays: a video's clock is the audio's (R151).
    fn has_audio(&self) -> bool {
        true
    }
}

impl Track for Pipeline {
    fn play(&self) {
        Pipeline::play(self)
    }
    fn pause(&self) {
        Pipeline::pause(self)
    }
    fn seek(&self, ms: u64) {
        Pipeline::seek(self, ms)
    }
    fn audio(&self, timeout: Duration) -> Option<(u64, Vec<i32>)> {
        Pipeline::audio(self, timeout)
    }
    fn events(&self) -> Vec<PipeEvent> {
        Pipeline::events(self)
    }
    fn video_out(&self) -> Option<Box<dyn LocalFrames>> {
        Some(Box::new(Pipeline::video_out(self)?))
    }
    fn has_audio(&self) -> bool {
        Pipeline::has_audio(self)
    }
}

/// Opens a file for playing.
pub type Engine = Box<dyn FnMut(&Path, Opts) -> Result<Box<dyn Track>, MediaError> + Send>;

/// The image's engine: GStreamer (`Pipeline::open` runs `gst::init`).
pub fn gstreamer() -> Engine {
    Box::new(|path, opts| Ok(Box::new(Pipeline::open(path, opts)?) as Box<dyn Track>))
}

/// The media thread's ends.
pub struct MediaIo {
    /// From the media screens and the media keys.
    pub cmds: Receiver<Cmd>,
    /// `cmds`' sender, for `PlayFolder`'s listing thread.
    pub cmd_tx: SyncSender<Cmd>,
    /// From the sessions (`MediaEvents`).
    pub events: Receiver<ArbIn>,
    pub audio: AudioSink,
    pub shared: OutShared,
    pub clock: MediaClock,
    pub outbox: Outbox,
    pub status: MediaStatus,
    pub owner: MusicOwner,
    pub paths: Paths,
    /// A local video's frames and state, to the display thread (R151).
    pub video: LocalVideoLink,
    /// O-3: Bluetooth music's stream and track, and AVRCP for its controls: the wireless side once it runs, or the
    /// simulator (`audio::bt::SimMusic`).
    pub bt: Arc<dyn crate::audio::bt::BtSource>,
    /// g-batch: the radio, for the voice assistant's pause (`ArbOut::RadioVoice`); `None` in tests without one.
    pub radio: Option<crate::radio::Radio>,
}

/// The open file and where its samples are.
struct Playing {
    track: Box<dyn Track>,
    item: QItem,
    /// The rate the audio thread was given (`LocalStart`): no sample goes before it.
    rate: Option<u32>,
    /// Added to the track's pts: the mixer's timeline, carried on across a gapless join, 0 after a flush.
    offset_us: u64,
    /// The timeline at the first sample sent since the open or the seek, and just after the last one.
    first_us: Option<u64>,
    next_us: u64,
    start_ms: u64,
    /// Codec, bits, native and delivered rate.
    format: Option<(String, u32, u32, u32)>,
    tags: Tags,
    /// The file is a video, decoded for the display thread.
    video: Option<VideoPlay>,
    /// O-17: the audio thread's count of moves to another card (`OutShared::moved`) its rate was last checked at.
    moved: u64,
}

/// What the media thread keeps of a playing video.
struct VideoPlay {
    /// A video without sound runs on this clock (R151).
    wall: Option<WallClock>,
    /// The audio tracks and the one playing; the embedded text subtitle tracks (`PipeEvent::Tracks`, `Subtitles`).
    tracks: Vec<TrackInfo>,
    track: usize,
    texts: Vec<TrackInfo>,
    /// The subtitle files beside it (R155), the embedded track it was opened with, and the file's cues shown.
    files: Vec<PathBuf>,
    embedded: Option<usize>,
    cues: Cues,
    /// The decoder R152 chose (`PipeEvent::Video`).
    decoder: String,
}

/// A subtitle file's cues, by its extension; `parse_*` cap what they keep, and at most 10 MiB is read.
fn read_cues(path: &Path) -> Cues {
    use std::io::Read;
    let mut bytes = Vec::new();
    if let Err(e) = std::fs::File::open(path).and_then(|f| f.take(10 << 20).read_to_end(&mut bytes)) {
        log::warn!("media: subtitles {}: {e}", path.display());
    }
    let ass = path.extension().is_some_and(|x| x.eq_ignore_ascii_case("ass") || x.eq_ignore_ascii_case("ssa"));
    if ass { super::ass::parse_ass_styled(&bytes).into() } else { parse_srt(&bytes).into() }
}

pub struct Media {
    pub io: MediaIo,
    engine: Engine,
    player: Player,
    arb: Arbiter,
    sources: Vec<Source>,
    notes: Vec<String>,
    playing: Option<Playing>,
    /// A resume is due until then (R157).
    resume_until: Option<Instant>,
    /// The view changed beyond the position.
    dirty: bool,
    shown_s: Option<u64>,
    /// The display thread has a video's feed (`LocalVideo::Start` sent, no `Stop` since); "Start over" is shown.
    video_on: bool,
    start_over: bool,
    /// R115: the file last skipped and why, and since when.
    error: Option<(String, Instant)>,
    /// Tier 3: the library's scan thread, from the first `Cmd::Library`; the library it built last; the saved
    /// playlists' names.
    scanner: Option<Scanner>,
    library: Option<Arc<Library>>,
    playlists: Vec<String>,
    /// O-3: Bluetooth music as the wireless side last showed it.
    bt: Option<MusicView>,
}

/// The library's scan thread (R156, Task 23): the mounted sources in, the library of them all out. A change of the
/// sources stops a scan under way; the newest sources are scanned instead.
struct Scanner {
    sources: Sender<Vec<Source>>,
    stop: Arc<AtomicBool>,
    built: Receiver<Arc<Library>>,
}

impl Scanner {
    fn start(dir: PathBuf) -> std::io::Result<Scanner> {
        let ((sources, want), (tx, built)) = (channel(), channel());
        let stop = Arc::new(AtomicBool::new(false));
        let halt = stop.clone();
        std::thread::Builder::new().name("media-scan".into()).spawn(move || scan_all(&dir, &want, &halt, &tx))?;
        Ok(Scanner { sources, stop, built })
    }

    fn scan(&self, sources: &[Source]) {
        self.stop.store(true, Relaxed);
        let _ = self.sources.send(sources.to_vec());
    }
}

/// The scan thread: for each set of sources sent (the newest, if several wait), each one not scanned yet is read into
/// its index (`media/library-<id>.tsv` on the data partition, incremental: the saved index is read back first, R156), saved, and the
/// library of them all is sent back. It runs at nice 19 and the idle I/O class (`scan` lowers it); it ends with the
/// media thread.
fn scan_all(dir: &Path, want: &Receiver<Vec<Source>>, stop: &AtomicBool, built: &Sender<Arc<Library>>) {
    let same = |a: &Source, b: &Source| a.id == b.id && a.root == b.root;
    let mut have: Vec<(Source, Arc<Index>)> = Vec::new();
    while let Ok(first) = want.recv() {
        stop.store(false, Relaxed);
        let sources = want.try_iter().last().unwrap_or(first);
        have.retain(|(h, _)| sources.iter().any(|s| same(h, s)));
        for s in &sources {
            if have.iter().any(|(h, _)| same(h, s)) {
                continue;
            }
            let path = dir.join(format!("library-{}.tsv", s.id));
            let index = scan(s, &Index::load(&path), stop);
            if stop.load(Relaxed) {
                break; // the sources changed: the newest are waiting
            }
            if let Err(e) = std::fs::create_dir_all(dir).and_then(|()| index.save(&path)) {
                log::warn!("media: library index {}: {e}", path.display());
            }
            have.push((s.clone(), Arc::new(index)));
        }
        if stop.load(Relaxed) {
            continue;
        }
        let library = Library::new(have.iter().map(|(s, i)| (s.id.clone(), i.clone())).collect());
        log::info!("media: the library: {} songs and {} videos on {} drives", library.songs().len(), library.videos().len(), have.len());
        if built.send(Arc::new(library)).is_err() {
            return;
        }
    }
}

/// `Cmd::PlayFolder`'s queue: the folder's audio files as Browse lists them (R148's order and caps), and the place of
/// `start` (a path from the source's root, as `QItem.rel`) in it, else 0.
pub fn folder_queue(source: &Source, dir: &Path, start: Option<&Path>) -> std::io::Result<(Vec<QItem>, usize)> {
    let items: Vec<QItem> = list(source, dir)?.into_iter().filter(|i| i.kind == Kind::Audio).map(|i| QItem { source: source.id.clone(), rel: i.rel }).collect();
    let at = start.and_then(|st| items.iter().position(|i| i.rel == st)).unwrap_or(0);
    Ok((items, at))
}

/// The media thread: after the first frame (or `SPLASH_WAIT`), resume, then the sources, commands, session events,
/// the pipeline and the clock, until the process ends.
pub fn run(first_commit: FirstCommit, io: MediaIo, engine: Engine) {
    if !first_commit.wait(SPLASH_WAIT) {
        log::warn!("no frame on screen within {SPLASH_WAIT:?}; starting the media thread anyway");
    }
    let mut watch = MountWatch::open().inspect_err(|e| log::warn!("media: /proc/self/mountinfo: {e}; polling")).ok();
    let mut m = Media::start(io, engine, Instant::now());
    let mut again = false;
    restarting("media", || {
        if std::mem::replace(&mut again, true) {
            m.recover();
        }
        m.run_loop(&mut watch)
    });
}

impl Media {
    /// R148 and R157 at start: the crash marker's file goes on the bad list, the saved queue is loaded, and a resume
    /// is due for `RESUME_WAIT` if local music was playing when it was saved.
    pub fn start(io: MediaIo, engine: Engine, now: Instant) -> Media {
        let mut bad = BadFiles::load(&io.paths.bad);
        if let Some(i) = take_crash_marker(&io.paths.run) {
            log::warn!("media: OneAuto stopped while decoding {:?} on {}: it is skipped from now on", i.rel, i.source);
            bad.add(&i);
            if let Err(e) = bad.save(&io.paths.bad) {
                log::warn!("media: {}: {e}", io.paths.bad.display());
            }
        }
        let r = load_resume(&io.paths.resume);
        let due = r.local && !r.items.is_empty();
        let seed = SystemTime::now().duration_since(UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
        let player = Player::from_resume(r, bad, seed);
        let mut m = Media {
            io,
            engine,
            player,
            arb: Arbiter::default(),
            sources: Vec::new(),
            notes: Vec::new(),
            playing: None,
            resume_until: due.then(|| now + RESUME_WAIT),
            dirty: true,
            shown_s: None,
            video_on: false,
            start_over: false,
            error: None,
            scanner: None,
            library: None,
            playlists: Vec::new(),
            bt: None,
        };
        m.rescan(now);
        m.publish();
        m
    }

    fn run_loop(&mut self, watch: &mut Option<MountWatch>) {
        let (mut tick, mut scan) = (Instant::now(), Instant::now());
        loop {
            let now = Instant::now();
            if watch.as_mut().is_some_and(|w| w.changed(Duration::ZERO)) || now >= scan + RESCAN {
                self.rescan(now);
                scan = now;
            }
            while let Ok(i) = self.io.events.try_recv() {
                self.arb(i);
            }
            self.pump();
            if now >= tick + TICK {
                self.tick(now);
                tick = now;
            }
            self.publish();
            // Every 10 ms while a file is open, to keep the audio thread fed; else at the tick.
            match self.io.cmds.recv_timeout(if self.playing.is_some() { Duration::from_millis(10) } else { TICK }) {
                Ok(c) => self.cmd(c),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    /// After a panic: the file it came from is closed, and playback stops.
    fn recover(&mut self) {
        self.playing = None;
        let e = self.player.on_cmd(Cmd::Stop);
        self.apply(e, false);
    }

    /// The sources and notes again; a source gone under the playing file stops it; a due resume starts once its
    /// source is there, or gives up after `RESUME_WAIT`.
    pub fn rescan(&mut self, now: Instant) {
        let info = std::fs::read_to_string(&self.io.paths.mountinfo).unwrap_or_default();
        let (s, n) = (sources(&info, &self.io.paths.sys_block), notes(&self.io.paths.notes));
        if s != self.sources
            && let Some(scanner) = &self.scanner
        {
            scanner.scan(&s);
        }
        if s != self.sources || n != self.notes {
            (self.sources, self.notes, self.dirty) = (s, n, true);
        }
        if let Some(p) = &self.playing
            && !self.mounted(&p.item.source)
        {
            log::info!("media: {} removed while playing; stopped", p.item.source);
            self.playing = None;
            let e = self.player.on_cmd(Cmd::Stop);
            self.apply(e, false);
        }
        let Some(until) = self.resume_until else { return };
        match self.player.queue().current().cloned() {
            Some(i) if self.mounted(&i.source) => {
                self.resume_until = None;
                log::info!("media: resuming {:?} on {} at {} ms", i.rel, i.source, self.player.position_ms());
                let e = self.player.resume_play();
                self.apply(e, false);
            }
            _ if now >= until => {
                self.resume_until = None;
                log::info!("media: the last music's drive did not mount within {RESUME_WAIT:?}; not resuming");
            }
            _ => {}
        }
    }

    fn mounted(&self, id: &str) -> bool {
        self.sources.iter().any(|s| s.id == id)
    }

    pub fn cmd(&mut self, c: Cmd) {
        self.dirty = true;
        match c {
            Cmd::PlayFolder { source, dir, start } => self.play_folder(source, dir, start),
            Cmd::Library => self.open_library(),
            Cmd::SaveQueue(name) => self.save_queue(name),
            Cmd::PlayPlaylist(name) => self.play_playlist(&name),
            Cmd::DeletePlaylist(name) => self.delete_playlist(&name),
            Cmd::Bluetooth => self.bt_send(MusicCmd::Play),
            Cmd::Radio => self.arb(ArbIn::Radio),
            // O-3: while Bluetooth music owns the music, the transport commands are the phone's (AVRCP).
            c if self.arb.owner() == Owner::Bluetooth && bt_transport(&c) => self.bt_cmd(c),
            c => {
                let e = self.player.on_cmd(c);
                self.apply(e, false);
            }
        }
    }

    /// Lists the folder's audio on a thread of its own (a failing drive can stall a listing for seconds), as
    /// Browse shows it, and plays it from `start` through `PlayItems`.
    fn play_folder(&self, source: String, dir: PathBuf, start: Option<PathBuf>) {
        let Some(s) = self.sources.iter().find(|s| s.id == source).cloned() else {
            log::info!("media: {source} isn't mounted");
            return;
        };
        let tx = self.io.cmd_tx.clone();
        let run = move || match folder_queue(&s, &dir, start.as_deref()) {
            Ok((items, at)) if !items.is_empty() => {
                let _ = tx.send(Cmd::PlayItems(items, at));
            }
            Ok(_) => log::info!("media: no music in {dir:?} on {}", s.id),
            Err(e) => log::warn!("media: listing {dir:?} on {}: {e}", s.id),
        };
        if let Err(e) = std::thread::Builder::new().name("media-list".into()).spawn(run) {
            log::warn!("media: no listing thread: {e}");
        }
    }

    /// The media screens are open (Task 23): the library's scan starts, once (tier 3: no drive is scanned before),
    /// and the saved playlists are listed again.
    fn open_library(&mut self) {
        if self.scanner.is_none() {
            match Scanner::start(self.io.paths.media.clone()) {
                Ok(s) => {
                    s.scan(&self.sources);
                    self.scanner = Some(s);
                }
                Err(e) => log::warn!("media: no library scan thread: {e}"),
            }
        }
        self.playlists = saved(&self.playlists_dir());
    }

    fn playlists_dir(&self) -> PathBuf {
        self.io.paths.media.join("playlists")
    }

    /// R161: the queue, in play order, saved as the playlist `name` on a thread of its own (data partition's fsyncs never hold
    /// up the audio), which then has the playlists listed again.
    fn save_queue(&self, name: String) {
        let items: Vec<QItem> = self.player.queue().in_order().cloned().collect();
        let (dir, tx) = (self.playlists_dir(), self.io.cmd_tx.clone());
        let save = move || {
            match save_m3u8(&dir, &name, &items) {
                Ok(p) => log::info!("media: the queue saved as {} ({} entries)", p.display(), items.len()),
                Err(e) => log::warn!("media: saving the queue as {name:?}: {e}"),
            }
            let _ = tx.send(Cmd::Library);
        };
        if let Err(e) = std::thread::Builder::new().name("save-queue".into()).spawn(save) {
            log::warn!("media: no thread to save the queue: {e}");
        }
    }

    /// A saved playlist played from its first entry, read and resolved against the drives mounted now on a thread of
    /// its own (each entry is looked up on its drive), as a folder is; a name that isn't a saved playlist's is refused.
    fn play_playlist(&self, name: &str) {
        let Some(path) = saved_path(&self.playlists_dir(), name) else { return };
        let (sources, tx) = (self.sources.clone(), self.io.cmd_tx.clone());
        let run = move || match load_saved(&path, &sources) {
            Ok(items) if !items.is_empty() => {
                let _ = tx.send(Cmd::PlayItems(items, 0));
            }
            Ok(_) => log::info!("media: nothing of {} is on the drives mounted now", path.display()),
            Err(e) => log::warn!("media: {}: {e}", path.display()),
        };
        if let Err(e) = std::thread::Builder::new().name("media-list".into()).spawn(run) {
            log::warn!("media: no listing thread: {e}");
        }
    }

    fn delete_playlist(&mut self, name: &str) {
        let Some(path) = saved_path(&self.playlists_dir(), name) else { return };
        if let Err(e) = std::fs::remove_file(&path) {
            log::warn!("media: deleting {}: {e}", path.display());
        }
        self.playlists = saved(&self.playlists_dir());
    }

    /// A session event or the player's: the arbiter's answer is carried out, and the maintainer published for the keys.
    pub fn arb(&mut self, i: ArbIn) {
        for o in self.arb.step(i) {
            self.dirty = true;
            match o {
                ArbOut::SendFocusLoss => {
                    log::info!("media: local music plays: audio focus loss sent to the phone");
                    self.io.outbox.send(audio_focus_loss_message());
                }
                ArbOut::SendMediaPause => {
                    log::info!("media: the phone still plays 1 s after the focus loss: media pause key sent");
                    let t = monotonic_us();
                    self.io.outbox.send(key_message(t, MEDIA_PAUSE_KEY, true));
                    self.io.outbox.send(key_message(t, MEDIA_PAUSE_KEY, false));
                }
                ArbOut::PauseLocal => {
                    let e = self.player.on_cmd(Cmd::Pause);
                    self.apply(e, false);
                }
                ArbOut::ResumeLocal => {
                    let e = self.player.on_cmd(Cmd::Play);
                    self.apply(e, false);
                }
                ArbOut::MutePhoneMedia(on) => self.io.audio.phone_media_muted(on),
                ArbOut::PauseBluetooth => self.bt_send(MusicCmd::Pause),
                ArbOut::ResumeBluetooth => self.bt_send(MusicCmd::Play),
                ArbOut::RadioVoice(on) => self.io.radio.iter().for_each(|r| r.voice(on)),
                ArbOut::Rebuild48k => self.rebuild_48k(),
            }
        }
        self.io.owner.set(self.arb.owner());
    }

    /// The player's effects. `ended`: they follow the file's end, so the next file joins it gaplessly; after a
    /// command what the old file has queued is dropped.
    fn apply(&mut self, effects: Vec<Effect>, ended: bool) {
        if effects.is_empty() {
            return self.end_video();
        }
        self.dirty = true;
        let (mut q, mut joined_at, mut closed) = (VecDeque::from(effects), None, false);
        while let Some(e) = q.pop_front() {
            match e {
                Effect::Mark(i) => {
                    if let Err(e) = write_crash_marker(&self.io.paths.run, &i) {
                        log::warn!("media: crash marker: {e}");
                    }
                }
                Effect::Unmark => clear_crash_marker(&self.io.paths.run),
                Effect::Close => {
                    joined_at = self.playing.take().map(|p| p.next_us);
                    closed = true;
                }
                Effect::Open { item, start_ms } => {
                    // A video never joins: its clock is its own pts (R151).
                    let join = joined_at.filter(|_| ended && !is_video(&item));
                    if join.is_none() {
                        self.io.audio.local_flush();
                    }
                    match self.open(&item, start_ms, join.unwrap_or(0), None) {
                        Ok(p) => {
                            (self.playing, closed) = (Some(p), false);
                            self.start_video();
                        }
                        Err(e) => {
                            log::warn!("media: {:?} on {}: {e}", item.rel, item.source);
                            self.failed(&item, &e.0);
                            q.extend(self.player.on_event(&PipeEvent::Error(e.0)));
                        }
                    }
                }
                Effect::Play => {
                    if let Some(p) = &self.playing {
                        p.track.play();
                        self.video_state(p, |w| w.play(Instant::now()), LocalVideo::Paused(false));
                    }
                    self.io.audio.local_pause(false);
                    self.arb(ArbIn::LocalPlay);
                }
                Effect::Pause => {
                    if let Some(p) = &self.playing {
                        p.track.pause();
                        self.video_state(p, |w| w.pause(Instant::now()), LocalVideo::Paused(true));
                    }
                    self.io.audio.local_pause(true);
                    self.arb(ArbIn::LocalPause);
                }
                Effect::Seek(ms) => {
                    if let Some(p) = &mut self.playing {
                        p.track.seek(ms);
                        (p.offset_us, p.first_us, p.next_us, p.start_ms) = (0, None, 0, ms);
                        self.io.audio.local_flush();
                    }
                    if let Some(p) = &self.playing {
                        self.video_state(p, |w| w.seek(ms * 1000, Instant::now()), LocalVideo::Flush);
                    }
                }
                Effect::Save => self.save(),
                Effect::Reopen { start_ms } => {
                    let sub = self.playing.as_ref().and_then(|p| p.video.as_ref()).and_then(|v| v.embedded);
                    if let Err(e) = self.reopen(start_ms, sub) {
                        q.extend(self.player.on_event(&PipeEvent::Error(e.0)));
                    }
                }
                Effect::Subtitle(s) => {
                    if let Err(e) = self.subtitle(s) {
                        q.extend(self.player.on_event(&PipeEvent::Error(e.0)));
                    }
                }
            }
        }
        if closed && self.playing.is_none() {
            self.io.audio.local_end(); // what is queued plays out
        }
        if self.player.state() == State::Stopped && self.arb.owner() == Owner::Local {
            self.arb(ArbIn::LocalStop);
        }
        self.end_video();
    }

    /// R115: why a file was skipped, on the media screens for `ERROR_FOR`: R152's "format not supported" and "too
    /// large" as they are, anything else as "can't be played" (the log has the detail).
    fn failed(&mut self, item: &QItem, why: &str) {
        let name = item.rel.file_name().map(display_name).unwrap_or_default();
        let why = if why.starts_with("format not supported") || why.contains("too large") { why } else { "can't be played" };
        (self.error, self.dirty) = (Some((format!("{name}: {why}"), Instant::now())), true);
    }

    /// A video's feed for the display thread, once its file is open: its clock, the file's cues, paused or not.
    fn start_video(&mut self) {
        let Some(p) = &self.playing else { return };
        let (Some(v), Some(frames)) = (&p.video, p.track.video_out()) else { return };
        let clock = v.wall.clone().map_or_else(|| VideoClock::Audio(self.io.clock.clone()), VideoClock::Wall);
        self.io.video.send(LocalVideo::Start(Feed { frames, clock, cues: v.cues.clone() }));
        if self.player.state() == State::Paused {
            self.io.video.send(LocalVideo::Paused(true));
        }
        self.video_on = true;
    }

    /// For a playing video: its wall clock (if it runs on one) told, and the display thread.
    fn video_state(&self, p: &Playing, wall: impl FnOnce(&WallClock), msg: LocalVideo) {
        let Some(v) = &p.video else { return };
        if let Some(w) = &v.wall {
            wall(w);
        }
        self.io.video.send(msg);
    }

    /// The display thread's feed ends once no video is open (its end, music next, a stop, a drive gone).
    fn end_video(&mut self) {
        if self.video_on && !self.playing.as_ref().is_some_and(|p| p.video.is_some()) {
            self.io.video.send(LocalVideo::Stop);
            self.video_on = false;
        }
    }

    /// The open file again at `ms`, as it was (paused or playing), with the player's audio track and the embedded
    /// subtitle `sub`: a track switch, a subtitle track, the 48 kHz rebuild (R150). A video's feed starts again, with
    /// the subtitle file's cues it had. No new crash marker: the file's is still there.
    fn reopen(&mut self, ms: u64, sub: Option<usize>) -> Result<(), MediaError> {
        let Some(old) = self.playing.take() else { return Ok(()) };
        self.io.audio.local_flush();
        let mut p = self.open(&old.item, ms, 0, sub)?;
        if let (Some(v), Some(was)) = (&mut p.video, old.video) {
            (v.tracks, v.track, v.texts, v.cues) = (was.tracks, was.track, was.texts, was.cues);
        }
        drop(old.track); // its decoder freed before the new one starts
        if self.player.state() == State::Playing {
            p.track.play();
            p.video.iter().flat_map(|v| &v.wall).for_each(|w| w.play(Instant::now()));
        }
        self.playing = Some(p);
        self.start_video();
        Ok(())
    }

    /// R155: subtitles `s` in `Cmd::Subtitle`'s numbering: an embedded text track reopens the file with it; a file
    /// beside it has its cues read and sent; off sends none. Either way an embedded one that was on goes off.
    fn subtitle(&mut self, s: Option<usize>) -> Result<(), MediaError> {
        let Some(v) = self.playing.as_mut().and_then(|p| p.video.as_mut()) else { return Ok(()) };
        let n = v.texts.len();
        let (embedded, cues) = match s {
            Some(i) if i < n => (Some(i), Cues::default()),
            Some(i) => (None, v.files.get(i - n).map(|f| read_cues(f)).unwrap_or_default()),
            None => (None, Cues::default()),
        };
        v.cues = cues.clone();
        let was = v.embedded;
        self.io.video.send(LocalVideo::Cues(cues));
        if embedded == was { Ok(()) } else { self.reopen(self.position_ms(), embedded) }
    }

    fn open(&mut self, item: &QItem, start_ms: u64, offset_us: u64, subtitle: Option<usize>) -> Result<Playing, MediaError> {
        // The dashcam's clips are played from the Dashcam page only: its drive is no source (media::sources).
        let root = if item.source == super::sources::DASHCAM { Some(super::sources::dashcam_root()) } else { self.sources.iter().find(|s| s.id == item.source).map(|s| s.root.clone()) };
        let root = root.ok_or_else(|| MediaError(format!("{} isn't mounted", item.source)))?;
        // resume.toml is on the data partition, but read as untrusted: a path is inside its source.
        if item.rel.components().any(|c| !matches!(c, Component::Normal(_))) {
            return Err(MediaError("not a path inside its drive".into()));
        }
        let shared = self.io.shared.clone();
        let out_rate_for = Box::new(move |r| device_rate(shared.session_up.load(Relaxed), Some(r), &shared.takes.lock().unwrap_or_else(PoisonError::into_inner)));
        let (path, video) = (root.join(&item.rel), is_video(item));
        let track = (self.engine)(&path, Opts { out_rate_for, audio_track: self.player.audio_track(), video, subtitle, start_ms })?;
        // A video file whose pipeline decodes a picture; one with sound only plays as music.
        let video = track.video_out().is_some().then(|| {
            let wall = (!track.has_audio()).then(WallClock::default);
            wall.iter().for_each(|w| w.seek(start_ms * 1000, Instant::now()));
            VideoPlay { wall, tracks: Vec::new(), track: 0, texts: Vec::new(), files: external_for(&path), embedded: subtitle, cues: Cues::default(), decoder: String::new() }
        });
        let moved = self.io.shared.moved.load(Relaxed);
        Ok(Playing { track, item: item.clone(), rate: None, offset_us, first_us: None, next_us: offset_us, start_ms, format: None, tags: Tags::default(), video, moved })
    }

    /// The pipeline's events (its format comes before any sample), then its samples to the audio thread, up to
    /// `LEAD_US` ahead of the speaker.
    pub fn pump(&mut self) {
        let Some(p) = &mut self.playing else { return };
        let events = p.track.events();
        for e in &events {
            match e {
                PipeEvent::Format { codec, native_rate, bits, out_rate, .. } => {
                    if p.rate != Some(*out_rate) {
                        self.io.audio.local_start(*out_rate);
                        p.rate = Some(*out_rate);
                    }
                    p.format = Some((codec.clone(), *bits, *native_rate, *out_rate));
                    self.dirty = true;
                }
                PipeEvent::Tags(t) => {
                    p.tags = t.clone();
                    self.dirty = true;
                }
                PipeEvent::Tracks(t, i) => {
                    if let Some(v) = &mut p.video {
                        (v.tracks, v.track, self.dirty) = (t.clone(), *i, true);
                    }
                }
                PipeEvent::Subtitles(t) => {
                    if let Some(v) = &mut p.video {
                        (v.texts, self.dirty) = (t.clone(), true);
                    }
                }
                PipeEvent::Video { decoder, .. } => {
                    if let Some(v) = &mut p.video {
                        v.decoder = decoder.clone();
                    }
                }
                PipeEvent::Error(e) => log::warn!("media: {:?} on {}: {e}", p.item.rel, p.item.source),
                _ => {}
            }
        }
        // R153: the HEVC block failing mid-file: software from now on, and the file goes on from where it was.
        let hevc = p.video.as_ref().filter(|v| v.decoder == "v4l2slh265dec").map(|v| v.embedded);
        if let Some(sub) = hevc
            && let Some(PipeEvent::Error(why)) = events.iter().find(|e| matches!(e, PipeEvent::Error(_)))
        {
            super::pipeline::hevc_hw_failed(why);
            if let Err(e) = self.reopen(self.position_ms(), sub) {
                let fx = self.player.on_event(&PipeEvent::Error(e.0));
                self.apply(fx, false);
            }
            return;
        }
        if self.follow_card() {
            return;
        }
        let Some(p) = &mut self.playing else { return };
        if let Some(rate) = p.rate {
            let clock = self.io.clock.get();
            loop {
                // The speaker's place in this file, or its first sample until it gets there (a stale clock after a
                // flush, or the file before still playing out).
                let at = match (p.first_us, clock) {
                    (Some(f), Some(c)) if (f..=p.next_us).contains(&c) => c,
                    (Some(f), _) => f,
                    (None, _) => p.next_us,
                };
                if p.next_us >= at + LEAD_US {
                    break;
                }
                let Some((pts, samples)) = p.track.audio(Duration::ZERO) else { break };
                let t = p.offset_us + pts;
                p.first_us.get_or_insert(t);
                p.next_us = t + (samples.len() / 2) as u64 * 1_000_000 / u64::from(rate);
                self.io.audio.local_data(t, samples);
            }
        }
        for e in events {
            let fx = self.player.on_event(&e);
            self.apply(fx, e == PipeEvent::Eos);
        }
    }

    /// Every `TICK`: the arbiter's pause-key timer, the player's position and its 10 s save.
    pub fn tick(&mut self, now: Instant) {
        self.bt_tick();
        self.arb(ArbIn::Tick(now));
        let fx = self.player.on_tick(now, self.position_ms());
        self.apply(fx, false);
        self.dirty |= self.player.start_over(now) != self.start_over; // R157's 5 s are up
        if self.error.as_ref().is_some_and(|(_, at)| now.saturating_duration_since(*at) >= ERROR_FOR) {
            (self.error, self.dirty) = (None, true);
        }
    }

    /// O-3: Bluetooth music from the wireless side: its stream's start and stop to the arbiter, and the view redrawn
    /// when what Now Playing shows of it changed (not for its position alone, which `publish` follows).
    fn bt_tick(&mut self) {
        let m = self.io.bt.music();
        let shown = |m: &Option<MusicView>| m.as_ref().map(|m| (m.streaming, m.status.clone(), m.track.clone(), m.format.clone(), m.name.clone()));
        if shown(&m) != shown(&self.bt) {
            self.dirty = true;
        }
        let (was, now) = (self.bt.as_ref().is_some_and(|m| m.streaming), m.as_ref().is_some_and(|m| m.streaming));
        self.bt = m;
        if was != now {
            log::info!("media: Bluetooth music {}", if now { "plays" } else { "stopped" });
            self.arb(ArbIn::Bluetooth(now));
        }
    }

    fn bt_send(&self, c: MusicCmd) {
        self.io.bt.send(c);
    }

    /// A transport command for the Bluetooth phone: a toggle by what it does now, a seek bar's position as a seek by.
    fn bt_cmd(&self, c: Cmd) {
        let playing = self.bt.as_ref().is_some_and(|m| m.streaming || m.status == "playing");
        let pos = self.bt.as_ref().map_or(0, |m| m.position_ms) as i64;
        let c = match c {
            Cmd::Toggle if playing => MusicCmd::Pause,
            Cmd::Toggle | Cmd::Play => MusicCmd::Play,
            Cmd::Pause => MusicCmd::Pause,
            Cmd::Next => MusicCmd::Next,
            Cmd::Prev => MusicCmd::Previous,
            Cmd::Stop => MusicCmd::Stop,
            Cmd::SeekBy(ms) => MusicCmd::SeekBy(ms),
            Cmd::Seek(ms) => MusicCmd::SeekBy(ms as i64 - pos),
            _ => return,
        };
        self.bt_send(c);
    }

    /// The position at the speaker (R151's clock), or a silent video's clock, else where the file was opened or
    /// sought to.
    fn position_ms(&self) -> u64 {
        let Some(p) = &self.playing else { return self.player.position_ms() };
        if let Some(w) = p.video.as_ref().and_then(|v| v.wall.as_ref()) {
            return w.get(Instant::now()).map_or(p.start_ms, |us| us / 1000);
        }
        match (p.first_us, self.io.clock.get()) {
            (Some(f), Some(c)) if (f..=p.next_us).contains(&c) => (c - p.offset_us) / 1000,
            (Some(f), _) => (f - p.offset_us) / 1000,
            (None, _) => p.start_ms,
        }
    }

    /// O-17: the output moved to another card (a USB DAC unplugged or plugged in, `OutShared::moved`): a track at a
    /// rate the card doesn't take, or resampled where the card takes the file's own, opens again from where it is, at
    /// the rate R150 gives for the new card. With a session up it is 48 kHz anyway (`rebuild_48k`). True if it did.
    fn follow_card(&mut self) -> bool {
        let shared = &self.io.shared;
        let moved = shared.moved.load(Relaxed);
        let Some(p) = self.playing.as_mut().filter(|p| p.moved != moved && p.format.is_some()) else { return false };
        p.moved = moved;
        let (native, out) = p.format.as_ref().map_or((0, 0), |f| (f.2, f.3));
        let want = device_rate(false, Some(native), &shared.takes.lock().unwrap_or_else(PoisonError::into_inner));
        if want == out || shared.session_up.load(Relaxed) {
            return false;
        }
        let (rel, sub) = (p.item.rel.clone(), p.video.as_ref().and_then(|v| v.embedded));
        let pos = self.position_ms();
        log::info!("media: the output moved to another card: {rel:?} goes on at {want} Hz from {pos} ms");
        if let Err(e) = self.reopen(pos, sub) {
            let fx = self.player.on_event(&PipeEvent::Error(e.0));
            self.apply(fx, false);
        }
        true
    }

    /// A phone connected while local music plays at another rate than 48 kHz: it goes on at 48 kHz from where it is
    /// (R150).
    fn rebuild_48k(&mut self) {
        self.io.shared.session_up.store(true, Relaxed);
        let Some(p) = &self.playing else { return };
        if p.rate.is_none_or(|r| r == 48_000) {
            return;
        }
        let (pos, sub) = (self.position_ms(), p.video.as_ref().and_then(|v| v.embedded));
        log::info!("media: a phone connected: local music goes on at 48 kHz from {pos} ms");
        self.io.audio.session_start();
        if let Err(e) = self.reopen(pos, sub) {
            let fx = self.player.on_event(&PipeEvent::Error(e.0));
            self.apply(fx, false);
        }
    }

    /// R157: on pause, track change, stop and seek, and every 10 s while playing. `local` says to resume at start:
    /// music, never a video (the car starting must not give a film the screen over Android Auto; a video keeps its
    /// own position for the next time it is played).
    fn save(&self) {
        let video = self.playing.as_ref().is_some_and(|p| p.video.is_some());
        let r = Resume { local: self.arb.owner() == Owner::Local && self.player.state() == State::Playing && !video, ..self.player.to_resume() };
        if let Err(e) = save_resume(&self.io.paths.resume, &r) {
            log::warn!("media: {}: {e}", self.io.paths.resume.display());
        }
    }

    /// The media screens' view: all of it after a change (a new library from the scan thread is one), else only the
    /// position, once a second.
    pub fn publish(&mut self) {
        if let Some(library) = self.scanner.as_ref().and_then(|s| s.built.try_iter().last()) {
            (self.library, self.dirty) = (Some(library), true);
        }
        let bt = self.bt.as_ref().filter(|_| self.arb.owner() == Owner::Bluetooth);
        let pos = bt.map_or_else(|| self.position_ms(), |m| m.position_ms);
        if !self.dirty {
            if self.shown_s != Some(pos / 1000) {
                self.shown_s = Some(pos / 1000);
                self.io.status.update(|v| v.now.iter_mut().for_each(|n| n.position_ms = pos));
            }
            return;
        }
        (self.dirty, self.shown_s) = (false, Some(pos / 1000));
        let (q, state) = (self.player.queue(), self.player.state());
        let phone = self.io.shared.session_up.load(Relaxed);
        let now = self.playing.as_ref().filter(|_| state != State::Stopped).map(|p| {
            let tag = |t: &Option<String>| t.as_deref().map(|t| display_name(OsStr::new(t.trim()))).filter(|t| !t.is_empty());
            let file = p.item.rel.file_name().map(display_name).unwrap_or_default();
            NowPlaying {
                // A video by its file's name: a container's title tag is often a release group's.
                title: if p.video.is_some() { file } else { tag(&p.tags.title).unwrap_or(file) },
                artist: tag(&p.tags.artist).unwrap_or_default(),
                album: tag(&p.tags.album).unwrap_or_default(),
                format: p.format.as_ref().map(|(c, b, n, o)| format_line(c, *b, *n, *o, phone)).unwrap_or_default(),
                position_ms: pos,
                duration_ms: self.player.duration_ms().unwrap_or(0),
                paused: state == State::Paused,
                shuffle: q.shuffle(),
                repeat: q.repeat(),
                art: None,
            }
        });
        let now = match bt {
            Some(m) => Some(bt_now(m, pos)),
            None => now,
        };
        self.start_over = self.player.start_over(Instant::now());
        let video = self.playing.as_ref().filter(|_| state != State::Stopped).and_then(|p| p.video.as_ref()).map(|v| {
            let name = |f: &PathBuf| f.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            VideoView {
                tracks: v.tracks.iter().map(track_label).collect(),
                track: v.track,
                subs: v.texts.iter().map(track_label).chain(v.files.iter().map(name)).collect(),
                sub: self.player.subtitle(),
                start_over: self.start_over,
            }
        });
        let view = MediaView {
            sources: self.sources.clone(),
            notes: self.notes.clone(),
            now,
            queue: q.in_order().cloned().collect(),
            current: q.pos(),
            bad: self.player.bad().items().cloned().collect(),
            video,
            error: self.error.as_ref().map(|(e, _)| e.clone()),
            library: self.library.clone(),
            playlists: self.playlists.clone(),
            videos: self.player.videos().to_vec(),
            recent: self.player.recent().to_vec(),
            bluetooth: self.bt.as_ref().map(|m| (m.name.clone(), bt_line(m))),
        };
        self.io.status.update(|v| *v = view);
    }
}

/// O-3: the transport commands Bluetooth music takes while it owns the music.
fn bt_transport(c: &Cmd) -> bool {
    matches!(c, Cmd::Toggle | Cmd::Play | Cmd::Pause | Cmd::Next | Cmd::Prev | Cmd::Stop | Cmd::Seek(_) | Cmd::SeekBy(_))
}

/// O-3: Now Playing for Bluetooth music: the phone's track (its name until a title comes), the format line naming the
/// phone, no art (AVRCP's cover art needs OBEX, which the image hasn't: the placeholder shows).
pub fn bt_now(m: &MusicView, pos: u64) -> NowPlaying {
    let title = if m.track.title.is_empty() { if m.app.is_empty() { "Bluetooth music".to_string() } else { m.app.clone() } } else { m.track.title.clone() };
    NowPlaying {
        title,
        artist: m.track.artist.clone(),
        album: m.track.album.clone(),
        format: format!("Bluetooth · {} · {}", m.name, m.format),
        position_ms: pos,
        duration_ms: m.track.duration_ms,
        paused: !m.streaming && m.status != "playing",
        shuffle: false,
        repeat: super::queue::Repeat::Off,
        art: None,
    }
}

/// The Media screen's Bluetooth tile's line: what plays, or why nothing does.
fn bt_line(m: &MusicView) -> String {
    match (m.streaming || m.status == "playing", m.track.title.as_str()) {
        (true, "") => "Playing".into(),
        (true, t) => format!("Playing: {t}"),
        (false, "") => "Connected for music · tap to play".into(),
        (false, t) => format!("Paused: {t}"),
    }
}
