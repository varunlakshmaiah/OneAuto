// SPDX-License-Identifier: GPL-3.0-or-later
//! The media pipeline (R140): `filesrc ! parsebin`, then per stream:
//! - the chosen audio stream: `decodebin ! audioconvert ! audioresample ! capsfilter ! appsink`, delivering S32LE
//!   interleaved stereo at the rate R150 picks, chosen when the decoder's raw pad appears, from its native rate;
//! - with `Opts::video`, the video stream: the decoder R152 picks (`vchoice`) into an appsink, as dmabufs from the
//!   Pi's blocks or I420 from software, for the display thread (`video_out`);
//! - the chosen embedded subtitle stream: a text appsink (R155);
//! - every other stream: a fakesink, so the demuxer runs.
//!
//! Each stream is linked as parsebin's pad for it comes; the default audio track is the one the demuxer's stream
//! collection flags SELECT, else the first. With a video, each decoding branch gets a queue: its own
//! thread, so a video waiting for its vblank never starves the audio. MP3 and AAC encoder delay and padding (§2.5) come
//! marked with `GstAudioClippingMeta` from the parser, and GstAudioDecoder trims them before our elements see a sample
//! (tests/media_audio.rs, mp3_gapless_sample_count). Tier 3: GStreamer starts with the first file played.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app::AppSink;

use super::subs::Cue;
use super::vchoice::{StreamInfo, VideoPath, not_supported, video_path};
use crate::audio::{LOCAL_RATES, device_rate};
use crate::video::decode::{self, DecodedFrame};
use crate::video::gop;
use crate::video::local::LocalFrames;

/// How long a file gets to reach PAUSED (preroll): a slow USB stick, a big MP4 index.
const PREROLL: Duration = Duration::from_secs(10);
/// With no stream collection to count against, the streams are all found once none has come for this long.
const SETTLE: Duration = Duration::from_millis(50);
/// Decoded buffers the appsink holds before the decoder waits for us.
const QUEUED: u32 = 8;
/// Decoded video frames the appsink holds: the clock pacer pulls them as it has room.
const VIDEO_QUEUED: u32 = 2;
/// Embedded cues held for the display thread; past it the oldest go (a subtitle stream never blocks the demuxer).
const TEXT_QUEUED: u32 = 1000;
/// A branch's queue: a file's audio and video may be this far apart in it. Bytes cap a hostile file's.
const QUEUE_TIME: u64 = 3_000_000_000;
const QUEUE_BYTES: u32 = 32 << 20;
/// R152: a software video decoder's threads (one core stays free) and their nice value.
const SOFT_THREADS: i32 = 3;
const SOFT_NICE: i32 = 5;

/// What the pipeline found in a file's tags.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tags {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
}

/// One audio or subtitle track of a file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrackInfo {
    pub codec: String,
    /// The ISO 639 code the file gives ("eng"), if any.
    pub language: Option<String>,
    /// Audio channels; 0 for subtitles.
    pub channels: u32,
}

/// Task 18's label: "ENG · AC-3 5.1", "AAC stereo", "FRA · SRT".
pub fn track_label(t: &TrackInfo) -> String {
    let lang: String = t.language.iter().flat_map(|l| l.chars()).filter(char::is_ascii_alphabetic).take(8).collect::<String>().to_uppercase();
    let lang = if lang.is_empty() || lang == "UND" { String::new() } else { format!("{lang} · ") };
    let channels = match t.channels {
        0 => String::new(),
        1 => " mono".into(),
        2 => " stereo".into(),
        6 => " 5.1".into(),
        8 => " 7.1".into(),
        n => format!(" {n} ch"),
    };
    format!("{lang}{}{channels}", t.codec)
}

/// What a pipeline reports, from its bus and its pads.
#[derive(Clone, Debug, PartialEq)]
pub enum PipeEvent {
    /// The audio stream: its codec, its own rate, depth and channels, and the rate it is delivered at (R150).
    Format { codec: String, native_rate: u32, bits: u32, channels: u32, out_rate: u32 },
    Tags(Tags),
    /// The file's length in ms.
    Duration(u64),
    /// Every sample and frame has been taken (`audio` and the video return nothing more).
    Eos,
    Error(String),
    /// The audio tracks, in the file's order (`Opts::audio_track` counts in it), and the one playing. Sent again when
    /// a track's language arrives late.
    Tracks(Vec<TrackInfo>, usize),
    /// The embedded subtitle tracks that are text (`Opts::subtitle` counts in them).
    Subtitles(Vec<TrackInfo>),
    /// The video stream, and the decoder R152 chose ("v4l2h264dec", "avdec_vp9").
    Video { info: StreamInfo, decoder: String },
}

/// R150's rule for a native rate, as `Opts` takes it.
type RateFor = Box<dyn Fn(u32) -> u32 + Send>;

