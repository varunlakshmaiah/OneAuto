// SPDX-License-Identifier: GPL-3.0-or-later
//! The phone's album art (round 2): PNG or JPEG from Android Auto's media metadata, decoded on demand (tier 3: nothing
//! before the first art arrives), off the session and UI threads, with bounded input, size and memory.

use crate::ui::Art;

/// Bytes, sides and memory past these are refused; the picture is kept at most `SHOWN` a side (Home's card and the
/// Now Playing page draw it smaller).
pub const MAX_BYTES: usize = aa_channels::MAX_ART;
const MAX_SIDE: u32 = 4096;
const MAX_ALLOC: u64 = 64 << 20;
pub const SHOWN: u32 = 300;

/// The picture in `bytes`, scaled down to `SHOWN`; `None` for anything else (too big, not PNG or JPEG, broken).
pub fn decode(bytes: &[u8]) -> Option<Art> {
    if bytes.len() > MAX_BYTES {
        return None;
    }
    let mut r = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    if !matches!(r.format(), Some(image::ImageFormat::Png | image::ImageFormat::Jpeg)) {
        return None;
    }
    let mut limits = image::Limits::default();
    (limits.max_image_width, limits.max_image_height, limits.max_alloc) = (Some(MAX_SIDE), Some(MAX_SIDE), Some(MAX_ALLOC));
    r.limits(limits);
    let img = r.decode().ok()?;
    let img = if img.width() > SHOWN || img.height() > SHOWN { img.thumbnail(SHOWN, SHOWN) } else { img };
    let rgba = img.to_rgba8();
    Some(Art { width: rgba.width(), height: rgba.height(), rgba: rgba.into_raw() })
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn png(w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::new();
        let mut e = png::Encoder::new(&mut out, w, h);
        e.set_color(png::ColorType::Rgb);
        e.set_depth(png::BitDepth::Eight);
        e.write_header().unwrap().write_image_data(&vec![0x40; (w * h * 3) as usize]).unwrap();
        out
    }

    /// A phone's art: scaled to fit, its aspect kept; anything else, and hostile input, is none, never a panic.
    #[test]
    fn decodes_png_bounded() {
        let a = decode(&png(400, 300)).unwrap();
        assert_eq!((a.width, a.height, a.rgba.len()), (300, 225, 300 * 225 * 4));
        assert_eq!(decode(&png(64, 64)).map(|a| (a.width, a.height)), Some((64, 64)), "small art as it is");
        let good = png(40, 40);
        assert!(decode(&good[..good.len() / 2]).is_none(), "cut short");
        assert!(decode(b"GIF89a....").is_none(), "not PNG or JPEG");
        assert!(decode(&vec![0x89; MAX_BYTES + 1]).is_none(), "too many bytes");
        // A header claiming 60 000 x 60 000: refused by the limits, not allocated.
        let mut huge = png(1, 1);
        huge[16..24].copy_from_slice(&[0, 0, 0xea, 0x60, 0, 0, 0xea, 0x60]);
        assert!(decode(&huge).is_none());
        // Random bytes behind a PNG or JPEG signature.
        let mut x = 0x9e37_79b9u32;
        for i in 0..300 {
            let mut b: Vec<u8> = if i % 2 == 0 { vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a] } else { vec![0xff, 0xd8, 0xff, 0xe0] };
            b.extend((0..(i * 7) % 2000).map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            }));
            let _ = decode(&b);
        }
    }
}
