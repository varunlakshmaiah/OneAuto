// SPDX-License-Identifier: GPL-3.0-or-later
//! RDS: the group decoder on a bit stream made by hand (tests/fixtures/rds-groups.txt, by its own Python script, not
//! by crate::rds), with a random start, burst errors and a slipped bit; and the whole chain on the generator's FM.

use std::io::Read;
use std::sync::Arc;

use oneauto_radio::arbiter::FM_RATE;
use oneauto_radio::fm::FmRx;
use oneauto_radio::proto::Rds;
use oneauto_radio::rds::{self, Groups};
use oneauto_radio::sim::{Band, Kind, SimIq, Station};

fn fixture() -> Vec<bool> {
    include_str!("fixtures/rds-groups.txt").lines().filter(|l| !l.starts_with('#')).flat_map(|l| l.bytes().map(|b| b == b'1')).collect()
}

fn has(out: &[Rds], want: &Rds) -> bool {
    out.iter().any(|r| r == want)
}

#[test]
fn the_hand_made_groups_decode() {
    let bits = fixture();
    assert_eq!(bits.len() % 104, 0);
    let mut g = Groups::default();
    // Thirteen bits of nothing first: synchronisation finds the blocks wherever they start.
    for b in [true, false, false, true, true, false, true, false, false, false, true, true, false] {
        g.push(b);
    }
    for _ in 0..3 {
        bits.iter().for_each(|&b| g.push(b));
    }
    let out = std::mem::take(&mut g.out);
    for want in [Rds::Pi(0x7A01), Rds::Pty(3), Rds::Ps("HELLO RD".into()), Rds::Rt("Hand-made RDS fixture".into()), Rds::Ct(1_796_099_400, 330)] {
        assert!(has(&out, &want), "{want:?} in {out:?}");
    }
    assert_eq!(g.bad_blocks, 0);
}

#[test]
fn bursts_are_corrected_and_a_slip_resynchronises() {
    let mut bits = fixture();
    let n = bits.len();
    // Four groups' block C get a burst: 1, 2, 1 and 2 bits long.
    for (k, len) in [1, 2, 1, 2].into_iter().enumerate() {
        let at = k * 104 + 52 + 7;
        for i in 0..len {
            if i == 0 || i == len - 1 {
                bits[at + i] = !bits[at + i];
            }
        }
    }
    let mut g = Groups::default();
    // Synchronised on a clean pass, then the damaged one.
    fixture().iter().chain(bits.iter()).for_each(|&b| g.push(b));
    assert!(g.bad_blocks == 0, "every burst corrected: {} bad", g.bad_blocks);
    // A bit lost: the blocks fail, the decoder hunts again and finds them.
    let clean = fixture();
    let slipped: Vec<bool> = clean[..n / 2].iter().chain(&clean[n / 2 + 1..]).chain(clean.iter()).chain(clean.iter()).copied().collect();
    let (good, bad) = (g.good_blocks, g.bad_blocks);
    slipped.iter().for_each(|&b| g.push(b));
    assert!(g.bad_blocks > bad, "the slip is seen");
    assert!(g.good_blocks > good + 80, "and in sync again after it: {}", g.good_blocks - good);
    // A 2-bit burst is corrected; a longer one and scattered errors are not passed as good.
    let b = rds::block(0x1234, rds::A);
    assert_eq!(rds::check(b ^ (0b11 << 9), rds::A, true), Some(0x1234));
    assert_ne!(rds::check(b ^ (0b10011 << 9), rds::A, true), Some(0x1234));
    assert_ne!(rds::check(b ^ 0x0200_4001, rds::A, true), Some(0x1234));
}

fn receive(st: Station, noise_db: f32, secs: f32) -> Vec<Rds> {
    let centre = st.hz - FM_RATE / 4;
    let band = Arc::new(Band { stations: vec![st.clone()], noise_db, prog: None });
    let mut iq = SimIq::new(band, centre, FM_RATE, false);
    let mut rx = FmRx::new(f64::from(st.hz - centre), 50);
    let (mut b, mut pcm, mut out) = (vec![0u8; 16_384], Vec::new(), Vec::new());
    for _ in 0..(FM_RATE as f32 * secs * 2.0 / 16_384.0) as usize {
        iq.read_exact(&mut b).unwrap();
        pcm.clear();
        rx.process(&b, &mut pcm);
        out.extend(rx.rds.take());
    }
    out
}

#[test]
fn the_generator_s_rds_decodes_through_the_fm_receiver() {
    let st = Station { hz: 98_300_000, db: -15.0, kind: Kind::Fm, ps: "DEMO FM", rt: "OneAuto's simulated station", pty: 10, pi: 0x4103, stereo: true };
    let out = receive(st.clone(), -45.0, 6.0);
    for want in [Rds::Pi(0x4103), Rds::Pty(10), Rds::Ps("DEMO FM ".into()), Rds::Rt("OneAuto's simulated station".into())] {
        assert!(has(&out, &want), "{want:?} in {out:?}");
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    assert!(out.iter().any(|r| matches!(r, Rds::Ct(t, 330) if (t - now).abs() <= 120)), "the clock: {out:?}");
    // Weaker (about 15 dB C/N): the name still comes.
    let out = receive(Station { db: -36.0, ..st }, -45.0, 8.0);
    assert!(has(&out, &Rds::Ps("DEMO FM ".into())), "{out:?}");
}