pub struct Opts {
    /// The delivered rate for a native one: `device_rate` with the session flag and the device's rates (R150).
    pub out_rate_for: Box<dyn Fn(u32) -> u32 + Send>,
    /// Which audio stream, counting from 0; None: the one the file flags as default, else the first (Task 18).
    pub audio_track: Option<usize>,
    /// Decode the video stream too, for `video_out` (Phase 2).
    pub video: bool,
    /// Which embedded text subtitle stream goes to `video_out`'s cues; None: none.
    pub subtitle: Option<usize>,
    pub start_ms: u64,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct MediaError(pub String);

fn gst_err(e: impl std::fmt::Display) -> MediaError {
    MediaError(e.to_string())
}

/// What the streaming threads found, for `events` and `decoder`.
#[derive(Default)]
struct Found {
    events: Vec<PipeEvent>,
    codec: String,
    decoder: Option<String>,
    tags: Tags,
    /// A video stream is decoded.
    video: bool,
    /// parsebin's pads so far, the streams the demuxer's collection says there are, and when the last pad came.
    pads: usize,
    streams: Option<usize>,
    last_pad: Option<Instant>,
    /// Streams whose branch waits for their first buffer (the video).
    pending: usize,
    tracks: Vec<TrackInfo>,
    track: usize,
    texts: Vec<TrackInfo>,
    /// The video went to the HEVC block (R153): an open that fails is tried again in software.
    hw_hevc: bool,
}

/// The appsinks, made once parsebin has found the streams.
#[derive(Default)]
struct Sinks {
    audio: OnceLock<AppSink>,
    video: OnceLock<AppSink>,
    text: OnceLock<AppSink>,
}

pub struct Pipeline {
    pipeline: gst::Pipeline,
    sinks: Arc<Sinks>,
    found: Arc<Mutex<Found>>,
    eos: AtomicBool,
    video: bool,
}

/// The appsink's caps at `rate`.
pub fn audio_caps(rate: u32) -> String {
    format!("audio/x-raw,format=S32LE,layout=interleaved,channels=2,rate={rate}")
}

/// A short name for a parsed stream's caps, for the format line.
fn codec_name(caps: &gst::CapsRef) -> String {
    let Some(s) = caps.structure(0) else { return "?".into() };
    let int = |f: &str| s.get::<i32>(f).ok();
    match s.name().as_str() {
        "audio/mpeg" if int("mpegversion") == Some(1) => format!("MP{}", int("layer").unwrap_or(3)),
        "audio/mpeg" => "AAC".into(),
        "audio/x-flac" => "FLAC".into(),
        "audio/x-alac" => "ALAC".into(),
        "audio/x-raw" => "PCM".into(),
        "audio/x-vorbis" => "Vorbis".into(),
        "audio/x-opus" => "Opus".into(),
        "audio/x-wma" => format!("WMA{}", int("wmaversion").map_or(String::new(), |v| format!(" v{v}"))),
        "audio/x-ac3" => "AC-3".into(),
        "audio/x-eac3" => "E-AC-3".into(),
        "audio/x-dts" => "DTS".into(),
        "audio/x-ffmpeg-parsed-ape" | "audio/x-ape" => "APE".into(),
        "text/x-raw" => "SRT".into(),
        "application/x-ssa" => "SSA".into(),
        "application/x-ass" => "ASS".into(),
        other => other.trim_start_matches("audio/").trim_start_matches("x-").to_uppercase(),
    }
}

/// A raw audio pad's rate, channels and depth (`S24_32LE` is 24 bits), once its caps are fixed. Read by hand rather
/// than with gstreamer-audio's `AudioInfo`, so OneAuto doesn't link libgstaudio and libgsttag, which the loader would
/// map at every start, before the first frame (G1).
fn raw_format(caps: &gst::CapsRef) -> Option<(u32, u32, u32)> {
    let s = caps.structure(0)?;
    let int = |f: &str| s.get::<i32>(f).ok().and_then(|v| u32::try_from(v).ok());
    let format = s.get::<&str>("format").ok()?;
    let bits = format.get(1..)?.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()?;
    Some((int("rate")?, int("channels")?, bits))
}

/// A video stream's caps as R152 reads them.
pub fn stream_info(caps: &gst::CapsRef) -> StreamInfo {
    let Some(s) = caps.structure(0) else { return StreamInfo::default() };
    let int = |f: &str| s.get::<i32>(f).ok();
    let text = |f: &str| s.get::<&str>(f).ok().map(str::to_string);
    let codec = match s.name().as_str() {
        "video/x-h264" => "h264",
        "video/x-h265" => "hevc",
        "video/mpeg" => match int("mpegversion") {
            Some(4) => "mpeg4",
            Some(1) => "mpeg1",
            _ => "mpeg2",
        },
        "video/x-divx" if int("divxversion") == Some(3) => "msmpeg4v3",
        "video/x-divx" | "video/x-xvid" => "mpeg4",
        "video/x-msmpeg" => match int("msmpegversion") {
            Some(41) => "msmpeg4v1",
            Some(42) => "msmpeg4v2",
            _ => "msmpeg4v3",
        },
        "video/x-wmv" => match (int("wmvversion"), s.get::<&str>("format").ok()) {
            (Some(3), Some("WVC1")) => "vc1",
            (Some(1), _) => "wmv1",
            (Some(2), _) => "wmv2",
            _ => "wmv3",
        },
        "video/x-vp8" => "vp8",
        "video/x-vp9" => "vp9",
        "video/x-av1" => "av1",
        "video/x-theora" => "theora",
        "video/x-h263" => "h263",
        "video/x-flash-video" => "flv1",
        "video/x-vp6-flash" => "vp6f",
        other => other.trim_start_matches("video/x-"),
    };
    let profile = text("profile");
    let depth = s.get::<u32>("bit-depth-luma").ok().or_else(|| s.get::<i32>("bit-depth-luma").ok().and_then(|v| u32::try_from(v).ok()));
    let by_profile = profile.as_deref().map_or(8, |p| if p.contains("12") { 12 } else if p.contains("10") { 10 } else { 8 });
    let bits = depth.map_or(by_profile, |d| d.min(255) as u8);
    let dim = |f: &str| int(f).and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
    let frac = |f: &str, default| s.get::<gst::Fraction>(f).map_or(default, |f| (f.numer(), f.denom()));
    StreamInfo { codec: codec.into(), profile, chroma: text("chroma-format"), bits, w: dim("width"), h: dim("height"), fps: frac("framerate", (0, 1)), par: frac("pixel-aspect-ratio", (1, 1)) }
}

fn lock(f: &Mutex<Found>) -> std::sync::MutexGuard<'_, Found> {
    f.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Every `init` call: the media thread's tests check that none comes before the first frame (R158, G1).
pub static GST_INITS: AtomicUsize = AtomicUsize::new(0);

/// `gst::init`, counted. The first in a process loads the registry; local music makes it at its first play. R111: as
/// the video decoder's, past anything but a regular file at `GST_REGISTRY` (`clear_registry`).
pub fn init() -> Result<(), MediaError> {
    GST_INITS.fetch_add(1, Relaxed);
    crate::video::decode::clear_registry();
    gst::init().map_err(gst_err)
}

/// R153: the HEVC block failed once in this run (to start, or mid-file): HEVC decodes in software from then on.
static HEVC_HW_OFF: AtomicBool = AtomicBool::new(false);

/// R153: HEVC on the HEVC block is off for the rest of this run, with one line saying why. A broken HEVC path costs
/// only HEVC files their hardware decoder; H.264 and Android Auto never use it.
pub fn hevc_hw_failed(why: &str) {
    if !HEVC_HW_OFF.swap(true, Relaxed) {
        log::warn!("video: the HEVC block failed ({why}); HEVC plays in software from now on");
    }
}

/// R153: `v4l2slh265dec` is there to use. GStreamer reads its registry at the first `gst::init`, Android Auto's
/// decoder's at the first frame, before oneauto-modules loads rpi-hevc-dec, so v4l2codecs found no HEVC device then;
/// the first HEVC video rescans the registry once (v4l2codecs depends on /dev/media*, which has changed). Tier 3.
fn hevc_hw() -> bool {
    static RESCAN: std::sync::Once = std::sync::Once::new();
    if HEVC_HW_OFF.load(Relaxed) {
        return false;
    }
    let found = || gst::ElementFactory::find("v4l2slh265dec").is_some();
    if !found() {
        RESCAN.call_once(|| {
            if let Err(e) = gst::Registry::update() {
                log::warn!("video: rescanning GStreamer's plugins for the HEVC block: {e}");
            }
        });
    }
    found() || {
        log::info!("video: no HEVC block decoder (v4l2slh265dec not registered: rpi-hevc-dec not loaded?); HEVC in software");
        false
    }
}

fn make(name: &str) -> Result<gst::Element, MediaError> {
    gst::ElementFactory::make(name).build().map_err(|_| MediaError(format!("no {name} element (GStreamer plugin missing)")))
}

/// A decoding branch's queue: its own streaming thread.
fn queue() -> Result<gst::Element, MediaError> {
    gst::ElementFactory::make("queue")
        .property("max-size-buffers", 0u32)
        .property("max-size-bytes", QUEUE_BYTES)
        .property("max-size-time", QUEUE_TIME)
        .build()
        .map_err(gst_err)
}

/// A pad's stream type and caps: its own if it has them yet (a parser's come with its first buffer), else the
/// demuxer's for its stream, else what it could take.
fn kind(pad: &gst::Pad) -> (String, gst::Caps) {
    let caps = pad.current_caps().or_else(|| pad.stream().and_then(|s| s.caps())).unwrap_or_else(|| pad.query_caps(None));
    (caps.structure(0).map_or_else(String::new, |s| s.name().to_string()), caps)
}

fn is_text(name: &str) -> bool {
    matches!(name, "text/x-raw" | "application/x-ssa" | "application/x-ass")
}

/// The ISO 639 code a pad's stream gives, from its stream object or its tags so far.
fn language(pad: &gst::Pad) -> Option<String> {
    let from = |t: &gst::TagListRef| t.get::<gst::tags::LanguageCode>().map(|v| v.get().to_string());
    let stream = pad.stream().and_then(|s| s.tags()).and_then(|t| from(&t));
    stream.or_else(|| pad.sticky_event::<gst::event::Tag>(0).and_then(|e| from(e.tag())))
}

/// Links `pad` into a fakesink, so its stream flows and ends without being decoded. Its buffers are dropped at the
/// pad: a sink, even one not async, waits on its first buffer while PAUSED, and with one demuxer thread for every
/// stream that would hold the played ones' prerolls up.
fn discard(pipeline: &gst::Pipeline, pad: &gst::Pad) {
    pad.add_probe(gst::PadProbeType::BUFFER | gst::PadProbeType::BUFFER_LIST, |_, _| gst::PadProbeReturn::Drop);
    let Ok(fake) = gst::ElementFactory::make("fakesink").property("sync", false).property("async", false).build() else { return };
    if pipeline.add(&fake).is_ok() && fake.sync_state_with_parent().is_ok() {
        let _ = pad.link(&fake.static_pad("sink").expect("fakesink has a sink"));
    }
}

/// Adds `chain` to `pipeline`, links it in order and after `pad`, and starts it.
fn branch(pipeline: &gst::Pipeline, pad: &gst::Pad, chain: &[gst::Element]) -> Result<(), MediaError> {
    pipeline.add_many(chain).map_err(gst_err)?;
    gst::Element::link_many(chain).map_err(gst_err)?;
    for e in chain.iter().rev() {
        e.sync_state_with_parent().map_err(gst_err)?;
    }
    pad.link(&chain[0].static_pad("sink").expect("a branch starts with a sink pad")).map_err(gst_err)?;
    Ok(())
}

impl Pipeline {
    /// Opens `path` and prerolls it (PAUSED, at `start_ms`); `play` starts it. An unreadable file, one with no stream
    /// to play, or one no decoder takes is an error here or, later, a `PipeEvent::Error`.
    pub fn open(path: &Path, opts: Opts) -> Result<Pipeline, MediaError> {
        init()?;
        let Opts { out_rate_for, audio_track, video, subtitle, start_ms } = opts;
        let want = Arc::new(Want { audio: audio_track, video, subtitle, out_rate_for: Mutex::new(out_rate_for).into() });
        match Self::build(path, &want, start_ms) {
            // R153: the HEVC block did not start: software from now on, and this file again.
            Err((e, true)) => {
                hevc_hw_failed(&e.0);
                Self::build(path, &want, start_ms).map_err(|(e, _)| e)
            }
            r => r.map_err(|(e, _)| e),
        }
    }

