// SPDX-License-Identifier: GPL-3.0-or-later
//! Direct KMS on one connector (spec 7.2): an exact 60 Hz mode, the video under the UI, and one
//! atomic commit per vblank.
//!
//! Plane roles: vc4 gives the primary plane an immutable zpos of 0 and its overlays zpos 1 to 17
//! (vc4_plane.c), so the primary is always the bottom plane. The video, which must sit under the
//! UI, goes on the primary and the UI on an overlay above it (layout A). If test commits show the
//! driver will not take that, the video goes on an overlay above a black primary (layout B, R14).
//! The mouse pointer goes on the CRTC's cursor plane, above both (R22). The Android Auto layout
//! moves the video plane's destination rect into a region of the screen, and the HVS scales.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::time::{Duration, Instant};

use drm::buffer::{self, Buffer as _, DrmFourcc, DrmModifier, PlanarBuffer};
use drm::control::atomic::AtomicModeReq;
use drm::control::dumbbuffer::{DumbBuffer, DumbMapping};
use drm::control::property::{self, ValueType};
use drm::control::{
    AtomicCommitFlags, Device as _, Event, FbCmd2Flags, Mode, ModeFlags, ModeTypeFlags, PlaneType, RawResourceHandle,
    ResourceHandle, connector, crtc, framebuffer,
};
use drm::{ClientCapability, Device as _, DriverCapability};

use aa_channels::Projection;

use gstreamer_video::prelude::VideoFrameExt;
use gstreamer_video::{VideoFormat, VideoFrameRef, VideoInfo};

use super::geometry::{Rect, fit_par, video_rects_in};
use super::mode::{ModeChoice, modes_60, pick_mode, pick_mode_capped};
use crate::media::pipeline::RawFrame;
use crate::video::decode::DecodedFrame;

// Every KMS property used here, by its kernel name (drm_mode_config.c, drm_blend.c, drm_plane.c).
const FB_ID: &str = "FB_ID";
/// On planes, and on the connector.
const CRTC_ID: &str = "CRTC_ID";
/// The source rectangle, in 16.16 fixed point.
const SRC: [&str; 4] = ["SRC_X", "SRC_Y", "SRC_W", "SRC_H"];
const DST: [&str; 4] = ["CRTC_X", "CRTC_Y", "CRTC_W", "CRTC_H"];
const ZPOS: &str = "zpos";
const BLEND: &str = "pixel blend mode";
const PREMULTIPLIED: &str = "Pre-multiplied";
const MODE_ID: &str = "MODE_ID";
const ACTIVE: &str = "ACTIVE";
/// Read only: primary, overlay or cursor.
const TYPE: &str = "type";

/// Longest `wait_vblank` waits for a page flip. A flip that never comes (vc4's "flip_done timed
/// out", around HDMI hotplug and monitor power changes) is then an error, not a silent hang.
pub const VBLANK_TIMEOUT: Duration = Duration::from_millis(500);

/// A cached video framebuffer unused for this many new frames is from a pool the decoder freed.
const EVICT_AFTER: u64 = 60;

/// Why `commit` failed. Nothing was committed either way.
#[derive(Debug, thiserror::Error)]
pub enum CommitError {
    /// The video frame could not be made a framebuffer: the display is fine without it.
    #[error("video frame: {0}")]
    Frame(String),
    #[error("{0}")]
    Display(String),
}

impl From<String> for CommitError {
    fn from(e: String) -> Self {
        Self::Display(e)
    }
}

/// What picking a card needs to know about it.
#[derive(Debug)]
pub struct CardInfo {
    pub driver: String,
    /// A connector reports a display.
    pub connected: bool,
}

/// The cards `Display::open_first` tries. On the Pi 4, vc4 (the display) and v3d (render only)
/// are card0 and card1 in whichever order they probed.
const CARDS: [&str; 3] = ["/dev/dri/card0", "/dev/dri/card1", "/dev/dri/card2"];

/// The card to use: the first with a display connected, else the first vc4 one (at boot its HDMI
/// may still be coming up, and opening it says so).
pub fn pick_card<'a>(cards: &[(&'a str, CardInfo)]) -> Option<&'a str> {
    let first = |want: &dyn Fn(&CardInfo) -> bool| cards.iter().find(|(_, c)| want(c)).map(|(path, _)| *path);
    first(&|c| c.connected).or_else(|| first(&|c| c.driver == "vc4"))
}

/// None if `path` is no card, or one without display resources.
fn card_info(path: &str) -> Option<CardInfo> {
    let card = Card(OpenOptions::new().read(true).write(true).open(path).ok()?);
    let driver = card.get_driver().ok()?.name().to_string_lossy().into_owned();
    let connectors = card.resource_handles().ok()?.connectors().to_vec();
    // The cached state: no EDID read here, open() probes the one it uses.
    let connected = connectors.into_iter().any(|c| card.get_connector(c, false).is_ok_and(|c| c.state() == connector::State::Connected));
    Some(CardInfo { driver, connected })
}

/// Where the video and the UI go (ruling R14).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Layout {
    /// The video on the primary plane, the UI on an overlay above it (R13).
    A,
    /// For a driver that rejects A: a black primary, the video on an overlay above it and the UI
    /// on another overlay above that.
    B,
}

/// A plane, as `plane_roles` and `cursor_plane` see it.
#[derive(Clone, Copy, Debug)]
pub struct PlaneCaps {
    pub kind: PlaneType,
    pub nv12: bool,
    pub argb: bool,
}

/// The planes a layout uses, as indices: the video's, the UI's, and layout B's black background.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Roles {
    pub video: usize,
    pub ui: usize,
    pub black: Option<usize>,
}

/// The planes `layout` needs, if `planes` has them.
pub fn plane_roles(layout: Layout, planes: &[PlaneCaps]) -> Option<Roles> {
    let find = |want: fn(&PlaneCaps) -> bool, not: Option<usize>| (0..planes.len()).find(|&i| Some(i) != not && want(&planes[i]));
    let ui = |video| find(|p| p.kind == PlaneType::Overlay && p.argb, Some(video));
    match layout {
        Layout::A => {
            let video = find(|p| p.kind == PlaneType::Primary && p.nv12, None)?;
            Some(Roles { video, ui: ui(video)?, black: None })
        }
        Layout::B => {
            let black = find(|p| p.kind == PlaneType::Primary && p.argb, None)?;
            let video = find(|p| p.kind == PlaneType::Overlay && p.nv12, None)?;
            Some(Roles { video, ui: ui(video)?, black: Some(black) })
        }
    }
}

/// The cursor plane that takes ARGB8888, if `planes` (this CRTC's) has one.
pub fn cursor_plane(planes: &[PlaneCaps]) -> Option<usize> {
    planes.iter().position(|p| p.kind == PlaneType::Cursor && p.argb)
}

/// The pointer, `#` black and `o` white, its tip at (0, 0).
const ARROW: [&str; 20] = [
    "#",
    "##",
    "#o#",
    "#oo#",
    "#ooo#",
    "#oooo#",
    "#ooooo#",
    "#oooooo#",
    "#ooooooo#",
    "#oooooooo#",
    "#ooooooooo#",
    "#oooooo#####",
    "#ooo#oo#",
    "#oo# #oo#",
    "#o#  #oo#",
    "##    #oo#",
    "#     #oo#",
    "       #oo#",
    "       #oo#",
    "        ##",
];

