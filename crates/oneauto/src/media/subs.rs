// SPDX-License-Identifier: GPL-3.0-or-later
//! Subtitles (R155): SRT, and ASS/SSA reduced to text, from files next to a video, as cues on the media clock.
//! Files are untrusted: no panic, at most 10 MiB read, 100,000 cues and 1,000 characters a cue, and every scan of the
//! text is linear, so a hostile file can't stall the player.

use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use super::ass::CueStyle;
use super::browse::natural_cmp;

pub(super) const FILE_BYTES: usize = 10 << 20;
const CUES: usize = 100_000;
const CUE_CHARS: usize = 1000;
/// Entries read of the video's folder (R148's per-folder cap), and fields of an ASS `Format:` line (it has 10).
const PER_DIR: usize = 5_000;
const ASS_FIELDS: usize = 16;
/// ASS's v4+ `[Events]` order, for a file with no `Format:` line (SSA's `Marked` takes `Layer`'s place).
const ASS_DEFAULT: [&str; 10] = ["layer", "start", "end", "style", "name", "marginl", "marginr", "marginv", "effect", "text"];

#[derive(Clone, Debug, PartialEq)]
pub struct Cue {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

/// A subtitle file's text: by its BOM (UTF-8, UTF-16LE or BE), else UTF-8, else Windows-1252 (R155).
pub fn decode_text(bytes: &[u8]) -> String {
    let utf16 = |b: &[u8], unit: fn([u8; 2]) -> u16| {
        char::decode_utf16(b.as_chunks::<2>().0.iter().map(|&c| unit(c))).map(|c| c.unwrap_or('\u{fffd}')).collect()
    };
    match bytes {
        [0xef, 0xbb, 0xbf, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        [0xff, 0xfe, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xfe, 0xff, rest @ ..] => utf16(rest, u16::from_be_bytes),
        _ => std::str::from_utf8(bytes).map_or_else(|_| bytes.iter().map(|&b| cp1252(b)).collect(), str::to_string),
    }
}

/// Windows-1252: Latin-1 except 0x80–0x9F, whose five unassigned bytes become U+FFFD.
fn cp1252(b: u8) -> char {
    const HIGH: [u16; 32] = [
        0x20ac, 0xfffd, 0x201a, 0x0192, 0x201e, 0x2026, 0x2020, 0x2021, 0x02c6, 0x2030, 0x0160, 0x2039, 0x0152, 0xfffd, 0x017d, 0xfffd,
        0xfffd, 0x2018, 0x2019, 0x201c, 0x201d, 0x2022, 0x2013, 0x2014, 0x02dc, 0x2122, 0x0161, 0x203a, 0x0153, 0xfffd, 0x017e, 0x0178,
    ];
    match b {
        0x80..=0x9f => char::from_u32(HIGH[usize::from(b - 0x80)].into()).unwrap_or('\u{fffd}'),
        _ => char::from(b),
    }
}

/// An SRT file's cues: a `start --> end` line starts one, a blank line ends it, and a block with a broken time, an
/// end before its start or no text left after the markup is skipped. Index lines are optional.
pub fn parse_srt(bytes: &[u8]) -> Vec<Cue> {
    let text = decode_text(&bytes[..bytes.len().min(FILE_BYTES)]);
    let mut cues = Vec::new();
    let mut open: Option<Cue> = None;
    for line in text.lines() {
        if let Some((a, b)) = line.split_once("-->") {
            finish(&mut cues, open.take());
            let times = time(a.trim()).zip(b.split_whitespace().next().and_then(time));
            open = times.filter(|(s, e)| s <= e).map(|(start_ms, end_ms)| Cue { start_ms, end_ms, text: String::new() });
        } else if line.trim().is_empty() {
            finish(&mut cues, open.take());
        } else if let Some(c) = &mut open {
            c.text.push_str(line);
            c.text.push('\n');
        }
        if cues.len() == CUES {
            return cues;
        }
    }
    finish(&mut cues, open);
    cues
}

/// Pushes a parsed SRT cue with its text made showable, unless that leaves nothing.
fn finish(cues: &mut Vec<Cue>, open: Option<Cue>) {
    if let Some(mut c) = open.filter(|_| cues.len() < CUES) {
        c.text = tidy(&strip_markup(&c.text));
        if !c.text.is_empty() {
            cues.push(c);
        }
    }
}

/// `[[h:]m:]s[.,fraction]` in ms: SRT's `00:00:01,500` and ASS's `0:00:01.50`; None for anything else or past u64.
pub(super) fn time(s: &str) -> Option<u64> {
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    let (hms, frac) = s.split_once([',', '.']).unwrap_or((s, ""));
    if !(frac.is_empty() || digits(frac)) || hms.split(':').count() > 3 {
        return None;
    }
    let mut secs: u64 = 0;
    for p in hms.split(':') {
        if !digits(p) {
            return None;
        }
        secs = secs.checked_mul(60)?.checked_add(p.parse().ok()?)?;
    }
    // The first three digits of the fraction, padded: ".5" is 500 ms.
    let ms = frac.bytes().chain(std::iter::repeat(b'0')).take(3).fold(0, |a, d| a * 10 + u64::from(d - b'0'));
    secs.checked_mul(1000)?.checked_add(ms)
}

/// An ASS or SSA file's `Dialogue:` lines in `[Events]` as text, its fields found by the `Format:` line (Text is the
/// last field, so it keeps its commas). Override blocks and drawings are dropped, `\N` is a new line, `\n` and `\h`
/// spaces. Full styling is libass's (Task 26).
pub fn parse_ass_text(bytes: &[u8]) -> Vec<Cue> {
    let text = decode_text(&bytes[..bytes.len().min(FILE_BYTES)]);
    let mut format: Vec<String> = ASS_DEFAULT.map(String::from).to_vec();
    let (mut events, mut cues) = (false, Vec::new());
    for line in text.lines().map(str::trim_start) {
        if line.starts_with('[') {
            events = line.trim_end().eq_ignore_ascii_case("[events]");
            continue;
        }
        if !events {
            continue;
        }
        if let Some(f) = after(line, "format:") {
            format = f.split(',').take(ASS_FIELDS).map(|f| f.trim().to_ascii_lowercase()).collect();
        } else if let Some(d) = after(line, "dialogue:") {
            let fields: Vec<&str> = d.splitn(format.len(), ',').collect();
            let field = |name: &str| format.iter().position(|f| f == name).and_then(|i| fields.get(i)).map(|f| f.trim());
            let (Some(start_ms), Some(end_ms)) = (field("start").and_then(time), field("end").and_then(time)) else { continue };
            let raw = strip_markup(field("text").unwrap_or(""));
            let text = tidy(&raw.replace("\\N", "\n").replace("\\n", " ").replace("\\h", " "));
            if start_ms <= end_ms && !text.is_empty() {
                cues.push(Cue { start_ms, end_ms, text });
                if cues.len() == CUES {
                    break;
                }
            }
        }
    }
    cues
}

/// `line` after a case-insensitive `prefix`.
pub(super) fn after<'a>(line: &'a str, prefix: &str) -> Option<&'a str> {
    line.get(..prefix.len()).filter(|p| p.eq_ignore_ascii_case(prefix)).map(|_| &line[prefix.len()..])
}

