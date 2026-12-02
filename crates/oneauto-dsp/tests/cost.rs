// SPDX-License-Identifier: GPL-3.0-or-later
//! The DSP's CPU cost per stereo stream, at 48 kHz and 192 kHz, with every part on: 10 bands, loudness, an LR4
//! high- and low-pass and a delay on each channel, and the limiter. CI runs it in release on its x86_64 server
//! (tools/ci.sh); on the Pi: `cargo test --release -p oneauto-dsp --test cost -- --ignored --nocapture`.

use std::time::Instant;

use oneauto_dsp::{Cmd, Dsp, DspSettings, Field};

#[test]
#[ignore = "measurement: run in release"]
fn cpu_per_stream() {
    let mut s = DspSettings { on: true, loudness: true, ..Default::default() };
    for i in 0..10 {
        s.apply(Cmd::Set(Field::Gain(i), if i % 2 == 0 { 2.0 } else { -1.5 }));
    }
    for c in 0..2 {
        s.apply(Cmd::Set(Field::Highpass(c), 60.0));
        s.apply(Cmd::Set(Field::Lowpass(c), 18_000.0));
        s.apply(Cmd::Set(Field::Delay(c), 1.0 + c as f64));
    }
    for rate in [48_000u32, 192_000] {
        let mut d = Dsp::new(rate, &s, 50);
        let mut period: Vec<i32> = (0..rate as usize / 100 * 2).map(|i| (i as i32).wrapping_mul(0x1e37_79b9)).collect();
        let seconds = 20;
        let start = Instant::now();
        for _ in 0..seconds * 100 {
            d.process(&mut period);
        }
        let took = start.elapsed().as_secs_f64();
        let frames = f64::from(rate) * seconds as f64;
        println!(
            "dsp cost, {} ({}): {rate} Hz stereo, 16 sections a channel: {:.2}% of one core, {:.1} ns a frame",
            std::env::consts::ARCH,
            if cfg!(debug_assertions) { "debug build: not a measurement" } else { "release" },
            100.0 * took / seconds as f64,
            took * 1e9 / frames
        );
    }
}
