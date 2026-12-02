// SPDX-License-Identifier: GPL-3.0-or-later
//! Album art (Task 24, R156). Tier 3: nothing here runs until a screen first asks for a picture (`Loader::want`),
//! and then on a thread of its own at nice 19 and the idle I/O class, so a scroll through albums never stalls the UI
//! or the audio.
//!
//! Where art comes from, in order: the file's embedded picture (lofty: the front cover, else the first), then
//! `cover`, `folder` or `front` `.jpg`, `.jpeg` or `.png` beside it, any case. The files are untrusted, so a picture
//! is at most 4 MiB and 4096 px a side, a progressive JPEG at most 32 scans, and the decoders are pure Rust
//! (zune-jpeg without its SIMD code, png), under catch_unwind; those caps bound each decode's memory and time.
//!
//! R112: art is decoded in software only. The Pi's codec block (whose firmware JPEG parser isn't memory-safe) stays
//! Android Auto's and the videos'.
//!
//! The rows' 128 px thumbnails are kept on the data partition (`media/art/`, PNG files written atomically, at most 8 MiB, the oldest
//! dropped), so a library seen once opens with its art; Now Playing's 512 px picture is made from the file each time.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::hash::Hash;
use std::io::{self, Cursor, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::SystemTime;

use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use super::tags::read_picture;

/// Now Playing's picture, and a row's, at most this many pixels a side.
pub const NOW_PX: u32 = 512;
pub const ROW_PX: u32 = 128;
/// A picture file, embedded or beside the track, is skipped above this size.
pub const PICTURE_BYTES: usize = 4 << 20;
/// A picture is skipped above this many pixels a side.
const SIDE: usize = 4096;
/// A progressive JPEG is skipped above this many scans (each a pass over the picture; zune's own cap is 100).
const SCANS: usize = 32;
/// Folder art's names, best first, and the extensions they may have.
const NAMES: [&str; 3] = ["cover", "folder", "front"];
const EXTS: [&str; 3] = ["jpg", "jpeg", "png"];
/// At most this many directory entries are read looking for folder art (R148's cap).
const PER_DIR: usize = 5_000;
/// Pictures asked for and not started: at most this many wait, the oldest dropped (rows scrolled past).
const WAITING: usize = 16;

/// An RGBA8 picture, `width` x `height`, rows of `width * 4` bytes.
#[derive(Clone, Debug, PartialEq)]
pub struct Art {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// The art of the media file `rel` in the source at `root`, at most `px` a side: its own picture, else its folder's;
/// g-batch: for a folder (the Folders view), its own cover. None if there is none that is within the caps and decodes,
/// or `rel` is not a plain path to a regular file or a folder.
pub fn find(root: &Path, rel: &Path, px: u32) -> Option<Art> {
    if rel.as_os_str().is_empty() || !rel.components().all(|c| matches!(c, Component::Normal(_))) {
        return None;
    }
    let path = root.join(rel);
    let meta = fs::symlink_metadata(&path).ok()?;
    if meta.is_dir() {
        return folder_picture(&path).and_then(|b| decode(&b, px));
    }
    if !meta.is_file() {
        return None;
    }
    let embedded = read_picture(&path, PICTURE_BYTES).and_then(|b| decode(&b, px));
    embedded.or_else(|| folder_picture(path.parent()?).and_then(|b| decode(&b, px)))
}

/// The best of `cover`, `folder` and `front` (.jpg, .jpeg, .png, any case) in `dir`: a regular file, not a link.
fn folder_picture(dir: &Path) -> Option<Vec<u8>> {
    let rank = |name: &[u8]| {
        let name = String::from_utf8_lossy(name).to_ascii_lowercase();
        let (stem, ext) = name.rsplit_once('.')?;
        EXTS.contains(&ext).then_some(())?;
        NAMES.iter().position(|n| *n == stem)
    };
    let mut found: Vec<(usize, PathBuf)> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .take(PER_DIR)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| Some((rank(e.file_name().as_bytes())?, e.path())))
        .collect();
    found.sort();
    found.into_iter().find_map(|(_, p)| read_capped(&p))
}

/// A file's bytes, if it is at most 4 MiB.
fn read_capped(p: &Path) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(p).ok()?.take(PICTURE_BYTES as u64 + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= PICTURE_BYTES).then_some(bytes)
}

/// A JPEG or PNG (by its first bytes) as RGBA, scaled down to fit `px` a side (never up); None if it is over 4 MiB or
/// 4096 px a side, damaged, or neither. Never panics.
pub fn decode(bytes: &[u8], px: u32) -> Option<Art> {
    if bytes.len() > PICTURE_BYTES || px == 0 {
        return None;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let (pixels, channels, w, h) = if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
            jpeg(bytes)?
        } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            png(bytes)?
        } else {
            return None;
        };
        shrink(&pixels, channels, w, h, px as usize)
    }))
    .ok()
    .flatten()
}

