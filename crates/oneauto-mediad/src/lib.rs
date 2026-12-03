// SPDX-License-Identifier: GPL-3.0-or-later
//! Decoder isolation (docs/security/decoder-isolation.md, ADR 0007): local music files are decoded in `oneauto-mediad`,
//! its own uid with no network, not in OneAuto. OneAuto opens the file read-only and sends the descriptor
//! (`SCM_RIGHTS`) with an `Open` frame; the helper never gets a path. Frames in both directions are
//! `[kind u8][len u32 LE][payload]`, `len` at most `MAX_PAYLOAD`; every field is bounded and anything malformed ends
//! the connection (OneAuto sees the track fail; the helper just ends that connection).
//!
//! OneAuto to helper: `Open` (with the fd), `Play`, `Pause`, `Seek`. Helper to OneAuto: `Opened` (the file prerolled),
//! `Format`, `Tags`, `Duration`, `Tracks`, `Pcm` (S32LE stereo, whole samples), `Eos`, `Error` (audio only: no
//! subtitle or video frames cross). `Pcm` and `Eos` carry the seek epoch they belong to, so OneAuto drops what a flush left behind.

#[cfg(target_os = "linux")]
pub mod decode;
#[cfg(target_os = "linux")]
pub mod fd;
#[cfg(target_os = "linux")]
pub mod serve;

use std::io::{self, Read, Write};

/// Where OneAuto finds it (root's `mediad:oneauto 0750` directory).
pub const SOCKET: &str = "/run/oneauto-mediad/sock";
/// The helper's binary on the image: none, and OneAuto decodes in its own process.
pub const BINARY: &str = "/usr/sbin/oneauto-mediad";
/// A frame's payload, at most (a PCM chunk is far smaller).
pub const MAX_PAYLOAD: usize = 64 * 1024;
/// PCM bytes per frame the helper sends: whole stereo S32 samples.
pub const PCM_CHUNK: usize = 32 * 1024;
/// A string field's bytes, at most; and the table sizes.
pub const MAX_STR: usize = 256;
pub const MAX_TRACKS: usize = 64;
pub const MAX_RATES: usize = 32;
/// The native rates OneAuto's rate rule is asked about at `Open`; the helper picks the nearest for any other.
pub const NATIVE_RATES: [u32; 16] = [8000, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000, 64000, 88200, 96000, 176400, 192000, 352800, 384000];
/// "The file's default audio track" in `Open`.
pub const DEFAULT_TRACK: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Open = 1,
    Play = 2,
    Pause = 3,
    Seek = 4,
    Opened = 0x80,
    Format = 0x81,
    Tags = 0x82,
    Duration = 0x83,
    Tracks = 0x84,
    Eos = 0x85,
    Error = 0x86,
    Pcm = 0x87,
}

impl Kind {
    pub fn from_u8(b: u8) -> Option<Kind> {
        Some(match b {
            1 => Kind::Open,
            2 => Kind::Play,
            3 => Kind::Pause,
            4 => Kind::Seek,
            0x80 => Kind::Opened,
            0x81 => Kind::Format,
            0x82 => Kind::Tags,
            0x83 => Kind::Duration,
            0x84 => Kind::Tracks,
            0x85 => Kind::Eos,
            0x86 => Kind::Error,
            0x87 => Kind::Pcm,
            _ => return None,
        })
    }
}

/// One audio track as the file lists it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    pub codec: String,
    pub language: Option<String>,
    pub channels: u32,
}

/// A decoded message, either direction.
#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    /// Start at `start_ms`, audio track `track` (`DEFAULT_TRACK`), `rates`: (native, delivered) rate pairs.
    Open { start_ms: u64, track: u32, rates: Vec<(u32, u32)> },
    Play,
    Pause,
    Seek(u64),
    Opened,
    Format { codec: String, native_rate: u32, bits: u32, channels: u32, out_rate: u32 },
    Tags { title: Option<String>, artist: Option<String>, album: Option<String> },
    Duration(u64),
    Tracks { tracks: Vec<Track>, playing: u32 },
    Eos { epoch: u32 },
    Error(String),
    Pcm { epoch: u32, pts_us: u64, pcm: Vec<i32> },
}

