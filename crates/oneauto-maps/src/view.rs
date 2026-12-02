// SPDX-License-Identifier: GPL-3.0-or-later
//! The map on screen: its centre, zoom and turn, and the picture of it made from the tiles. The picture is made here,
//! in one pass over its pixels (the software renderer has no rotation of its own: heading-up turns it here), and only
//! when the view or the tiles change; the markers over it are the UI's own small items.

use crate::merc;
use crate::tiles::{Key, Px, SIZE};

/// The ground where no tile is (yet): the page's own dark.
pub const GROUND: [u8; 3] = [0x0d, 0x11, 0x16];
/// A missing tile is drawn from an ancestor up to this many zooms up, enlarged, until it comes.
const FALLBACK: u8 = 5;

/// The tile a run of pixels comes from: its x and y, and its pixels with how many zooms up they were found.
type Run = ((i64, i64), Option<(Px, u8)>);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    /// The centre in world pixels at zoom `z`.
    pub x: f64,
    pub y: f64,
    pub z: u8,
    /// The bearing shown up, degrees (0: north-up; the heading: heading-up).
    pub rot: f64,
    pub w: u32,
    pub h: u32,
}

impl View {
    pub fn new(lat: f64, lon: f64, z: u8, w: u32, h: u32) -> View {
        let (x, y) = merc::to_px(lat, lon, z);
        View { x, y, z, rot: 0.0, w, h }
    }

    pub fn centre(&self) -> (f64, f64) {
        merc::to_lat_lon(self.x, self.y, self.z)
    }

    pub fn set_centre(&mut self, lat: f64, lon: f64) {
        (self.x, self.y) = merc::to_px(lat, lon, self.z);
    }

    /// Zoom to `z` about the centre.
    pub fn set_zoom(&mut self, z: u8) {
        let k = 2f64.powi(i32::from(z) - i32::from(self.z));
        (self.x, self.y, self.z) = (self.x * k, self.y * k, z);
    }

    /// The screen point of a position (it may be off screen).
    pub fn to_screen(&self, lat: f64, lon: f64) -> (f64, f64) {
        let (wx, wy) = merc::to_px(lat, lon, self.z);
        let n = merc::world(self.z);
        // The nearer copy of the world, across the antimeridian.
        let dx = (wx - self.x + n / 2.0).rem_euclid(n) - n / 2.0;
        let dy = wy - self.y;
        let (s, c) = self.rot.to_radians().sin_cos();
        (f64::from(self.w) / 2.0 + c * dx + s * dy, f64::from(self.h) / 2.0 - s * dx + c * dy)
    }

    /// The position at a screen point.
    pub fn at(&self, sx: f64, sy: f64) -> (f64, f64) {
        let (dx, dy) = (sx - f64::from(self.w) / 2.0, sy - f64::from(self.h) / 2.0);
        let (s, c) = self.rot.to_radians().sin_cos();
        merc::to_lat_lon(self.x + c * dx - s * dy, self.y + s * dx + c * dy, self.z)
    }

    /// The map dragged by (dx, dy) screen pixels: what was under the finger stays under it.
    pub fn pan(&mut self, dx: f64, dy: f64) {
        let (s, c) = self.rot.to_radians().sin_cos();
        let n = merc::world(self.z);
        self.x = (self.x - (c * dx - s * dy)).rem_euclid(n);
        self.y = (self.y - (s * dx + c * dy)).clamp(0.0, n);
    }

    /// Ground metres per screen pixel at the centre.
    pub fn metres_per_px(&self) -> f64 {
        merc::metres_per_px(self.centre().0, self.z)
    }