/// A JPEG's pixels, channels, width and height.
fn jpeg(bytes: &[u8]) -> Option<(Vec<u8>, usize, usize, usize)> {
    let options = DecoderOptions::default()
        .set_max_width(SIDE)
        .set_max_height(SIDE)
        .jpeg_set_max_scans(SCANS)
        .set_use_unsafe(false)
        .jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut d = JpegDecoder::new_with_options(Cursor::new(bytes), options);
    d.decode_headers().ok()?;
    let info = d.info()?;
    let (w, h) = (usize::from(info.width), usize::from(info.height));
    if w == 0 || h == 0 || w > SIDE || h > SIDE {
        return None;
    }
    let pixels = d.decode().ok()?;
    let channels = pixels.len() / (w * h);
    (pixels.len() == w * h * channels && (1..=4).contains(&channels)).then_some((pixels, channels, w, h))
}

/// A PNG's pixels (8 bits a channel, palettes expanded), channels, width and height.
fn png(bytes: &[u8]) -> Option<(Vec<u8>, usize, usize, usize)> {
    let limits = png::Limits { bytes: SIDE * SIDE * 4 };
    let mut d = png::Decoder::new_with_limits(Cursor::new(bytes), limits);
    d.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = d.read_info().ok()?;
    let (w, h) = (reader.info().width as usize, reader.info().height as usize);
    if w == 0 || h == 0 || w > SIDE || h > SIDE {
        return None;
    }
    let mut buf = vec![0; reader.output_buffer_size()?];
    let out = reader.next_frame(&mut buf).ok()?;
    let channels = out.color_type.samples();
    buf.truncate(out.buffer_size());
    (out.width as usize == w && out.height as usize == h && buf.len() == w * h * channels).then_some((buf, channels, w, h))
}