/// A protocol violation: the connection ends.
pub fn bad(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why.to_string())
}

struct Out(Vec<u8>);

impl Out {
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    /// A string, cut to `MAX_STR` bytes at a character boundary; `u16::MAX` for none.
    fn opt(&mut self, s: Option<&str>) {
        match s {
            None => self.0.extend_from_slice(&u16::MAX.to_le_bytes()),
            Some(s) => {
                let mut n = s.len().min(MAX_STR);
                while !s.is_char_boundary(n) {
                    n -= 1;
                }
                self.0.extend_from_slice(&(n as u16).to_le_bytes());
                self.0.extend_from_slice(&s.as_bytes()[..n]);
            }
        }
    }
}

struct In<'a>(&'a [u8]);

impl In<'_> {
    fn take(&mut self, n: usize) -> io::Result<&[u8]> {
        if self.0.len() < n {
            return Err(bad("a field runs past its frame"));
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().expect("4 bytes")))
    }
    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().expect("8 bytes")))
    }
    fn opt(&mut self) -> io::Result<Option<String>> {
        let n = u16::from_le_bytes(self.take(2)?.try_into().expect("2 bytes"));
        if n == u16::MAX {
            return Ok(None);
        }
        if usize::from(n) > MAX_STR {
            return Err(bad("a string is too long"));
        }
        String::from_utf8(self.take(usize::from(n))?.to_vec()).map(Some).map_err(|_| bad("a string is not UTF-8"))
    }
    fn string(&mut self) -> io::Result<String> {
        self.opt()?.ok_or_else(|| bad("a string is missing"))
    }
    fn done(&self) -> io::Result<()> {
        if self.0.is_empty() { Ok(()) } else { Err(bad("bytes after a frame's fields")) }
    }
}

impl Msg {
    /// The frame, ready to write.
    pub fn encode(&self) -> Vec<u8> {
        let mut o = Out(Vec::new());
        let kind = match self {
            Msg::Open { start_ms, track, rates } => {
                o.u64(*start_ms);
                o.u32(*track);
                o.0.push(rates.len().min(MAX_RATES) as u8);
                for &(n, r) in rates.iter().take(MAX_RATES) {
                    o.u32(n);
                    o.u32(r);
                }
                Kind::Open
            }
            Msg::Play => Kind::Play,
            Msg::Pause => Kind::Pause,
            Msg::Seek(ms) => {
                o.u64(*ms);
                Kind::Seek
            }
            Msg::Opened => Kind::Opened,
            Msg::Format { codec, native_rate, bits, channels, out_rate } => {
                o.opt(Some(codec));
                for v in [native_rate, bits, channels, out_rate] {
                    o.u32(*v);
                }
                Kind::Format
            }
            Msg::Tags { title, artist, album } => {
                for t in [title, artist, album] {
                    o.opt(t.as_deref());
                }
                Kind::Tags
            }
            Msg::Duration(ms) => {
                o.u64(*ms);
                Kind::Duration
            }
            Msg::Tracks { tracks, playing } => {
                o.u32(*playing);
                o.0.push(tracks.len().min(MAX_TRACKS) as u8);
                for t in tracks.iter().take(MAX_TRACKS) {
                    o.opt(Some(&t.codec));
                    o.opt(t.language.as_deref());
                    o.u32(t.channels);
                }
                Kind::Tracks
            }
            Msg::Eos { epoch } => {
                o.u32(*epoch);
                Kind::Eos
            }
            Msg::Error(e) => {
                o.opt(Some(e));
                Kind::Error
            }
            Msg::Pcm { epoch, pts_us, pcm } => {
                o.u32(*epoch);
                o.u64(*pts_us);
                for s in pcm.iter().take(PCM_CHUNK / 4) {
                    o.0.extend_from_slice(&s.to_le_bytes());
                }
                Kind::Pcm
            }
        };
        let mut f = Vec::with_capacity(5 + o.0.len());
        f.push(kind as u8);
        f.extend_from_slice(&(o.0.len() as u32).to_le_bytes());
        f.extend_from_slice(&o.0);
        f
    }

