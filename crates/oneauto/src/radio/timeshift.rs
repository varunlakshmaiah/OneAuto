// SPDX-License-Identifier: GPL-3.0-or-later
//! f-radio (docs/design/radio-design.md §12): pause and rewind live radio, and "record this". The radio's audio goes through
//! a bounded ring (`Timeshift`, two minutes); paused, the ring keeps filling and playing resumes where it stopped;
//! rewound, it plays further back; Live jumps to now. A recording (`Recorder`) is the programme as it comes, as a WAV
//! file (16-bit stereo, 48 kHz), at most `REC_MAX_S` long, and all of them together at most `REC_BUDGET`.

use std::collections::VecDeque;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Interleaved stereo samples a second.
pub const PER_S: usize = 48_000 * 2;
/// The ring's length: how far back the radio can be rewound, and how long a pause can last.
pub const RING_S: usize = 120;
/// A recording stops by itself after this long (about 345 MB), or sooner at `REC_BUDGET`.
pub const REC_MAX_S: u32 = 30 * 60;
/// shortcut: the recordings are on the data partition (128 MiB, shared with the update downloads, ~52 MB) until the
/// storage helper gives OneAuto a writable directory on the media partition: all of them together at most this much
/// (about two minutes); a recording that would pass it stops, and a new one is refused. Upgrade with that directory.
pub const REC_BUDGET: u64 = 24 * 1024 * 1024;

pub struct Timeshift {
    ring: VecDeque<i16>,
    cap: usize,
    /// Samples behind live (0: live).
    behind: usize,
    pub held: bool,
}

impl Default for Timeshift {
    fn default() -> Self {
        Timeshift::new(RING_S)
    }
}

impl Timeshift {
    pub fn new(secs: usize) -> Self {
        Timeshift { ring: VecDeque::new(), cap: secs * PER_S, behind: 0, held: false }
    }

    /// Live samples in; what plays now out (as many, `behind` back), or nothing while paused.
    pub fn push(&mut self, p: &[i16], out: &mut Vec<i16>) {
        self.ring.extend(p);
        if self.ring.len() > self.cap {
            let n = self.ring.len() - self.cap;
            self.ring.drain(..n);
        }
        if self.held {
            self.behind += p.len();
        }
        self.behind = self.behind.min(self.ring.len().saturating_sub(p.len())) & !1;
        if self.held {
            return;
        }
        if self.behind == 0 {
            out.extend_from_slice(p);
            return;
        }
        let start = self.ring.len() - self.behind - p.len();
        out.extend(self.ring.range(start..start + p.len()));
    }

    /// Further back by `secs` (as far as the ring goes); playing again if it was paused.
    pub fn rewind(&mut self, secs: usize) {
        self.behind = (self.behind + secs * PER_S).min(self.ring.len()) & !1;
        self.held = false;
    }

    pub fn live(&mut self) {
        (self.behind, self.held) = (0, false);
    }

    pub fn behind_s(&self) -> u32 {
        (self.behind / PER_S) as u32
    }

    /// Paused for as long as the ring holds: the pause becomes a real one (the station is let go).
    pub fn full(&self) -> bool {
        self.held && self.behind + PER_S >= self.cap
    }

    pub fn clear(&mut self) {
        self.ring.clear();
        (self.behind, self.held) = (0, false);
    }
}

/// A WAV file being written: 16-bit stereo at 48 kHz.
pub struct Recorder {
    file: std::fs::File,
    pub path: PathBuf,
    bytes: u32,
    /// What this recording may write: the budget left by the others, at most `REC_MAX_S`.
    room: u64,
}

