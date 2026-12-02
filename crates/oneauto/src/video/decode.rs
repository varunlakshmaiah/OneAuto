// SPDX-License-Identifier: GPL-3.0-or-later
//! The hardware H.264 decoder: Annex-B access units in, NV12 dmabufs out (spec 7.3). The appsink
//! neither renders nor syncs: pacing is the pacer's job.

use std::os::fd::{BorrowedFd, OwnedFd};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_allocators::DmaBufMemory;
use gstreamer_app::{AppSink, AppSrc};
use gstreamer_video::{VideoFormat, VideoInfo, VideoMeta};

use super::gop::{self, GopCache};
use super::pacer;

const V4L2: &str = "v4l2h264dec name=dec capture-io-mode=dmabuf";
/// Linear NV12 dmabufs, as DMA_DRM caps (GStreamer 1.24 on) or the older plain form. Caps cannot
/// say "NV12 with any modifier" without also letting the decoder pick another fourcc first. Last,
/// plain NV12 without the DMABuf feature: with capture-io-mode=dmabuf the decoder still hands out
/// dmabufs, and `DecodedFrame::from_sample` rejects any buffer that is not one.
pub(crate) const NV12_CAPS: &str =
    "video/x-raw(memory:DMABuf),format=DMA_DRM,drm-format=NV12; video/x-raw(memory:DMABuf),format=NV12; video/x-raw,format=NV12";
/// The caps fields logged for the parser's output and the decoder's, once per pipeline (R92).
const PARSE_FIELDS: &[&str] = &["stream-format", "alignment", "profile", "level", "width", "height", "framerate"];
const DEC_FIELDS: &[&str] = &["format", "drm-format", "width", "height", "framerate"];
/// A bus error's debug text is cut here.
const DEBUG_CHARS: usize = 200;
/// Bytes waiting in the appsrc at most; past it, `push` drops access units rather than block.
const MAX_QUEUED: u64 = 8 << 20;

/// Decoded frames held past the decoder: the pacer's queue, the display's three (pending flip, on
/// screen, and the one it replaced, held a flip longer) and the appsink's queue. v4l2 adds its
/// own references and 2 spare on top.
const HELD_DOWNSTREAM: u32 = pacer::CAPACITY as u32 + 3 + 2;

/// `DRM_FORMAT_MOD_BROADCOM_SAND128` with no column height (drm_fourcc.h): what 1.26's v4l2codecs, and R153's
/// backport, name the HEVC block's NV12 in 128-byte columns.
pub const SAND128: u64 = 0x0700_0000_0000_0004;
/// The column height's bits in a Broadcom modifier (`fourcc_mod_broadcom_param`).
const SAND_HEIGHT: u64 = 0x00ff_ffff_ffff_ff00;

/// `DRM_FORMAT_MOD_BROADCOM_SAND128_COL_HEIGHT(col_height)` from `modifier`: vc4 steps from one column to the next by
/// this height, so a SAND128 frame without it shows as garbled columns (R153).
pub fn sand128_with_height(modifier: u64, col_height: u32) -> u64 {
    (modifier & !SAND_HEIGHT) | ((u64::from(col_height) << 8) & SAND_HEIGHT)
}

fn description(decoder: &str, caps: &str) -> String {
    format!(
        "appsrc name=src format=time block=false max-bytes={MAX_QUEUED} ! h264parse name=parse ! {decoder} \
         ! capsfilter name=out caps=\"{caps}\" ! appsink name=sink sync=false max-buffers=2 drop=false enable-last-sample=false"
    )
}

