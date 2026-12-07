// SPDX-License-Identifier: GPL-3.0-or-later
//! The helper's protocol, one request a connection. Request: `[lang_len u8][lang][text_len u16 LE][text]`. Reply:
//! `[status u8][rate u32 LE][len u32 LE][PCM]` (mono S16LE at `rate`; `len` is 0 unless the status is `OK`). Everything
//! a request holds is checked before the engine sees it: the helper trusts nothing OneAuto sends, and OneAuto nothing
//! the helper sends back (the reply's length and rate are bounded on reading).

use std::io::{self, Read, Write};

pub const SOCKET: &str = "/run/oneauto-speech/sock";
/// The longest text, in bytes: one spoken prompt ("In 500 metres, turn left onto ...").
pub const MAX_TEXT: usize = 400;
/// The longest language tag.
pub const MAX_LANG: usize = 8;
/// The most PCM a reply holds: 2 MiB is 47 s at 22 050 Hz, far past MAX_TEXT bytes of text at any speaking rate.
pub const MAX_PCM: usize = 2 << 20;
/// The languages the image carries data for (espeak-ng voice names: `en` is British English, the nearest to India's), and
/// the only ones the helper loads.
pub const LANGS: &[&str] = &["en", "en-US", "hi", "kn", "ta", "te"];

pub const OK: u8 = 0;
/// The request was refused (a bound, a language, bad text): nothing was synthesised.
pub const REFUSED: u8 = 1;
/// The engine failed or ran past a limit.
pub const FAILED: u8 = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub lang: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pcm {
    pub rate: u32,
    pub samples: Vec<i16>,
}

fn bad(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why.to_string())
}

/// `Err` says why a request is not served; the text is the engine's input, so no control character, and not empty.
pub fn check(r: &Request) -> Result<(), &'static str> {
    if !LANGS.contains(&r.lang.as_str()) {
        return Err("language not carried");
    }
    if r.text.is_empty() || r.text.len() > MAX_TEXT {
        return Err("text length");
    }
    if r.text.chars().any(char::is_control) {
        return Err("control character in the text");
    }
    Ok(())
}

pub fn write_request(w: &mut impl Write, r: &Request) -> io::Result<()> {
    check(r).map_err(bad)?;
    let mut b = vec![r.lang.len() as u8];
    b.extend_from_slice(r.lang.as_bytes());
    b.extend_from_slice(&(r.text.len() as u16).to_le_bytes());
    b.extend_from_slice(r.text.as_bytes());
    w.write_all(&b)
}

/// Reads one request, reading no more than its own bounds say (a length past a bound is refused before its bytes are read).
pub fn read_request(r: &mut impl Read) -> io::Result<Request> {
    let mut n = [0u8; 1];
    r.read_exact(&mut n)?;
    if n[0] as usize > MAX_LANG {
        return Err(bad("language tag too long"));
    }
    let mut lang = vec![0u8; n[0] as usize];
    r.read_exact(&mut lang)?;
    let mut t = [0u8; 2];
    r.read_exact(&mut t)?;
    let len = u16::from_le_bytes(t) as usize;
    if len > MAX_TEXT {
        return Err(bad("text too long"));
    }
    let mut text = vec![0u8; len];
    r.read_exact(&mut text)?;
    let req = Request { lang: String::from_utf8(lang).map_err(|_| bad("language not UTF-8"))?, text: String::from_utf8(text).map_err(|_| bad("text not UTF-8"))? };
    check(&req).map_err(bad)?;
    Ok(req)
}

pub fn write_reply(w: &mut impl Write, status: u8, pcm: Option<&Pcm>) -> io::Result<()> {
    let (rate, body): (u32, Vec<u8>) = match pcm {
        Some(p) if status == OK => (p.rate, p.samples.iter().flat_map(|s| s.to_le_bytes()).collect()),
        _ => (0, Vec::new()),
    };
    let mut b = vec![status];
    b.extend_from_slice(&rate.to_le_bytes());
    b.extend_from_slice(&(body.len() as u32).to_le_bytes());
    b.extend_from_slice(&body);
    w.write_all(&b)
}

