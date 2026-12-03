// SPDX-License-Identifier: GPL-3.0-or-later
//! An RGB ring of WS2812 (NeoPixel) LEDs around a knob, driven from the Pi 4's SPI0 MOSI (GPIO 10, pin 19) through
//! the kernel's spidev: no kernel module of its own, no timing in user space. The SPI clock is 2.4 MHz and each
//! WS2812 bit is three SPI bits (a 0 is `100`, a 1 is `110`: 0.42 us and 0.83 us high of a 1.25 us bit, inside the
//! datasheet's tolerance), so a LED's 24 bits are nine bytes, sent green first. A reset (the data low for more than
//! 280 us) follows the frame. [`bytes`] is that stream; [`State`] and [`frame`] say what colour the ring shows.
//!
//! The data line is 3.3 V from the Pi: a WS2812B wants 0.7 x 5 V = 3.5 V to read a high reliably, so the wiring file
//! (docs/user/knobs-and-rings.md) has a level shifter (74AHCT125 or a 74HCT245) or a sacrificial first LED on 3.3 V.

/// The SPI clock the stream is made for.
pub const SPI_HZ: u32 = 2_400_000;
/// A ring longer than this is refused (one spidev write is at most 4096 bytes: 9 per LED).
pub const MAX_LEDS: usize = 64;
/// Zero bytes after the frame: 90 x 8 bits at 2.4 MHz is 300 us.
pub const RESET_BYTES: usize = 90;