/// Text without SRT's `<i> <b> <u> <s> <font …>` tags (and their closing forms) or ASS's `{…}` blocks, nor the
/// drawing commands between `{\p1}` and `{\p0}`. Any other `<`, and an unclosed `{`, stay as text.
pub fn strip_markup(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let (mut i, mut from, mut drawing) = (0, 0, false);
    // The first '>' and '}' found after the last search for each, so each part of `s` is searched once: "<<<<…" stays
    // linear.
    let mut seen: [Option<Option<usize>>; 2] = [None, None];
    while i < b.len() {
        let (close, slot) = match b[i] {
            b'<' => (b'>', 0),
            b'{' => (b'}', 1),
            _ => {
                i += 1;
                continue;
            }
        };
        let j = match seen[slot] {
            Some(Some(j)) if j > i => Some(j),
            Some(None) => None,
            _ => {
                let j = b[i + 1..].iter().position(|&c| c == close).map(|p| p + i + 1);
                seen[slot] = Some(j);
                j
            }
        };
        let Some(j) = j.filter(|&j| close == b'}' || is_tag(&b[i + 1..j])) else {
            i += 1;
            continue;
        };
        if !drawing {
            out.push_str(&s[from..i]);
        }
        if close == b'}' {
            let block = &s[i + 1..j];
            // `\p1` (any scale) starts a drawing and `\p0` ends it; `\pos` and `\pbo` are other tags.
            for (k, _) in block.match_indices("\\p") {
                if let Some(&d) = block.as_bytes().get(k + 2).filter(|d| d.is_ascii_digit()) {
                    drawing = d != b'0';
                }
            }
        }
        (i, from) = (j + 1, j + 1);
    }
    if !drawing {
        out.push_str(&s[from..]);
    }
    out
}