    /// One payload, strictly: every byte accounted for, every size within its bound.
    pub fn decode(kind: Kind, payload: &[u8]) -> io::Result<Msg> {
        let mut i = In(payload);
        let m = match kind {
            Kind::Open => {
                let (start_ms, track) = (i.u64()?, i.u32()?);
                let n = usize::from(i.take(1)?[0]);
                if n > MAX_RATES {
                    return Err(bad("too many rates"));
                }
                let rates = (0..n).map(|_| Ok((i.u32()?, i.u32()?))).collect::<io::Result<Vec<_>>>()?;
                if rates.iter().any(|&(n, r)| n == 0 || r == 0 || r > 768_000) {
                    return Err(bad("a rate is out of range"));
                }
                Msg::Open { start_ms, track, rates }
            }
            Kind::Play => Msg::Play,
            Kind::Pause => Msg::Pause,
            Kind::Seek => Msg::Seek(i.u64()?),
            Kind::Opened => Msg::Opened,
            Kind::Format => Msg::Format { codec: i.string()?, native_rate: i.u32()?, bits: i.u32()?, channels: i.u32()?, out_rate: i.u32()? },
            Kind::Tags => Msg::Tags { title: i.opt()?, artist: i.opt()?, album: i.opt()? },
            Kind::Duration => Msg::Duration(i.u64()?),
            Kind::Tracks => {
                let playing = i.u32()?;
                let n = usize::from(i.take(1)?[0]);
                if n > MAX_TRACKS {
                    return Err(bad("too many tracks"));
                }
                let tracks = (0..n).map(|_| Ok(Track { codec: i.string()?, language: i.opt()?, channels: i.u32()? })).collect::<io::Result<Vec<_>>>()?;
                Msg::Tracks { tracks, playing }
            }
            Kind::Eos => Msg::Eos { epoch: i.u32()? },
            Kind::Error => Msg::Error(i.string()?),
            Kind::Pcm => {
                let (epoch, pts_us) = (i.u32()?, i.u64()?);
                let rest = i.take(i.0.len())?;
                if rest.len() % 8 != 0 || rest.len() > PCM_CHUNK {
                    return Err(bad("PCM is not whole stereo samples, or too long"));
                }
                Msg::Pcm { epoch, pts_us, pcm: rest.as_chunks::<4>().0.iter().map(|b| i32::from_le_bytes(*b)).collect() }
            }
        };
        i.done()?;
        Ok(m)
    }
}

/// Reads one frame from `r`. A length over `MAX_PAYLOAD` is refused before any of it is read; a clean end between
/// frames is `Ok(None)`.
pub fn read_msg(r: &mut impl Read) -> io::Result<Option<Msg>> {
    let mut h = [0u8; 5];
    match r.read(&mut h[..1]) {
        Ok(0) => return Ok(None),
        Ok(_) => {}
        Err(e) => return Err(e),
    }
    r.read_exact(&mut h[1..])?;
    let kind = Kind::from_u8(h[0]).ok_or_else(|| bad("unknown frame kind"))?;
    let len = u32::from_le_bytes([h[1], h[2], h[3], h[4]]) as usize;
    if len > MAX_PAYLOAD {
        return Err(bad("frame too large"));
    }
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)?;
    Msg::decode(kind, &payload).map(Some)
}

pub fn write_msg(w: &mut impl Write, m: &Msg) -> io::Result<()> {
    w.write_all(&m.encode())
}