#[derive(Debug, PartialEq, thiserror::Error)]
pub enum DecodeError {
    #[error("GStreamer: {0}")]
    Gst(String),
    /// The GStreamer element that is not installed, and its package.
    #[error("GStreamer element missing: {0}")]
    Missing(&'static str),
}

/// One decoded NV12 picture, its two planes in one dmabuf.
pub struct DecodedFrame {
    /// 0 if the stream carried no timestamp.
    pub pts_us: u64,
    pub width: u32,
    pub height: u32,
    /// A dup of the buffer's dmabuf fd.
    pub fd: OwnedFd,
    pub offsets: [u32; 2],
    pub strides: [u32; 2],
    /// The DRM format modifier from the negotiated caps; 0 is DRM_FORMAT_MOD_LINEAR. SAND128 carries its column
    /// height (`sand128_with_height`).
    pub modifier: u64,
    /// The pixel aspect ratio from the caps (local video, R152); 1:1 for Android Auto.
    pub par: (i32, i32),
    /// Held, not read: keeps the decoder from reusing the buffer while the frame is on screen.
    #[allow(dead_code)]
    sample: gst::Sample,
}

impl DecodedFrame {
    pub(crate) fn from_sample(sample: gst::Sample) -> Result<Self, String> {
        let buffer = sample.buffer().ok_or("no buffer")?;
        let (info, modifier) = nv12_info(sample.caps().ok_or("no caps")?)?;
        if buffer.n_memory() != 1 {
            return Err(format!("{} memories, not one dmabuf", buffer.n_memory()));
        }
        let mem = buffer.peek_memory(0);
        let dmabuf = mem.downcast_memory_ref::<DmaBufMemory>().ok_or("not a dmabuf")?;
        // SAFETY: `dmabuf` borrows the sample's buffer, which is alive for this whole statement, and so is the descriptor it
        // holds; the borrow is duplicated into an owned fd at once and never kept.
        let fd = unsafe { BorrowedFd::borrow_raw(dmabuf.fd()) }.try_clone_to_owned().map_err(|e| e.to_string())?;
        let layout = |offsets: &[usize], strides: &[i32]| {
            ([0, 1].map(|i| (mem.offset() + offsets[i]) as u32), [0, 1].map(|i| strides[i] as u32))
        };
        let meta = buffer.meta::<VideoMeta>().filter(|meta| meta.n_planes() == 2);
        let (offsets, mut strides) = match &meta {
            Some(meta) => layout(meta.offset(), meta.stride()),
            None => layout(info.offset(), info.stride()),
        };
        let mut modifier = modifier;
        if modifier & !SAND_HEIGHT == SAND128 {
            // v4l2codecs' SAND layout (1.26.0): both strides are the column height, the chroma at height x 128.
            if meta.is_none() {
                return Err("a SAND128 frame without a video meta: its column height is unknown".into());
            }
            modifier = sand128_with_height(modifier, strides[0]);
            // vc4 takes the column height from the modifier, not the pitches; DRM still checks pitch >= width.
            strides = [info.width(); 2];
        }
        let pts_us = buffer.pts().map_or(0, |t| t.useconds());
        let par = par_of(sample.caps().ok_or("no caps")?);
        Ok(Self { pts_us, width: info.width(), height: info.height(), fd, offsets, strides, modifier, par, sample })
    }
}

/// The default NV12 layout and the DRM modifier of negotiated caps: `format=NV12` is linear, and
/// `format=DMA_DRM` names its `drm-format` "NV12" (linear) or "NV12:0x<modifier>".
pub(crate) fn nv12_info(caps: &gst::CapsRef) -> Result<(VideoInfo, u64), String> {
    let s = caps.structure(0).ok_or("empty caps")?;
    let drm = match s.get::<&str>("format").map_err(|e| e.to_string())? {
        "NV12" => "NV12",
        "DMA_DRM" => s.get::<&str>("drm-format").map_err(|e| e.to_string())?,
        other => other,
    };
    let modifier = match drm.split_once(':') {
        None if drm == "NV12" => 0,
        Some(("NV12", m)) => m.strip_prefix("0x").and_then(|m| u64::from_str_radix(m, 16).ok()).ok_or(format!("bad modifier: {drm}"))?,
        _ => return Err(format!("not NV12: {drm}")),
    };
    let dim = |name| s.get::<i32>(name).ok().and_then(|v| u32::try_from(v).ok()).ok_or(format!("no {name}"));
    let info = VideoInfo::builder(VideoFormat::Nv12, dim("width")?, dim("height")?).build().map_err(|e| e.to_string())?;
    Ok((info, modifier))
}

/// The caps' `pixel-aspect-ratio`, 1:1 when absent or nonsense.
pub(crate) fn par_of(caps: &gst::CapsRef) -> (i32, i32) {
    let par = caps.structure(0).and_then(|s| s.get::<gst::Fraction>("pixel-aspect-ratio").ok());
    par.map(|f| (f.numer(), f.denom())).filter(|&(n, d)| n > 0 && d > 0).unwrap_or((1, 1))
}

/// The appsrc end of the pipeline.
struct Input {
    src: AppSrc,
    /// The next picture needs the cached SPS and PPS in front: config came, or the pipeline is new.
    config_pending: bool,
    dropped: u64,
    /// B-M2: a picture was dropped, so those after it reference one never decoded: none is fed until an IDR.
    wait_idr: bool,
}

impl Input {
    fn new(src: AppSrc, dropped: u64) -> Self {
        Input { src, config_pending: true, dropped, wait_idr: false }
    }

    /// `config` is the cached SPS and PPS, put in front of the next picture.
    fn feed(&mut self, config: &[u8], pts_us: u64, annexb: &[u8]) -> Result<(), DecodeError> {
        if !gop::is_picture(annexb) {
            self.config_pending = true;
            return Ok(());
        }
        // Skipped, not fed broken: the picture on screen stays as it was until the stream's next IDR.
        if self.wait_idr && !gop::is_idr(annexb) {
            self.dropped += 1;
            return Ok(());
        }
        let config = if self.config_pending { config } else { &[] };
        let au = [config, annexb].concat();
        if self.src.current_level_bytes() + au.len() as u64 > MAX_QUEUED {
            (self.dropped, self.wait_idr) = (self.dropped + 1, true); // the decoder is far behind; never block the session thread
            return Ok(());
        }
        self.wait_idr = false;
        let mut buffer = gst::Buffer::from_slice(au);
        // The phone's pts is untrusted: one that does not fit a ClockTime is left unset.
        let pts = pts_us.checked_mul(1000).filter(|&ns| ns != u64::MAX).map(gst::ClockTime::from_nseconds);
        buffer.get_mut().expect("a new buffer is writable").set_pts(pts);
        self.src.push_buffer(buffer).map_err(|e| DecodeError::Gst(format!("appsrc: {e:?}")))?;
        self.config_pending = false;
        Ok(())
    }
}

pub struct Decoder {
    description: String,
    pipeline: gst::Pipeline,
    input: Input,
    sink: AppSink,
    gop: GopCache,
    /// The SPS level clamp was logged.
    clamp_logged: bool,
    /// The first picture's config was logged.
    picture_logged: bool,
    /// B-M2: decoded frames that could not be shown (`DecodedFrame::from_sample`), the lines logged for them, and
    /// whether this pipeline logged its first: one line a pipeline, the count in `dropped` (the session line's).
    bad_frames: u64,
    bad_logged: u64,
    bad_seen: bool,
}

/// R111: gst::init opens `GST_REGISTRY` with a plain open(2), and the image keeps it on the data partition, whose root is oneauto's: a
/// FIFO an earlier boot's OneAuto left there would hang the display thread at every boot. So whatever is there but a
/// regular file goes first, never opened: a directory (which GStreamer could never replace) is moved aside
/// (`data::aside`, as every data partition file's), anything else unlinked, and GStreamer writes a new registry. A regular file it
/// checks itself: a huge one is rebuilt too. Every `gst::init` (the video decoder's, the media pipeline's) runs this
/// first: there is one registry, `GST_REGISTRY`'s.
pub fn clear_registry() {
    let Some(path) = std::env::var_os("GST_REGISTRY").map(std::path::PathBuf::from) else { return };
    let Ok(m) = std::fs::symlink_metadata(&path) else { return };
    if m.is_file() {
        return;
    }
    let (done, what) = match m.is_dir() {
        true => (crate::data::aside(&path).map(drop), "renamed aside"),
        false => (std::fs::remove_file(&path), "removed"),
    };
    match done {
        Ok(()) => log::warn!("video decoder: {} was not a regular file; {what}", path.display()),
        Err(e) => log::error!("video decoder: {} is not a regular file, and could not be {what}: {e}", path.display()),
    }
}

/// H-2 (rc2 on the Pi): the registry is the squashfs's (S-M5), built where no /dev/video* exists, so video4linux2 is
/// scanned again in memory at the first `gst::init`. On a fast boot (first frame at 1.3 s) that scan registered no
/// `v4l2h264dec`, and Android Auto's picture stayed black for the whole run: `Registry::update` won't look again, as
/// nothing it hashes changes. So at each retry the plugin is dropped and its file loaded afresh, in this process, which
/// probes the devices again. True if the plugin was loaded.
fn reload_plugin(name: &str) -> bool {
    static FILES: std::sync::Mutex<Vec<(String, std::path::PathBuf)>> = std::sync::Mutex::new(Vec::new());
    let registry = gst::Registry::get();
    let mut files = FILES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(plugin) = registry.find_plugin(name) {
        if let Some(file) = plugin.filename() {
            files.retain(|(n, _)| n != name);
            files.push((name.to_string(), file));
        }
        registry.remove_plugin(&plugin);
    }
    let Some((_, file)) = files.iter().find(|(n, _)| n == name) else { return false };
    match gst::Plugin::load_file(file).map_err(|e| e.to_string()).and_then(|p| registry.add_plugin(&p).map_err(|e| e.to_string())) {
        Ok(()) => {
            log::warn!("video decoder: {name} had no decoder element; loaded {} again", file.display());
            true
        }
        Err(e) => {
            log::warn!("video decoder: {name} had no decoder element, and {} did not load again: {e}", file.display());
            false
        }
    }
}

impl Decoder {
    pub fn new() -> Result<Self, DecodeError> {
        clear_registry();
        gst::init().map_err(|e| DecodeError::Gst(e.to_string()))?;
        for (element, missing) in [
            ("h264parse", "h264parse (gstreamer1.0-plugins-bad)"),
            ("v4l2h264dec", "v4l2h264dec (gstreamer1.0-plugins-good)"),
        ] {
            if gst::ElementFactory::find(element).is_none() && !(element == "v4l2h264dec" && reload_plugin("video4linux2") && gst::ElementFactory::find(element).is_some()) {
                return Err(DecodeError::Missing(missing));
            }
        }
        Self::with(description(V4L2, NV12_CAPS))
    }