fn header(data: u32) -> [u8; 44] {
    let mut h = [0u8; 44];
    let rate = 48_000u32;
    h[..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&(36 + data).to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    h[22..24].copy_from_slice(&2u16.to_le_bytes());
    h[24..28].copy_from_slice(&rate.to_le_bytes());
    h[28..32].copy_from_slice(&(rate * 4).to_le_bytes());
    h[32..34].copy_from_slice(&4u16.to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data.to_le_bytes());
    h
}

impl Recorder {
    /// A new file in `dir`, named by its time and what is recorded.
    pub fn start(dir: &Path, name: &str) -> std::io::Result<Recorder> {
        Self::start_within(dir, name, REC_BUDGET)
    }

    /// As `start`, with all the files in `dir` together at most `budget` bytes: refused with less than a second left.
    pub fn start_within(dir: &Path, name: &str, budget: u64) -> std::io::Result<Recorder> {
        std::fs::create_dir_all(dir)?;
        let used: u64 = std::fs::read_dir(dir)?.filter_map(|e| e.ok()?.metadata().ok()).filter(|m| m.is_file()).map(|m| m.len()).sum();
        let room = budget.saturating_sub(used + 44).min(u64::from(REC_MAX_S) * 48_000 * 4);
        if room < 48_000 * 4 {
            return Err(std::io::Error::other(format!("the recordings are full ({} MiB together): delete some", budget >> 20)));
        }
        let path = dir.join(format!("{name}.wav"));
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
        file.write_all(&header(0))?;
        Ok(Recorder { file, path, bytes: 0, room })
    }

    /// Samples written; false once the recording is full (or the disk refused): it should be finished.
    pub fn write(&mut self, p: &[i16]) -> bool {
        if u64::from(self.bytes) + 2 * p.len() as u64 > self.room {
            return false;
        }
        let b: Vec<u8> = p.iter().flat_map(|s| s.to_le_bytes()).collect();
        if self.file.write_all(&b).is_err() {
            return false;
        }
        self.bytes += b.len() as u32;
        true
    }

    pub fn seconds(&self) -> u32 {
        self.bytes / (48_000 * 4)
    }

    /// The sizes written into the header: a file any player opens.
    pub fn finish(mut self) -> std::io::Result<PathBuf> {
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&header(self.bytes))?;
        self.file.sync_all()?;
        Ok(self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tick(t: &mut Timeshift, k: i16) -> Vec<i16> {
        let mut out = Vec::new();
        t.push(&[k; PER_S], &mut out); // one second, every sample `k`
        out
    }

    #[test]
    fn pause_resumes_where_it_stopped_and_rewind_and_live() {
        let mut t = Timeshift::new(10);
        assert_eq!(tick(&mut t, 1)[0], 1, "live");
        t.held = true;
        assert!(tick(&mut t, 2).is_empty() && tick(&mut t, 3).is_empty(), "paused: nothing plays");
        t.held = false;
        assert_eq!((tick(&mut t, 4)[0], t.behind_s()), (2, 2), "it resumes at the pause, two seconds behind");
        t.rewind(1);
        assert_eq!(tick(&mut t, 5)[0], 2, "a second further back");
        t.live();
        assert_eq!(tick(&mut t, 6)[0], 6);
        t.rewind(60);
        assert_eq!(t.behind_s(), 6, "as far back as the ring goes");
        t.held = true;
        for k in 0..10 {
            tick(&mut t, k);
        }
        assert!(t.full(), "a pause as long as the ring");
    }

    #[test]
    fn a_recording_is_a_wav_file() {
        let dir = std::env::temp_dir().join(format!("oneauto-rec-{}", std::process::id()));
        let mut r = Recorder::start(&dir, "test").unwrap();
        assert!(r.write(&[1, -1, 2, -2]));
        let path = r.finish().unwrap();
        let b = std::fs::read(&path).unwrap();
        assert_eq!((&b[..4], &b[8..12], b.len()), (&b"RIFF"[..], &b"WAVE"[..], 44 + 8));
        assert_eq!(u32::from_le_bytes([b[40], b[41], b[42], b[43]]), 8);
        assert!(Recorder::start(&dir, "test").is_err(), "never over a file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 0.12 integration: the recordings together never pass their budget (the data partition is small and shared).
    #[test]
    fn recordings_stay_within_their_budget() {
        let dir = std::env::temp_dir().join(format!("oneauto-rec-budget-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let budget = 3 * 48_000 * 4; // three seconds
        let mut r = Recorder::start_within(&dir, "a", budget).unwrap();
        let second = vec![0i16; PER_S];
        assert!(r.write(&second) && r.write(&second));
        assert!(!r.write(&second), "the third second would pass the budget with the header");
        r.finish().unwrap();
        let e = Recorder::start_within(&dir, "b", budget).err().expect("under a second left: refused");
        assert!(e.to_string().contains("full"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