/// The mouse pointer as 32x32 ARGB8888, premultiplied: a white arrow with a black outline, its
/// tip (the hotspot) at (0, 0).
pub fn arrow_argb() -> [u32; 32 * 32] {
    let mut px = [0; 32 * 32];
    for (y, row) in ARROW.iter().enumerate() {
        for (x, c) in row.bytes().enumerate() {
            px[y * 32 + x] = match c {
                b'#' => 0xff00_0000,
                b'o' => 0xffff_ffff,
                _ => 0,
            };
        }
    }
    px
}

/// The first layout, A then B, whose planes exist and that `works` (test-only commits) accepts.
pub fn choose_layout(planes: &[PlaneCaps], mut works: impl FnMut(Layout, Roles) -> bool) -> Option<(Layout, Roles)> {
    [Layout::A, Layout::B].into_iter().find_map(|layout| {
        let roles = plane_roles(layout, planes)?;
        works(layout, roles).then_some((layout, roles))
    })
}

struct Card(File);

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl drm::Device for Card {}
impl drm::control::Device for Card {}

/// A KMS object and its properties, by name.
struct Object {
    id: RawResourceHandle,
    props: HashMap<String, (property::Info, property::RawValue)>,
}

impl Object {
    fn new<H: ResourceHandle>(card: &Card, handle: H) -> Result<Self, String> {
        let set = card.get_properties(handle).map_err(|e| format!("KMS properties: {e}"))?;
        let (ids, values) = set.as_props_and_values();
        let props = ids
            .iter()
            .zip(values)
            .map(|(&id, &value)| {
                let info = card.get_property(id).map_err(|e| format!("KMS property: {e}"))?;
                Ok((info.name().to_string_lossy().into_owned(), (info, value)))
            })
            .collect::<Result<_, String>>()?;
        Ok(Self { id: handle.into(), props })
    }

    fn set(&self, req: &mut AtomicModeReq, name: &str, value: u64) -> Result<(), String> {
        let (info, _) = self.props.get(name).ok_or_else(|| format!("KMS object {} has no {name:?} property", self.id))?;
        req.add_raw_property(self.id, info.handle(), value);
        Ok(())
    }

    /// Sets `zpos` as near `want` as its range allows, if the driver lets it change.
    fn set_zpos(&self, req: &mut AtomicModeReq, want: u64) {
        let Some((info, _)) = self.props.get(ZPOS).filter(|(info, _)| info.mutable()) else { return };
        let (min, max) = match *info.value_type() {
            ValueType::UnsignedRange(min, max) => (min, max),
            ValueType::Boolean => (0, 1), // how the drm crate types a 0..1 range
            _ => return,
        };
        req.add_raw_property(self.id, info.handle(), want.clamp(min, max));
    }

    fn set_premultiplied(&self, req: &mut AtomicModeReq) {
        let Some((info, _)) = self.props.get(BLEND) else { return };
        let ValueType::Enum(values) = info.value_type() else { return };
        if let Some(v) = values.values().1.iter().find(|v| v.name().to_bytes() == PREMULTIPLIED.as_bytes()) {
            req.add_raw_property(self.id, info.handle(), v.value());
        }
    }
}

fn id(handle: impl Into<u32>) -> u64 {
    handle.into().into()
}

/// Puts the `src` pixels of `fb` on `plane` at `dst`.
fn show(req: &mut AtomicModeReq, plane: &Object, crtc: RawResourceHandle, fb: framebuffer::Handle, src: Rect, dst: Rect) -> Result<(), String> {
    plane.set(req, FB_ID, id(fb))?;
    plane.set(req, CRTC_ID, id(crtc))?;
    place(req, plane, src, dst)
}

/// Moves `plane`'s picture: its `src` pixels to `dst`, scaled by the HVS.
fn place(req: &mut AtomicModeReq, plane: &Object, src: Rect, dst: Rect) -> Result<(), String> {
    for (name, v) in SRC.iter().zip([src.x as u64, src.y as u64, src.w.into(), src.h.into()]) {
        plane.set(req, name, v << 16)?;
    }
    for (name, v) in DST.iter().zip([i64::from(dst.x) as u64, i64::from(dst.y) as u64, dst.w.into(), dst.h.into()]) {
        plane.set(req, name, v)?;
    }
    Ok(())
}

/// An NV12 picture as DRM sees it: both planes in the one buffer object.
struct Nv12 {
    /// The visible size: a 1088-row buffer shows 1080.
    size: (u32, u32),
    gem: buffer::Handle,
    offsets: [u32; 2],
    strides: [u32; 2],
    modifier: u64,
}

impl PlanarBuffer for Nv12 {
    fn size(&self) -> (u32, u32) {
        self.size
    }
    fn format(&self) -> DrmFourcc {
        DrmFourcc::Nv12
    }
    fn modifier(&self) -> Option<DrmModifier> {
        Some(self.modifier.into())
    }
    fn pitches(&self) -> [u32; 4] {
        [self.strides[0], self.strides[1], 0, 0]
    }
    fn handles(&self) -> [Option<buffer::Handle>; 4] {
        [Some(self.gem), Some(self.gem), None, None]
    }
    fn offsets(&self) -> [u32; 4] {
        [self.offsets[0], self.offsets[1], 0, 0]
    }
}

/// A blank, linear NV12 framebuffer the size of the screen, for the test commits in `open`.
fn nv12_probe(card: &Card, (w, h): (u32, u32)) -> Result<(DumbBuffer, framebuffer::Handle), String> {
    let db = card.create_dumb_buffer((w, h * 3 / 2), DrmFourcc::R8, 8).map_err(|e| format!("NV12 test buffer: {e}"))?;
    let nv12 = Nv12 { size: (w, h), gem: db.handle(), offsets: [0, db.pitch() * h], strides: [db.pitch(); 2], modifier: 0 };
    match card.add_planar_framebuffer(&nv12, FbCmd2Flags::MODIFIERS) {
        Ok(fb) => Ok((db, fb)),
        Err(e) => {
            let _ = card.destroy_dumb_buffer(db);
            Err(format!("NV12 test framebuffer: {e}"))
        }
    }
}

struct UiBuffer {
    fb: framebuffer::Handle,
    map: DumbMapping<'static>,
}

fn ui_buffer(card: &Card, (w, h): (u32, u32)) -> Result<UiBuffer, String> {
    let db = card.create_dumb_buffer((w, h), DrmFourcc::Argb8888, 32).map_err(|e| format!("UI buffer: {e}"))?;
    if db.pitch() != w * 4 {
        return Err(format!("UI buffer rows are {} bytes, not {w}x4", db.pitch()));
    }
    let fb = card.add_framebuffer(&db, 32, 32).map_err(|e| format!("UI framebuffer: {e}"))?; // depth 32 is ARGB8888
    // shortcut: leaks the 32-byte buffer record so its mapping can outlive this call: 64 to 128 bytes per Display::open, and the display thread reopens only after errors; own the records in Display if reopens become routine.
    let map = card.map_dumb_buffer(Box::leak(Box::new(db))).map_err(|e| format!("UI buffer map: {e}"))?;
    Ok(UiBuffer { fb, map })
}

