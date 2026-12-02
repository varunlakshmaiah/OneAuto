// SPDX-License-Identifier: GPL-3.0-or-later
//! O-14: spatial focus for four-way keys, from the controls' real places on screen (docs/design/input-design.md).
//!
//! Every focusable control draws its focus outline as a border `Theme.focus-w` wide (parts.slint's Panel, Key, the
//! category tiles, list rows, sliders, the seek bar). So the place of each stop of the knob's line is found the way
//! the screen draws it: the stop is focused, the item tree is walked for borders that wide which weren't there with
//! nothing focused, and the stop's place is their union. No layout is copied into Rust: a page redesigned, another
//! theme or another screen size moves the focus with it.
//!
//! shortcut: the walk reads Slint's item tree through `private_unstable_api` (what Slint's own testing backend reads),
//! pinned by Cargo.lock to 1.19.1; a Slint upgrade that breaks it fails to compile, and `focus_moves_on_every_page`
//! catches one that compiles but finds nothing. Upgrade to a public geometry API if Slint gains one.

use std::ops::ControlFlow;

use slint::private_unstable_api::re_exports::{BasicBorderRectangle, BorderRectangle, Flickable, ItemRc, WindowInner};

/// A control's place on screen, in window pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Area {
    fn union(self, o: Area) -> Area {
        let (x, y) = (self.x.min(o.x), self.y.min(o.y));
        Area { x, y, w: (self.x + self.w).max(o.x + o.w) - x, h: (self.y + self.h).max(o.y + o.h) - y }
    }

    pub fn centre(self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
}

/// The four directions of a D-pad or a knob's nudge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Up,
    Down,
    Left,
    Right,
}

/// Every visible border at least `min` wide, in window pixels.
pub fn outlines(window: &slint::Window, min: f32) -> Vec<Area> {
    let root = ItemRc::new_root(WindowInner::from_pub(window).component());
    let mut found = Vec::new();
    root.visit_descendants(|item| {
        let width = item
            .downcast::<BorderRectangle>()
            .map(|r| r.as_pin_ref().border_width().get())
            .or_else(|| item.downcast::<BasicBorderRectangle>().map(|r| r.as_pin_ref().border_width().get()));
        if width.is_some_and(|w| w >= min) && item.is_visible() {
            let g = item.geometry();
            let at = item.map_to_window(g.origin);
            found.push(Area { x: at.x, y: at.y, w: g.width(), h: g.height() });
        }
        ControlFlow::<()>::Continue(())
    });
    found
}

/// Where each scrolling list shows its rows (Slint's Flickable, which a ListView is), in window pixels.
pub fn lists(window: &slint::Window) -> Vec<Area> {
    let root = ItemRc::new_root(WindowInner::from_pub(window).component());
    let mut found = Vec::new();
    root.visit_descendants(|item| {
        if item.downcast::<Flickable>().is_some() && item.is_visible() {
            let g = item.geometry();
            let at = item.map_to_window(g.origin);
            found.push(Area { x: at.x, y: at.y, w: g.width(), h: g.height() });
        }
        ControlFlow::<()>::Continue(())
    });
    found
}

/// The place of the outline that `outlines` finds now and not in `base` (taken with nothing focused): the union of the
/// new borders, `None` if the stop isn't drawn (scrolled away, or hidden).
pub fn outline(window: &slint::Window, min: f32, base: &[Area]) -> Option<Area> {
    outlines(window, min).into_iter().filter(|a| !base.contains(a)).reduce(Area::union)
}