    /// `open`'s pipeline; an error says whether the video had gone to the HEVC block.
    fn build(path: &Path, want: &Arc<Want>, start_ms: u64) -> Result<Pipeline, (MediaError, bool)> {
        let (found, sinks) = (Arc::new(Mutex::new(Found::default())), Arc::new(Sinks::default()));
        let p = Pipeline { pipeline: gst::Pipeline::new(), sinks, found, eos: AtomicBool::new(false), video: want.video };
        p.start(path, want, start_ms).map_err(|e| (e, lock(&p.found).hw_hevc))?;
        Ok(p)
    }

    fn start(&self, path: &Path, want: &Arc<Want>, start_ms: u64) -> Result<(), MediaError> {
        let (pipeline, video) = (&self.pipeline, want.video);
        let src = gst::ElementFactory::make("filesrc").property("location", path).build().map_err(gst_err)?;
        let parse = make("parsebin")?;
        pipeline.add_many([&src, &parse]).map_err(gst_err)?;
        src.link(&parse).map_err(gst_err)?;

        // Each stream is linked as its pad comes (parsebin lets its data through at once, and 1.26's has no
        // no-more-pads): to its branch if it is played, else to a fakesink. An error here ends the open.
        let (weak, f, s, w) = (pipeline.downgrade(), self.found.clone(), self.sinks.clone(), want.clone());
        parse.connect_pad_added(move |parse, pad| {
            let Some(pipeline) = weak.upgrade() else { return };
            if let Err(e) = link_pad(&pipeline, pad, &f, &s, &w) {
                gst::element_error!(parse, gst::StreamError::Format, ("{}", e.0)); // the reason as the message (R115)
            }
        });

        self.preroll()?;
        if !self.has_audio() && !self.has_video() {
            return Err(MediaError(if video { "no audio or video stream" } else { "no audio stream" }.into()));
        }
        if start_ms > 0 {
            self.seek(start_ms);
            self.wait()?;
        }
        if let Some(d) = self.pipeline.query_duration::<gst::ClockTime>() {
            lock(&self.found).events.push(PipeEvent::Duration(d.mseconds()));
        }
        Ok(())
    }

