// SPDX-License-Identifier: GPL-3.0-or-later
//! The AM receiver against the generator: the programme's tone comes out, a weak and a strong station play alike
//! (the automatic gain), a tuning error is pulled in (the synchronous detector), and nothing is quiet.

use std::io::Read;
use std::sync::Arc;

use oneauto_radio::am::{AmRx, Meter};
use oneauto_radio::arbiter::NARROW_RATE;
use oneauto_radio::dsp::tone;
use oneauto_radio::sim::{Band, Kind, SimIq, Station};
use oneauto_radio::synth::Programme;

const CENTRE: u32 = 975_000;

fn iq(hz: u32, db: f32, noise_db: f32, secs: f32) -> Vec<u8> {
    let st = Station { hz, db, kind: Kind::Am, ps: "", rt: "", pty: 0, pi: 0, stereo: false };
    let band = Arc::new(Band { stations: vec![st], noise_db, prog: Some(Programme::Tones { left: 1000.0, right: 1000.0 }) });
    let mut s = SimIq::new(band, CENTRE, NARROW_RATE, false);
    let mut b = vec![0u8; (NARROW_RATE as f32 * secs) as usize * 2];
    s.read_exact(&mut b).unwrap();
    b
}

/// The audio (left) and the last meter, the receiver tuned to 1035 kHz.
fn receive(b: &[u8]) -> (Vec<f32>, Meter) {
    let mut rx = AmRx::new(f64::from(1_035_000 - CENTRE));
    let (mut pcm, mut meter) = (Vec::new(), Meter::default());
    for c in b.chunks(16_384) {
        if let Some(m) = rx.process(c, &mut pcm) {
            meter = m;
        }
    }
    (pcm.iter().step_by(2).map(|&s| f32::from(s) / 32768.0).collect(), meter)
}

fn level(x: &[f32]) -> f64 {
    tone(&x[x.len() - 48_000..], 1000.0, 48_000.0)
}

#[test]
fn the_tone_comes_out_and_the_gain_follows_the_carrier() {
    let (strong, m) = receive(&iq(1_035_000, -15.0, -50.0, 3.0));
    assert!(m.locked && m.cnr > 20.0, "{m:?}");
    let (weak, m) = receive(&iq(1_035_000, -38.0, -55.0, 3.0));
    assert!(m.cnr > 8.0, "{m:?}");
    let (a, b) = (level(&strong), level(&weak));
    assert!(a > 0.2, "the tone: {a}");
    assert!((20.0 * (a / b).log10()).abs() < 3.0, "a weak station as loud as a strong one: {a} {b}");
}

#[test]
fn a_tuning_error_is_pulled_in() {
    let (x, m) = receive(&iq(1_035_150, -15.0, -50.0, 4.0));
    assert!(m.locked, "150 Hz off: {m:?}");
    assert!(level(&x) > 0.2, "{}", level(&x));
}

#[test]
fn nothing_there_is_quiet() {
    let (x, m) = receive(&iq(1_200_000, -15.0, -45.0, 2.0));
    assert!(!m.locked || m.cnr < 6.0, "{m:?}");
    let rms = (x[x.len() - 24_000..].iter().map(|v| v * v).sum::<f32>() / 24_000.0).sqrt();
    assert!(rms < 0.05, "{rms}");
}