/// `pixels` (grey, grey and alpha, RGB or RGBA) as RGBA, its shape kept, scaled down to fit `px` a side by averaging
/// each box of source pixels.
fn shrink(pixels: &[u8], channels: usize, w: usize, h: usize, px: usize) -> Option<Art> {
    let scale = |a: usize, b: usize| (a * px / b.max(1)).max(1);
    let (dw, dh) = if w <= px && h <= px { (w, h) } else if w >= h { (px, scale(h, w)) } else { (scale(w, h), px) };
    let mut rgba = Vec::with_capacity(dw * dh * 4);
    for dy in 0..dh {
        let (y0, y1) = (dy * h / dh, ((dy + 1) * h / dh).max(dy * h / dh + 1));
        for dx in 0..dw {
            let (x0, x1) = (dx * w / dw, ((dx + 1) * w / dw).max(dx * w / dw + 1));
            let mut sum = [0u64; 4];
            for y in y0..y1 {
                for p in pixels.get((y * w + x0) * channels..(y * w + x1) * channels)?.chunks_exact(channels) {
                    let c = match *p {
                        [g] => [g, g, g, 255],
                        [g, a] => [g, g, g, a],
                        [r, g, b] => [r, g, b, 255],
                        [r, g, b, a] => [r, g, b, a],
                        _ => return None,
                    };
                    sum.iter_mut().zip(c).for_each(|(s, c)| *s += u64::from(c));
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as u64;
            rgba.extend(sum.map(|s| ((s + n / 2) / n) as u8));
        }
    }
    Some(Art { width: dw as u32, height: dh as u32, rgba })
}

/// The rows' thumbnails on the data partition: one file a key, `<hash>.png`, or `<hash>.none` for a file known to have no art;
/// written atomically, at most `cap` bytes in all, the oldest removed first. Best effort: a cache that can't be read
/// or written only makes the art slower.
pub struct Cache {
    dir: PathBuf,
    cap: u64,
}

impl Cache {
    pub fn new(dir: PathBuf, cap: u64) -> Cache {
        Cache { dir, cap }
    }

    /// Some(art), Some(None) for no art, or None if `key` isn't cached.
    pub fn get(&self, key: &str) -> Option<Option<Art>> {
        let name = hash(key);
        if self.dir.join(format!("{name}.none")).is_file() {
            return Some(None);
        }
        let bytes = read_capped(&self.dir.join(format!("{name}.png")))?;
        let (pixels, channels, w, h) = png(&bytes)?;
        Some(Some(shrink(&pixels, channels, w, h, SIDE)?))
    }

    /// Keeps `art` (or that there is none) for `key`, then removes the oldest files past the cap.
    pub fn put(&self, key: &str, art: Option<&Art>) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let name = hash(key);
        let bytes = match art {
            Some(a) => {
                let mut out = Vec::new();
                let mut e = png::Encoder::new(&mut out, a.width, a.height);
                e.set_color(png::ColorType::Rgba);
                e.set_depth(png::BitDepth::Eight);
                e.write_header().and_then(|mut w| w.write_image_data(&a.rgba)).map_err(io::Error::other)?;
                out
            }
            None => Vec::new(),
        };
        let (ext, other) = if art.is_some() { ("png", "none") } else { ("none", "png") };
        let _ = fs::remove_file(self.dir.join(format!("{name}.{other}")));
        crate::data::write_atomic(&self.dir.join(format!("{name}.{ext}")), &bytes)?;
        self.prune();
        Ok(())
    }

    /// The oldest files removed while there are more than `cap` bytes.
    fn prune(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else { return };
        let mut files: Vec<(SystemTime, u64, PathBuf)> = entries
            .flatten()
            .filter_map(|e| {
                let m = e.metadata().ok()?;
                Some((m.modified().ok()?, m.len(), e.path()))
            })
            .collect();
        let mut total: u64 = files.iter().map(|f| f.1).sum();
        files.sort();
        for (_, len, path) in files {
            if total <= self.cap {
                break;
            }
            if fs::remove_file(path).is_ok() {
                total -= len;
            }
        }
    }
}

/// FNV-1a, 64 bits, as 16 hex digits: a file name for a key that stays the same from one build to the next.
fn hash(key: &str) -> String {
    let h = key.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    format!("{h:016x}")
}

/// The `cap` items used last; the least recently used goes first.
pub struct Lru<K, V> {
    cap: usize,
    items: VecDeque<(K, V)>,
}

impl<K: PartialEq, V> Lru<K, V> {
    pub fn new(cap: usize) -> Self {
        Lru { cap, items: VecDeque::new() }
    }

    /// `k`'s value, now the most recently used.
    pub fn get(&mut self, k: &K) -> Option<&V> {
        let i = self.items.iter().position(|(x, _)| x == k)?;
        let item = self.items.remove(i)?;
        self.items.push_front(item);
        self.items.front().map(|(_, v)| v)
    }

    pub fn put(&mut self, k: K, v: V) {
        self.items.retain(|(x, _)| *x != k);
        self.items.push_front((k, v));
        self.items.truncate(self.cap);
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// A picture asked for: the media file `rel` of the source `source` (mounted at `root`), at most `px` a side.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Job {
    pub source: String,
    pub root: PathBuf,
    pub rel: PathBuf,
    pub px: u32,
}

/// The jobs waiting (newest last), and whether the loader is gone.
type Queue = (Mutex<(Vec<Job>, bool)>, Condvar);

/// Fetches pictures on a thread of its own, started at the first `want` (Tier 3): the newest job first, at most 16
/// waiting. Each comes back through `take`, with None for no art. The thread ends with the loader.
pub struct Loader {
    cache: Option<Cache>,
    queue: Arc<Queue>,
    done: Option<Receiver<(Job, Option<Art>)>>,
}

impl Loader {
    /// A loader keeping the rows' thumbnails in `cache`. Starts nothing.
    pub fn new(cache: Cache) -> Loader {
        Loader { cache: Some(cache), queue: Arc::new((Mutex::new((Vec::new(), false)), Condvar::new())), done: None }
    }

    /// Asks for `job`'s picture; past 16 waiting, the oldest is dropped.
    pub fn want(&mut self, job: Job) {
        if let Some(cache) = self.cache.take() {
            let (tx, rx) = channel();
            let queue = self.queue.clone();
            match std::thread::Builder::new().name("art".into()).spawn(move || work(&queue, &cache, &tx)) {
                Ok(_) => self.done = Some(rx),
                Err(e) => log::warn!("album art: {e}"),
            }
        }
        let mut q = self.queue.0.lock().unwrap_or_else(PoisonError::into_inner);
        q.0.retain(|j| *j != job);
        q.0.push(job);
        if q.0.len() > WAITING {
            q.0.remove(0);
        }
        self.queue.1.notify_one();
    }

    /// The pictures fetched since the last call.
    pub fn take(&mut self) -> Vec<(Job, Option<Art>)> {
        self.done.as_ref().map(|rx| rx.try_iter().collect()).unwrap_or_default()
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        self.queue.0.lock().unwrap_or_else(PoisonError::into_inner).1 = true;
        self.queue.1.notify_one();
    }
}

/// The loader's thread: low priority for good, then the newest job each time, a row's thumbnail through the cache.
fn work(queue: &Queue, cache: &Cache, done: &Sender<(Job, Option<Art>)>) {
    super::scan::lower_priority();
    loop {
        let job = {
            let mut q = queue.0.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if q.1 {
                    return;
                }
                if let Some(job) = q.0.pop() {
                    break job;
                }
                q = queue.1.wait(q).unwrap_or_else(PoisonError::into_inner);
            }
        };
        let art = if job.px <= ROW_PX { cached(cache, &job) } else { find(&job.root, &job.rel, job.px) };
        if done.send((job, art)).is_err() {
            return;
        }
    }
}

/// A row's thumbnail from the cache, keyed by the file's source, path, size and mtime; made and kept on a miss.
fn cached(cache: &Cache, job: &Job) -> Option<Art> {
    let meta = fs::symlink_metadata(job.root.join(&job.rel)).ok()?;
    let key = format!("{}\0{}\0{}\0{}\0{}", job.source, job.rel.display(), meta.len(), meta.mtime(), job.px);
    if let Some(hit) = cache.get(&key) {
        return hit;
    }
    let art = find(&job.root, &job.rel, job.px);
    if let Err(e) = cache.put(&key, art.as_ref()) {
        log::debug!("album art cache: {e}");
    }
    art
}