    /// A decoder on the pipeline `description`; tests put a stand-in where the v4l2 decoder goes.
    fn with(description: String) -> Result<Self, DecodeError> {
        let (pipeline, src, sink) = build(&description)?;
        Ok(Self { description, pipeline, input: Input::new(src, 0), sink, gop: GopCache::default(), clamp_logged: false, picture_logged: false, bad_frames: 0, bad_logged: 0, bad_seen: false })
    }

    /// Takes one complete access unit (Android Auto sends one per AvMediaWithTimestamp message)
    /// or a codec config message. A buffer without a picture is not fed on its own: the cached
    /// SPS and PPS go in front of the next picture, so the parser only sees whole access units.
    /// Never blocks: if the decoder is 8 MiB behind, the access unit is dropped (see `dropped`).
    pub fn push(&mut self, pts_us: u64, annexb: &[u8]) -> Result<(), DecodeError> {
        let clamped = gop::clamp_sps_level(annexb);
        if let Some((_, was)) = &clamped
            && !std::mem::replace(&mut self.clamp_logged, true)
        {
            let max = gop::MAX_LEVEL;
            log::info!("SPS level {}.{} \u{2192} {}.{} for the Pi decoder", was / 10, was % 10, max / 10, max % 10);
        }
        let annexb = clamped.as_ref().map_or(annexb, |c| &c.0);
        self.gop.push(pts_us, annexb);
        if gop::is_picture(annexb) && !std::mem::replace(&mut self.picture_logged, true) {
            let ((sps, pps), config) = (self.gop.has_config(), self.gop.config());
            let pl = gop::sps_profile_level(&config).map_or(String::new(), |(p, l)| format!(", profile {p} level {}.{}", l / 10, l % 10));
            log::info!("first picture: SPS {sps}, PPS {pps}{pl}");
        }
        self.input.feed(&self.gop.config(), pts_us, annexb)?;
        bus_error(&self.pipeline).map_or(Ok(()), Err)
    }

    /// The next decoded frame, if one is ready; never blocks.
    pub fn try_frame(&mut self) -> Option<DecodedFrame> {
        let sample = self.sink.try_pull_sample(gst::ClockTime::ZERO)?;
        DecodedFrame::from_sample(sample)
            .inspect_err(|e| {
                self.bad_frames += 1;
                if !std::mem::replace(&mut self.bad_seen, true) {
                    self.bad_logged += 1;
                    log::warn!("decoded frame dropped: {e} (once a pipeline; the session line counts them)");
                }
            })
            .ok()
    }

    /// After an error or a new SPS: rebuilds the pipeline and re-feeds the cached codec config and
    /// the frames since the last IDR, so a picture shows without waiting for the next IDR. A
    /// second restart before the next IDR re-feeds the config only (`GopCache::replay`).
    pub fn restart(&mut self) -> Result<(), DecodeError> {
        let _ = self.pipeline.set_state(gst::State::Null);
        let (pipeline, src, sink) = build(&self.description)?;
        (self.pipeline, self.sink, self.bad_seen) = (pipeline, sink, false);
        self.input = Input::new(src, self.input.dropped);
        let (config, input) = (self.gop.config(), &mut self.input);
        self.gop.replay().try_for_each(|(pts_us, au)| input.feed(&config, pts_us, au))
    }