/// The SPI bytes for `leds` (red, green, blue each), brightness already applied.
pub fn bytes(leds: &[[u8; 3]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(leds.len().min(MAX_LEDS) * 9 + RESET_BYTES);
    for [r, g, b] in leds.iter().take(MAX_LEDS) {
        // 24 WS bits, MSB first, G R B; three SPI bits each: 24 x 3 = 72 bits = 9 bytes.
        let mut word: u128 = 0;
        for byte in [g, r, b] {
            for bit in (0..8).rev() {
                word = word << 3 | if byte >> bit & 1 == 1 { 0b110 } else { 0b100 };
            }
        }
        out.extend((0..9).rev().map(|i| (word >> (i * 8)) as u8));
    }
    out.extend([0u8; RESET_BYTES]);
    out
}

/// What the ring says, most important first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    Off,
    Ignition,
    Night,
    Speeding,
    Call,
    Alert,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Inputs {
    pub ignition: bool,
    pub night: bool,
    pub speeding: bool,
    pub call: bool,
    pub alert: bool,
}

pub fn state(i: &Inputs) -> State {
    if i.alert {
        State::Alert
    } else if i.call {
        State::Call
    } else if i.speeding {
        State::Speeding
    } else if i.night && i.ignition {
        State::Night
    } else if i.ignition {
        State::Ignition
    } else {
        State::Off
    }
}

/// The colours (red, green, blue), full brightness: ignition a soft white, night a dim amber, speeding orange, a call
/// green (breathing), an alert red (blinking).
pub fn colour(s: State) -> [u8; 3] {
    match s {
        State::Off => [0, 0, 0],
        State::Ignition => [255, 230, 200],
        State::Night => [255, 120, 10],
        State::Speeding => [255, 90, 0],
        State::Call => [0, 255, 40],
        State::Alert => [255, 0, 0],
    }
}

/// One frame of `n` LEDs at `t_ms`, `brightness` percent of full (a ring in the dark is a quarter of it).
pub fn frame(s: State, t_ms: u64, n: usize, brightness: u8) -> Vec<[u8; 3]> {
    let level = match s {
        State::Night => u32::from(brightness) * 25 / 100,
        _ => u32::from(brightness.min(100)),
    };
    let level = match s {
        // A breath every 1.6 s, between a third and the whole.
        State::Call => {
            let p = (t_ms % 1600) as u32;
            let tri = if p < 800 { p } else { 1600 - p }; // 0..=800
            level * (33 + 67 * tri / 800) / 100
        }
        // Four blinks a second.
        State::Alert if t_ms / 125 % 2 == 1 => 0,
        _ => level,
    };
    let c = colour(s).map(|v| (u32::from(v) * level / 100) as u8);
    vec![c; n.min(MAX_LEDS)]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The stream back to the WS2812 bits it encodes, to check it against the datasheet's meaning.
    fn decode(stream: &[u8]) -> Vec<u8> {
        let bits: Vec<bool> = stream.iter().flat_map(|b| (0..8).rev().map(move |i| b >> i & 1 == 1)).collect();
        let body = &bits[..bits.len() - RESET_BYTES * 8];
        body.chunks(3)
            .map(|c| {
                assert!(c[0] && !c[2], "every WS bit is high first and low last");
                u8::from(c[1])
            })
            .collect::<Vec<_>>()
            .chunks(8)
            .map(|b| b.iter().fold(0, |a, x| a << 1 | x))
            .collect()
    }

    #[test]
    fn one_led_is_nine_bytes_green_first_then_a_reset() {
        let s = bytes(&[[0xff, 0x00, 0x80]]);
        assert_eq!(s.len(), 9 + RESET_BYTES);
        assert_eq!(decode(&s), [0x00, 0xff, 0x80], "green, red, blue");
        // Hand-checked: 0x00 is eight 100s (92 49 24), 0xFF eight 110s (db 6d b6).
        assert_eq!(&s[..6], &[0x92, 0x49, 0x24, 0xdb, 0x6d, 0xb6]);
        assert!(s[9..].iter().all(|&b| b == 0));
    }

    #[test]
    fn n_leds_make_n_times_nine_and_the_ring_is_bounded() {
        for n in [1usize, 12, 16, 24, MAX_LEDS] {
            assert_eq!(bytes(&vec![[1, 2, 3]; n]).len(), n * 9 + RESET_BYTES);
        }
        assert_eq!(bytes(&vec![[1, 2, 3]; 1000]).len(), MAX_LEDS * 9 + RESET_BYTES, "at most MAX_LEDS");
        assert!(bytes(&vec![[1, 2, 3]; MAX_LEDS]).len() < 4096, "one spidev write");
        assert_eq!(bytes(&[]).len(), RESET_BYTES);
        let mixed = bytes(&[[1, 2, 3], [250, 128, 0]]);
        assert_eq!(decode(&mixed), [2, 1, 3, 128, 250, 0]);
    }

    #[test]
    fn priority_and_colours_by_state() {
        let mut i = Inputs::default();
        assert_eq!(state(&i), State::Off);
        i.ignition = true;
        assert_eq!(state(&i), State::Ignition);
        i.night = true;
        assert_eq!(state(&i), State::Night);
        i.speeding = true;
        assert_eq!(state(&i), State::Speeding);
        i.call = true;
        assert_eq!(state(&i), State::Call);
        i.alert = true;
        assert_eq!(state(&i), State::Alert);
        assert_eq!(frame(State::Off, 0, 12, 100), vec![[0, 0, 0]; 12]);
        assert_eq!(frame(State::Speeding, 5, 3, 100), vec![[255, 90, 0]; 3]);
        assert_eq!(frame(State::Speeding, 5, 3, 50), vec![[127, 45, 0]; 3]);
        assert!(frame(State::Night, 0, 1, 100)[0][0] <= 64, "night is a quarter");
    }

    #[test]
    fn alert_blinks_and_a_call_breathes() {
        assert_ne!(frame(State::Alert, 0, 1, 100), frame(State::Alert, 125, 1, 100));
        assert_eq!(frame(State::Alert, 125, 1, 100)[0], [0, 0, 0]);
        let dim = frame(State::Call, 0, 1, 100)[0][1];
        let full = frame(State::Call, 800, 1, 100)[0][1];
        assert!(dim < full && full == 255, "{dim} {full}");
        assert!(frame(State::Call, 3, 1, 100)[0][1] >= 80, "never dark in a call");
    }
}
