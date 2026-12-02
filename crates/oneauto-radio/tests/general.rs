// SPDX-License-Identifier: GPL-3.0-or-later
//! The general-coverage receiver against the generator: narrow FM's tone, the upper sideband's 1 kHz tone (and none
//! on the wrong side), and the squelch shut on noise, open on a carrier.

use std::io::Read;
use std::sync::Arc;

use oneauto_radio::arbiter::{Demod, NARROW_RATE};
use oneauto_radio::dsp::tone;
use oneauto_radio::general::GeneralRx;
use oneauto_radio::sim::{Band, Kind, SimIq, Station};
use oneauto_radio::synth::Programme;

const CENTRE: u32 = 156_740_000;
const CH16: u32 = 156_800_000;

fn iq(kind: Option<Kind>, db: f32, secs: f32) -> Vec<u8> {
    let stations = kind.map(|kind| Station { hz: CH16, db, kind, ps: "", rt: "", pty: 0, pi: 0, stereo: false }).into_iter().collect();
    let band = Arc::new(Band { stations, noise_db: -45.0, prog: Some(Programme::Tones { left: 1000.0, right: 1000.0 }) });
    let mut s = SimIq::new(band, CENTRE, NARROW_RATE, false);
    let mut b = vec![0u8; (NARROW_RATE as f32 * secs) as usize * 2];
    s.read_exact(&mut b).unwrap();
    b
}

fn receive(b: &[u8], demod: Demod, squelch: f32) -> Vec<f32> {
    let mut rx = GeneralRx::new(f64::from(CH16 - CENTRE), demod, squelch);
    let mut pcm = Vec::new();
    for c in b.chunks(16_384) {
        rx.process(c, &mut pcm);
    }
    pcm.iter().step_by(2).map(|&s| f32::from(s) / 32768.0).collect()
}

fn level(x: &[f32], hz: f64) -> f64 {
    tone(&x[x.len() - 24_000..], hz, 48_000.0)
}

#[test]
fn narrow_fm_and_the_sidebands() {
    let x = receive(&iq(Some(Kind::Nfm), -20.0, 1.5), Demod::Nfm, 0.0);
    assert!(level(&x, 1000.0) > 0.1, "narrow FM: {}", level(&x, 1000.0));
    let b = iq(Some(Kind::Usb), -20.0, 1.5);
    let usb = receive(&b, Demod::Usb, 0.0);
    assert!(level(&usb, 1000.0) > 0.1, "upper sideband: {}", level(&usb, 1000.0));
    let lsb = receive(&b, Demod::Lsb, 0.0);
    assert!(level(&lsb, 1000.0) < level(&usb, 1000.0) / 5.0, "the other side is empty: {}", level(&lsb, 1000.0));
}

#[test]
fn the_squelch_shuts_on_noise_and_opens_on_a_signal() {
    let rms = |x: &[f32]| (x[x.len() - 24_000..].iter().map(|v| v * v).sum::<f32>() / 24_000.0).sqrt();
    let quiet = receive(&iq(None, 0.0, 2.0), Demod::Nfm, 10.0);
    assert!(rms(&quiet) < 0.01, "shut: {}", rms(&quiet));
    let open = receive(&iq(None, 0.0, 2.0), Demod::Nfm, 0.0);
    assert!(rms(&open) > 0.05, "open, the hiss: {}", rms(&open));
    let x = receive(&iq(Some(Kind::Nfm), -25.0, 2.0), Demod::Nfm, 10.0);
    assert!(level(&x, 1000.0) > 0.1, "a station opens it: {}", level(&x, 1000.0));
}