    /// PAUSED, waited for; a failure comes back with the bus's error. The sinks are made as parsebin finds the
    /// streams, and a pipeline with none reaches PAUSED at once (1.26's parsebin has no no-more-pads either), so the
    /// streams are waited for: all the demuxer's collection names, or until none has come for `SETTLE`.
    fn preroll(&self) -> Result<(), MediaError> {
        if self.pipeline.set_state(gst::State::Paused).is_err() {
            return Err(self.bus_error().unwrap_or_else(|| MediaError("the pipeline refused to start".into())));
        }
        let deadline = Instant::now() + PREROLL;
        loop {
            let found = {
                let f = lock(&self.found);
                f.pending == 0 && f.last_pad.is_some_and(|t| t.elapsed() >= SETTLE || f.streams.is_some_and(|n| f.pads >= n))
            };
            if found {
                break;
            }
            if let Some(e) = self.bus_error() {
                return Err(e);
            }
            if Instant::now() > deadline {
                return Err(MediaError(format!("no streams found within {PREROLL:?}")));
            }
            // shortcut: a 5 ms poll while a file opens, once per file; a condvar if opening ever shows in a profile.
            std::thread::sleep(Duration::from_millis(5));
        }
        self.wait()
    }

    fn wait(&self) -> Result<(), MediaError> {
        let (got, _, _) = self.pipeline.state(gst::ClockTime::from_nseconds(PREROLL.as_nanos() as u64));
        match got {
            Ok(gst::StateChangeSuccess::Async) => Err(MediaError(format!("did not preroll within {PREROLL:?}"))),
            Ok(_) => self.bus_error().map_or(Ok(()), Err),
            Err(_) => Err(self.bus_error().unwrap_or_else(|| MediaError("the pipeline failed".into()))),
        }
    }

    /// The first error on the bus, if any; other messages stay for `events`.
    fn bus_error(&self) -> Option<MediaError> {
        let m = self.pipeline.bus()?.pop_filtered(&[gst::MessageType::Error])?;
        let gst::MessageView::Error(e) = m.view() else { return None };
        Some(MediaError(error_text(e)))
    }

    pub fn play(&self) {
        let _ = self.pipeline.set_state(gst::State::Playing);
    }

    pub fn pause(&self) {
        let _ = self.pipeline.set_state(gst::State::Paused);
    }

    /// A flushing, accurate seek: the samples and frames after it start at the new position. A video is decoded from
    /// the key frame before it, and the decoder drops the frames up to it (O-13: a key-unit seek, Task 18's, took the
    /// maintainer's clips, one key frame in 8 s, back to their start at every touch on the seek bar).
    pub fn seek(&self, ms: u64) {
        self.eos.store(false, Relaxed);
        if let Err(e) = self.pipeline.seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE, gst::ClockTime::from_mseconds(ms)) {
            log::warn!("media: seek to {ms} ms: {e}");
        }
    }

    /// The file has an audio stream that plays (else a video runs on its own clock, R151).
    pub fn has_audio(&self) -> bool {
        self.sinks.audio.get().is_some()
    }

    /// A video stream is decoded.
    pub fn has_video(&self) -> bool {
        self.sinks.video.get().is_some()
    }

    /// The next decoded samples (interleaved stereo S32 at the delivered rate) and the first one's pts, waiting up to
    /// `timeout`.
    pub fn audio(&self, timeout: Duration) -> Option<(u64, Vec<i32>)> {
        let Some(sink) = self.sinks.audio.get() else {
            std::thread::sleep(timeout);
            return None;
        };
        let sample = sink.try_pull_sample(gst::ClockTime::from_nseconds(timeout.as_nanos().min(u128::from(u64::MAX - 1)) as u64))?;
        let Some(buffer) = sample.buffer() else { return Some((0, vec![])) };
        let pts_us = buffer.pts().map_or(0, |t| t.useconds());
        let Ok(map) = buffer.map_readable() else { return Some((pts_us, vec![])) };
        Some((pts_us, map.as_chunks::<4>().0.iter().map(|b| i32::from_le_bytes(*b)).collect()))
    }

    /// The video's frames and embedded cues, for the display thread; None without a video stream.
    pub fn video_out(&self) -> Option<VideoOut> {
        Some(VideoOut { video: self.sinks.video.get()?.clone(), text: self.sinks.text.get().cloned() })
    }

    /// The next decoded frame, if one is ready (the display thread pulls through `video_out`).
    pub fn video(&self) -> Option<MediaFrame> {
        self.video_out()?.frame()
    }

    /// The next embedded cue, if one came.
    pub fn text(&self) -> Option<Cue> {
        self.video_out()?.cue()
    }