/// Whether `<inner>` is one of the SRT tags, from no more than its first few bytes.
fn is_tag(inner: &[u8]) -> bool {
    let n = inner.strip_prefix(b"/").unwrap_or(inner);
    let end = n.iter().take(5).position(|c| !c.is_ascii_alphabetic()).unwrap_or(n.len().min(5));
    let named = [&b"i"[..], b"b", b"u", b"s", b"font"].iter().any(|t| n[..end].eq_ignore_ascii_case(t));
    named && n.get(end).is_none_or(u8::is_ascii_whitespace)
}

/// Cue text to show: no control characters but new lines (a tab is a space), no blank lines, at most 1,000 characters.
pub(super) fn tidy(s: &str) -> String {
    let s: String = s.chars().filter_map(|c| if c == '\t' { Some(' ') } else { (c == '\n' || !c.is_control()).then_some(c) }).collect();
    s.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n").chars().take(CUE_CHARS).collect()
}

/// The subtitle files beside `video`: its stem, then `.srt`, `.ass` or `.ssa` (any case), optionally with a language
/// between (`.en.srt`, `.pt-BR.srt`, `.en.forced.srt`). Only real files (no links, R148) of at most 10 MiB; plain
/// ones first, then by name.
pub fn external_for(video: &Path) -> Vec<PathBuf> {
    let (Some(dir), Some(stem)) = (video.parent(), video.file_stem()) else { return Vec::new() };
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    let lang_ok = |l: &str| {
        (1..=32).contains(&l.len()) && !l.starts_with('.') && !l.ends_with('.') && l.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    };
    let mut found: Vec<(bool, String, PathBuf)> = entries
        .flatten()
        .take(PER_DIR)
        .filter_map(|e| {
            let name = e.file_name();
            let rest = std::str::from_utf8(name.as_bytes().strip_prefix(stem.as_bytes())?.strip_prefix(b".")?).ok()?;
            let (lang, ext) = rest.rsplit_once('.').map_or((None, rest), |(l, x)| (Some(l), x));
            if !["srt", "ass", "ssa"].iter().any(|x| ext.eq_ignore_ascii_case(x)) || !lang.is_none_or(lang_ok) {
                return None;
            }
            let meta = e.metadata().ok()?; // DirEntry::metadata does not follow links
            (meta.is_file() && meta.len() <= FILE_BYTES as u64).then(|| (lang.is_some(), name.to_string_lossy().into_owned(), e.path()))
        })
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| natural_cmp(&a.1, &b.1)));
    found.into_iter().map(|(_, _, p)| p).collect()
}

/// A video's cues, from a file or pushed as an embedded track delivers them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cues(Vec<Cue>, Vec<CueStyle>);

impl From<Vec<Cue>> for Cues {
    fn from(cues: Vec<Cue>) -> Self {
        Cues(cues, Vec::new())
    }
}

impl From<Vec<(Cue, CueStyle)>> for Cues {
    /// Styled cues (an ASS file): each cue's style is kept beside it.
    fn from(v: Vec<(Cue, CueStyle)>) -> Self {
        let (cues, styles) = v.into_iter().unzip();
        Cues(cues, styles)
    }
}

impl Cues {
    /// The text on screen at `ms`: of the cues showing then (the end exclusive), the one that started last, the later
    /// one on a tie. shortcut: a linear scan, ~0.1 ms at the 100,000 cap; index by start if a profile ever shows it.
    pub fn at(&self, ms: u64) -> Option<&str> {
        self.styled_at(ms).map(|(c, _)| c.text.as_str())
    }

    /// The cue `at` shows and how to draw it (the default style for SRT and embedded cues, which have none).
    pub fn styled_at(&self, ms: u64) -> Option<(&Cue, &CueStyle)> {
        static PLAIN: std::sync::OnceLock<CueStyle> = std::sync::OnceLock::new();
        let i = (0..self.0.len()).filter(|&i| self.0[i].start_ms <= ms && ms < self.0[i].end_ms).max_by_key(|&i| self.0[i].start_ms)?;
        Some((&self.0[i], self.1.get(i).unwrap_or_else(|| PLAIN.get_or_init(CueStyle::default))))
    }

    /// An embedded track's cue, its text made showable as a file's is (SRT in Matroska keeps its tags); at most
    /// 100,000 are kept.
    pub fn push(&mut self, mut c: Cue) {
        c.text = tidy(&strip_markup(&c.text));
        if self.0.len() < CUES && !c.text.is_empty() {
            self.0.push(c);
        }
    }
}
