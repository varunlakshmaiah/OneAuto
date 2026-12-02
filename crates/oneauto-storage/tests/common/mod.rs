// SPDX-License-Identifier: GPL-3.0-or-later
//! Fixtures shared by the storage tests.
#![allow(dead_code)]

/// Sector 0 of the R116 image (genimage.cfg: p1 64 MiB at 4 MiB, p2 the extended partition from 68 MiB
/// to 2252 MiB, p3 root B's 2 GiB from 2252 MiB, no p4). Bytes 0–439 are zero; these are bytes 440–511.
const IMAGE_S0_TAIL: &str = "4bbea00e0000808203000caa2208002000000000020000aa23080f16771f00200200004044000016781f832c882400604600000040000000000000000000000000000000000055aa";
/// The same from oneauto-0.6.0 to 0.9.0-pre1 (p2 the squashfs at 68 MiB, p3 data 64 MiB at 192 MiB).
const OLD_S0_TAIL: &str = "4bbea00e0000808203000caa2208002000000000020000aa230883b42a0a00200200008000000079221883a2022000000600000002000000000000000000000000000000000055aa";

fn s0(tail: &str) -> [u8; 512] {
    let mut s = [0u8; 512];
    for (i, b) in s[440..].iter_mut().enumerate() {
        *b = u8::from_str_radix(&tail[2 * i..2 * i + 2], 16).unwrap();
    }
    s
}

pub fn image_s0() -> [u8; 512] {
    s0(IMAGE_S0_TAIL)
}

pub fn old_image_s0() -> [u8; 512] {
    s0(OLD_S0_TAIL)
}

/// xorshift64, fixed seeds (as M5's random-input tests).
pub fn rnd(seed: u64) -> impl FnMut() -> u64 {
    let mut x = seed;
    move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    }
}