    /// What happened since the last call: the format, tags, the duration, the tracks, errors, and the end once every
    /// sample has been taken.
    pub fn events(&self) -> Vec<PipeEvent> {
        let mut out = std::mem::take(&mut lock(&self.found).events);
        while let Some(m) = self.pipeline.bus().and_then(|b| b.pop()) {
            match m.view() {
                gst::MessageView::Error(e) => out.push(PipeEvent::Error(error_text(e))),
                gst::MessageView::Tag(t) => {
                    let tags = t.tags();
                    let mut found = lock(&self.found);
                    let pick = |new: Option<String>, old: &Option<String>| new.or_else(|| old.clone());
                    let new = Tags {
                        title: pick(tags.get::<gst::tags::Title>().map(|v| v.get().to_owned()), &found.tags.title),
                        artist: pick(tags.get::<gst::tags::Artist>().map(|v| v.get().to_owned()), &found.tags.artist),
                        album: pick(tags.get::<gst::tags::Album>().map(|v| v.get().to_owned()), &found.tags.album),
                    };
                    if new != found.tags {
                        found.tags = new.clone();
                        out.push(PipeEvent::Tags(new));
                    }
                }
                gst::MessageView::DurationChanged(_) => {
                    if let Some(d) = self.pipeline.query_duration::<gst::ClockTime>() {
                        out.push(PipeEvent::Duration(d.mseconds()));
                    }
                }
                _ => {}
            }
        }
        // The bus's EOS comes once the appsinks have their last buffers queued; this one once they have been taken.
        let ended = [&self.sinks.audio, &self.sinks.video].iter().filter_map(|s| s.get()).all(|s| s.is_eos());
        let any = self.has_audio() || self.has_video();
        if any && ended && !self.eos.swap(true, Relaxed) {
            out.push(PipeEvent::Eos);
        }
        out
    }

    /// The audio decoder element's name (`avdec_flac`), once the stream is decoding.
    pub fn decoder(&self) -> Option<String> {
        lock(&self.found).decoder.clone()
    }