/// The reply: PCM, or the helper's refusal or failure as an error. The rate and length are bounded before they are used.
pub fn read_reply(r: &mut impl Read) -> io::Result<Pcm> {
    let mut h = [0u8; 9];
    r.read_exact(&mut h)?;
    let (rate, len) = (u32::from_le_bytes([h[1], h[2], h[3], h[4]]), u32::from_le_bytes([h[5], h[6], h[7], h[8]]) as usize);
    match h[0] {
        OK => {}
        REFUSED => return Err(bad("the helper refused the request")),
        _ => return Err(io::Error::other("the helper's engine failed")),
    }
    if !(8_000..=48_000).contains(&rate) || len > MAX_PCM || len % 2 != 0 || len == 0 {
        return Err(bad("reply out of bounds"));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    Ok(Pcm { rate, samples: body.as_chunks::<2>().0.iter().map(|&c| i16::from_le_bytes(c)).collect() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(lang: &str, text: &str) -> Request {
        Request { lang: lang.into(), text: text.into() }
    }

    #[test]
    fn a_request_round_trips() {
        let r = req("en", "In 500 metres, turn left onto MG Road");
        let mut b = Vec::new();
        write_request(&mut b, &r).unwrap();
        assert_eq!(read_request(&mut &b[..]).unwrap(), r);
    }

    #[test]
    fn the_bounds_hold_both_ways() {
        let mut b = Vec::new();
        assert!(write_request(&mut b, &req("en", &"a".repeat(MAX_TEXT + 1))).is_err());
        assert!(write_request(&mut b, &req("en", &"a".repeat(MAX_TEXT))).is_ok());
        for r in [req("fr", "x"), req("", "x"), req("en", ""), req("en", "a\u{0}b"), req("en", "line\nbreak"), req("en", "tab\t")] {
            assert!(write_request(&mut Vec::new(), &r).is_err(), "{r:?}");
        }
        // Hostile bytes the writer would never send: a text length past the bound is refused before it is read.
        let mut hostile = vec![2u8, b'e', b'n'];
        hostile.extend_from_slice(&u16::MAX.to_le_bytes());
        let mut src = io::Cursor::new(hostile);
        assert!(read_request(&mut src).is_err());
        assert!(src.position() <= 5, "no text read past a bad length");
        assert!(read_request(&mut &[200u8][..]).is_err(), "a language tag past its bound");
        assert!(read_request(&mut &[2u8, b'e', b'n', 1, 0, 0xff][..]).is_err(), "text not UTF-8");
        assert!(read_request(&mut &[2u8, b'e', b'n', 5, 0, b'a'][..]).is_err(), "torn text");
        assert!(read_request(&mut &[][..]).is_err());
    }

    #[test]
    fn a_reply_round_trips_and_its_bounds_hold() {
        let p = Pcm { rate: 22_050, samples: vec![1, -2, 300] };
        let mut b = Vec::new();
        write_reply(&mut b, OK, Some(&p)).unwrap();
        assert_eq!(read_reply(&mut &b[..]).unwrap(), p);
        for (status, rate, len) in [(REFUSED, 0u32, 0u32), (FAILED, 0, 0), (OK, 22_050, MAX_PCM as u32 + 2), (OK, 5, 4), (OK, 22_050, 3), (OK, 22_050, 0), (9, 22_050, 4)] {
            let mut h = vec![status];
            h.extend_from_slice(&rate.to_le_bytes());
            h.extend_from_slice(&len.to_le_bytes());
            h.extend(std::iter::repeat_n(0u8, 8));
            assert!(read_reply(&mut &h[..]).is_err(), "{status} {rate} {len}");
        }
    }
}