/// The cursor plane and its arrow, in a buffer of the size the driver says a cursor may be.
struct Cursor {
    plane: Object,
    buf: UiBuffer,
    size: (u32, u32),
}

impl Cursor {
    /// The arrow on `crtc`'s `plane`, if a test commit shows the driver takes it there.
    fn new(card: &Card, plane: Object, crtc: RawResourceHandle) -> Result<Self, String> {
        // DRM_CAP_CURSOR_*: "a valid width x height combination for the hardware cursor"; 64x64 if the driver gives none.
        let side = |cap| card.get_driver_capability(cap).map_or(64, |v| u32::try_from(v).unwrap_or(64)).max(32);
        let size = (side(DriverCapability::CursorWidth), side(DriverCapability::CursorHeight));
        let mut buf = ui_buffer(card, size).map_err(|e| format!("cursor {e}"))?;
        let arrow = arrow_argb();
        for (y, row) in buf.map.chunks_exact_mut(size.0 as usize * 4).take(size.1 as usize).enumerate() {
            for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let v = if x < 32 && y < 32 { arrow[y * 32 + x] } else { 0 };
                px.copy_from_slice(&v.to_le_bytes()); // ARGB8888 is little-endian: B, G, R, A
            }
        }
        let cursor = Self { plane, buf, size };
        let mut req = AtomicModeReq::new();
        cursor.place(&mut req, crtc, Some((0, 0)))?;
        card.atomic_commit(AtomicCommitFlags::TEST_ONLY, req).map_err(|e| format!("cursor plane rejected: {e}"))?;
        Ok(cursor)
    }

    /// Puts the arrow's tip at `pos` on `crtc`, or takes it off with `None`.
    fn place(&self, req: &mut AtomicModeReq, crtc: RawResourceHandle, pos: Option<(i32, i32)>) -> Result<(), String> {
        let Some((x, y)) = pos else {
            self.plane.set(req, FB_ID, 0)?;
            return self.plane.set(req, CRTC_ID, 0);
        };
        let (w, h) = self.size;
        show(req, &self.plane, crtc, self.buf.fb, Rect { x: 0, y: 0, w, h }, Rect { x, y, w, h })?;
        self.plane.set_zpos(req, u64::MAX); // the top of its range: above the UI
        self.plane.set_premultiplied(req);
        Ok(())
    }
}

/// The pointer's move since the last commit, and whether a rejected position was logged since the
/// display opened.
#[derive(Default)]
struct CursorMove {
    /// Where `set_cursor` moved it; `Some(None)` hides it.
    pending: Option<Option<(i32, i32)>>,
    rejected: bool,
}

impl CursorMove {
    /// Runs `commit` with the pending move (`None`: none). If the driver rejects the cursor shown,
    /// commits again with it hidden: the frame still goes out, and the pointer is back at its next
    /// move. Only a failure of that retry is the caller's error; the move then waits.
    fn commit<E: std::fmt::Display>(&mut self, mut commit: impl FnMut(Option<Option<(i32, i32)>>) -> Result<(), E>) -> Result<(), E> {
        let result = match (commit(self.pending), self.pending) {
            (Err(e), Some(Some(at))) => commit(Some(None)).inspect(|()| {
                if !std::mem::replace(&mut self.rejected, true) {
                    log::warn!("display: cursor plane rejected at {at:?}: {e}; the pointer is hidden there");
                }
            }),
            (result, _) => result,
        };
        if result.is_ok() {
            self.pending = None;
        }
        result
    }
}

/// Software frames' ring (R152): three linear NV12 dumb buffers, one being filled, one pending, one on screen.
const RAW_RING: usize = 3;

/// I420 planes (`src`, rows `strides` apart) into one NV12 buffer of rows `dst_stride` apart: the luma's `h` rows,
/// then the interleaved chroma from row `h` rounded up to even, which is where `Display::raw_frame`'s framebuffer puts
/// its second plane. Odd sizes take the last chroma sample whole. Panics if a buffer is too small for its sizes.
pub fn copy_i420_to_nv12(src: [&[u8]; 3], strides: [usize; 3], w: usize, h: usize, dst: &mut [u8], dst_stride: usize) {
    for (row, out) in dst.chunks_mut(dst_stride).take(h).enumerate() {
        out[..w].copy_from_slice(&src[0][row * strides[0]..][..w]);
    }
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let chroma = &mut dst[dst_stride * h.next_multiple_of(2)..];
    for (row, out) in chroma.chunks_mut(dst_stride).take(ch).enumerate() {
        let (u, v) = (&src[1][row * strides[1]..][..cw], &src[2][row * strides[2]..][..cw]);
        for (x, pair) in out[..cw * 2].as_chunks_mut::<2>().0.iter_mut().enumerate() {
            *pair = [u[x], v[x]];
        }
    }
}

/// One buffer of the ring: its GEM handle (freed with the ring), framebuffer and mapping.
struct RawBuf {
    gem: buffer::Handle,
    fb: framebuffer::Handle,
    map: DumbMapping<'static>,
    pitch: u32,
}

struct RawRing {
    size: (u32, u32),
    bufs: Vec<RawBuf>,
    next: usize,
}

impl RawRing {
    fn new(card: &Card, (w, h): (u32, u32)) -> Result<Self, String> {
        let (ew, eh) = ((w + 1) & !1, (h + 1) & !1);
        let bufs = (0..RAW_RING)
            .map(|_| {
                let db = card.create_dumb_buffer((ew, eh * 3 / 2), DrmFourcc::R8, 8).map_err(|e| format!("NV12 frame buffer: {e}"))?;
                let (gem, pitch) = (db.handle(), db.pitch());
                let nv12 = Nv12 { size: (w, h), gem, offsets: [0, pitch * eh], strides: [pitch; 2], modifier: 0 };
                let fb = card.add_planar_framebuffer(&nv12, FbCmd2Flags::MODIFIERS).map_err(|e| format!("NV12 framebuffer: {e}"))?;
                // shortcut: leaks each 32-byte buffer record so its mapping can be kept (ui_buffer's way); a few per
                // new video size, and the GEM is freed by handle in `free`.
                let map = card.map_dumb_buffer(Box::leak(Box::new(db))).map_err(|e| format!("NV12 frame map: {e}"))?;
                Ok(RawBuf { gem, fb, map, pitch })
            })
            .collect::<Result<_, String>>()?;
        Ok(Self { size: (w, h), bufs, next: 0 })
    }

    fn free(self, card: &Card) {
        for b in self.bufs {
            let _ = card.destroy_framebuffer(b.fb);
            drop(b.map);
            let _ = card.close_buffer(b.gem);
        }
    }
}

/// The dmabuf's inode and the frame's layout: [width, height], offsets, strides, modifier.
type FbKey = (u64, [u32; 2], [u32; 2], [u32; 2], u64);