    /// Opened with `Opts::video`: frames are wanted.
    pub fn wants_video(&self) -> bool {
        self.video
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// What `open` asked for, for `link_streams`.
struct Want {
    audio: Option<usize>,
    video: bool,
    subtitle: Option<usize>,
    out_rate_for: Arc<Mutex<RateFor>>,
}

/// The default audio track: the first of the file's audio streams it flags SELECT (the demuxer's stream collection,
/// which reaches each pad), else none.
fn flagged_audio(pad: &gst::Pad) -> Option<usize> {
    let ev = pad.sticky_event::<gst::event::StreamCollection>(0)?;
    let audio = ev.stream_collection().iter().filter(|s| s.stream_type().contains(gst::StreamType::AUDIO)).collect::<Vec<_>>();
    audio.iter().position(|s| s.stream_flags().contains(gst::StreamFlags::SELECT))
}

/// One of parsebin's streams into its branch (see the module's comment), or a fakesink.
fn link_pad(pipeline: &gst::Pipeline, pad: &gst::Pad, found: &Arc<Mutex<Found>>, sinks: &Arc<Sinks>, want: &Want) -> Result<(), MediaError> {
    let (name, caps) = kind(pad);
    let result = link_stream(pipeline, pad, &name, &caps, found, sinks, want);
    let mut f = lock(found);
    f.pads += 1;
    f.last_pad = Some(Instant::now());
    if f.streams.is_none() {
        f.streams = pad.sticky_event::<gst::event::StreamCollection>(0).map(|e| e.stream_collection().len());
    }
    result
}

fn link_stream(pipeline: &gst::Pipeline, pad: &gst::Pad, name: &str, caps: &gst::Caps, found: &Arc<Mutex<Found>>, sinks: &Arc<Sinks>, want: &Want) -> Result<(), MediaError> {
    let info = |p: &gst::Pad| {
        let channels = caps.structure(0).and_then(|s| s.get::<i32>("channels").ok()).map_or(0, |c| c.max(0) as u32);
        TrackInfo { codec: codec_name(caps), language: language(p), channels }
    };
    if name.starts_with("audio/") {
        let target = want.audio.or_else(|| flagged_audio(pad)).unwrap_or(0);
        let played = {
            let mut f = lock(found);
            let i = f.tracks.len();
            f.tracks.push(info(pad));
            if i == target {
                f.track = i;
            }
            let (tracks, track) = (f.tracks.clone(), f.track);
            f.events.push(PipeEvent::Tracks(tracks, track));
            i == target
        };
        language_updates(pad, found, lock(found).tracks.len() - 1);
        if played {
            return audio_branch(pipeline, pad, want.video, found, sinks, want);
        }
        discard(pipeline, pad);
        return Ok(());
    }
    if is_text(name) {
        // A subtitle track by the demuxer's caps: parsebin may have parsed ASS into plain text already.
        let codec = pad.stream().and_then(|s| s.caps()).map_or_else(|| codec_name(caps), |c| codec_name(&c));
        let played = {
            let mut f = lock(found);
            let i = f.texts.len();
            f.texts.push(TrackInfo { codec, channels: 0, ..info(pad) });
            let texts = f.texts.clone();
            f.events.push(PipeEvent::Subtitles(texts));
            want.subtitle == Some(i)
        };
        if !played {
            discard(pipeline, pad);
            return Ok(());
        }
        let sink = AppSink::builder().sync(false).max_buffers(TEXT_QUEUED).drop(true).enable_last_sample(false).build();
        sink.set_property("async", false); // sparse: a cue may be minutes away, and must not hold up the preroll
        // A queue of its own, unlimited but by bytes: in PAUSED the sink waits on its first cue, which must not hold
        // the demuxer's thread before the picture's preroll.
        let queue = gst::ElementFactory::make("queue")
            .property("max-size-buffers", 0u32)
            .property("max-size-time", 0u64)
            .property("max-size-bytes", 1u32 << 20)
            .build()
            .map_err(gst_err)?;
        branch(pipeline, pad, &[queue, sink.clone().upcast()])?;
        let _ = sinks.text.set(sink);
        return Ok(());
    }
    // R152 needs the parser's caps (profile, depth, size), which come just before its first buffer: the choice is
    // made there, the stream held meanwhile.
    if name.starts_with("video/") && want.video && !std::mem::replace(&mut lock(found).video, true) {
        lock(found).pending += 1;
        let (weak, f, s) = (pipeline.downgrade(), found.clone(), sinks.clone());
        pad.add_probe(gst::PadProbeType::BLOCK | gst::PadProbeType::BUFFER | gst::PadProbeType::BUFFER_LIST, move |pad, _| {
            if let Some(pipeline) = weak.upgrade()
                && let Err(e) = choose_video(&pipeline, pad, &f, &s)
            {
                if let Some(parse) = pad.parent_element() {
                    gst::element_error!(parse, gst::StreamError::CodecNotFound, ("{}", e.0)); // the reason as the message (R115)
                }
                discard(&pipeline, pad);
            }
            lock(&f).pending -= 1;
            gst::PadProbeReturn::Remove
        });
        return Ok(());
    }
    discard(pipeline, pad);
    Ok(())
}

/// The video stream's decoder, by R152 on its parser's caps, and its branch.
fn choose_video(pipeline: &gst::Pipeline, pad: &gst::Pad, found: &Arc<Mutex<Found>>, sinks: &Arc<Sinks>) -> Result<(), MediaError> {
    let info = stream_info(&kind(pad).1);
    let hevc_hw = info.codec == "hevc" && hevc_hw();
    let mut path = video_path(&info, hevc_hw).map_err(MediaError)?;
    lock(found).hw_hevc = path == VideoPath::HwHevc;
    if path == VideoPath::HwH264 && gst::ElementFactory::find("v4l2h264dec").is_none() {
        path = VideoPath::Soft("avdec_h264"); // no H.264 block (CI, QEMU)
    }
    // A software decoder the image lacks says so as R115's own do, not as a missing plugin.
    if let VideoPath::Soft(element) = path
        && gst::ElementFactory::find(element).is_none()
    {
        return Err(MediaError(not_supported(&info.codec)));
    }
    let decoder = video_branch(pipeline, pad, &path, sinks)?;
    log::info!("video: decoder {decoder} for {} {}x{} {:?}", info.codec, info.w, info.h, info.profile);
    lock(found).events.push(PipeEvent::Video { info, decoder });
    Ok(())
}

/// A language that comes in a tag event after the pad: the tracks again, with it.
fn language_updates(pad: &gst::Pad, found: &Arc<Mutex<Found>>, i: usize) {
    let f = found.clone();
    pad.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, probe| {
        let Some(gst::EventView::Tag(t)) = probe.event().map(|e| e.view()) else { return gst::PadProbeReturn::Ok };
        let Some(lang) = t.tag().get::<gst::tags::LanguageCode>().map(|v| v.get().to_string()) else { return gst::PadProbeReturn::Ok };
        let mut f = lock(&f);
        if f.tracks.get(i).is_some_and(|t| t.language.is_none()) {
            f.tracks[i].language = Some(lang);
            let (tracks, track) = (f.tracks.clone(), f.track);
            f.events.push(PipeEvent::Tracks(tracks, track));
        }
        gst::PadProbeReturn::Ok
    });
}

/// The chosen audio stream into decodebin; its raw pad's rate decides the delivered one (R150), set before any
/// sample flows. With a video, a queue first.
fn audio_branch(pipeline: &gst::Pipeline, pad: &gst::Pad, queued: bool, found: &Arc<Mutex<Found>>, sinks: &Arc<Sinks>, want: &Want) -> Result<(), MediaError> {
    let (decode, convert, resample, filter) = (make("decodebin")?, make("audioconvert")?, make("audioresample")?, make("capsfilter")?);
    // Bit-perfect: no dither and no noise shaping, so S16 or S24 to S32 is a shift. More than 2 channels downmix.
    convert.set_property_from_str("dithering", "none");
    convert.set_property_from_str("noise-shaping", "none");
    let sink = AppSink::builder().sync(false).max_buffers(QUEUED).drop(false).enable_last_sample(false).build();
    let tail = [convert.clone(), resample, filter.clone(), sink.clone().upcast()];
    pipeline.add_many(&tail).map_err(gst_err)?;
    gst::Element::link_many(&tail).map_err(gst_err)?;
    tail.iter().rev().try_for_each(|e| e.sync_state_with_parent().map(|_| ())).map_err(gst_err)?;
    lock(found).codec = codec_name(&kind(pad).1);
    let (f, conv_sink, out_rate_for) = (found.clone(), convert.static_pad("sink").expect("audioconvert has a sink"), want.out_rate_for.clone());
    let decode_bin = decode.clone().downcast::<gst::Bin>().expect("decodebin is a bin");
    decode.connect_pad_added(move |_, pad| {
        let caps = pad.current_caps().unwrap_or_else(|| pad.query_caps(None));
        let Some((rate, channels, bits)) = raw_format(&caps) else { return };
        let out = (out_rate_for.lock().unwrap_or_else(PoisonError::into_inner))(rate);
        let caps: gst::Caps = audio_caps(out).parse().expect("audio_caps parses");
        filter.set_property("caps", caps);
        let decoder = decode_bin.iterate_recurse().into_iter().flatten().find_map(|e| {
            let factory = e.factory()?;
            factory.metadata("klass").is_some_and(|k| k.contains("Decoder")).then(|| factory.name().to_string())
        });
        {
            let mut found = lock(&f);
            found.decoder = decoder;
            let codec = found.codec.clone();
            found.events.push(PipeEvent::Format { codec, native_rate: rate, bits, channels, out_rate: out });
        }
        if let Err(e) = pad.link(&conv_sink) {
            log::warn!("media: linking the decoder: {e:?}");
        }
    });
    let head: Vec<gst::Element> = if queued { vec![queue()?, decode] } else { vec![decode] };
    branch(pipeline, pad, &head)?;
    let _ = sinks.audio.set(sink);
    Ok(())
}

/// The video stream into R152's decoder and an appsink; returns the decoder's name.
fn video_branch(pipeline: &gst::Pipeline, pad: &gst::Pad, path: &VideoPath, sinks: &Arc<Sinks>) -> Result<String, MediaError> {
    let sink = AppSink::builder().sync(false).max_buffers(VIDEO_QUEUED).drop(false).enable_last_sample(false).build();
    let caps = |c: &str| -> Result<gst::Element, MediaError> {
        let caps: gst::Caps = c.parse().map_err(gst_err)?;
        gst::ElementFactory::make("capsfilter").property("caps", caps).build().map_err(gst_err)
    };
    let (chain, decoder) = match path {
        // The Android Auto path's pieces (spec 7.3): dmabufs straight to the KMS plane.
        VideoPath::HwH264 => {
            let parse = gst::ElementFactory::make("h264parse").property("config-interval", -1i32).build().map_err(gst_err)?;
            let dec = make("v4l2h264dec")?;
            dec.set_property_from_str("capture-io-mode", "dmabuf"); // as decode::V4L2
            decode::fit_parser_caps(&parse);
            clamp_level(&parse);
            decode::answer_allocation(&dec);
            (vec![queue()?, parse, dec, caps(decode::NV12_CAPS)?], "v4l2h264dec")
        }
        // R153: NV12 in SAND128 columns, as DMA_DRM only.
        VideoPath::HwHevc => {
            let dec = make("v4l2slh265dec")?;
            decode::answer_allocation(&dec);
            (vec![queue()?, make("h265parse")?, dec, caps("video/x-raw(memory:DMABuf),format=DMA_DRM")?], "v4l2slh265dec")
        }
        VideoPath::Soft(element) => {
            let dec = make(element)?;
            if dec.find_property("max-threads").is_some() {
                dec.set_property("max-threads", SOFT_THREADS);
            }
            nice_streaming_thread(&dec);
            (vec![queue()?, dec, make("videoconvert")?, caps("video/x-raw,format=I420")?], *element)
        }
    };
    let mut chain = chain;
    chain.push(sink.clone().upcast());
    branch(pipeline, pad, &chain)?;
    let _ = sinks.video.set(sink);
    Ok(decoder.to_string())
}

/// The H.264 block takes level 4.2 at most (`gop::MAX_LEVEL`, as Android Auto's streams): each SPS the parser puts out
/// is clamped, as `Decoder::push` does.
fn clamp_level(parse: &gst::Element) {
    let src = parse.static_pad("src").expect("a parser has a src pad");
    src.add_probe(gst::PadProbeType::BUFFER, |_, info| {
        let Some(gst::PadProbeData::Buffer(buffer)) = info.data.as_mut() else { return gst::PadProbeReturn::Ok };
        let clamped = buffer.map_readable().ok().and_then(|m| gop::clamp_sps_level(&m));
        if let Some((au, _)) = clamped {
            let mut new = gst::Buffer::from_slice(au);
            let b = new.get_mut().expect("a new buffer is writable");
            b.set_pts(buffer.pts());
            b.set_dts(buffer.dts());
            b.set_duration(buffer.duration());
            b.set_flags(buffer.flags());
            *buffer = new;
        }
        gst::PadProbeReturn::Ok
    });
}

/// R152: a software decoder's streaming thread at nice 5, set before its codec opens (the caps event), so FFmpeg's
/// own threads, made then, inherit it.
fn nice_streaming_thread(dec: &gst::Element) {
    let sink = dec.static_pad("sink").expect("a decoder has a sink pad");
    sink.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, |_, _| {
        // SAFETY: setpriority on this thread (Linux: a tid is a PRIO_PROCESS id); no memory is passed.
        if unsafe { libc::setpriority(libc::PRIO_PROCESS, libc::gettid() as libc::id_t, SOFT_NICE) } != 0 {
            log::warn!("media: nice {SOFT_NICE} for the video decoder: {}", std::io::Error::last_os_error());
        }
        gst::PadProbeReturn::Remove
    });
}

