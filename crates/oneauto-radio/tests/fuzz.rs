// SPDX-License-Identifier: GPL-3.0-or-later
//! The radio's inputs are untrusted (OneAuto's commands as the process reads them, the process's lines as OneAuto
//! reads them, anyone transmitting): random bytes never panic a parser.

use oneauto_radio::proto::{Cmd, Event};
use oneauto_radio::rds::{Demod, Groups};

pub fn bytes(seed: u64, alphabet: &[u8], rounds: usize, mut f: impl FnMut(&[u8])) {
    let mut x = seed | 1;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    for round in 0..rounds {
        let len = (next() % 300) as usize;
        let b: Vec<u8> = (0..len).map(|_| if round % 2 == 0 { next() as u8 } else { alphabet[(next() % alphabet.len() as u64) as usize] }).collect();
        f(&b);
    }
}

#[test]
fn random_bytes_never_panic() {
    let alphabet = b"source fm am gen nfm usb view spectrum off audible 1 0 gain ppm -98300000 sig rds ps rt pty ct pi found scanned spec noise cal mode tpms @radio active 0123456789abcdef. \n";
    bytes(0x9E37_79B9_7F4A_7C15, alphabet, 20_000, |b| {
        let text = String::from_utf8_lossy(b);
        for l in text.split('\n') {
            let _ = Cmd::decode(l);
            let _ = Event::decode(l);
        }
    });
}

/// Anyone can transmit: random bits never panic the group decoder, nor random samples the demodulator.
#[test]
fn random_rds_never_panics() {
    let mut g = Groups::default();
    let mut d = Demod::new();
    bytes(0x1234_5678_9ABC_DEF1, b"01", 2_000, |b| {
        for &x in b {
            g.push(x & 1 == 1);
            d.push(f32::from(x) / 128.0 - 1.0);
        }
    });
    let _ = (g.out.len(), d.take());
}