struct CachedFb {
    fb: framebuffer::Handle,
    /// The `Display::frames` count when it was last committed.
    last_used: u64,
}

pub struct Display {
    card: Card,
    size: (u32, u32),
    /// The connector, and the planes this display holds (the video, the UI, the black primary of layout B, the cursor), so
    /// a second output on another connector keeps clear of them (`second_ctx`).
    con: u32,
    con_name: String,
    used_planes: Vec<u32>,
    crtc: Object,
    video_plane: Object,
    ui_plane: Object,
    ui: [UiBuffer; 2],
    /// Layout B's opaque black primary, kept while it is on screen.
    _black: Option<UiBuffer>,
    /// The UI buffer `ui_buffer` hands out; the other is on screen.
    back: usize,
    /// A commit is waiting for its page flip, and what it changes: the UI buffer, and the video
    /// (`Some(None)` turns it off).
    in_flight: bool,
    ui_flip: bool,
    video_flip: Option<Option<DecodedFrame>>,
    /// The video frame on screen, and the one it replaced, held for one more flip.
    current: Option<DecodedFrame>,
    previous: Option<DecodedFrame>,
    /// `clear_video` was called: the next commit turns the video plane off.
    clear: bool,
    fbs: HashMap<FbKey, CachedFb>,
    /// New video frames committed so far.
    frames: u64,
    /// The session's projection, which the video is cropped with; `None`: the display's own.
    projection: Option<Projection>,
    /// The Android Auto layout's region, which the video is fitted into; whether it changed since
    /// the last commit; and one the driver rejected on this display, which is shown full screen.
    region: Rect,
    moved: bool,
    rejected: Option<Rect>,
    /// None if the CRTC has no cursor plane that works.
    cursor: Option<Cursor>,
    cursor_move: CursorMove,
    /// The connector's 60 Hz sizes, for the settings page.
    modes: Vec<(u16, u16)>,
    refresh: u32,
    /// A local video is shown: whole frames in their own shape, not the phone's content area (R152).
    local: bool,
    raw: Option<RawRing>,
    /// The ring buffer `raw_frame` filled for the next commit, and its frame's size and pixel aspect ratio.
    raw_pending: Option<RawPending>,
}

/// A filled ring buffer: its index, and its frame's size and pixel aspect ratio.
type RawPending = (usize, (u32, u32), (i32, i32));

impl Display {
    /// Opens the card `pick_card` chooses from /dev/dri/card0 to card2.
    pub fn open_first(want: Option<(u16, u16)>) -> Result<Self, String> {
        let cards: Vec<_> = CARDS.iter().filter_map(|&path| Some((path, card_info(path)?))).collect();
        Self::open(pick_card(&cards).ok_or("no display connected (no DRM card has one, and none is vc4)")?, want)
    }

    /// Takes over `card` (say "/dev/dri/card1") as DRM master and sets its first connected display
    /// to the 60 Hz mode `pick_mode` takes for `want`, with the video plane off and a transparent
    /// UI, in the first plane layout that test commits (video on and off) show the driver takes.
    pub fn open(card: &str, want: Option<(u16, u16)>) -> Result<Self, String> {
        let path = card;
        let card = Card(OpenOptions::new().read(true).write(true).open(path).map_err(|e| format!("{path}: {e}"))?);
        card.acquire_master_lock()
            .map_err(|e| format!("{path}: not the DRM master ({e}); stop oneauto.service or any compositor"))?;
        for cap in [ClientCapability::UniversalPlanes, ClientCapability::Atomic] {
            card.set_client_capability(cap, true).map_err(|e| format!("{path}: no {cap:?} capability: {e}"))?;
        }
        let res = card.resource_handles().map_err(|e| format!("{path}: {e}"))?;
        let con = res
            .connectors()
            .iter()
            .filter_map(|&c| card.get_connector(c, true).ok())
            .find(|c| c.state() == connector::State::Connected)
            .ok_or("no display connected")?;
        let modes: Vec<Mode> = con.modes().iter().filter(|m| !m.flags().contains(ModeFlags::INTERLACE)).copied().collect();
        let choices: Vec<ModeChoice> = modes
            .iter()
            .map(|m| ModeChoice {
                width: m.size().0,
                height: m.size().1,
                refresh: m.vrefresh(),
                preferred: m.mode_type().contains(ModeTypeFlags::PREFERRED),
            })
            .collect();
        let mode = modes[pick_mode(&choices, want)?];
        let crtc = con
            .current_encoder()
            .into_iter()
            .chain(con.encoders().iter().copied())
            .filter_map(|e| card.get_encoder(e).ok())
            .find_map(|e| e.crtc().or_else(|| res.filter_crtcs(e.possible_crtcs()).first().copied()))
            .ok_or_else(|| format!("no CRTC for {con}"))?;
        let mut planes = Vec::new();
        for plane in card.plane_handles().map_err(|e| format!("{path}: {e}"))? {
            let Ok(info) = card.get_plane(plane) else { continue };
            if !res.filter_crtcs(info.possible_crtcs()).contains(&crtc) || info.crtc().is_some_and(|c| c != crtc) {
                continue;
            }
            let supports = |f: DrmFourcc| info.formats().contains(&(f as u32));
            let obj = Object::new(&card, plane)?;
            let Some(kind) = obj.props.get(TYPE).and_then(|&(_, v)| [PlaneType::Primary, PlaneType::Overlay, PlaneType::Cursor].into_iter().find(|&t| t as u64 == v)) else {
                continue;
            };
            planes.push((obj, PlaneCaps { kind, nv12: supports(DrmFourcc::Nv12), argb: supports(DrmFourcc::Argb8888) }));
        }
        let size = (u32::from(mode.size().0), u32::from(mode.size().1));
        let screen = Rect { x: 0, y: 0, w: size.0, h: size.1 };
        let ui = [ui_buffer(&card, size)?, ui_buffer(&card, size)?];
        let (con_obj, crtc_obj) = (Object::new(&card, con.handle())?, Object::new(&card, crtc)?);
        let blob: u64 = card.create_property_blob(&mode).map_err(|e| format!("mode blob: {e}"))?.into();
        // The modeset in `roles`, with `video` on the video plane, or the video plane off.
        let modeset = |roles: Roles, black: Option<framebuffer::Handle>, video: Option<framebuffer::Handle>| {
            let mut req = AtomicModeReq::new();
            con_obj.set(&mut req, CRTC_ID, id(crtc))?;
            crtc_obj.set(&mut req, MODE_ID, blob)?;
            crtc_obj.set(&mut req, ACTIVE, 1)?;
            if let (Some(i), Some(fb)) = (roles.black, black) {
                show(&mut req, &planes[i].0, crtc_obj.id, fb, screen, screen)?;
            }
            let up = u64::from(roles.black.is_some()); // layout B stacks both one higher
            let (video_plane, ui_plane) = (&planes[roles.video].0, &planes[roles.ui].0);
            match video {
                Some(fb) => show(&mut req, video_plane, crtc_obj.id, fb, screen, screen)?,
                None => {
                    video_plane.set(&mut req, FB_ID, 0)?;
                    video_plane.set(&mut req, CRTC_ID, 0)?;
                }
            }
            video_plane.set_zpos(&mut req, up);
            show(&mut req, ui_plane, crtc_obj.id, ui[0].fb, screen, screen)?;
            ui_plane.set_zpos(&mut req, 1 + up);
            ui_plane.set_premultiplied(&mut req);
            Ok::<_, String>(req)
        };
        let probe = nv12_probe(&card, size).inspect_err(|e| log::warn!("display: {e}; plane layouts tested with the video off only")).ok();
        let videos: Vec<_> = probe.iter().map(|&(_, fb)| Some(fb)).chain([None]).collect();
        let mut black: Option<UiBuffer> = None;
        let caps: Vec<PlaneCaps> = planes.iter().map(|p| p.1).collect();
        let chosen = choose_layout(&caps, |layout, roles| {
            if roles.black.is_some() && black.is_none() {
                black = ui_buffer(&card, size).inspect_err(|e| log::warn!("display: layout B background: {e}")).ok();
                if let Some(b) = &mut black {
                    b.map.as_chunks_mut::<4>().0.iter_mut().for_each(|px| *px = [0, 0, 0, 0xff]); // opaque black
                }
            }
            let black_fb = black.as_ref().map(|b| b.fb);
            if roles.black.is_some() && black_fb.is_none() {
                return false;
            }
            videos.iter().all(|&video| {
                let test = AtomicCommitFlags::TEST_ONLY | AtomicCommitFlags::ALLOW_MODESET;
                let tested = modeset(roles, black_fb, video).and_then(|req| card.atomic_commit(test, req).map_err(|e| e.to_string()));
                let state = if video.is_some() { "on" } else { "off" };
                tested.inspect_err(|e| log::info!("display: plane layout {layout:?} rejected, video {state}: {e}")).is_ok()
            })
        });
        if let Some((db, fb)) = probe {
            let _ = card.destroy_framebuffer(fb);
            let _ = card.destroy_dumb_buffer(db);
        }
        let used_planes: Vec<u32> = chosen
            .iter()
            .flat_map(|(_, r)| [Some(r.video), Some(r.ui), r.black])
            .flatten()
            .chain(cursor_plane(&caps))
            .map(|i| u32::from(planes[i].0.id))
            .collect();
        let (layout, roles) = chosen.ok_or_else(|| format!("no plane layout works on {con}: neither A (NV12 primary, ARGB8888 overlay) nor B (ARGB8888 primary, NV12 and ARGB8888 overlays)"))?;
        let black = black.filter(|_| roles.black.is_some());
        let black_fb = black.as_ref().map(|b| b.fb);
        card.atomic_commit(AtomicCommitFlags::ALLOW_MODESET, modeset(roles, black_fb, None)?).map_err(|e| format!("modeset on {con}: {e}"))?;
        let mut planes: Vec<Option<Object>> = planes.into_iter().map(|(obj, _)| Some(obj)).collect();
        let mut take = |i: usize| planes[i].take().expect("a layout's planes are distinct");
        let cursor = match cursor_plane(&caps) {
            Some(i) => Cursor::new(&card, take(i), crtc_obj.id).inspect_err(|e| log::warn!("display: {e}; the mouse works without a pointer")).ok(),
            None => {
                log::warn!("no cursor plane; the mouse works without a pointer");
                None
            }
        };
        let display = Display {
            size,
            con: u32::from(con.handle()),
            con_name: format!("{con}"),
            used_planes,
            crtc: crtc_obj,
            video_plane: take(roles.video),
            ui_plane: take(roles.ui),
            ui,
            _black: black,
            back: 1,
            in_flight: false,
            ui_flip: false,
            video_flip: None,
            current: None,
            previous: None,
            clear: false,
            fbs: HashMap::new(),
            frames: 0,
            projection: None,
            region: screen,
            moved: false,
            rejected: None,
            cursor,
            cursor_move: CursorMove::default(),
            modes: modes_60(&choices),
            refresh: mode.vrefresh(),
            local: false,
            raw: None,
            raw_pending: None,
            card,
        };
        log::info!("display {con} {}x{}@{} on CRTC {} ({path}, plane layout {layout:?})", size.0, size.1, mode.vrefresh(), u32::from(crtc));
        Ok(display)
    }