/// A decoded video frame: the Pi's dmabufs, or a software decoder's I420 for the display to copy (R152).
pub enum MediaFrame {
    Dmabuf(DecodedFrame),
    Raw(RawFrame),
}

impl MediaFrame {
    pub fn pts_us(&self) -> u64 {
        match self {
            MediaFrame::Dmabuf(f) => f.pts_us,
            MediaFrame::Raw(f) => f.pts_us,
        }
    }
}

/// An I420 frame in system memory.
pub struct RawFrame {
    pub pts_us: u64,
    pub w: u32,
    pub h: u32,
    pub par: (i32, i32),
    pub sample: gst::Sample,
}

/// The video appsink and the text one, for the display thread (`LocalFrames`); cheap to clone, `Send`.
#[derive(Clone)]
pub struct VideoOut {
    video: AppSink,
    text: Option<AppSink>,
}

/// Whether a sample's caps are the hardware decoders' output. The Pi's H.264 decoder may settle on plain
/// `video/x-raw,format=NV12` (the last of `decode::NV12_CAPS`) and still hand out dmabufs: read by the DMABuf
/// feature alone, those frames went to the software path, which takes only I420, and no H.264 file showed a picture.
fn hardware_caps(caps: &gst::CapsRef) -> bool {
    caps.features(0).is_some_and(|f| f.contains("memory:DMABuf"))
        || caps.structure(0).and_then(|s| s.get::<&str>("format").ok()).is_some_and(|f| f == "NV12")
}

impl LocalFrames for VideoOut {
    fn frame(&mut self) -> Option<MediaFrame> {
        let sample = self.video.try_pull_sample(gst::ClockTime::ZERO)?;
        let caps = sample.caps()?;
        if hardware_caps(caps) {
            return DecodedFrame::from_sample(sample).inspect_err(|e| log::warn!("video: frame dropped: {e}")).ok().map(MediaFrame::Dmabuf);
        }
        let s = caps.structure(0)?;
        let dim = |f: &str| s.get::<i32>(f).ok().and_then(|v| u32::try_from(v).ok());
        let (w, h) = (dim("width")?, dim("height")?);
        let pts_us = sample.buffer()?.pts().map_or(0, |t| t.useconds());
        Some(MediaFrame::Raw(RawFrame { pts_us, w, h, par: decode::par_of(caps), sample }))
    }

    fn cue(&mut self) -> Option<Cue> {
        let sample = self.text.as_ref()?.try_pull_sample(gst::ClockTime::ZERO)?;
        let format = sample.caps().and_then(|c| c.structure(0).map(|s| (s.name().to_string(), s.get::<&str>("format").ok().map(str::to_string))));
        let buffer = sample.buffer()?;
        let start = buffer.pts()?;
        let end = start + buffer.duration().unwrap_or(gst::ClockTime::from_seconds(4));
        let map = buffer.map_readable().ok()?;
        let raw = String::from_utf8_lossy(&map);
        let text = match format {
            Some((name, _)) if name != "text/x-raw" => ass_event_text(&raw).to_string(),
            Some((_, Some(f))) if f == "pango-markup" => unescape_markup(&raw),
            _ => raw.into_owned(),
        };
        Some(Cue { start_ms: start.mseconds(), end_ms: end.mseconds(), text })
    }
}

