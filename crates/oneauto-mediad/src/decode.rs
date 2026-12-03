// SPDX-License-Identifier: GPL-3.0-or-later
//! The helper's decoder: the in-process pipeline's audio half (crates/oneauto/src/media/pipeline.rs), `fdsrc ! parsebin`
//! and per audio stream `decodebin ! audioconvert ! audioresample ! capsfilter ! appsink` (S32LE interleaved stereo at
//! the rate OneAuto's table gives for the file's own), every other stream into a fakesink. The source is the file
//! descriptor OneAuto passed (`fdsrc`), never a path. Gapless trimming is GstAudioDecoder's (clipping meta from the
//! parsers), unchanged.
//!
//! shortcut: the stream-linking helpers below (`codec_name`, `raw_format`, `kind`, `language`, `discard`, `branch`,
//! `error_text`) copy the in-process pipeline's; merge them into one crate when the video path is isolated too.

use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app::{AppSink, AppSrc, AppSrcCallbacks, AppStreamType};

use super::{Msg, Track, out_rate};

const PREROLL: Duration = Duration::from_secs(10);
const SETTLE: Duration = Duration::from_millis(50);
const QUEUED: u32 = 8;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[derive(Default)]
struct Found {
    events: Vec<Msg>,
    codec: String,
    pads: usize,
    streams: Option<usize>,
    last_pad: Option<Instant>,
    tracks: Vec<Track>,
    track: u32,
    tags: (Option<String>, Option<String>, Option<String>),
}

pub struct Decoder {
    pipeline: gst::Pipeline,
    sink: Arc<OnceLock<AppSink>>,
    found: Arc<Mutex<Found>>,
    eos: AtomicBool,
}

fn make(name: &str) -> Result<gst::Element, String> {
    gst::ElementFactory::make(name).build().map_err(|_| format!("no {name} element (GStreamer plugin missing)"))
}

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
        other => other.trim_start_matches("audio/").trim_start_matches("x-").to_uppercase(),
    }
}

/// A raw audio pad's rate, channels and depth, by hand (as the in-process pipeline: no libgstaudio).
fn raw_format(caps: &gst::CapsRef) -> Option<(u32, u32, u32)> {
    let s = caps.structure(0)?;
    let int = |f: &str| s.get::<i32>(f).ok().and_then(|v| u32::try_from(v).ok());
    let format = s.get::<&str>("format").ok()?;
    let bits = format.get(1..)?.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()?;
    Some((int("rate")?, int("channels")?, bits))
}

fn kind(pad: &gst::Pad) -> (String, gst::Caps) {
    let caps = pad.current_caps().or_else(|| pad.stream().and_then(|s| s.caps())).unwrap_or_else(|| pad.query_caps(None));
    (caps.structure(0).map_or_else(String::new, |s| s.name().to_string()), caps)
}

fn language(pad: &gst::Pad) -> Option<String> {
    let from = |t: &gst::TagListRef| t.get::<gst::tags::LanguageCode>().map(|v| v.get().to_string());
    let stream = pad.stream().and_then(|s| s.tags()).and_then(|t| from(&t));
    stream.or_else(|| pad.sticky_event::<gst::event::Tag>(0).and_then(|e| from(e.tag())))
}

fn discard(pipeline: &gst::Pipeline, pad: &gst::Pad) {
    pad.add_probe(gst::PadProbeType::BUFFER | gst::PadProbeType::BUFFER_LIST, |_, _| gst::PadProbeReturn::Drop);
    let Ok(fake) = gst::ElementFactory::make("fakesink").property("sync", false).property("async", false).build() else { return };
    if pipeline.add(&fake).is_ok() && fake.sync_state_with_parent().is_ok() {
        let _ = pad.link(&fake.static_pad("sink").expect("fakesink has a sink"));
    }
}

fn branch(pipeline: &gst::Pipeline, pad: &gst::Pad, chain: &[gst::Element]) -> Result<(), String> {
    pipeline.add_many(chain).map_err(err)?;
    gst::Element::link_many(chain).map_err(err)?;
    for e in chain.iter().rev() {
        e.sync_state_with_parent().map_err(err)?;
    }
    pad.link(&chain[0].static_pad("sink").expect("a branch starts with a sink pad")).map_err(err)?;
    Ok(())
}