    /// What the second output needs from this display: the card's file (the same open file, so the same DRM master and
    /// capabilities), and what this display holds. `Send`: the second output runs on a thread of its own.
    pub fn second_ctx(&self) -> io::Result<SecondCtx> {
        Ok(SecondCtx { card: self.card.0.try_clone()?, taken_con: self.con, taken_crtc: u32::from(self.crtc.id), taken_planes: self.used_planes.clone() })
    }

    /// The connector's name ("HDMI-A-1"), for the Devices page's second-screen choice.
    pub fn connector_name(&self) -> &str {
        &self.con_name
    }

    /// The opened mode's refresh rate in Hz.
    pub fn refresh(&self) -> u32 {
        self.refresh
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Each size the connector has a 60 Hz mode for, once.
    pub fn modes(&self) -> &[(u16, u16)] {
        &self.modes
    }

    /// The projection of the session whose video is committed from now on.
    pub fn set_projection(&mut self, p: Option<Projection>) {
        self.projection = p;
    }

    /// True while a local video is committed: frames are placed by their own size and pixel aspect ratio.
    pub fn set_local(&mut self, local: bool) {
        self.local = local;
    }

    /// Copies a software decoder's I420 frame into the next of three dumb NV12 buffers, for the next commit (R152).
    /// The ring is made again when the size changes. // shortcut: a CPU copy (about 3 MB per 1080p frame); upgrade to
    /// GstDRMDumbAllocator buffers offered in the appsink's allocation query if hardware item M6-20 shows the display
    /// thread missing vblanks.
    pub fn raw_frame(&mut self, f: &RawFrame) -> Result<(), String> {
        let info = VideoInfo::from_caps(f.sample.caps().ok_or("no caps")?).map_err(|e| e.to_string())?;
        if info.format() != VideoFormat::I420 {
            return Err(format!("{:?}, not I420", info.format()));
        }
        let frame = VideoFrameRef::from_buffer_ref_readable(f.sample.buffer().ok_or("no buffer")?, &info).map_err(|e| e.to_string())?;
        let size = (info.width(), info.height());
        if self.raw.as_ref().map(|r| r.size) != Some(size) {
            self.raw_pending = None;
            if let Some(old) = self.raw.take() {
                old.free(&self.card);
            }
            self.raw = Some(RawRing::new(&self.card, size)?);
        }
        let ring = self.raw.as_mut().expect("made above");
        let i = ring.next;
        let buf = &mut ring.bufs[i];
        let plane = |p: u32| frame.plane_data(p).map_err(|e| e.to_string());
        let stride = |p: usize| usize::try_from(frame.plane_stride()[p]).map_err(|e| e.to_string());
        let (pitch, len) = (buf.pitch as usize, buf.map.len());
        copy_i420_to_nv12([plane(0)?, plane(1)?, plane(2)?], [stride(0)?, stride(1)?, stride(2)?], size.0 as usize, size.1 as usize, &mut buf.map[..len], pitch);
        ring.next = (i + 1) % RAW_RING;
        self.raw_pending = Some((i, size, f.par));
        Ok(())
    }

    /// Fits the video into `region` of the screen from the next commit (the whole screen: Full).
    /// Only the video plane's rects change; the frame on screen moves too.
    pub fn set_region(&mut self, region: Rect) {
        if region != self.region {
            (self.region, self.moved) = (region, true);
        }
    }

    /// Where the video goes: the region set, or the whole screen if the driver rejected it here.
    pub fn region(&self) -> Rect {
        if self.rejected == Some(self.region) { self.screen() } else { self.region }
    }

    fn screen(&self) -> Rect {
        Rect { x: 0, y: 0, w: self.size.0, h: self.size.1 }
    }

    /// Moves the mouse pointer's tip to `pos`, or hides it (`None`), in the next commit. Nothing
    /// without a cursor plane.
    pub fn set_cursor(&mut self, pos: Option<(i32, i32)>) {
        if self.cursor.is_some() {
            self.cursor_move.pending = Some(pos);
        }
    }

    /// The UI back buffer: ARGB8888 (bytes B, G, R, A), premultiplied, rows of width x 4 bytes.
    /// Draw the whole frame after `wait_vblank` and before the commit that shows it.
    /// The UI buffer `ui_buffer` hands out, read: the frame just drawn, before its commit (the second screen's mirror).
    pub fn ui_frame(&self) -> &[u8] {
        &self.ui[self.back].map[..(self.size.0 * self.size.1 * 4) as usize]
    }

    pub fn ui_buffer(&mut self) -> &mut [u8] {
        let len = (self.size.0 * self.size.1 * 4) as usize;
        &mut self.ui[self.back].map[..len]
    }

    /// One atomic commit, shown at the next vblank; `wait_vblank` must follow before the next.
    /// `Some` is a new video frame, held until two flips after it is replaced; `None` keeps the
    /// current one. `ui_changed` flips the UI to the buffer `ui_buffer` gave.
    pub fn commit(&mut self, video: Option<DecodedFrame>, ui_changed: bool) -> Result<(), CommitError> {
        if self.in_flight {
            return Err(CommitError::Display("commit before the last one's page flip".into()));
        }
        let mut req = AtomicModeReq::new();
        self.crtc.set(&mut req, ACTIVE, 1)?; // the CRTC in every commit, so every commit gets its flip event
        let (region, mut placed) = (self.region(), false);
        let raw = self.raw_pending.take().filter(|_| video.is_none() && !self.clear);
        let video_flip = match video {
            Some(frame) => {
                let fb = self.import(&frame).map_err(CommitError::Frame)?;
                // Only the phone's content area, filling the region (M2 notes 5.4): margins are cut off. A local video
                // shows whole, in its own shape, on the whole screen, whatever the Android Auto layout.
                let (src, dst) = match self.local {
                    true => (Rect { x: 0, y: 0, w: frame.width, h: frame.height }, fit_par(frame.width, frame.height, frame.par, self.size)),
                    false => video_rects_in(self.projection, (frame.width, frame.height), region),
                };
                show(&mut req, &self.video_plane, self.crtc.id, fb, src, dst)?;
                placed = !self.local; // the region's to test; a local video's is the screen
                Some(Some(frame))
            }
            None if raw.is_some() => {
                let ((i, (w, h), par), ring) = (raw.expect("checked"), self.raw.as_ref().expect("a pending frame has its ring"));
                show(&mut req, &self.video_plane, self.crtc.id, ring.bufs[i].fb, Rect { x: 0, y: 0, w, h }, fit_par(w, h, par, self.size))?;
                Some(None) // the dmabuf frames held go back to their decoder
            }
            None if self.clear => {
                self.video_plane.set(&mut req, FB_ID, 0)?;
                self.video_plane.set(&mut req, CRTC_ID, 0)?;
                Some(None)
            }
            None => {
                // A new region and no new frame (a still screen sends none): the one shown moves.
                if let Some(f) = self.current.as_ref().filter(|_| self.moved && !self.local) {
                    let (src, dst) = video_rects_in(self.projection, (f.width, f.height), region);
                    place(&mut req, &self.video_plane, src, dst)?;
                    placed = true;
                }
                None
            }
        };
        if ui_changed {
            self.ui_plane.set(&mut req, FB_ID, id(self.ui[self.back].fb))?;
        }
        let flags = AtomicCommitFlags::PAGE_FLIP_EVENT | AtomicCommitFlags::NONBLOCK;
        let (card, crtc, cursor) = (&self.card, self.crtc.id, &self.cursor);
        let committed = self.cursor_move.commit(|pos| {
            let mut req = req.clone();
            if let (Some(c), Some(pos)) = (cursor, pos) {
                c.place(&mut req, crtc, pos)?;
            }
            card.atomic_commit(flags, req).map_err(|e| format!("atomic commit: {e}"))
        });
        // A region the HVS will not scale into must not cost the video: full screen on this display.
        if let Err(e) = &committed
            && placed
            && region != self.screen()
        {
            log::warn!("display: the video in {region:?} was rejected ({e}); full screen on this display");
            (self.rejected, self.moved) = (Some(region), true);
        }
        committed?;
        (self.in_flight, self.ui_flip, self.video_flip, self.clear, self.moved) = (true, ui_changed, video_flip, false, false);
        Ok(())
    }

    /// Turns the video plane off in the next commit, so no frozen last frame stays on screen.
    pub fn clear_video(&mut self) -> Result<(), String> {
        self.clear = true;
        Ok(())
    }

    /// Blocks until the last commit's page flip; returns the flip's timestamp. After
    /// `VBLANK_TIMEOUT` without one it errs and the commit stays pending: wait again, or reopen.
    pub fn wait_vblank(&mut self) -> Result<Instant, String> {
        if !self.in_flight {
            return Err("wait_vblank with no commit waiting".into());
        }
        let crtc = crtc::Handle::from(self.crtc.id);
        let at = loop {
            match poll_readable(&self.card, VBLANK_TIMEOUT) {
                Ok(true) => {}
                Ok(false) => return Err(format!("no page flip in {} ms", VBLANK_TIMEOUT.as_millis())),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(format!("DRM events: {e}")),
            }
            let events = match self.card.receive_events() {
                Ok(events) => events,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(format!("DRM events: {e}")),
            };
            let flip = events.filter_map(|e| if let Event::PageFlip(f) = e { (f.crtc == crtc).then_some(f.duration) } else { None });
            if let Some(at) = flip.last() {
                break at;
            }
        };
        self.flipped();
        Ok(instant(at))
    }

    fn flipped(&mut self) {
        self.in_flight = false;
        // The old `previous` has now been off screen for a full flip: it goes back to the decoder.
        self.previous = self.video_flip.take().and_then(|next| std::mem::replace(&mut self.current, next));
        if std::mem::take(&mut self.ui_flip) {
            self.back ^= 1;
        }
        if self.current.is_none() && self.previous.is_none() {
            self.evict(|_| false); // no video on screen: its decoder pool may be gone
        }
    }

    /// The framebuffer for a frame's dmabuf, made the first time it comes and then cached: the
    /// decoder's pool hands the same buffers round again.
    fn import(&mut self, frame: &DecodedFrame) -> Result<framebuffer::Handle, String> {
        self.frames += 1;
        let frames = self.frames;
        self.evict(|c| frames - c.last_used <= EVICT_AFTER);
        let ino = rustix::fs::fstat(&frame.fd).map_err(|e| format!("dmabuf: {e}"))?.st_ino;
        let key = (ino, [frame.width, frame.height], frame.offsets, frame.strides, frame.modifier);
        if let Some(c) = self.fbs.get_mut(&key) {
            c.last_used = frames;
            return Ok(c.fb);
        }
        if frame.modifier == u64::from(DrmModifier::Invalid) {
            return Err("decoded frame has no DRM modifier".into());
        }
        let gem = self.card.prime_fd_to_buffer(frame.fd.as_fd()).map_err(|e| format!("PRIME import: {e}"))?;
        let nv12 = Nv12 { size: (frame.width, frame.height), gem, offsets: frame.offsets, strides: frame.strides, modifier: frame.modifier };
        let fb = self.card.add_planar_framebuffer(&nv12, FbCmd2Flags::MODIFIERS);
        let _ = self.card.close_buffer(gem); // the framebuffer holds its own reference
        let fb = fb.map_err(|e| format!("NV12 framebuffer: {e}"))?;
        self.fbs.insert(key, CachedFb { fb, last_used: frames });
        Ok(fb)
    }

    fn evict(&mut self, keep: impl Fn(&CachedFb) -> bool) {
        let card = &self.card;
        self.fbs.retain(|_, c| {
            let keep = keep(c);
            if !keep {
                let _ = card.destroy_framebuffer(c.fb);
            }
            keep
        });
    }
}

/// Waits up to `timeout` for `fd` to have something to read; false if the time ran out.
pub(crate) fn poll_readable(fd: impl AsFd, timeout: Duration) -> io::Result<bool> {
    let timeout = rustix::time::Timespec { tv_sec: timeout.as_secs() as i64, tv_nsec: timeout.subsec_nanos().into() };
    let mut fds = [rustix::event::PollFd::new(&fd, rustix::event::PollFlags::IN)];
    Ok(rustix::event::poll(&mut fds, Some(&timeout))? > 0)
}

/// The Instant of a CLOCK_MONOTONIC time (DRM's event clock), which is what Instant counts on Linux.
fn instant(at: Duration) -> Instant {
    let (mono, now) = (rustix::time::clock_gettime(rustix::time::ClockId::Monotonic), Instant::now());
    let mono = Duration::new(mono.tv_sec as u64, mono.tv_nsec as u32);
    now.checked_sub(mono.saturating_sub(at)).unwrap_or(now)
}

/// What `Display::second_ctx` hands the second output's thread.
pub struct SecondCtx {
    card: File,
    taken_con: u32,
    taken_crtc: u32,
    taken_planes: Vec<u32>,
}

/// The second screen: another connected connector on the same card, its own CRTC, one plane (an ARGB8888 UI buffer, two of
/// them swapped) and no video. Untested on hardware (docs/design/storage.md): written to the same KMS calls `Display` uses.
/// Its commits are synchronous and ask for no page-flip event, so the shared file's event queue is the main display's alone.
pub struct SecondOutput {
    card: Card,
    size: (u32, u32),
    con: Object,
    crtc: Object,
    plane: Object,
    bufs: [UiBuffer; 2],
    back: usize,
    pub name: String,
}

impl SecondOutput {
    pub fn open(ctx: SecondCtx) -> Result<Self, String> {
        let card = Card(ctx.card);
        let res = card.resource_handles().map_err(|e| format!("second output: {e}"))?;
        let con = res
            .connectors()
            .iter()
            .filter(|&&c| u32::from(c) != ctx.taken_con)
            .filter_map(|&c| card.get_connector(c, true).ok())
            // HDMI only (the DSI panel is the main screen's, and nothing else is a monitor).
            .find(|c| c.state() == connector::State::Connected && c.interface() == connector::Interface::HDMIA)
            .ok_or("no second HDMI display connected")?;
        let modes: Vec<Mode> = con.modes().iter().filter(|m| !m.flags().contains(ModeFlags::INTERLACE)).copied().collect();
        let choices: Vec<ModeChoice> = modes
            .iter()
            .map(|m| ModeChoice { width: m.size().0, height: m.size().1, refresh: m.vrefresh(), preferred: m.mode_type().contains(ModeTypeFlags::PREFERRED) })
            .collect();
        let mode = modes[pick_mode_capped(&choices)?];
        let free = |c: &crtc::Handle| u32::from(*c) != ctx.taken_crtc;
        let crtc = con
            .current_encoder()
            .into_iter()
            .chain(con.encoders().iter().copied())
            .filter_map(|e| card.get_encoder(e).ok())
            .find_map(|e| e.crtc().filter(free).or_else(|| res.filter_crtcs(e.possible_crtcs()).into_iter().find(free)))
            .ok_or_else(|| format!("no free CRTC for {con}"))?;
        // One plane for this CRTC that the main display does not hold and that takes ARGB8888: the primary first.
        let mut best: Option<(bool, Object)> = None;
        for plane in card.plane_handles().map_err(|e| format!("second output: {e}"))? {
            let Ok(info) = card.get_plane(plane) else { continue };
            if ctx.taken_planes.contains(&u32::from(plane)) || !res.filter_crtcs(info.possible_crtcs()).contains(&crtc) || info.crtc().is_some_and(|c| c != crtc) {
                continue;
            }
            if !info.formats().contains(&(DrmFourcc::Argb8888 as u32)) {
                continue;
            }
            let obj = Object::new(&card, plane)?;
            let kind = obj.props.get(TYPE).map(|&(_, v)| v);
            let primary = kind == Some(PlaneType::Primary as u64);
            if (primary || kind == Some(PlaneType::Overlay as u64)) && best.as_ref().is_none_or(|b| primary && !b.0) {
                best = Some((primary, obj));
            }
        }
        let plane = best.ok_or_else(|| format!("no free plane for {con}"))?.1;
        let size = (u32::from(mode.size().0), u32::from(mode.size().1));
        let screen = Rect { x: 0, y: 0, w: size.0, h: size.1 };
        let bufs = [ui_buffer(&card, size)?, ui_buffer(&card, size)?];
        let (con_obj, crtc_obj) = (Object::new(&card, con.handle())?, Object::new(&card, crtc)?);
        let blob: u64 = card.create_property_blob(&mode).map_err(|e| format!("mode blob: {e}"))?.into();
        let mut req = AtomicModeReq::new();
        con_obj.set(&mut req, CRTC_ID, id(crtc))?;
        crtc_obj.set(&mut req, MODE_ID, blob)?;
        crtc_obj.set(&mut req, ACTIVE, 1)?;
        show(&mut req, &plane, crtc_obj.id, bufs[0].fb, screen, screen)?;
        card.atomic_commit(AtomicCommitFlags::TEST_ONLY | AtomicCommitFlags::ALLOW_MODESET, req.clone()).map_err(|e| format!("second output on {con}: the driver refused: {e}"))?;
        card.atomic_commit(AtomicCommitFlags::ALLOW_MODESET, req).map_err(|e| format!("modeset on {con}: {e}"))?;
        let name = format!("{con}");
        log::info!("second display {name} {}x{}@{} on CRTC {}", size.0, size.1, mode.vrefresh(), u32::from(crtc));
        Ok(SecondOutput { card, size, con: con_obj, crtc: crtc_obj, plane, bufs, back: 1, name })
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// The buffer to draw the next picture into (premultiplied ARGB8888, B G R A), the one not on screen.
    pub fn buffer(&mut self) -> &mut [u8] {
        let len = (self.size.0 * self.size.1 * 4) as usize;
        &mut self.bufs[self.back].map[..len]
    }

    /// Shows what `buffer` holds: one blocking atomic commit (no event asked for), then the buffers swap.
    pub fn present(&mut self) -> Result<(), String> {
        let mut req = AtomicModeReq::new();
        self.plane.set(&mut req, FB_ID, id(self.bufs[self.back].fb))?;
        self.card.atomic_commit(AtomicCommitFlags::empty(), req).map_err(|e| format!("second output: {e}"))?;
        self.back ^= 1;
        Ok(())
    }

    /// The output off (a monitor with no signal sleeps) and the card file given back.
    pub fn close(self) {
        let mut req = AtomicModeReq::new();
        let off = (|| {
            self.plane.set(&mut req, FB_ID, 0)?;
            self.plane.set(&mut req, CRTC_ID, 0)?;
            self.con.set(&mut req, CRTC_ID, 0)?;
            self.crtc.set(&mut req, ACTIVE, 0)
        })();
        if off.is_ok() {
            let _ = self.card.atomic_commit(AtomicCommitFlags::ALLOW_MODESET, req);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn pick_card_takes_the_first_with_a_display_then_vc4() {
        let card = |driver: &str, connected| CardInfo { driver: driver.into(), connected };
        // The Pi 4: v3d only renders, vc4 drives HDMI, in either probe order.
        assert_eq!(pick_card(&[("card0", card("v3d", false)), ("card1", card("vc4", true))]), Some("card1"));
        assert_eq!(pick_card(&[("card0", card("vc4", true)), ("card1", card("v3d", false))]), Some("card0"));
        // HDMI still coming up at boot: vc4 anyway, so opening it says what is missing.
        assert_eq!(pick_card(&[("card0", card("v3d", false)), ("card1", card("vc4", false))]), Some("card1"));
        // A display on another driver wins over an idle vc4.
        assert_eq!(pick_card(&[("card0", card("vc4", false)), ("card1", card("udl", true))]), Some("card1"));
        assert_eq!(pick_card(&[("card0", card("v3d", false))]), None);
        assert_eq!(pick_card(&[]), None);
    }

    #[test]
    fn layout_b_when_the_driver_rejects_a() {
        let (primary, overlay) = (PlaneType::Primary, PlaneType::Overlay);
        let plane = |kind, nv12, argb| PlaneCaps { kind, nv12, argb };
        // vc4: a primary and overlays, all of them taking NV12 and ARGB8888.
        let vc4 = [plane(primary, true, true), plane(overlay, true, true), plane(overlay, true, true)];
        assert_eq!(choose_layout(&vc4, |_, _| true), Some((Layout::A, Roles { video: 0, ui: 1, black: None })));
        let mut tried = Vec::new();
        let rejects_a = choose_layout(&vc4, |layout, _| {
            tried.push(layout);
            layout == Layout::B
        });
        assert_eq!(rejects_a, Some((Layout::B, Roles { video: 1, ui: 2, black: Some(0) })));
        assert_eq!(tried, [Layout::A, Layout::B]);
        // No NV12 on the primary: B, without testing A.
        let mut tried = Vec::new();
        let planes = [plane(primary, false, true), plane(overlay, false, true), plane(overlay, true, false)];
        let chosen = choose_layout(&planes, |layout, _| {
            tried.push(layout);
            true
        });
        assert_eq!(chosen, Some((Layout::B, Roles { video: 2, ui: 1, black: Some(0) })));
        assert_eq!(tried, [Layout::B]);
        // One overlay is not enough for B.
        assert_eq!(choose_layout(&vc4[..2], |layout, _| layout == Layout::B), None);
        // The cursor plane is the pointer's (R22), never the video's or the UI's.
        let cursor = plane(PlaneType::Cursor, true, true);
        assert_eq!(choose_layout(&[vc4[0], cursor, vc4[1]], |_, _| true), Some((Layout::A, Roles { video: 0, ui: 2, black: None })));
        assert_eq!(choose_layout(&[vc4[0], cursor, vc4[1]], |layout, _| layout == Layout::B), None);
        assert_eq!(choose_layout(&[], |_, _| true), None);
    }

    /// A cursor position the driver rejects costs neither the frame nor a display error (run.rs
    /// counts one only when `commit` errs): the same commit goes out with the pointer hidden.
    #[test]
    fn cursor_rejection_retries_without_cursor_and_counts_no_error() {
        let edge = Some(Some((1919, 1079)));
        let mut m = CursorMove { pending: edge, rejected: false };
        let mut tried = Vec::new();
        let result = m.commit(|pos| {
            tried.push(pos);
            if pos == edge { Err("Invalid argument") } else { Ok(()) }
        });
        assert_eq!(result, Ok(()));
        assert_eq!(tried, [edge, Some(None)], "the same commit again, the pointer hidden");
        tried.clear();
        m.commit(|pos| {
            tried.push(pos);
            Ok::<_, &str>(())
        })
        .unwrap();
        assert_eq!(tried, [None], "the next frame carries no stale move");
        // A failed retry is a display error; the move waits for the next commit.
        m.pending = Some(Some((5, 5)));
        assert_eq!(m.commit(|_| Err("No such device")), Err("No such device"));
        assert_eq!(m.pending, Some(Some((5, 5))));
        // Only a shown cursor is retried without it.
        let mut n = 0;
        for pending in [None, Some(None)] {
            m.pending = pending;
            assert!(m.commit(|_| Err::<(), _>({ n += 1; "Invalid argument" })).is_err());
        }
        assert_eq!(n, 2);
    }

    #[test]
    fn poll_readable_times_out_on_a_silent_fd() {
        let (reader, _writer) = io::pipe().unwrap();
        let start = Instant::now();
        assert!(!poll_readable(&reader, Duration::from_millis(50)).unwrap());
        assert!(start.elapsed() >= Duration::from_millis(50), "{:?}", start.elapsed());
    }

    #[test]
    fn poll_readable_returns_when_data_arrives() {
        let (reader, mut writer) = io::pipe().unwrap();
        let start = Instant::now();
        let write = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            writer.write_all(b"x").unwrap();
        });
        assert!(poll_readable(&reader, Duration::from_secs(5)).unwrap());
        assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
        write.join().unwrap();
    }
}