/// An embedded ASS/SSA event: "ReadOrder, Layer, Style, Name, MarginL, MarginR, MarginV, Effect, Text" (Matroska's
/// order); the text is after the eighth comma. A line with fewer is taken whole.
pub fn ass_event_text(line: &str) -> &str {
    line.splitn(9, ',').nth(8).unwrap_or(line)
}

/// Pango markup's escapes, as matroskademux gives SRT: `&amp;` `&lt;` `&gt;` `&quot;` `&apos;`.
fn unescape_markup(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// "<message> (<reason>)", on one line: GStreamer's debug text is "file.c(123): function (): /element/path:\nreason",
/// and only the reason is kept.
fn error_text(e: &gst::message::Error) -> String {
    // R115: a refusal of ours is its reason alone ("format not supported: WMV video"); the debug only says where from.
    if e.error().matches(gst::StreamError::CodecNotFound) {
        return e.error().to_string();
    }
    let reason = e.debug().map(|d| d.rsplit_once(":\n").map_or(d.as_str(), |r| r.1).split_whitespace().collect::<Vec<_>>().join(" "));
    match reason.filter(|r| !r.is_empty()) {
        Some(r) => format!("{} ({r})", e.error()),
        None => e.error().to_string(),
    }
}

/// `oneauto --media-check FILE…`: decodes each file as local media plays with no phone and a device that takes every
/// rate, and prints `media-check: <file>: audio <codec> <rate>→<out> <n> samples (<decoder>)`, with
/// `; video <codec> <w>x<h> <n> frames (<decoder>)` for a video, or `media-check: <file>: error <why>`. `<n>` counts
/// frames. `--list-decoders` prints whether each hardware decoder is registered. Returns the exit status: 1 if any
/// failed. `--init-only` times `gst::init` alone (R158's registry cost): `media-check: gst init <ms> ms`.
pub fn media_check(files: impl Iterator<Item = String>) -> i32 {
    let mut files = files.peekable();
    if files.peek().is_some_and(|f| f == "--init-only") {
        let t = Instant::now();
        return match init() {
            Ok(()) => {
                println!("media-check: gst init {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
                0
            }
            Err(e) => {
                println!("media-check: gst init error {e}");
                1
            }
        };
    }
    let mut failed = false;
    for f in files {
        if f == "--list-decoders" {
            if let Err(e) = init() {
                println!("media-check: error {e}");
                return 1;
            }
            for d in ["v4l2h264dec", "v4l2slh265dec"] {
                println!("media-check: {d}: {}", if gst::ElementFactory::find(d).is_some() { "present" } else { "absent" });
            }
            continue;
        }
        match check(Path::new(&f)) {
            Ok(line) => println!("media-check: {f}: {line}"),
            Err(e) => {
                println!("media-check: {f}: error {e}");
                failed = true;
            }
        }
    }
    i32::from(failed)
}

fn check(path: &Path) -> Result<String, MediaError> {
    let video = super::browse::kind_of(&path.file_name().unwrap_or_default().to_string_lossy()) == Some(super::browse::Kind::Video);
    let opts = Opts { out_rate_for: Box::new(|r| device_rate(false, Some(r), &LOCAL_RATES)), audio_track: None, video, subtitle: None, start_ms: 0 };
    let p = Pipeline::open(path, opts)?;
    p.play();
    let mut out = p.video_out();
    let (deadline, mut frames, mut pictures, mut format, mut shown) = (Instant::now() + Duration::from_secs(120), 0usize, 0usize, None, None);
    loop {
        let mut got = false;
        while let Some(o) = out.as_mut().and_then(|o| o.frame()) {
            let _ = o.pts_us();
            (pictures, got) = (pictures + 1, true);
        }
        if let Some((_, s)) = p.audio(Duration::from_millis(if got { 0 } else { 20 })) {
            frames += s.len() / 2;
            continue;
        }
        for e in p.events() {
            match e {
                PipeEvent::Format { codec, native_rate, out_rate, .. } => format = Some((codec, native_rate, out_rate)),
                PipeEvent::Video { info, decoder } => shown = Some((info, decoder)),
                PipeEvent::Error(e) => return Err(MediaError(e)),
                PipeEvent::Eos => {
                    let audio = format.as_ref().map(|(codec, rate, out)| {
                        let decoder = p.decoder().unwrap_or_else(|| "no decoder".into());
                        format!("audio {codec} {rate}\u{2192}{out} {frames} samples ({decoder})")
                    });
                    let video = shown.as_ref().map(|(i, d)| format!("video {} {}x{} {pictures} frames ({d})", i.codec, i.w, i.h));
                    let line: Vec<String> = audio.into_iter().chain(video).collect();
                    return if line.is_empty() { Err(MediaError("no audio format".into())) } else { Ok(line.join("; ")) };
                }
                _ => {}
            }
        }
        if Instant::now() > deadline {
            return Err(MediaError("did not finish within 120 s".into()));
        }
    }
}

#[cfg(test)]
mod hardware_caps_tests {
    use super::gst;

    #[test]
    fn plain_nv12_from_the_h264_decoder_is_a_hardware_frame() {
        gst::init().unwrap();
        let caps = |c: &str| c.parse::<gst::Caps>().unwrap();
        // What v4l2h264dec settled on, on the Pi: no DMABuf feature, and dmabufs all the same.
        assert!(super::hardware_caps(&caps("video/x-raw,format=NV12,width=1920,height=1080")));
        assert!(super::hardware_caps(&caps("video/x-raw(memory:DMABuf),format=DMA_DRM,drm-format=NV12,width=1920,height=1080")));
        // A software decoder's frame stays on the copy path.
        assert!(!super::hardware_caps(&caps("video/x-raw,format=I420,width=1280,height=720")));
    }
}