/// The nearest of `places` in direction `d` from `from`, by Android's FocusFinder weights: places overlapping `from`
/// across the direction (in its beam) beat those that don't; then the least 13 × along² + across², along being the
/// gap in the direction and across the offset of the centres. A place counts only if it lies wholly past `from`'s edge
/// in that direction (no diagonal slips past a neighbour), or, where the two overlap (a card and the buttons on it),
/// if its centre lies past `from`'s; along is then the distance between their edges on that side, so Down from a card
/// goes onto the buttons along its foot before the next card. `None`: nothing there (an edge).
pub fn nearest(from: Area, d: Dir, places: &[Area]) -> Option<usize> {
    const SLACK: f32 = 0.5; // float noise between abutting places
    let (fx, fy) = from.centre();
    let score = |a: &Area| -> Option<(bool, f32)> {
        let (ax, ay) = a.centre();
        let nested = overlap(a.x, a.w, from.x, from.w) && overlap(a.y, a.h, from.y, from.h);
        // gap: from `from`'s edge to `a`'s near edge; edges: between their edges on that side (for nested places).
        let (gap, centres, edges, across, beam) = match d {
            Dir::Right => (a.x - (from.x + from.w), ax - fx, (a.x + a.w) - (from.x + from.w), ay - fy, overlap(a.y, a.h, from.y, from.h)),
            Dir::Left => (from.x - (a.x + a.w), fx - ax, a.x - from.x, ay - fy, overlap(a.y, a.h, from.y, from.h)),
            Dir::Down => (a.y - (from.y + from.h), ay - fy, (a.y + a.h) - (from.y + from.h), ax - fx, overlap(a.x, a.w, from.x, from.w)),
            Dir::Up => (from.y - (a.y + a.h), fy - ay, a.y - from.y, ax - fx, overlap(a.x, a.w, from.x, from.w)),
        };
        let along = match nested {
            // Buttons along a card's foot are as far down from the card as their foot is from its foot.
            true if centres > SLACK => edges.abs(),
            false if gap > -SLACK => gap.max(0.0),
            _ => return None,
        };
        Some((!beam, 13.0 * along * along + across * across))
    };
    let scored = places.iter().enumerate().filter_map(|(i, a)| score(a).map(|s| (s, i)));
    scored.min_by(|(a, _), (b, _)| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1))).map(|(_, i)| i)
}

/// Spans `[a, a + al)` and `[b, b + bl)` overlap.
fn overlap(a: f32, al: f32, b: f32, bl: f32) -> bool {
    a < b + bl && b < a + al
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f32, y: f32) -> Area {
        Area { x, y, w: 10.0, h: 10.0 }
    }

    /// A grid with a wide control under it: each direction takes the nearest in its beam, else the nearest past the
    /// edge; nothing past it is an edge.
    #[test]
    fn nearest_in_each_direction() {
        let places = [at(0.0, 0.0), at(20.0, 0.0), at(40.0, 0.0), at(0.0, 20.0), at(20.0, 20.0), at(40.0, 20.0), Area { x: 0.0, y: 40.0, w: 50.0, h: 10.0 }];
        let go = |i: usize, d| nearest(places[i], d, &places);
        assert_eq!((go(0, Dir::Right), go(1, Dir::Right), go(2, Dir::Right)), (Some(1), Some(2), None));
        assert_eq!((go(0, Dir::Down), go(3, Dir::Down), go(5, Dir::Down)), (Some(3), Some(6), Some(6)));
        assert_eq!((go(6, Dir::Up), go(0, Dir::Up), go(4, Dir::Left)), (Some(4), None, Some(3)));
        // Out of the beam, FocusFinder's weights: nearness along the direction counts 13 times nearness across it; a place
        // not wholly past the edge doesn't count (no diagonal slip).
        let off = [at(0.0, 0.0), at(30.0, 25.0), at(15.0, 60.0), at(5.0, 30.0)];
        assert_eq!(nearest(off[0], Dir::Right, &off), Some(2));
        assert_eq!(nearest(off[0], Dir::Down, &off), Some(3));
        assert_eq!(nearest(off[1], Dir::Right, &off), None);
        // A card with buttons on it (Home's Now Playing): Down goes onto the buttons, Up from one back to the card,
        // Left and Right along them.
        let card = Area { x: 100.0, y: 0.0, w: 90.0, h: 60.0 };
        let below = Area { x: 100.0, y: 68.0, w: 90.0, h: 40.0 };
        let on = [card, Area { x: 105.0, y: 40.0, w: 20.0, h: 15.0 }, Area { x: 135.0, y: 40.0, w: 20.0, h: 15.0 }, Area { x: 165.0, y: 40.0, w: 20.0, h: 15.0 }, below];
        assert_eq!(nearest(on[0], Dir::Down, &on), Some(2), "onto the buttons before the card below");
        assert_eq!(nearest(on[2], Dir::Down, &on), Some(4), "then the card below");
        assert_eq!((nearest(on[1], Dir::Up, &on), nearest(on[2], Dir::Up, &on)), (Some(0), Some(0)));
        assert_eq!((nearest(on[1], Dir::Right, &on), nearest(on[3], Dir::Left, &on)), (Some(2), Some(2)));
    }
}