fn error_text(e: &gst::message::Error) -> String {
    if e.error().matches(gst::StreamError::CodecNotFound) {
        return e.error().to_string();
    }
    let reason = e.debug().map(|d| d.rsplit_once(":\n").map_or(d.as_str(), |r| r.1).split_whitespace().collect::<Vec<_>>().join(" "));
    match reason.filter(|r| !r.is_empty()) {
        Some(r) => format!("{} ({r})", e.error()),
        None => e.error().to_string(),
    }
}

struct Want {
    track: Option<usize>,
    rates: Vec<(u32, u32)>,
}

fn flagged_audio(pad: &gst::Pad) -> Option<usize> {
    let ev = pad.sticky_event::<gst::event::StreamCollection>(0)?;
    let audio = ev.stream_collection().iter().filter(|s| s.stream_type().contains(gst::StreamType::AUDIO)).collect::<Vec<_>>();
    audio.iter().position(|s| s.stream_flags().contains(gst::StreamFlags::SELECT))
}

fn link_pad(pipeline: &gst::Pipeline, pad: &gst::Pad, found: &Arc<Mutex<Found>>, sink: &Arc<OnceLock<AppSink>>, want: &Want) -> Result<(), String> {
    let (name, caps) = kind(pad);
    let result = if name.starts_with("audio/") {
        let target = want.track.or_else(|| flagged_audio(pad)).unwrap_or(0);
        let played = {
            let mut f = lock(found);
            let i = f.tracks.len();
            let channels = caps.structure(0).and_then(|s| s.get::<i32>("channels").ok()).map_or(0, |c| c.max(0) as u32);
            f.tracks.push(Track { codec: codec_name(&caps), language: language(pad), channels });
            if i == target {
                f.track = i as u32;
            }
            let (tracks, playing) = (f.tracks.clone(), f.track);
            f.events.push(Msg::Tracks { tracks, playing });
            i == target
        };
        language_updates(pad, found, lock(found).tracks.len() - 1);
        if played {
            audio_branch(pipeline, pad, found, sink, want)
        } else {
            discard(pipeline, pad);
            Ok(())
        }
    } else {
        // Video (a cover's picture, or a video file that should have stayed in OneAuto), subtitles, data: no decode.
        discard(pipeline, pad);
        Ok(())
    };
    let mut f = lock(found);
    f.pads += 1;
    f.last_pad = Some(Instant::now());
    if f.streams.is_none() {
        f.streams = pad.sticky_event::<gst::event::StreamCollection>(0).map(|e| e.stream_collection().len());
    }
    result
}

fn language_updates(pad: &gst::Pad, found: &Arc<Mutex<Found>>, i: usize) {
    let f = found.clone();
    pad.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, probe| {
        let Some(gst::EventView::Tag(t)) = probe.event().map(|e| e.view()) else { return gst::PadProbeReturn::Ok };
        let Some(lang) = t.tag().get::<gst::tags::LanguageCode>().map(|v| v.get().to_string()) else { return gst::PadProbeReturn::Ok };
        let mut f = lock(&f);
        if f.tracks.get(i).is_some_and(|t| t.language.is_none()) {
            f.tracks[i].language = Some(lang);
            let (tracks, playing) = (f.tracks.clone(), f.track);
            f.events.push(Msg::Tracks { tracks, playing });
        }
        gst::PadProbeReturn::Ok
    });
}