    /// Frames dropped since the decoder was made: access units because it had fallen 8 MiB behind (and the pictures
    /// after one until the next IDR), and decoded frames that could not be shown.
    pub fn dropped(&self) -> u64 {
        self.input.dropped + self.bad_frames
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

fn build(description: &str) -> Result<(gst::Pipeline, AppSrc, AppSink), DecodeError> {
    let pipeline = gst::parse::launch(description)
        .map_err(|e| DecodeError::Gst(e.to_string()))?
        .downcast::<gst::Pipeline>()
        .expect("the description is a pipeline");
    let src = pipeline.by_name("src").and_downcast::<AppSrc>().expect("the pipeline has an appsrc");
    let sink = pipeline.by_name("sink").and_downcast::<AppSink>().expect("the pipeline has an appsink");
    // Android Auto sends one access unit per message, so the parser need not wait for the next.
    src.set_caps(Some(
        &gst::Caps::builder("video/x-h264").field("stream-format", "byte-stream").field("alignment", "au").build(),
    ));
    answer_allocation(&pipeline.by_name("dec").expect("the pipeline has a decoder"));
    fit_parser_caps(&pipeline.by_name("parse").expect("the pipeline has a parser"));
    log_caps_once(&pipeline, "parse", PARSE_FIELDS);
    log_caps_once(&pipeline, "dec", DEC_FIELDS);
    if let Err(e) = pipeline.set_state(gst::State::Playing) {
        let err = bus_error(&pipeline).unwrap_or(DecodeError::Gst(e.to_string()));
        let _ = pipeline.set_state(gst::State::Null);
        return Err(err);
    }
    Ok((pipeline, src, sink))
}

/// Answers `dec`'s ALLOCATION query ourselves: a minimum of HELD_DOWNSTREAM grows its capture pool (and turns off its
/// copy-when-low fallback), and the video meta lets it hand out its padded buffers instead of copying them to system
/// memory. Android Auto's decoder and local video's hardware ones (R152).
pub(crate) fn answer_allocation(dec: &gst::Element) {
    let dec_src = dec.static_pad("src").expect("a decoder has a src pad");
    dec_src.add_probe(gst::PadProbeType::QUERY_DOWNSTREAM | gst::PadProbeType::PUSH, |_, info| {
        let Some(gst::QueryViewMut::Allocation(query)) = info.query_mut().map(|q| q.view_mut()) else {
            return gst::PadProbeReturn::Ok;
        };
        let size = query.caps().and_then(|caps| nv12_info(caps).ok()).map_or(0, |(info, _)| info.size() as u32);
        query.add_allocation_pool(None::<&gst::BufferPool>, size, HELD_DOWNSTREAM, 0);
        query.add_allocation_meta::<VideoMeta>(None);
        gst::PadProbeReturn::Handled
    });
}

/// GStreamer 1.24's h264parse sends its byte-stream sink caps on before it has an SPS: no profile, level or size,
/// which v4l2h264dec refuses (R93). Its caps from the SPS come before the first picture, made to fit the decoder's: the
/// Pi's refused them as they were (R95, R96).
pub(crate) fn fit_parser_caps(parse: &gst::Element) {
    let parse_src = parse.static_pad("src").expect("a parser has a src pad");
    parse_src.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, |pad, info| {
        let Some(gst::EventView::Caps(c)) = info.event().map(|e| e.view()) else { return gst::PadProbeReturn::Ok };
        if !sized(c.caps()) {
            return gst::PadProbeReturn::Drop;
        }
        let Some(takes) = pad.peer().map(|p| p.query_caps(None)) else { return gst::PadProbeReturn::Ok };
        let got = fit(c.caps(), &takes);
        // I2: the field-by-field dump (R95) only when the caps change, not at every restart.
        if changed("fit", format!("{} {takes}", c.caps())) {
            log_fields("parse caps", c.caps());
            log_fields("dec takes", &takes);
            match &got {
                Some((caps, dropped)) => {
                    log::info!("caps fit: dropped {dropped:?} \u{2192} (fit lines)");
                    log_fields("fit", caps);
                }
                None => log::warn!("caps fit: none, with every droppable field gone; the parser's caps go on as they are"),
            }
        }
        let Some((caps, _)) = got else { return gst::PadProbeReturn::Ok };
        info.data = Some(gst::PadProbeData::Event(gst::event::Caps::new(&caps)));
        gst::PadProbeReturn::Ok
    });
}

fn bus_error(pipeline: &gst::Pipeline) -> Option<DecodeError> {
    let msg = pipeline.bus()?.pop_filtered(&[gst::MessageType::Error])?;
    let gst::MessageView::Error(err) = msg.view() else { return None };
    let from = err.src().map(|s| s.name().to_string()).unwrap_or_default();
    Some(DecodeError::Gst(error_text(&err.error().to_string(), err.debug().as_deref(), &from)))
}

/// "<message> (<debug>) [<element>]": the reason first, as the diagnostics page shows the start.
/// GStreamer's debug text is "file.c(123): function (): /element/path:\nreason"; the reason is kept.
fn error_text(message: &str, debug: Option<&str>, element: &str) -> String {
    let reason = debug.map(|d| d.rsplit_once(":\n").map_or(d, |r| r.1).split_whitespace().collect::<Vec<_>>().join(" "));
    let reason = match reason.filter(|r| !r.is_empty()) {
        None => String::new(),
        Some(r) if r.chars().count() > DEBUG_CHARS => format!(" ({}\u{2026})", r.chars().take(DEBUG_CHARS).collect::<String>()),
        Some(r) => format!(" ({r})"),
    };
    format!("{message}{reason} [{element}]")
}

/// Caps that say the picture size: the parser's once it has an SPS, and every decoder's.
fn sized(caps: &gst::CapsRef) -> bool {
    caps.structure(0).is_some_and(|s| s.has_field("width"))
}

/// Parser caps fields that may go, in this order, until the decoder takes the rest (R96).
const DROPPABLE: [&str; 10] = ["colorimetry", "chroma-format", "bit-depth-luma", "bit-depth-chroma", "profile", "level", "framerate", "interlace-mode", "chroma-site", "pixel-aspect-ratio"];

/// The parser's caps made to fit the decoder's `takes`, and the fields dropped for it: with
/// `parsed=true`, then less one `DROPPABLE` field at a time until they meet; fixated, so the
/// decoder's accept-caps (a subset check) passes. `None`: they never meet, and go on as they are.
fn fit(caps: &gst::CapsRef, takes: &gst::CapsRef) -> Option<(gst::Caps, Vec<&'static str>)> {
    let mut caps = caps.to_owned();
    caps.make_mut().iter_mut().for_each(|s| s.set("parsed", true));
    let mut dropped = Vec::new();
    for field in std::iter::once(None).chain(DROPPABLE.map(Some)) {
        if let Some(f) = field {
            if !caps.iter().any(|s| s.has_field(f)) {
                continue;
            }
            caps.make_mut().iter_mut().for_each(|s| s.remove_field(f));
            dropped.push(f);
        }
        let mut both = caps.intersect(takes);
        if !both.is_empty() {
            both.fixate();
            return Some((both, dropped));
        }
    }
    None
}

/// True when `now` differs from the last value given for `what` (I2): the restarts at each session start and
/// resolution change rebuild the pipeline with the same caps, which would fill the 500-line log ring.
fn changed(what: &'static str, now: String) -> bool {
    static LAST: std::sync::Mutex<Vec<(&str, String)>> = std::sync::Mutex::new(Vec::new());
    let mut last = LAST.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    match last.iter_mut().find(|(w, _)| *w == what) {
        Some((_, v)) if *v == now => false,
        Some((_, v)) => {
            *v = now;
            true
        }
        None => {
            last.push((what, now));
            true
        }
    }
}

/// Each field of `caps` on its own line, so the log keeps each value whole.
fn log_fields(what: &str, caps: &gst::CapsRef) {
    for (i, s) in caps.iter().enumerate() {
        log::info!("{what} [{i}] {}", s.name());
        for (field, value) in s.iter() {
            log::info!("{what} [{i}] {field}={}", value.serialize().map_or_else(|_| "?".into(), |v| v.to_string()));
        }
    }
}

/// "video/x-h264 profile=high level=5.1 …": the caps' first structure, `fields` that it has.
fn caps_summary(caps: &gst::CapsRef, fields: &[&str]) -> String {
    let Some(s) = caps.structure(0) else { return caps.to_string() };
    let values = fields.iter().filter_map(|&f| Some(format!(" {f}={}", s.value(f).ok()?.serialize().ok()?)));
    let dmabuf = if caps.features(0).is_some_and(|f| f.contains("memory:DMABuf")) { "(memory:DMABuf)" } else { "" };
    format!("{}{dmabuf}{}", s.name(), values.collect::<String>())
}

/// Logs the first caps on `element`'s src pad, so a hardware log shows what was negotiated (when they changed since
/// the last pipeline, I2); and, if the next element cannot take them, what it would take.
fn log_caps_once(pipeline: &gst::Pipeline, element: &'static str, fields: &'static [&'static str]) {
    let pad = pipeline.by_name(element).and_then(|e| e.static_pad("src")).expect("the pipeline has the element");
    pad.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |pad, info| {
        let Some(gst::EventView::Caps(event)) = info.event().map(|e| e.view()) else { return gst::PadProbeReturn::Ok };
        if !sized(event.caps()) {
            return gst::PadProbeReturn::Ok; // dropped above: not what the decoder gets
        }
        let summary = caps_summary(event.caps(), fields);
        if changed(element, summary.clone()) {
            log::info!("{element} out: {summary}");
        }
        if let Some(peer) = pad.peer() {
            let takes = peer.query_caps(None);
            if !takes.can_intersect(event.caps()) {
                log::warn!("{element} out does not fit the next element, which takes {takes}");
            }
        }
        gst::PadProbeReturn::Remove
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use gstreamer_allocators::prelude::*;
    use gstreamer_video::{VideoFormat, VideoFrameFlags, VideoMeta};
    use std::os::fd::AsRawFd;
    use std::time::{Duration, Instant};

    const CLIP: &[u8] = include_bytes!("../../tests/fixtures/clip-1080p.h264");
    /// The wait for a sample that must come: a loaded host can hold the streaming thread back for seconds. A wait that
    /// must find nothing keeps a short bound (a late sample there only lets the test pass less often, never wrongly).
    const SLOW: gst::ClockTime = gst::ClockTime::from_seconds(10);

    fn caps(s: &str) -> gst::Caps {
        gst::init().unwrap();
        s.parse().unwrap()
    }

    #[test]
    fn error_text_puts_the_reason_first() {
        let debug = "../libs/gst/base/gstbasesrc.c(3132): gst_base_src_loop (): /GstPipeline:pipeline41/GstAppSrc:src:\nstreaming stopped, reason not-negotiated (-4)";
        assert_eq!(
            error_text("Internal data stream error.", Some(debug), "src"),
            "Internal data stream error. (streaming stopped, reason not-negotiated (-4)) [src]"
        );
        assert_eq!(error_text("Could not decode stream.", None, "dec"), "Could not decode stream. [dec]");
        let long = error_text("m", Some(&"x".repeat(500)), "dec");
        assert_eq!(long, format!("m ({}\u{2026}) [dec]", "x".repeat(DEBUG_CHARS)));
    }

    #[test]
    fn caps_summary_names_the_fields_present() {
        let c = caps("video/x-h264,stream-format=byte-stream,alignment=au,profile=high,level=(string)5.1,width=1920,height=1080,framerate=60/1,chroma-format=4:2:0");
        assert_eq!(caps_summary(&c, PARSE_FIELDS), "video/x-h264 stream-format=byte-stream alignment=au profile=high level=5.1 width=1920 height=1080 framerate=60/1");
    }

    #[test]
    fn parses_dma_drm_with_modifier() {
        let c = caps("video/x-raw(memory:DMABuf),format=DMA_DRM,drm-format=NV12:0x0700000000000004,width=1920,height=1080");
        let (info, modifier) = nv12_info(&c).unwrap();
        assert_eq!((info.width(), info.height(), modifier), (1920, 1080, 0x0700_0000_0000_0004));
    }

    #[test]
    fn parses_dma_drm_without_modifier_as_linear() {
        let c = caps("video/x-raw(memory:DMABuf),format=DMA_DRM,drm-format=NV12,width=1920,height=1080");
        let (info, modifier) = nv12_info(&c).unwrap();
        assert_eq!((info.width(), info.height(), modifier), (1920, 1080, 0));
        assert_eq!((info.offset()[1], info.stride()[1]), (1920 * 1080, 1920), "the NV12 default layout");
    }

    #[test]
    fn parses_plain_nv12_as_linear() {
        let (info, modifier) = nv12_info(&caps("video/x-raw(memory:DMABuf),format=NV12,width=1280,height=720")).unwrap();
        assert_eq!((info.width(), info.height(), modifier), (1280, 720, 0));
    }

    #[test]
    fn rejects_non_nv12() {
        for c in [
            "video/x-raw(memory:DMABuf),format=DMA_DRM,drm-format=YU12,width=1920,height=1080",
            "video/x-raw(memory:DMABuf),format=DMA_DRM,drm-format=NV21:0x0100000000000001,width=1920,height=1080",
            "video/x-raw,format=I420,width=1920,height=1080",
            "video/x-raw(memory:DMABuf),format=DMA_DRM,drm-format=NV12:zz,width=1920,height=1080",
            "video/x-raw(memory:DMABuf),format=DMA_DRM,width=1920,height=1080",
            "video/x-raw(memory:DMABuf),format=NV12,width=-1,height=1080",
            "video/x-h264",
        ] {
            assert!(nv12_info(&caps(c)).is_err(), "{c}");
        }
    }

    /// The capsfilter as `description` writes it. (A whole pipeline cannot be parsed here: no
    /// software element links to dmabuf caps.)
    #[test]
    fn sink_caps_accept_dma_drm_and_plain_nv12() {
        gst::init().unwrap();
        assert!(description(V4L2, NV12_CAPS).contains(&format!("capsfilter name=out caps=\"{NV12_CAPS}\"")));
        let out = gst::parse::bin_from_description(&format!("capsfilter name=out caps=\"{NV12_CAPS}\""), false).unwrap();
        let filter = out.by_name("out").unwrap().property::<gst::Caps>("caps");
        let accepts = |c: &str| filter.can_intersect(&caps(&format!("{c},width=1920,height=1080")));
        assert!(accepts("video/x-raw(memory:DMABuf),format=DMA_DRM,drm-format=NV12"));
        assert!(accepts("video/x-raw(memory:DMABuf),format=NV12"));
        assert!(!accepts("video/x-raw(memory:DMABuf),format=DMA_DRM,drm-format=YU12"));
        // The last resort: v4l2 with capture-io-mode=dmabuf still hands out dmabufs under these
        // caps, and from_sample rejects any buffer that is not one.
        assert!(accepts("video/x-raw,format=NV12"));
        assert!(!accepts("video/x-raw,format=I420"));
    }

    /// The appsink's last-sample would hold one more decoded frame, uncounted in HELD_DOWNSTREAM.
    #[test]
    fn appsink_keeps_no_last_sample() {
        assert!(!passthrough().sink.property::<bool>("enable-last-sample"));
    }

    /// A stand-in decoder that passes H.264 through to the appsink.
    fn passthrough() -> Decoder {
        gst::init().unwrap();
        Decoder::with(description("identity name=dec", "video/x-h264")).unwrap()
    }

    #[test]
    fn push_never_blocks_and_counts_drops() {
        let mut dec = passthrough(); // nothing pulls from the appsink, so the pipeline stalls
        let aus = gop::access_units(CLIP);
        let pushed = 3000; // about 14 MiB
        // A blocked push waits for ever (nothing pulls), so the bound only has to outlast a slow host, not time it.
        let (done, finished) = std::sync::mpsc::channel();
        let pusher = std::thread::spawn(move || {
            for (i, au) in aus.iter().cycle().take(pushed).enumerate() {
                dec.push(i as u64 * 16_667, au).unwrap();
            }
            done.send(()).unwrap();
            dec
        });
        finished.recv_timeout(Duration::from_secs(60)).expect("push blocked");
        let dec = pusher.join().unwrap();
        assert!(dec.input.src.current_level_bytes() <= MAX_QUEUED);
        assert!(dec.dropped() > 1000 && dec.dropped() < pushed as u64, "{} dropped", dec.dropped());
    }

    /// B-M2: after an access unit is dropped (the decoder 8 MiB behind), the pictures after it reference one never
    /// decoded: none reaches the decoder until the next IDR, which does, and so do the pictures after it.
    #[test]
    fn after_a_drop_nothing_is_fed_until_an_idr() {
        let mut dec = passthrough(); // nothing pulls until the first drop, so the pipeline stalls
        let aus = gop::access_units(CLIP);
        let au = |n: usize| aus[n % aus.len()];
        let mut n = 0;
        while dec.dropped() == 0 {
            dec.push(n as u64 * 16_667, au(n)).unwrap();
            n += 1;
            assert!(n < 5000, "no drop");
        }
        // What was queued before it, up to the last picture fed (the one at n - 1 was dropped).
        let last = (0..n - 1).rev().find(|&i| gop::is_picture(au(i))).unwrap() as u64 * 16_667;
        while dec.sink.try_pull_sample(SLOW).expect("what was queued before the drop").buffer().unwrap().pts().unwrap().useconds() != last {}
        let idr = (n..).find(|&i| gop::is_idr(au(i))).unwrap();
        assert!(idr > n, "a picture between the drop and the next IDR");
        for i in n..idr + 3 {
            dec.push(i as u64 * 16_667, au(i)).unwrap();
        }
        // In order: a picture fed before the IDR would be among the first three.
        let fed: Vec<u64> = (0..3).map(|_| dec.sink.try_pull_sample(SLOW).expect("fed").buffer().unwrap().pts().unwrap().useconds()).collect();
        assert_eq!(fed, (idr..idr + 3).map(|i| i as u64 * 16_667).collect::<Vec<_>>(), "the IDR first, then the pictures after it");
        assert!(dec.sink.try_pull_sample(gst::ClockTime::from_mseconds(300)).is_none(), "nothing else fed");
        assert_eq!(dec.dropped(), 1 + (idr - n) as u64, "the pictures skipped count as dropped");
    }

    /// B-M2: a decoded frame that can't be shown (here H.264, not NV12) is counted as dropped, and logged once a
    /// pipeline, not at every frame.
    #[test]
    fn a_bad_frame_logs_once_a_pipeline() {
        let mut dec = passthrough();
        for (i, au) in gop::access_units(CLIP).iter().enumerate() {
            dec.push(i as u64 * 16_667, au).unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(60);
        while dec.bad_frames < 60 && Instant::now() < deadline {
            assert!(dec.try_frame().is_none());
        }
        assert_eq!((dec.bad_frames, dec.dropped()), (60, 60), "each counted");
        assert_eq!(dec.bad_logged, 1, "one line for 60 bad frames");
        dec.restart().unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        while dec.bad_frames == 60 && Instant::now() < deadline {
            dec.try_frame();
        }
        assert_eq!(dec.bad_logged, 2, "a new pipeline logs its first again");
    }

    /// Fixture AUs 31-39 with each slice kept to its start code, NAL header and 3 more bytes and
    /// the rest overwritten with 0xFF: malformed H.264 that still gets past the parser.
    fn malformed(aus: &[&[u8]]) -> Vec<Vec<u8>> {
        aus[31..40]
            .iter()
            .map(|au| {
                let mut au = au.to_vec();
                let slices: Vec<_> = gop::nal_spans(&au).filter(|nal| matches!(au[nal.start] & 0x1f, 1..=5)).collect();
                for nal in slices {
                    au[(nal.start + 4).min(nal.end)..nal.end].fill(0xff);
                }
                au
            })
            .collect()
    }

    /// The Docker twin of decode_pi's `garbage_restarts_the_pipeline`, with avdec_h264 standing in.
    #[test]
    fn malformed_slices_reach_the_decoder_and_restart_recovers() {
        gst::init().unwrap();
        let mut dec = Decoder::with(description("avdec_h264 name=dec max-threads=1", "video/x-raw")).unwrap();
        let aus = gop::access_units(CLIP);
        let decoder_in = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = decoder_in.clone();
        let dec_sink = dec.pipeline.by_name("dec").unwrap().static_pad("sink").unwrap();
        dec_sink.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            gst::PadProbeReturn::Ok
        });
        let frames = |dec: &Decoder, wait| std::iter::from_fn(|| dec.sink.try_pull_sample(wait)).count();
        let mut pts = 0;
        let mut push = |dec: &mut Decoder, au: &[u8]| {
            pts += 16_667;
            dec.push(pts, au)
        };
        for au in &aus[..31] {
            push(&mut dec, au).unwrap(); // up to the IDR at 30, so the decoder takes what follows
            frames(&dec, gst::ClockTime::ZERO);
        }
        frames(&dec, gst::ClockTime::from_mseconds(500));
        let before = decoder_in.load(std::sync::atomic::Ordering::SeqCst);
        for au in malformed(&aus) {
            if push(&mut dec, &au).is_err() {
                break; // an error is fine
            }
            frames(&dec, gst::ClockTime::ZERO); // and so are concealed pictures
        }
        let reached = || decoder_in.load(std::sync::atomic::Ordering::SeqCst) - before;
        let deadline = Instant::now() + Duration::from_secs(60);
        while reached() < 9 && Instant::now() < deadline {
            frames(&dec, gst::ClockTime::from_mseconds(100));
        }
        let reached = reached();
        assert!(reached >= 9, "{reached} malformed access units reached the decoder");
        dec.restart().unwrap();
        frames(&dec, gst::ClockTime::from_mseconds(500)); // the replay
        let mut n = 0;
        for au in &aus {
            push(&mut dec, au).unwrap();
            n += frames(&dec, gst::ClockTime::ZERO);
        }
        while n < 55 && dec.sink.try_pull_sample(SLOW).is_some() {
            n += 1;
        }
        assert!(n >= 55, "{n} frames after restart()");
    }

    /// The image's h264parse (GStreamer 1.24) sends its byte-stream sink caps on at once, before
    /// any SPS: no profile, level or size. v4l2h264dec refuses them (not a subset of its caps), and
    /// appsrc stops with not-negotiated (R93). Its caps after the SPS must still get through.
    #[test]
    fn caps_before_the_sps_never_reach_the_decoder() {
        let mut dec = passthrough();
        let pad = |name: &str, dir: &str| dec.pipeline.by_name(name).unwrap().static_pad(dir).unwrap();
        let (parse_src, dec_sink) = (pad("parse", "src"), pad("dec", "sink"));
        parse_src.push_event(gst::event::Caps::new(&caps("video/x-h264,stream-format=byte-stream,alignment=au")));
        assert!(dec_sink.current_caps().is_none(), "premature caps reached the decoder");
        for (i, au) in gop::access_units(CLIP).iter().take(3).enumerate() {
            dec.push(i as u64 * 16_667, au).unwrap();
        }
        assert!(dec.sink.try_pull_sample(SLOW).is_some());
        let s = dec_sink.current_caps().unwrap();
        assert_eq!(s.structure(0).unwrap().get::<i32>("width"), Ok(1920));
    }

    /// The Pi's v4l2h264dec refused h264parse's `profile=baseline, level=4.2` caps: its lists come
    /// from bcm2835-codec's V4L2 menus (R95). A capsfilter with such lists stands in for it.
    #[test]
    fn decoder_profile_and_level_lists_do_not_block_the_stream() {
        gst::init().unwrap();
        let picky = "capsfilter name=dec caps=\"video/x-h264,stream-format=byte-stream,alignment=au,profile=(string){main,baseline},level=(string){1,2,3,4}\"";
        let mut dec = Decoder::with(description(picky, "video/x-h264")).unwrap();
        for (i, au) in gop::access_units(CLIP).iter().take(3).enumerate() {
            dec.push(i as u64 * 16_667, au).unwrap(); // the fixture is high 4.2
        }
        assert!(dec.sink.try_pull_sample(SLOW).is_some(), "no frame through");
        assert!(bus_error(&dec.pipeline).is_none());
    }

    /// The Pi's v4l2h264dec sink caps as the R95 photo showed them, less colorimetry 1:3:5:1 (left out so the
    /// drop test has one the decoder lacks).
    const PI_TAKES: &str = "video/x-h264,width=(int)[32,1920,2],height=(int)[32,1920,2],framerate=(fraction)[0/1,2147483647/1],stream-format=(string)byte-stream,alignment=(string)au,level=(string){1,1b,1.1,1.2,1.3,2,2.1,2.2,3,3.1,3.2,4,4.1,4.2,5,5.1},profile=(string){baseline,constrained-baseline,main,high},colorimetry=(string){bt709,bt601,smpte240m,bt2020},parsed=(boolean)true";
    const PARSE: &str = "video/x-h264,stream-format=(string)byte-stream,alignment=(string)au,width=(int)1920,height=(int)1080,framerate=(fraction)0/1,profile=(string)baseline,level=(string)4.2";

    #[test]
    fn fit_adds_parsed() {
        let takes = caps(PI_TAKES);
        let (out, dropped) = fit(&caps(&format!("{PARSE},colorimetry=(string)bt709")), &takes).unwrap();
        assert!(dropped.is_empty(), "{dropped:?}");
        assert!(out.is_fixed() && out.is_subset(&takes), "{out}");
        assert_eq!(out.structure(0).unwrap().get::<bool>("parsed"), Ok(true));
        assert_eq!(out.structure(0).unwrap().get::<&str>("level"), Ok("4.2"));
    }

    #[test]
    fn fit_drops_a_colorimetry_the_decoder_lacks() {
        let takes = caps(PI_TAKES);
        let (out, dropped) = fit(&caps(&format!("{PARSE},colorimetry=(string)1:3:5:1,parsed=(boolean)true")), &takes).unwrap();
        assert_eq!(dropped, ["colorimetry"]);
        assert!(out.is_fixed() && out.is_subset(&takes), "{out}");
        assert_eq!(out.structure(0).unwrap().get::<&str>("profile"), Ok("baseline"), "profile kept");
    }

    #[test]
    fn fit_leaves_caps_that_fit() {
        let takes = caps(PI_TAKES);
        let ok = caps(&format!("{PARSE},colorimetry=(string)bt709,parsed=(boolean)true"));
        assert_eq!(fit(&ok, &takes), Some((ok.clone(), vec![])));
    }

    /// M2: caps that never meet (a size the decoder lacks) are not fitted at all.
    #[test]
    fn fit_gives_up_on_caps_that_never_meet() {
        assert_eq!(fit(&caps(&PARSE.replace("1920", "4096")), &caps(PI_TAKES)), None);
    }

    /// I2: the caps dump is logged again only when the caps change.
    #[test]
    fn caps_dump_only_when_changed() {
        assert!(changed("test", "a".into()));
        assert!(!changed("test", "a".into()), "the same caps at a restart");
        assert!(changed("test", "b".into()));
        assert!(changed("test 2", "b".into()), "each kind on its own");
    }

    #[test]
    fn config_goes_in_front_of_the_next_picture() {
        let mut dec = passthrough();
        let aus = gop::access_units(CLIP);
        let sei = aus[0].windows(5).position(|w| w == [0, 0, 0, 1, 0x06]).unwrap();
        let (config, picture) = aus[0].split_at(sei); // AUD, SPS, PPS | SEI, IDR
        dec.push(1000, config).unwrap();
        dec.push(2000, &[0xff; 100]).unwrap(); // no picture: never reaches the parser on its own
        dec.push(3000, picture).unwrap();
        dec.push(4000, aus[1]).unwrap();
        let has = |s: &gst::Sample, nal: u8| s.buffer().unwrap().map_readable().unwrap().windows(4).any(|w| w == [0, 0, 1, nal]);
        let first = dec.sink.try_pull_sample(SLOW).unwrap();
        assert_eq!(first.buffer().unwrap().pts(), Some(gst::ClockTime::from_useconds(3000)));
        assert!(has(&first, 0x67) && has(&first, 0x68) && has(&first, 0x65), "SPS, PPS and IDR in one access unit");
        let second = dec.sink.try_pull_sample(SLOW).unwrap();
        assert_eq!(second.buffer().unwrap().pts(), Some(gst::ClockTime::from_useconds(4000)));
        assert!(!has(&second, 0x67));
        assert!(dec.sink.try_pull_sample(gst::ClockTime::from_mseconds(500)).is_none());
    }

    fn sample(memory: gst::Memory, meta: bool) -> gst::Sample {
        let mut buffer = gst::Buffer::new();
        let b = buffer.get_mut().unwrap();
        b.append_memory(memory);
        b.set_pts(gst::ClockTime::from_useconds(33_333));
        if meta {
            // A decoder's padded layout: 2048-byte rows, the chroma plane after 1088 rows.
            VideoMeta::add_full(b, VideoFrameFlags::empty(), VideoFormat::Nv12, 1920, 1080, &[0, 2048 * 1088], &[2048, 2048]).unwrap();
        }
        let caps = gstreamer_video::VideoInfo::builder(VideoFormat::Nv12, 1920, 1080).build().unwrap().to_caps().unwrap();
        gst::Sample::builder().buffer(&buffer).caps(&caps).build()
    }

    fn dmabuf() -> (gst::Memory, i32) {
        let file = std::fs::File::open("/dev/zero").unwrap(); // any fd will do: nothing maps it
        let raw = file.as_raw_fd();
        let mem = unsafe { gstreamer_allocators::DmaBufAllocator::new().alloc_dmabuf(file, 2048 * 1088 * 3 / 2) }.unwrap();
        (mem, raw)
    }

    #[test]
    fn frame_takes_the_dmabuf_and_the_video_meta_layout() {
        gst::init().unwrap();
        let (mem, raw) = dmabuf();
        let f = DecodedFrame::from_sample(sample(mem, true)).unwrap();
        assert_eq!((f.pts_us, f.width, f.height, f.modifier), (33_333, 1920, 1080, 0));
        assert_eq!((f.offsets, f.strides), ([0, 2048 * 1088], [2048, 2048]));
        assert_ne!(f.fd.as_raw_fd(), raw, "a dup, not the buffer's own fd");
        // Without a video meta, the caps' default layout.
        let (mem, _) = dmabuf();
        let f = DecodedFrame::from_sample(sample(mem, false)).unwrap();
        assert_eq!((f.offsets, f.strides), ([0, 1920 * 1080], [1920, 1920]));
    }

    #[test]
    fn frame_rejects_system_memory() {
        gst::init().unwrap();
        assert!(DecodedFrame::from_sample(sample(gst::Memory::with_size(16), false)).is_err());
    }
}

#[cfg(test)]
mod reload_plugin_tests {
    use gstreamer as gst;

    /// gst-plugins-good's `debug`: no other test makes its elements. (While a plugin is reloaded its elements are gone
    /// from the process's registry: reloading `coreelements` here failed the decoder tests' `identity` pipelines.)
    #[test]
    fn a_reloaded_plugin_has_its_elements_again() {
        gst::init().unwrap();
        assert!(super::reload_plugin("debug"));
        assert!(super::reload_plugin("debug"), "a second reload finds the file it remembered");
        assert!(gst::ElementFactory::make("progressreport").build().is_ok());
        assert!(!super::reload_plugin("no-such-plugin"));
    }
}
