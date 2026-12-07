// SPDX-License-Identifier: GPL-3.0-or-later
//! Constants of the `route.oar` layout and the two cost functions the builder and the reader share (so a path the
//! reader unpacks costs exactly what the builder's hierarchy was built with).

pub const MAGIC: &[u8; 8] = b"ONEAUTOR";
/// Version 2 stores the posted speed limit in the last byte of a segment record (0 in version 1 files).
pub const VERSION: u32 = 2;
pub const MIN_VERSION: u32 = 1;
pub const HEADER_LEN: usize = 96;
pub const SEC_ENTRY_LEN: usize = 32;
pub const MAX_SECTIONS: u32 = 64;

pub const S_NODES: u32 = 1;
pub const S_NODE_FLAGS: u32 = 2;
pub const S_ADJ_OFF: u32 = 3;
pub const S_ADJ: u32 = 4;
pub const S_SEGS: u32 = 5;
pub const S_GEOM: u32 = 6;
pub const S_NAME_OFF: u32 = 7;
pub const S_NAME_BYTES: u32 = 8;
pub const S_RESTR: u32 = 9;
pub const S_UP_OFF: u32 = 10;
pub const S_UP: u32 = 11;
pub const S_DOWN_OFF: u32 = 12;
pub const S_DOWN: u32 = 13;
pub const S_RANK: u32 = 14;
pub const S_GRID_OFF: u32 = 15;
pub const S_GRID_ITEMS: u32 = 16;
pub const N_SECTIONS: usize = 17; // ids 1..=16, index 0 unused

/// Header flag: left-hand traffic (India).
pub const H_LEFT_HAND: u32 = 1;

/// Segment flags.
pub const F_FWD: u8 = 1; // traversable a to b
pub const F_BWD: u8 = 2; // traversable b to a
pub const F_ROUNDABOUT: u8 = 4;
pub const F_TOLL: u8 = 8;
pub const F_LINK: u8 = 16; // a slip road / ramp (*_link)
pub const F_BRIDGE: u8 = 32;

/// Node flag: traffic signals.
pub const N_SIGNAL: u8 = 1;

pub const SEG_LEN: u64 = 24;
pub const ARC_LEN: u64 = 12;
pub const NONE: u32 = u32::MAX;
/// Weights are centiseconds (10 ms).
pub const INF: u64 = u32::MAX as u64;

pub fn fnv64(data: &[u8], mut h: u64) -> u64 {
    for &b in data {
        h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
    }
    h
}
pub const FNV_START: u64 = 0xcbf2_9ce4_8422_2325;

/// Time in centiseconds to drive `len_dm` decimetres at `speed_kmh` (at least 1).
pub fn edge_time_cs(len_dm: u32, speed_kmh: u8) -> u32 {
    let v = speed_kmh.max(1) as u64;
    ((len_dm as u64 * 36 + v / 2) / v).clamp(1, u32::MAX as u64 / 4) as u32
}

pub struct TurnCtx {
    pub degree: u32,
    pub signal: bool,
    pub left_hand: bool,
    pub rb_in: bool,
    pub rb_out: bool,
    pub uturn: bool,
}

fn bearing_e7(a: (i32, i32), b: (i32, i32)) -> f64 {
    let dy = (b.0 as f64) - (a.0 as f64);
    let coslat = (((a.0 as f64 + b.0 as f64) / 2.0) * 1e-7).to_radians().cos();
    let dx = ((b.1 as f64) - (a.1 as f64)) * coslat;
    dx.atan2(dy).to_degrees()
}

/// Signed turn angle in (-180, 180], positive to the right, from points (lat, lon in 1e-7 degrees).
pub fn turn_angle(p_in: (i32, i32), at: (i32, i32), p_out: (i32, i32)) -> f64 {
    let mut d = bearing_e7(at, p_out) - bearing_e7(p_in, at);
    while d > 180.0 {
        d -= 360.0;
    }
    while d <= -180.0 {
        d += 360.0;
    }
    d
}

/// The penalty in centiseconds for the transition at a junction: signals, crossing the opposing traffic and U-turns.
/// A bend (degree 2) costs nothing; roundabouts cost little.
pub fn turn_cost_cs(p_in: (i32, i32), at: (i32, i32), p_out: (i32, i32), c: &TurnCtx) -> u32 {
    let mut cs = if c.signal { 800 } else { 0 };
    if c.rb_in && c.rb_out {
        return cs;
    }
    if c.rb_in || c.rb_out {
        return cs + 300;
    }
    if c.uturn {
        return cs + 1500;
    }
    if c.degree >= 3 {
        let a = turn_angle(p_in, at, p_out);
        let crossing = if c.left_hand { a > 0.0 } else { a < 0.0 }; // the turn across the oncoming lane
        let m = a.abs();
        cs += if m < 25.0 {
            0
        } else if crossing {
            700
        } else {
            300
        };
    }
    cs
}