fn audio_branch(pipeline: &gst::Pipeline, pad: &gst::Pad, found: &Arc<Mutex<Found>>, sink: &Arc<OnceLock<AppSink>>, want: &Want) -> Result<(), String> {
    let (decode, convert, resample, filter) = (make("decodebin")?, make("audioconvert")?, make("audioresample")?, make("capsfilter")?);
    convert.set_property_from_str("dithering", "none");
    convert.set_property_from_str("noise-shaping", "none");
    let appsink = AppSink::builder().sync(false).max_buffers(QUEUED).drop(false).enable_last_sample(false).build();
    let tail = [convert.clone(), resample, filter.clone(), appsink.clone().upcast()];
    pipeline.add_many(&tail).map_err(err)?;
    gst::Element::link_many(&tail).map_err(err)?;
    tail.iter().rev().try_for_each(|e| e.sync_state_with_parent().map(|_| ())).map_err(err)?;
    lock(found).codec = codec_name(&kind(pad).1);
    let (f, conv_sink, rates) = (found.clone(), convert.static_pad("sink").expect("audioconvert has a sink"), want.rates.clone());
    decode.connect_pad_added(move |_, pad| {
        let caps = pad.current_caps().unwrap_or_else(|| pad.query_caps(None));
        let Some((rate, channels, bits)) = raw_format(&caps) else { return };
        let out = out_rate(&rates, rate);
        let caps: gst::Caps = format!("audio/x-raw,format=S32LE,layout=interleaved,channels=2,rate={out}").parse().expect("caps parse");
        filter.set_property("caps", caps);
        {
            let mut found = lock(&f);
            let codec = found.codec.clone();
            found.events.push(Msg::Format { codec, native_rate: rate, bits, channels, out_rate: out });
        }
        if let Err(e) = pad.link(&conv_sink) {
            eprintln!("oneauto-mediad: linking the decoder: {e:?}");
        }
    });
    branch(pipeline, pad, &[decode])?;
    let _ = sink.set(appsink);
    Ok(())
}

/// The file as a random-access `appsrc`, so parsebin pulls from it as from a `filesrc` (the demuxers know the length
/// and the end, as in the in-process pipeline; `fdsrc`'s push mode lost Ogg's duration and end trimming) without any
/// path: the descriptor OneAuto passed is read with `pread`.
fn file_source(file: OwnedFd) -> Result<gst::Element, String> {
    let size = rustix::fs::fstat(&file).map_err(err)?.st_size;
    let (file, at) = (Arc::new(file), Arc::new(AtomicU64::new(0)));
    let (f, a) = (file.clone(), at.clone());
    let src = AppSrc::builder().stream_type(AppStreamType::RandomAccess).format(gst::Format::Bytes).size(size).build();
    src.set_callbacks(
        AppSrcCallbacks::builder()
            .need_data(move |src, length| {
                let want = if length == 0 || length == u32::MAX { 64 << 10 } else { (length as usize).min(1 << 20) };
                let mut buf = vec![0u8; want];
                let off = a.load(Relaxed);
                match rustix::io::pread(&*f, &mut buf, off) {
                    Ok(0) => {
                        let _ = src.end_of_stream();
                    }
                    Ok(n) => {
                        buf.truncate(n);
                        a.store(off + n as u64, Relaxed);
                        let _ = src.push_buffer(gst::Buffer::from_slice(buf));
                    }
                    Err(_) => {
                        let _ = src.end_of_stream();
                    }
                }
            })
            .seek_data(move |_, offset| {
                at.store(offset, Relaxed);
                true
            })
            .build(),
    );
    Ok(src.upcast())
}

impl Decoder {
    /// Opens `file` and prerolls it (PAUSED, at `start_ms`); an error says why the file can't be played.
    pub fn open(file: OwnedFd, start_ms: u64, track: Option<usize>, rates: Vec<(u32, u32)>) -> Result<Decoder, String> {
        gst::init().map_err(err)?;
        let d = Decoder { pipeline: gst::Pipeline::new(), sink: Arc::default(), found: Arc::default(), eos: AtomicBool::new(false) };
        let want = Arc::new(Want { track, rates });
        let src = file_source(file)?;
        let parse = make("parsebin")?;
        d.pipeline.add_many([&src, &parse]).map_err(err)?;
        src.link(&parse).map_err(err)?;
        let (weak, f, s, w) = (d.pipeline.downgrade(), d.found.clone(), d.sink.clone(), want);
        parse.connect_pad_added(move |parse, pad| {
            let Some(pipeline) = weak.upgrade() else { return };
            if let Err(e) = link_pad(&pipeline, pad, &f, &s, &w) {
                gst::element_error!(parse, gst::StreamError::Format, ("{}", e));
            }
        });
        d.preroll()?;
        if d.sink.get().is_none() {
            return Err("no audio stream".into());
        }
        if start_ms > 0 {
            d.seek(start_ms);
            d.wait()?;
        }
        if let Some(t) = d.pipeline.query_duration::<gst::ClockTime>() {
            lock(&d.found).events.push(Msg::Duration(t.mseconds()));
        }
        Ok(d)
    }

