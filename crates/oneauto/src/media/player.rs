// SPDX-License-Identifier: GPL-3.0-or-later
//! The player's state machine (pure): commands and pipeline events in, effects out for the media thread to carry out.
//! It writes the crash marker before each open and clears it at each clean close (R148), and saves on pause, track
//! change, stop and seek, and every 10 s while playing (R157). A video's position is kept per file, and it starts there
//! again (R157); its audio and subtitle tracks are chosen here, and carried out by the media thread (Task 18).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::browse::{Kind, kind_of};
use super::pipeline::PipeEvent;
use super::queue::{Prev, QItem, Queue, Repeat};
use super::resume::{BadFiles, Resume, VideoPos};

const SAVE_EVERY: Duration = Duration::from_secs(10);
/// R157: a video resumes only past its first 10 s and before its last 30 s.
const VIDEO_HEAD_MS: u64 = 10_000;
const VIDEO_TAIL_MS: u64 = 30_000;
/// "Start over" shows this long after a video resumed.
pub const START_OVER_FOR: Duration = Duration::from_secs(5);

/// R157's rule: a video stopped at `ms` of `duration_ms` starts there next time.
pub fn keep_video_position(ms: u64, duration_ms: Option<u64>) -> bool {
    ms > VIDEO_HEAD_MS && duration_ms.is_none_or(|d| ms.saturating_add(VIDEO_TAIL_MS) < d)
}

/// A video file, by its name (`browse::kind_of`).
pub fn is_video(item: &QItem) -> bool {
    item.rel.file_name().is_some_and(|n| kind_of(&n.to_string_lossy()) == Some(Kind::Video))
}

#[derive(Clone, Debug, PartialEq)]
pub enum Cmd {
    /// Resolved by the media thread, which lists the folder (`browse::list`) and sends `PlayItems`.
    PlayFolder { source: String, dir: PathBuf, start: Option<PathBuf> },
    /// The media thread's own (Task 23, R161): the media screens are open (the library's scan starts, once; the saved
    /// playlists are listed again); save the queue as the playlist of this name; play a saved playlist (read, then
    /// `PlayItems`); delete one.
    Library,
    SaveQueue(String),
    PlayPlaylist(String),
    DeletePlaylist(String),
    /// A tap: plays the `usize`th item, bad or not.
    PlayItems(Vec<QItem>, usize),
    Toggle,
    /// R159's `KEY_PLAY` and `KEY_PAUSE`: unlike `Toggle`, never the other way.
    Play,
    Pause,
    Next,
    Prev,
    Seek(u64),
    SeekBy(i64),
    Shuffle(bool),
    Repeat(Repeat),
    /// The `usize`th item in play order (`Queue::in_order`).
    Jump(usize),
    Stop,
    /// The playing file's `usize`th audio track (`PipeEvent::Tracks`' order): reopened at the position (Task 18).
    AudioTrack(usize),
    /// Subtitles: the `usize`th of the embedded text tracks then the external files (`PipeEvent::Subtitles`, then
    /// `subs::external_for`), or off.
    Subtitle(Option<usize>),
    /// O-3: the media thread's own: Bluetooth music from the phone (Media's Bluetooth tile): AVRCP's play.
    Bluetooth,
    /// f-radio (0.12 integration): the radio starts playing: the arbiter's newest source (`ArbIn::Radio`).
    Radio,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Open { item: QItem, start_ms: u64 },
    Play,
    Pause,
    Seek(u64),
    Close,
    /// Save `Player::to_resume` (with the maintainer) to `RESUME_PATH`.
    Save,
    /// Write the crash marker for this item (`write_crash_marker`), before its open.
    Mark(QItem),
    /// Clear the crash marker, after a clean close.
    Unmark,
    /// Open the current item again at `start_ms`, with `Player::audio_track` (R140: a track switch rebuilds).
    Reopen { start_ms: u64 },
    /// Show these subtitles (`Cmd::Subtitle`'s numbering): the media thread reopens for an embedded track, or loads a
    /// file's cues.
    Subtitle(Option<usize>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Stopped,
    Playing,
    Paused,
}

pub struct Player {
    queue: Queue,
    state: State,
    position_ms: u64,
    duration_ms: Option<u64>,
    bad: BadFiles,
    seed: u64,
    last_save: Option<Instant>,
    /// Files in a row that failed to open: a whole queue of them stops playback instead of looping.
    errors: usize,
    videos: Vec<VideoPos>,
    /// g-batch: the files played, the newest last, at most `MAX_RECENT`.
    recent: Vec<QItem>,
    /// The item opened, until its close: its video position is recorded then.
    opened: Option<QItem>,
    audio_track: Option<usize>,
    subtitle: Option<usize>,
    /// A video that started where it last stopped: that position, and when the first tick after came.
    resumed: Option<(u64, Option<Instant>)>,
}

impl Player {
    /// An empty queue; `seed` seeds the shuffles.
    pub fn new(bad: BadFiles, seed: u64) -> Player {
        Player::from_resume(Resume::default(), bad, seed)
    }

