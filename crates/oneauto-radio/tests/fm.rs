// SPDX-License-Identifier: GPL-3.0-or-later
//! The FM receiver against the generator: stereo separation, the mono fallback and blend, de-emphasis, the output
//! rate, and its CPU per second of audio (`cost`, ignored: run in release with --ignored --nocapture).

use std::io::Read;
use std::sync::Arc;

use oneauto_radio::arbiter::FM_RATE;
use oneauto_radio::dsp::tone;
use oneauto_radio::fm::{FmRx, Meter};
use oneauto_radio::sim::{Band, Kind, SimIq, Station};
use oneauto_radio::synth::Programme;

const CENTRE: u32 = 98_072_000;

fn station(db: f32, stereo: bool) -> Station {
    Station { hz: 98_300_000, db, kind: Kind::Fm, ps: "TEST FM", rt: "Test", pty: 10, pi: 0x4103, stereo }
}

/// `secs` of the station's I/Q at the dongle's rate, as 8-bit samples.
fn iq(st: Station, noise_db: f32, prog: Programme, secs: f32) -> Vec<u8> {
    let band = Arc::new(Band { stations: vec![st], noise_db, prog: Some(prog) });
    let mut s = SimIq::new(band, CENTRE, FM_RATE, false);
    let mut b = vec![0u8; (FM_RATE as f32 * secs) as usize * 2];
    s.read_exact(&mut b).unwrap();
    b
}

/// The receiver over the samples in dongle-sized chunks: left, right, the last meter.
fn receive(b: &[u8], us: u32) -> (Vec<f32>, Vec<f32>, Meter, usize) {
    let mut rx = FmRx::new(f64::from(98_300_000 - CENTRE), us);
    let (mut pcm, mut meter) = (Vec::new(), Meter::default());
    for c in b.chunks(16_384) {
        if let Some(m) = rx.process(c, &mut pcm) {
            meter = m;
        }
    }
    let l = pcm.iter().step_by(2).map(|&s| f32::from(s) / 32768.0).collect();
    let r = pcm.iter().skip(1).step_by(2).map(|&s| f32::from(s) / 32768.0).collect();
    (l, r, meter, pcm.len() / 2)
}

/// The last second's tone at `hz`.
fn level(x: &[f32], hz: f64) -> f64 {
    tone(&x[x.len() - 48_000..], hz, 48_000.0)
}

#[test]
fn stereo_separates_left_from_right() {
    let b = iq(station(-10.0, true), -50.0, Programme::Tones { left: 1000.0, right: 0.0 }, 3.0);
    let (l, r, m, n) = receive(&b, 50);
    assert!((143_000..=145_000).contains(&n), "48 kHz out: {n} frames for 3 s");
    assert!(m.pilot > 0.07 && m.cnr > 30.0 && m.blend > 0.9, "{m:?}");
    let (ll, rl) = (level(&l, 1000.0), level(&r, 1000.0));
    assert!(ll > 0.2, "left {ll}");
    let sep = 20.0 * (ll / rl.max(1e-9)).log10();
    assert!(sep > 25.0, "separation {sep:.1} dB (left {ll}, right {rl})");
    let b = iq(station(-10.0, true), -50.0, Programme::Tones { left: 0.0, right: 1000.0 }, 3.0);
    let (l, r, ..) = receive(&b, 50);
    assert!(level(&r, 1000.0) > 10.0 * level(&l, 1000.0), "and the other way");
}

#[test]
fn a_mono_station_and_a_weak_one_play_mono() {
    let b = iq(station(-10.0, false), -50.0, Programme::Tones { left: 1000.0, right: 0.0 }, 2.0);
    let (l, r, m, _) = receive(&b, 50);
    assert!(m.pilot < 0.02 && m.blend < 0.01, "no pilot: mono {m:?}");
    assert!((level(&l, 1000.0) - level(&r, 1000.0)).abs() < 0.01 && level(&l, 1000.0) > 0.1);
    // Weak: about 12 dB C/N in the channel. Stereo would be noisy: the blend goes to mono, the audio still plays.
    let b = iq(station(-39.0, true), -45.0, Programme::Tones { left: 1000.0, right: 0.0 }, 3.0);
    let (l, r, m, _) = receive(&b, 50);
    assert!(m.cnr < 15.0 && m.blend < 0.2, "{m:?}");
    let (ll, rl) = (level(&l, 1000.0), level(&r, 1000.0));
    assert!(ll > 0.05 && (ll - rl).abs() < 0.3 * ll, "mono blend: {ll} {rl}");
}

#[test]
fn de_emphasis_matches_the_transmitter() {
    let at = |hz: f32, us: u32| {
        let b = iq(station(-10.0, false), -50.0, Programme::Tones { left: hz, right: hz }, 1.5);
        level(&receive(&b, us).0, f64::from(hz))
    };
    let flat = 20.0 * (at(5000.0, 50) / at(500.0, 50)).log10();
    assert!(flat.abs() < 1.0, "50 µs both ends: flat within 1 dB, {flat:.2}");
    let dull = 20.0 * (at(5000.0, 75) / at(500.0, 75)).log10();
    assert!(dull < -1.5, "75 µs here, 50 µs there: dull, {dull:.2}");
}

#[test]
fn silence_when_nothing_is_there() {
    let band = Arc::new(Band { stations: vec![], noise_db: -40.0, prog: None });
    let mut s = SimIq::new(band, CENTRE, FM_RATE, false);
    let mut b = vec![0u8; FM_RATE as usize * 2];
    s.read_exact(&mut b).unwrap();
    let (l, _, m, _) = receive(&b, 50);
    assert!(m.cnr < 6.0, "{m:?}");
    let rms = (l[l.len() - 24_000..].iter().map(|x| x * x).sum::<f32>() / 24_000.0).sqrt();
    assert!(rms < 0.05, "muted, not hiss: {rms}");
}

/// CPU per second of audio: run with `cargo test --release -p oneauto-radio --test fm -- --ignored --nocapture`.
#[test]
#[ignore]
fn cost() {
    let b = iq(station(-15.0, true), -45.0, Programme::Melody(7), 10.0);
    let start = std::time::Instant::now();
    let (_, _, _, n) = receive(&b, 50);
    let t = start.elapsed().as_secs_f64();
    println!("FM receiver: {:.1} ms of CPU per second of audio ({n} frames in {t:.3} s; this host)", t * 1000.0 / (n as f64 / 48_000.0));
}