    fn preroll(&self) -> Result<(), String> {
        if self.pipeline.set_state(gst::State::Paused).is_err() {
            return Err(self.bus_error().unwrap_or_else(|| "the pipeline refused to start".into()));
        }
        let deadline = Instant::now() + PREROLL;
        loop {
            let found = {
                let f = lock(&self.found);
                f.last_pad.is_some_and(|t| t.elapsed() >= SETTLE || f.streams.is_some_and(|n| f.pads >= n))
            };
            if found {
                break;
            }
            if let Some(e) = self.bus_error() {
                return Err(e);
            }
            if Instant::now() > deadline {
                return Err(format!("no streams found within {PREROLL:?}"));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.wait()
    }

    fn wait(&self) -> Result<(), String> {
        let (got, _, _) = self.pipeline.state(gst::ClockTime::from_nseconds(PREROLL.as_nanos() as u64));
        match got {
            Ok(gst::StateChangeSuccess::Async) => Err(format!("did not preroll within {PREROLL:?}")),
            Ok(_) => self.bus_error().map_or(Ok(()), Err),
            Err(_) => Err(self.bus_error().unwrap_or_else(|| "the pipeline failed".into())),
        }
    }

    fn bus_error(&self) -> Option<String> {
        let m = self.pipeline.bus()?.pop_filtered(&[gst::MessageType::Error])?;
        let gst::MessageView::Error(e) = m.view() else { return None };
        Some(error_text(e))
    }

    pub fn play(&self) {
        let _ = self.pipeline.set_state(gst::State::Playing);
    }

    pub fn pause(&self) {
        let _ = self.pipeline.set_state(gst::State::Paused);
    }

    pub fn seek(&self, ms: u64) {
        self.eos.store(false, Relaxed);
        if let Err(e) = self.pipeline.seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE, gst::ClockTime::from_mseconds(ms)) {
            eprintln!("oneauto-mediad: seek to {ms} ms: {e}");
        }
    }

    /// The next decoded buffer's pts (µs) and samples, or None after `timeout`.
    pub fn pull(&self, timeout: Duration) -> Option<(u64, Vec<i32>)> {
        let sink = self.sink.get()?;
        let sample = sink.try_pull_sample(gst::ClockTime::from_nseconds(timeout.as_nanos().min(u128::from(u64::MAX - 1)) as u64))?;
        let buffer = sample.buffer()?;
        let pts_us = buffer.pts().map_or(0, |t| t.useconds());
        let map = buffer.map_readable().ok()?;
        Some((pts_us, map.as_chunks::<4>().0.iter().map(|b| i32::from_le_bytes(*b)).collect()))
    }

    /// What was found (format, tracks, duration), the bus's errors and tags, and the end once every sample was pulled.
    pub fn events(&self) -> Vec<Msg> {
        let mut out = std::mem::take(&mut lock(&self.found).events);
        while let Some(m) = self.pipeline.bus().and_then(|b| b.pop()) {
            match m.view() {
                gst::MessageView::Error(e) => out.push(Msg::Error(error_text(e))),
                gst::MessageView::Tag(t) => {
                    let tags = t.tags();
                    let mut found = lock(&self.found);
                    let new = (
                        tags.get::<gst::tags::Title>().map(|v| v.get().to_owned()).or_else(|| found.tags.0.clone()),
                        tags.get::<gst::tags::Artist>().map(|v| v.get().to_owned()).or_else(|| found.tags.1.clone()),
                        tags.get::<gst::tags::Album>().map(|v| v.get().to_owned()).or_else(|| found.tags.2.clone()),
                    );
                    if new != found.tags {
                        found.tags = new.clone();
                        out.push(Msg::Tags { title: new.0, artist: new.1, album: new.2 });
                    }
                }
                gst::MessageView::DurationChanged(_) => {
                    if let Some(d) = self.pipeline.query_duration::<gst::ClockTime>() {
                        out.push(Msg::Duration(d.mseconds()));
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// Every sample was pulled (once per end: a seek rearms it).
    pub fn ended(&self) -> bool {
        self.sink.get().is_some_and(|s| s.is_eos()) && !self.eos.swap(true, Relaxed)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}
