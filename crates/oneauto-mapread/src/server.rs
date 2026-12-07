// SPDX-License-Identifier: GPL-3.0-or-later
//! The map reader's side of the protocol (oneauto_maps::proto): the map files OneAuto names, each checked to be a
//! regular file in a volume's `maps` folder and opened without following a link at any step; their tiles read and
//! decoded to the one format OneAuto draws. Everything read is untrusted (any USB drive): bounded in size, entries,
//! depth, pixels and memory (crate::pmtiles' caps, the decoder's limits, `ROOTS` for all files' root directories); a
//! file found bad is closed and named to OneAuto with the reason.

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Result};
use std::os::unix::net::UnixStream;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use oneauto_maps::proto::{self, LINE, LabelLang, Reply, Req, Style};
use oneauto_maps::tiles::{FILES, SIZE, TILE_BYTES};

use crate::pmtiles::{Archive, Kind, Leaves, bad};

/// All open files' root directories, parsed, at most (each is 8 MiB at most: crate::pmtiles::ENTRIES).
pub const ROOTS: usize = 16 << 20;
/// A tile's image: 256 or 512 px a side (a 512 px one is halved), and what its decoder may allocate.
const PX_MAX: u32 = 512;
const DECODE_ALLOC: u64 = 8 << 20;
/// How long a reply may wait for OneAuto to read it.
const WRITE: Duration = Duration::from_secs(5);