    /// The saved queue, stopped at its position; `resume_play` starts it.
    pub fn from_resume(r: Resume, bad: BadFiles, seed: u64) -> Player {
        let queue = Queue::restore(r.items, r.order, r.index, r.shuffle, r.repeat, seed);
        let position_ms = r.position_ms;
        let mut recent = r.recent;
        recent.drain(..recent.len().saturating_sub(super::resume::MAX_RECENT)); // the file is untrusted: no more than its cap
        Player { queue, state: State::Stopped, position_ms, duration_ms: None, bad, seed, last_save: None, errors: 0, videos: r.videos, recent, opened: None, audio_track: None, subtitle: None, resumed: None }
    }

    /// R157 at start: the current item at its position; a bad one is skipped to the next good one, from its start.
    pub fn resume_play(&mut self) -> Vec<Effect> {
        let Some(item) = self.queue.current().cloned() else { return vec![] };
        if !self.bad.has(&item) {
            return self.open(item, self.position_ms);
        }
        match self.queue.forward(Some(&self.bad)).cloned() {
            Some(next) => self.open(next, 0),
            None => vec![],
        }
    }

    /// What `Effect::Save` writes; the media thread sets `local` from the arbiter.
    pub fn to_resume(&self) -> Resume {
        let q = &self.queue;
        Resume {
            local: false,
            items: q.items().to_vec(),
            order: q.order().to_vec(),
            index: q.pos(),
            position_ms: self.position_ms,
            shuffle: q.shuffle(),
            repeat: q.repeat(),
            videos: self.videos.clone(),
            recent: self.recent.clone(),
        }
    }

    /// g-batch: the files played, the newest last (`Resume::recent`).
    pub fn recent(&self) -> &[QItem] {
        &self.recent
    }