/// The delivered rate for a native one, from `Open`'s table: its entry, else the nearest native rate's.
pub fn out_rate(table: &[(u32, u32)], native: u32) -> u32 {
    table.iter().min_by_key(|&&(n, _)| n.abs_diff(native)).map_or(48_000, |&(_, r)| r)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round(m: Msg) {
        let f = m.encode();
        assert_eq!(read_msg(&mut &f[..]).unwrap(), Some(m));
    }

    #[test]
    fn every_message_round_trips() {
        round(Msg::Open { start_ms: 1234, track: DEFAULT_TRACK, rates: vec![(44_100, 44_100), (96_000, 48_000)] });
        for m in [Msg::Play, Msg::Pause, Msg::Opened, Msg::Seek(99), Msg::Duration(180_000), Msg::Eos { epoch: 3 }, Msg::Error("no decoder".into())] {
            round(m);
        }
        round(Msg::Format { codec: "AAC".into(), native_rate: 44_100, bits: 16, channels: 2, out_rate: 48_000 });
        round(Msg::Tags { title: Some("Tön".into()), artist: None, album: Some("".into()) });
        round(Msg::Tracks { tracks: vec![Track { codec: "AC-3".into(), language: Some("eng".into()), channels: 6 }], playing: 0 });
        round(Msg::Pcm { epoch: 1, pts_us: 5, pcm: vec![1, -2, 3, i32::MIN] });
    }

    #[test]
    fn an_oversized_frame_is_refused_before_it_is_read() {
        let mut f = vec![Kind::Pcm as u8];
        f.extend_from_slice(&(MAX_PAYLOAD as u32 + 1).to_le_bytes()); // and no payload follows: refused on the length alone
        assert!(read_msg(&mut &f[..]).is_err());
        let mut f = vec![Kind::Error as u8];
        f.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(read_msg(&mut &f[..]).is_err());
    }

    #[test]
    fn malformed_frames_are_refused() {
        let frame = |k: Kind, p: &[u8]| [&[k as u8][..], &(p.len() as u32).to_le_bytes(), p].concat();
        let cases = [
            frame(Kind::Pcm, &[0; 12 + 4]),                    // half a stereo sample
            frame(Kind::Pcm, &[0; 12 + PCM_CHUNK + 8]),        // longer than a chunk
            frame(Kind::Seek, &[0; 9]),                        // a byte too many
            frame(Kind::Seek, &[0; 7]),                        // a byte too few
            frame(Kind::Error, &[5, 0, b'a']),                 // a string past the frame
            frame(Kind::Error, &[0xff, 0x00, 0]),              // a string longer than MAX_STR
            frame(Kind::Error, &[1, 0, 0xff]),                 // not UTF-8
            frame(Kind::Tracks, &[0, 0, 0, 0, (MAX_TRACKS + 1) as u8]),
            vec![0x7f, 0, 0, 0, 0],                            // an unknown kind
            vec![Kind::Eos as u8, 4, 0],                       // torn header
        ];
        for c in cases {
            assert!(read_msg(&mut &c[..]).is_err(), "{c:?}");
        }
        assert_eq!(read_msg(&mut &b""[..]).unwrap(), None);
        // Open: a zero rate, and too many rates
        let mut p = Vec::from(0u64.to_le_bytes());
        p.extend_from_slice(&0u32.to_le_bytes());
        p.push(1);
        p.extend_from_slice(&[0; 8]);
        assert!(read_msg(&mut &frame(Kind::Open, &p)[..]).is_err());
    }

    #[test]
    fn strings_are_cut_at_a_character() {
        let long = "é".repeat(300);
        let f = Msg::Error(long).encode();
        let Some(Msg::Error(e)) = read_msg(&mut &f[..]).unwrap() else { panic!() };
        assert!(e.len() <= MAX_STR && e.chars().all(|c| c == 'é'));
    }

    #[test]
    fn the_rate_table_picks_the_nearest() {
        let t = [(44_100, 44_100), (96_000, 48_000)];
        assert_eq!(out_rate(&t, 96_000), 48_000);
        assert_eq!(out_rate(&t, 88_200), 48_000);
        assert_eq!(out_rate(&t, 22_050), 44_100);
        assert_eq!(out_rate(&[], 22_050), 48_000);
    }
}