    /// The picture: `out` is `w`×`h` RGB. Tiles come from zoom `src` (the view's, or the maps' deepest when zoomed past
    /// it, enlarged); `tile(key, ask)` gives a decoded tile or `None`, asking for it when `ask`. A tile not here yet is
    /// drawn from its nearest ancestor that is, enlarged, else the ground. Returns whether any was missing.
    pub fn draw(&self, out: &mut [u8], src: u8, mut tile: impl FnMut(Key, bool) -> Option<Px>) -> bool {
        let (w, h) = (self.w as usize, self.h as usize);
        if out.len() < w * h * 3 {
            return false;
        }
        let src = src.min(self.z);
        let k = 2f64.powi(i32::from(self.z - src));
        let side = (1i64 << src) * SIZE as i64;
        let (s, c) = self.rot.to_radians().sin_cos();
        let (cx, cy) = (self.x / k, self.y / k);
        let (sk, ck) = (s / k, c / k);
        let mut missing = false;
        let mut cur: Option<Run> = None;
        for row in 0..h {
            let dy = row as f64 + 0.5 - h as f64 / 2.0;
            let mut fx = cx + (-(w as f64) / 2.0 + 0.5) * ck - dy * sk;
            let mut fy = cy + (-(w as f64) / 2.0 + 0.5) * sk + dy * ck;
            let line = &mut out[row * w * 3..(row + 1) * w * 3];
            for px in line.as_chunks_mut::<3>().0 {
                let (ix, iy) = ((fx.floor() as i64).rem_euclid(side), fy.floor() as i64);
                fx += ck;
                fy += sk;
                if !(0..side).contains(&iy) {
                    *px = GROUND;
                    continue;
                }
                let t = (ix >> 8, iy >> 8);
                if cur.as_ref().is_none_or(|c| c.0 != t) {
                    let found = (0..=FALLBACK.min(src)).find_map(|up| tile((src - up, (t.0 >> up) as u32, (t.1 >> up) as u32), up == 0).map(|p| (p, up)));
                    missing |= found.as_ref().is_none_or(|f| f.1 > 0);
                    cur = Some((t, found));
                }
                match cur.as_ref().and_then(|c| c.1.as_ref()) {
                    Some((p, up)) => {
                        let i = ((((iy >> up) & 255) as usize) * SIZE + (((ix >> up) & 255) as usize)) * 3;
                        px.copy_from_slice(&p[i..i + 3]);
                    }
                    None => *px = GROUND,
                }
            }
        }
        missing
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Arc;

    fn solid(v: u8) -> Px {
        Arc::new(vec![v; SIZE * SIZE * 3])
    }

    #[test]
    fn screen_and_ground_round_trip_turned_or_not() {
        for rot in [0.0, 37.0, 90.0, 271.0] {
            let mut v = View::new(13.0, 80.0, 14, 720, 456);
            v.rot = rot;
            let (sx, sy) = v.to_screen(13.001, 80.002);
            let (lat, lon) = v.at(sx, sy);
            assert!((lat - 13.001).abs() < 1e-9 && (lon - 80.002).abs() < 1e-9, "{rot}");
            assert_eq!(v.to_screen(13.0, 80.0), (360.0, 228.0));
        }
        // Heading east, heading-up: a point east of the centre is straight up the screen.
        let mut v = View::new(0.0, 0.0, 10, 100, 100);
        v.rot = 90.0;
        let (sx, sy) = v.to_screen(0.0, 0.01);
        assert!((sx - 50.0).abs() < 1e-6 && sy < 50.0, "{sx} {sy}");
    }

    #[test]
    fn a_drag_keeps_the_ground_under_the_finger() {
        for rot in [0.0, 120.0] {
            let mut v = View::new(13.0, 80.0, 12, 400, 300);
            v.rot = rot;
            let under = v.at(100.0, 80.0);
            v.pan(35.0, -20.0);
            let (sx, sy) = v.to_screen(under.0, under.1);
            assert!((sx - 135.0).abs() < 1e-6 && (sy - 60.0).abs() < 1e-6, "{rot}: {sx} {sy}");
        }
        let mut v = View::new(13.0, 80.0, 12, 400, 300);
        v.set_zoom(14);
        let (lat, lon) = v.centre();
        assert!((lat - 13.0).abs() < 1e-9 && (lon - 80.0).abs() < 1e-9, "zoom keeps the centre");
    }

    /// The picture copies each tile's pixels; a missing one falls back to its parent, else the ground; heading-up
    /// turns it.
    #[test]
    fn the_picture_is_made_from_the_tiles() {
        let mut have: HashMap<Key, Px> = HashMap::new();
        have.insert((1, 0, 0), solid(10));
        have.insert((1, 1, 0), solid(20));
        have.insert((0, 0, 0), solid(99));
        let mut asked = Vec::new();
        // At zoom 1 the world is 512 px: the view at its centre, 512×512, shows the four tiles.
        let v = View { x: 256.0, y: 256.0, z: 1, rot: 0.0, w: 512, h: 512 };
        let mut out = vec![0u8; 512 * 512 * 3];
        let missing = v.draw(&mut out, 1, |k, ask| {
            if ask && !asked.contains(&k) {
                asked.push(k);
            }
            have.get(&k).cloned()
        });
        assert!(missing);
        let at = |out: &[u8], x: usize, y: usize| out[(y * 512 + x) * 3];
        assert_eq!((at(&out, 10, 10), at(&out, 500, 10), at(&out, 10, 500)), (10, 20, 99), "the bottom left from zoom 0");
        assert_eq!(asked, [(1, 0, 0), (1, 1, 0), (1, 0, 1), (1, 1, 1)]);
        // Turned half round: the top left tile is now at the bottom right.
        let v = View { rot: 180.0, ..v };
        v.draw(&mut out, 1, |k, _| have.get(&k).cloned());
        assert_eq!((at(&out, 500, 500), at(&out, 10, 500)), (10, 20));
        // Past the maps' deepest zoom (1), zoom 3 enlarges zoom 1's tiles; above the world's top is the ground.
        let v = View { x: 256.0 * 4.0, y: 100.0, z: 3, rot: 0.0, w: 64, h: 512 };
        let mut out = vec![0u8; 64 * 512 * 3];
        v.draw(&mut out, 1, |k, _| have.get(&k).cloned());
        assert_eq!(out[0..3], GROUND, "off the world");
        assert_eq!(out[(200 * 64 + 10) * 3], 10);
    }
}