    pub fn queue(&self) -> &Queue {
        &self.queue
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn position_ms(&self) -> u64 {
        self.position_ms
    }

    pub fn duration_ms(&self) -> Option<u64> {
        self.duration_ms
    }

    pub fn bad(&self) -> &BadFiles {
        &self.bad
    }

    /// The audio track to open with; None: the file's default (Task 18).
    pub fn audio_track(&self) -> Option<usize> {
        self.audio_track
    }

    pub fn subtitle(&self) -> Option<usize> {
        self.subtitle
    }

    /// Where videos were left part-way (R157), the newest last.
    pub fn videos(&self) -> &[VideoPos] {
        &self.videos
    }

    /// R157: offer "Start over" (a `Cmd::Seek(0)`): a video resumed, for 5 s from its first tick, until a seek.
    pub fn start_over(&self, now: Instant) -> bool {
        self.resumed.is_some_and(|(_, at)| at.is_none_or(|t| now.saturating_duration_since(t) < START_OVER_FOR))
    }

    /// Where a video stopped, as `to_resume` saves it, for the item open now.
    fn note_video(&mut self) {
        let Some(item) = self.opened.clone().filter(is_video) else { return };
        let mut r = Resume { videos: std::mem::take(&mut self.videos), ..Resume::default() };
        if keep_video_position(self.position_ms, self.duration_ms) {
            r.set_video(&item, self.position_ms);
        } else {
            r.videos.retain(|v| v.item != item);
        }
        self.videos = r.videos;
    }

    pub fn on_cmd(&mut self, c: Cmd) -> Vec<Effect> {
        match c {
            Cmd::PlayFolder { .. } | Cmd::Library | Cmd::SaveQueue(_) | Cmd::PlayPlaylist(_) | Cmd::DeletePlaylist(_) | Cmd::Bluetooth | Cmd::Radio => vec![],
            Cmd::AudioTrack(i) => {
                self.audio_track = Some(i);
                if self.state == State::Stopped { vec![] } else { vec![Effect::Reopen { start_ms: self.position_ms }] }
            }
            Cmd::Subtitle(s) => {
                self.subtitle = s;
                if self.state == State::Stopped { vec![] } else { vec![Effect::Subtitle(s)] }
            }
            Cmd::PlayItems(items, i) => {
                let (shuffle, repeat) = (self.queue.shuffle(), self.queue.repeat());
                self.seed = self.seed.wrapping_add(1);
                self.queue = Queue::new(items, i, self.seed);
                self.queue.set_repeat(repeat);
                self.queue.set_shuffle(shuffle);
                self.errors = 0;
                self.switch()
            }
            Cmd::Toggle if self.state == State::Playing => self.on_cmd(Cmd::Pause),
            Cmd::Toggle => self.on_cmd(Cmd::Play),
            Cmd::Play => match self.state {
                State::Playing => vec![],
                State::Paused => {
                    self.state = State::Playing;
                    vec![Effect::Play]
                }
                State::Stopped => self.queue.current().cloned().map_or(vec![], |i| self.open(i, self.position_ms)),
            },
            Cmd::Pause if self.state == State::Playing => {
                self.state = State::Paused;
                self.note_video();
                vec![Effect::Pause, Effect::Save]
            }
            Cmd::Pause => vec![],
            Cmd::Next if self.queue.advance(false, &self.bad).is_some() => self.switch(),
            Cmd::Next => self.end(),
            Cmd::Prev => match self.queue.prev(self.position_ms) {
                Prev::Restart => self.seek(0),
                Prev::Previous => self.switch(),
            },
            Cmd::Seek(ms) => self.seek(ms),
            Cmd::SeekBy(by) => self.seek(self.position_ms.saturating_add_signed(by)),
            Cmd::Shuffle(on) => {
                self.queue.set_shuffle(on);
                vec![Effect::Save]
            }
            Cmd::Repeat(r) => {
                self.queue.set_repeat(r);
                vec![Effect::Save]
            }
            Cmd::Jump(i) if i < self.queue.len() => {
                self.queue.jump(i);
                self.switch()
            }
            Cmd::Jump(_) => vec![],
            Cmd::Stop => {
                let mut e = self.close();
                e.push(Effect::Save);
                e
            }
        }
    }

    pub fn on_event(&mut self, e: &PipeEvent) -> Vec<Effect> {
        if self.state == State::Stopped {
            return vec![]; // from a pipeline closed since
        }
        match e {
            PipeEvent::Duration(ms) => {
                self.duration_ms = Some(*ms);
                vec![]
            }
            PipeEvent::Format { .. } => {
                self.errors = 0;
                vec![]
            }
            PipeEvent::Error(_) if self.errors + 1 >= self.queue.len() => {
                self.errors = 0;
                self.end()
            }
            PipeEvent::Eos | PipeEvent::Error(_) => {
                self.errors = if matches!(e, PipeEvent::Error(_)) { self.errors + 1 } else { 0 };
                if self.queue.advance(true, &self.bad).is_some() { self.switch() } else { self.end() }
            }
            PipeEvent::Tracks(_, playing) => {
                self.audio_track.get_or_insert(*playing);
                vec![]
            }
            PipeEvent::Tags(_) | PipeEvent::Subtitles(_) | PipeEvent::Video { .. } => vec![],
        }
    }

    /// The media thread's clock: the position while playing, and a save every 10 s of it.
    pub fn on_tick(&mut self, now: Instant, position_ms: u64) -> Vec<Effect> {
        if self.state != State::Playing {
            self.last_save = None;
            return vec![];
        }
        self.position_ms = position_ms;
        if let Some((_, at @ None)) = &mut self.resumed {
            *at = Some(now);
        }
        match self.last_save {
            Some(t) if now.saturating_duration_since(t) < SAVE_EVERY => vec![],
            Some(_) => {
                self.last_save = Some(now);
                self.note_video();
                vec![Effect::Save]
            }
            None => {
                self.last_save = Some(now);
                vec![]
            }
        }
    }

    /// The marker, then the open, and playing. A video opened from its start starts where it last stopped (R157);
    /// each file starts with its default tracks.
    fn open(&mut self, item: QItem, start_ms: u64) -> Vec<Effect> {
        let saved = self.videos.iter().find(|v| v.item == item).map(|v| v.ms).filter(|_| start_ms == 0 && is_video(&item));
        self.resumed = saved.map(|ms| (ms, None));
        let start_ms = saved.unwrap_or(start_ms);
        (self.state, self.position_ms, self.duration_ms) = (State::Playing, start_ms, None);
        (self.opened, self.audio_track, self.subtitle) = (Some(item.clone()), None, None);
        self.recent.retain(|r| *r != item);
        self.recent.push(item.clone());
        self.recent.drain(..self.recent.len().saturating_sub(super::resume::MAX_RECENT));
        vec![Effect::Mark(item.clone()), Effect::Open { item, start_ms }, Effect::Play]
    }

    fn close(&mut self) -> Vec<Effect> {
        if self.state != State::Stopped {
            self.note_video();
        }
        self.opened = None;
        let was = std::mem::replace(&mut self.state, State::Stopped);
        if was == State::Stopped { vec![] } else { vec![Effect::Close, Effect::Unmark] }
    }

    /// The queue's current item, from its start.
    fn switch(&mut self) -> Vec<Effect> {
        let mut e = self.close();
        if let Some(i) = self.queue.current().cloned() {
            e.extend(self.open(i, 0));
        }
        e.push(Effect::Save);
        e
    }

    /// The queue ran out: stopped, and the next play starts from the top.
    fn end(&mut self) -> Vec<Effect> {
        let mut e = self.close();
        self.queue.jump(0);
        self.position_ms = 0;
        e.push(Effect::Save);
        e
    }

    fn seek(&mut self, ms: u64) -> Vec<Effect> {
        let ms = self.duration_ms.map_or(ms, |d| ms.min(d));
        (self.position_ms, self.resumed) = (ms, None);
        if self.state == State::Stopped { vec![Effect::Save] } else { vec![Effect::Seek(ms), Effect::Save] }
    }
}