/// `path` opened, if it is a regular file `<media>/<volume>/maps/<name>.pmtiles`: no `..`, and no step a link (each
/// directory and the file opened with O_NOFOLLOW, one from the other), no FIFO or device (opened non-blocking, then
/// checked).
pub fn open_map(media: &Path, path: &str) -> Result<File> {
    use rustix::fs::{Mode, OFlags, openat};
    let rest = Path::new(path).strip_prefix(media).map_err(|_| bad("not on a volume under the media folder"))?;
    let parts: Vec<&std::ffi::OsStr> = rest.components().map(|c| if let Component::Normal(n) = c { Ok(n) } else { Err(bad("not a plain path")) }).collect::<Result<_>>()?;
    let [vol, maps, name] = parts[..] else { return Err(bad("not in a volume's maps folder")) };
    if maps != "maps" || !Path::new(name).extension().is_some_and(|x| x.eq_ignore_ascii_case("pmtiles")) {
        return Err(bad("not a .pmtiles file in a maps folder"));
    }
    let dir = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let root = rustix::fs::open(media, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?;
    let v = openat(&root, vol, dir, Mode::empty())?;
    let m = openat(&v, maps, dir, Mode::empty())?;
    let f = openat(&m, name, OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC, Mode::empty())?;
    let f = File::from(f);
    if !f.metadata()?.is_file() {
        return Err(bad("not a regular file"));
    }
    Ok(f)
}

/// Tile bytes as 256×256 RGB: PNG, JPEG or WebP, 256 or 512 px square (a 512 px tile is halved); anything larger is
/// refused from its header, before the decoder allocates.
pub fn decode(b: &[u8], kind: Kind) -> Result<Vec<u8>> {
    let fmt = match kind {
        Kind::Png => image::ImageFormat::Png,
        Kind::Jpeg => image::ImageFormat::Jpeg,
        Kind::Webp => image::ImageFormat::WebP,
        Kind::Mvt => return Err(bad("a vector tile is drawn by `draw`, not decoded")),
    };
    let mut r = image::ImageReader::with_format(std::io::Cursor::new(b), fmt);
    let mut limits = image::Limits::default();
    (limits.max_image_width, limits.max_image_height, limits.max_alloc) = (Some(PX_MAX), Some(PX_MAX), Some(DECODE_ALLOC));
    r.limits(limits);
    let img = r.decode().map_err(|e| bad(format!("not a {kind:?} tile OneAuto reads ({e})")))?.to_rgb8();
    match img.dimensions() {
        (256, 256) => Ok(img.into_raw()),
        // shortcut: 512 px ("retina") tiles are halved, losing their detail; draw them at 512 if such maps are used.
        (512, 512) => {
            let raw = img.as_raw();
            let mut px = Vec::with_capacity(TILE_BYTES);
            for r in 0..SIZE {
                for c in 0..SIZE {
                    let i = (r * 2 * 512 + c * 2) * 3;
                    px.extend_from_slice(&raw[i..i + 3]);
                }
            }
            Ok(px)
        }
        (w, h) => Err(bad(format!("a {w}×{h} tile: OneAuto draws 256 or 512 px square tiles"))),
    }
}

/// Vector tiles may be drawn from an ancestor this many zoom levels up (overzoom): past that the shapes are magnified
/// beyond use and the tile is absent, as a raster map's is past its deepest zoom.
pub const OVERZOOM: u8 = 6;

/// A vector tile's bytes drawn as 256×256 RGB: tile z/x/y from data of zoom `data_z`.
pub fn draw(b: &[u8], style: Style, at: (u8, u32, u32), data_z: u8) -> Result<Vec<u8>> {
    draw_in(b, style, at, data_z, LabelLang::Auto)
}

/// `draw`, the labels' names chosen by `lang`.
pub fn draw_in(b: &[u8], style: Style, (z, x, y): (u8, u32, u32), data_z: u8, lang: LabelLang) -> Result<Vec<u8>> {
    let tile = crate::mvt::decode(b).map_err(bad)?;
    Ok(crate::render::render_in(&tile, crate::style::palette(style), z, crate::render::View::child(z, x, y, data_z), lang))
}

/// Tile z/x/y from `a`: PNG, JPEG or WebP decoded as stored; a vector tile drawn in `style`, from its ancestor at the
/// archive's deepest zoom when deeper than that (up to `OVERZOOM` levels).
pub fn tile_rgb(a: &mut Archive, leaves: &mut Leaves, at: (u8, u32, u32), style: Style) -> Result<Option<Vec<u8>>> {
    tile_rgb_in(a, leaves, at, style, LabelLang::Auto)
}

/// `tile_rgb`, the labels' names chosen by `lang`.
pub fn tile_rgb_in(a: &mut Archive, leaves: &mut Leaves, (z, x, y): (u8, u32, u32), style: Style, lang: LabelLang) -> Result<Option<Vec<u8>>> {
    if a.header.kind != Kind::Mvt {
        return a.tile(leaves, z, x, y)?.map(|b| decode(&b, a.header.kind)).transpose();
    }
    let dz = z.saturating_sub(a.header.max_zoom);
    if dz > OVERZOOM {
        return Ok(None);
    }
    let (pz, px, py) = (z - dz, x >> dz, y >> dz);
    a.tile(leaves, pz, px, py)?.map(|b| draw_in(&b, style, (z, x, y), pz, lang)).transpose()
}

/// One OneAuto link's state: the files it opened (the most detailed first), and their leaves.
pub struct Server {
    media: PathBuf,
    maps: Vec<Archive>,
    /// `open` requests so far on this link (a file's id: the place `Broken` names).
    opened: usize,
    leaves: Leaves,
}

impl Server {
    pub fn new(media: &Path) -> Server {
        Server { media: media.to_path_buf(), maps: Vec::new(), opened: 0, leaves: Leaves::default() }
    }

    /// One request line (without its newline), answered.
    pub fn handle(&mut self, line: &str) -> Reply {
        match Req::parse(line) {
            None => Reply::Refused("not a request".into()),
            Some(Req::Open(path)) => {
                let id = self.opened;
                self.opened += 1;
                match self.open(&path, id) {
                    Ok(info) => Reply::File(info),
                    Err(e) => Reply::Refused(e.to_string()),
                }
            }
            Some(Req::Tile(k)) => self.tile(k, Style::Day, LabelLang::Auto),
            Some(Req::Styled(k, s)) => self.tile(k, s, LabelLang::Auto),
            Some(Req::Labeled(k, s, l)) => self.tile(k, s, l),
        }
    }

    fn tile(&mut self, key @ (z, x, y): (u8, u32, u32), style: Style, lang: LabelLang) -> Reply {
        let mut i = 0;
        while i < self.maps.len() {
            let a = &mut self.maps[i];
            match tile_rgb_in(a, &mut self.leaves, key, style, lang) {
                Ok(Some(px)) => return Reply::Tile(Arc::new(px)),
                Ok(None) => i += 1,
                // The file is closed: a crafted or damaged one is not read again.
                Err(e) => {
                    let id = self.maps.remove(i).id;
                    self.leaves.forget(id);
                    return Reply::Broken(id, format!("tile {z}/{x}/{y}: {e}"));
                }
            }
        }
        Reply::Absent
    }

    fn open(&mut self, path: &str, id: usize) -> Result<proto::Info> {
        if self.maps.len() >= FILES {
            return Err(bad(format!("more than {FILES} map files: this one is left out")));
        }
        let mut a = Archive::new(open_map(&self.media, path)?)?;
        if self.maps.iter().map(Archive::root_bytes).sum::<usize>() + a.root_bytes() > ROOTS {
            return Err(bad("too many tiles in the map files' first directories together: remove a file"));
        }
        a.id = id;
        let info = a.info();
        let at = self.maps.partition_point(|m| m.header.max_zoom >= a.header.max_zoom);
        self.maps.insert(at, a);
        Ok(info)
    }
}

/// One OneAuto link, until it closes: each line answered. `watch(true)` before a request and `watch(false)` after
/// (the process's watchdog: crate's binary).
pub fn serve(conn: UnixStream, media: &Path, mut watch: impl FnMut(bool)) -> Result<()> {
    conn.set_write_timeout(Some(WRITE))?;
    let mut r = BufReader::new(conn.try_clone()?);
    let mut w = conn;
    let mut s = Server::new(media);
    let mut line = Vec::new();
    loop {
        line.clear();
        if (&mut r).take(LINE as u64).read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        if line.pop() != Some(b'\n') {
            return Err(bad("a request too long"));
        }
        watch(true);
        let reply = s.handle(std::str::from_utf8(&line).unwrap_or(""));
        watch(false);
        proto::write(&mut w, &reply)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture;
    use crate::pmtiles::tile_id;

    pub fn media(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("oneauto-mapread-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("usb-1/maps")).unwrap();
        d
    }

    fn path(m: &Path, name: &str) -> String {
        m.join("usb-1/maps").join(name).to_string_lossy().into_owned()
    }

    /// The fixture: zooms 0 to 3 of synthetic PNG tiles in one archive, its directories gzipped, root only and with a
    /// leaf; each tile read back and decoded to the pixels it was made from; one past the deepest zoom absent.
    #[test]
    fn a_generated_archive_reads_back() {
        let m = media("fixture");
        let tiles = fixture::png_tiles(0..=3);
        assert_eq!(tiles.len(), 1 + 4 + 16 + 64);
        for leaf in [false, true] {
            std::fs::write(path(&m, "test.pmtiles"), fixture::pmtiles(&tiles, 2, leaf, "<a href=\"x\">© OpenStreetMap contributors</a>")).unwrap();
            let mut s = Server::new(&m);
            let Reply::File(info) = s.handle(&format!("open {}", path(&m, "test.pmtiles"))) else { panic!("not opened") };
            assert_eq!((info.min_zoom, info.max_zoom, info.attribution.as_str()), (0, 3, "© OpenStreetMap contributors"));
            for (z, x, y, _) in &tiles {
                assert_eq!(s.handle(&format!("tile {z} {x} {y}")), Reply::Tile(Arc::new(oneauto_maps::synth::tile(*z, *x, *y))), "{z}/{x}/{y} leaf {leaf}");
            }
            assert_eq!(s.handle("tile 4 0 0"), Reply::Absent, "past the deepest zoom");
        }
    }

    /// Only a regular file in a volume's maps folder, reached without a link: never `..`, a link to elsewhere, a
    /// FIFO, a folder or another name.
    #[test]
    fn only_a_map_file_in_a_maps_folder_is_opened() {
        let m = media("paths");
        let good = fixture::pmtiles(&fixture::png_tiles(0..=0), 2, false, "x");
        std::fs::write(path(&m, "a.pmtiles"), &good).unwrap();
        std::fs::create_dir_all(m.join("usb-1/other")).unwrap();
        std::fs::write(m.join("usb-1/other/b.pmtiles"), &good).unwrap();
        std::fs::write(m.join("usb-1/maps/notes.txt"), &good).unwrap();
        std::os::unix::fs::symlink(m.join("usb-1/other/b.pmtiles"), m.join("usb-1/maps/link.pmtiles")).unwrap();
        std::fs::create_dir_all(m.join("usb-2")).unwrap();
        std::os::unix::fs::symlink(m.join("usb-1/other"), m.join("usb-2/maps")).unwrap();
        std::fs::create_dir_all(m.join("usb-1/maps/dir.pmtiles")).unwrap();
        let fifo = std::process::Command::new("mkfifo").arg(path(&m, "fifo.pmtiles")).status().is_ok_and(|s| s.success());
        assert!(open_map(&m, &path(&m, "a.pmtiles")).is_ok());
        let p = |s: &str| m.join(s).to_string_lossy().into_owned();
        let mut refused = vec![p("usb-1/other/b.pmtiles"), path(&m, "notes.txt"), path(&m, "link.pmtiles"), p("usb-2/maps/b.pmtiles"), path(&m, "dir.pmtiles"), p("usb-1/maps/../other/b.pmtiles"), "/etc/passwd".into(), p("usb-1/maps/sub/a.pmtiles")];
        if fifo {
            refused.push(path(&m, "fifo.pmtiles"));
        }
        for r in refused {
            assert!(open_map(&m, &r).is_err(), "{r}");
        }
    }

    /// A vector archive (its tiles gzipped or not) answers day and night, overzooms to 6 levels past its deepest zoom
    /// and no further, and a bad tile closes its file with a reason; the plain `tile` line is the day style.
    #[test]
    fn a_vector_archive_is_drawn_in_a_style_and_overzoomed() {
        let m = media("vector");
        let f = path(&m, "v.pmtiles");
        let tile = |s: &mut Server, line: &str| match s.handle(line) {
            Reply::Tile(p) => p,
            r => panic!("{line}: {r:?}"),
        };
        for gz in [false, true] {
            std::fs::write(&f, fixture::vector_pmtiles(gz)).unwrap();
            let mut s = Server::new(&m);
            let Reply::File(info) = s.handle(&format!("open {f}")) else { panic!("not opened") };
            assert_eq!((info.min_zoom, info.max_zoom), (14, 14));
            let (day, night) = (tile(&mut s, "tile 14 0 0"), tile(&mut s, "tile 14 0 0 night"));
            assert_eq!(day.len(), TILE_BYTES);
            assert_eq!(day, tile(&mut s, "tile 14 0 0 day"));
            assert_ne!(day, night);
            assert_eq!(night[..3], crate::style::NIGHT.earth, "night's top-left pixel is earth");
            tile(&mut s, "tile 16 3 3");
            tile(&mut s, "tile 20 63 0 night");
            assert_eq!(s.handle("tile 21 0 0"), Reply::Absent, "past the overzoom");
            assert_eq!(s.handle("tile 14 1 0"), Reply::Absent, "no such tile");
            assert_eq!(s.handle("tile 13 0 0"), Reply::Absent, "above the archive's zooms");
        }
        // A cut tile ends the file with the reason.
        let cut = fixture::vector_tile();
        std::fs::write(&f, fixture::pmtiles(&[(14, 0, 0, cut[..cut.len() - 5].to_vec())], 1, false, "x")).unwrap();
        let mut s = Server::new(&m);
        assert!(matches!(s.handle(&format!("open {f}")), Reply::File(_)));
        assert!(matches!(s.handle("tile 14 0 0"), Reply::Broken(0, w) if w.contains("not a vector tile")));
        assert_eq!(s.handle("tile 14 0 0"), Reply::Absent);
    }

    fn rnd(seed: &mut u64) -> u64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed
    }

    /// Untrusted input: random bytes, a real archive cut at every length and with bytes flipped: never a panic, and
    /// every request answered (a file refused or closed with a reason, or read).
    #[test]
    fn random_and_truncated_files_never_panic() {
        let m = media("fuzz");
        let good = fixture::pmtiles(&fixture::png_tiles(0..=1), 2, true, "x");
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut tries: Vec<Vec<u8>> = (0..good.len()).step_by(7).map(|n| good[..n].to_vec()).collect();
        for _ in 0..300 {
            let mut b = good.clone();
            for _ in 0..1 + rnd(&mut seed) % 8 {
                let i = (rnd(&mut seed) as usize) % b.len();
                b[i] = rnd(&mut seed) as u8;
            }
            tries.push(b);
            let n = (rnd(&mut seed) % 400) as usize;
            let mut junk = b"PMTiles\x03".to_vec();
            junk.extend((0..n).map(|_| rnd(&mut seed) as u8));
            tries.push(junk);
        }
        let f = path(&m, "f.pmtiles");
        for b in tries {
            std::fs::write(&f, &b).unwrap();
            let mut s = Server::new(&m);
            if let Reply::File(_) = s.handle(&format!("open {f}")) {
                for t in ["tile 0 0 0", "tile 1 0 1", "tile 1 1 1", "tile 2 3 3"] {
                    assert!(matches!(s.handle(t), Reply::Tile(_) | Reply::Absent | Reply::Broken(0, _)));
                }
            }
        }
    }

    /// Decompression bombs and oversize directories end in the reason, never a growth: a root that inflates past
    /// 8 MiB, a directory of too many entries, a tile that inflates past 2 MiB, a PNG that says it is 30000 px a side
    /// (refused from its header), a 600 px tile; a leaf bomb closes the file at its first tile.
    #[test]
    fn bombs_end_in_a_reason() {
        let m = media("bombs");
        let f = path(&m, "b.pmtiles");
        let zeros = |n: usize| fixture::gzip(&vec![0u8; n]);
        // 16 MiB of zeros: past a directory's 8 MiB and a tile's 2 MiB, in 16 KiB.
        let open = |b: Vec<u8>| {
            std::fs::write(&f, b).unwrap();
            let mut s = Server::new(&m);
            let r = s.handle(&format!("open {f}"));
            (s, r)
        };
        let refused = |r: Reply, why: &str| assert!(matches!(&r, Reply::Refused(w) if w.contains(why)), "{r:?}: not {why}");
        let (_, r) = open(fixture::archive([&zeros(16 << 20), b"", b"", b""], [2, 1, 2], (0, 0), 1));
        refused(r, "too large once decompressed");
        let mut many = Vec::new();
        fixture::varint(&mut many, 1 << 19);
        many.resize(4 << 20, 1);
        let (_, r) = open(fixture::archive([&fixture::gzip(&many), b"", b"", b""], [2, 1, 2], (0, 0), 1));
        refused(r, "entries: more than");
        // A tile bomb: tile compression gzip.
        let bomb = zeros(16 << 20);
        let root = fixture::gzip(&fixture::dir(&[(0, 0, bomb.len() as u64, 1)]));
        let (mut s, r) = open(fixture::archive([&root, b"", b"", &bomb], [2, 2, 2], (0, 0), 1));
        assert!(matches!(r, Reply::File(_)));
        assert!(matches!(s.handle("tile 0 0 0"), Reply::Broken(0, w) if w.contains("too large once decompressed")));
        assert_eq!(s.handle("tile 0 0 0"), Reply::Absent, "the file is closed");
        // A leaf bomb.
        let leaf = zeros(16 << 20);
        let root = fixture::gzip(&fixture::dir(&[(0, 0, leaf.len() as u64, 0)]));
        let (mut s, _) = open(fixture::archive([&root, b"", &leaf, b"x"], [2, 1, 2], (0, 0), 1));
        assert!(matches!(s.handle("tile 0 0 0"), Reply::Broken(0, w) if w.contains("too large once decompressed")));
        // Images: a header of 30000×30000 (its CRC made good), a 600 px tile.
        let png = &fixture::png_tiles(0..=0)[0].3;
        let mut huge = png.clone();
        huge[16..24].copy_from_slice(&[0, 0, 0x75, 0x30, 0, 0, 0x75, 0x30]);
        let mut crc = flate2::Crc::new();
        crc.update(&huge[12..29]);
        huge[29..33].copy_from_slice(&crc.sum().to_be_bytes());
        let mut big = Vec::new();
        image::RgbImage::new(600, 600).write_to(&mut std::io::Cursor::new(&mut big), image::ImageFormat::Png).unwrap();
        for (img, why) in [(huge, "not a Png tile"), (big, "not a Png tile")] {
            let root = fixture::gzip(&fixture::dir(&[(tile_id(0, 0, 0), 0, img.len() as u64, 1)]));
            let (mut s, _) = open(fixture::archive([&root, b"", b"", &img], [2, 1, 2], (0, 0), 1));
            assert!(matches!(s.handle("tile 0 0 0"), Reply::Broken(0, w) if w.contains(why)), "{why}");
        }
        // A 512 px tile is halved.
        let mut r512 = Vec::new();
        image::RgbImage::from_pixel(512, 512, image::Rgb([9, 8, 7])).write_to(&mut std::io::Cursor::new(&mut r512), image::ImageFormat::Png).unwrap();
        let root = fixture::gzip(&fixture::dir(&[(0, 0, r512.len() as u64, 1)]));
        let (mut s, _) = open(fixture::archive([&root, b"", b"", &r512], [2, 1, 2], (0, 0), 1));
        assert!(matches!(s.handle("tile 0 0 0"), Reply::Tile(p) if p[..3] == [9, 8, 7] && p.len() == TILE_BYTES));
    }
}
