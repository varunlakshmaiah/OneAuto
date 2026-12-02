// SPDX-License-Identifier: GPL-3.0-or-later
//! Synthetic tiles: the map shown when no map file is found (the demo, and a car with no map yet), plainly not a real
//! map (a grid on a flat ground). Made here, in OneAuto: nothing is read. (The fixtures' PMTiles writer is the map
//! reader's, crates/oneauto-mapread's `fixture`.)

use crate::tiles::SIZE;

/// Tile z/x/y as 256×256 RGB: a flat ground, alternating a little by tile, its edges drawn as grid lines.
pub fn tile(z: u8, x: u32, y: u32) -> Vec<u8> {
    let ground: [u8; 3] = if (x + y).is_multiple_of(2) { [0x16, 0x1d, 0x26] } else { [0x19, 0x21, 0x2b] };
    let line = [0x2b, 0x35, 0x41];
    // Finer lines every 64 px from zoom 10, as a street grid would be at that scale.
    let fine = if z >= 10 { 64 } else { SIZE };
    let mut px = Vec::with_capacity(SIZE * SIZE * 3);
    for r in 0..SIZE {
        for c in 0..SIZE {
            let edge = r == 0 || c == 0 || r % fine == 0 || c % fine == 0;
            px.extend_from_slice(if edge { &line } else { &ground });
        }
    }
    px
}
