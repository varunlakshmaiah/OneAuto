// SPDX-License-Identifier: GPL-3.0-or-later
//! Styled ASS/SSA subtitles, a bounded basic subset. Each cue gets ONE style (its style line, then the cue-wide override
//! tags): font family and size, colour, bold, italic, `\an`/`\a` alignment, `\pos`, `\fad`. Mid-line changes (a second `\c`
//! or `\i` after some text), karaoke, `\move`, clips, drawings, rotation and effects are not drawn: the first value wins,
//! the rest are ignored. libass is not linked (a C library parsing hostile files in the UI process).
//!
//! The file is untrusted. Everything is bounded: 10 MiB read, 100,000 cues, 1,000 characters a cue, 64 styles, 4 KiB of
//! override text scanned per line, numbers of at most 9 digits, a font name of at most 48 plain characters; every scan is
//! linear. Positions are clamped to the picture, sizes to 0.5x-2.5x of the normal line, fades to 5 s.

use super::subs::{Cue, FILE_BYTES, after, decode_text, strip_markup, tidy, time};

const CUES: usize = 100_000;
const STYLES: usize = 64;
const FIELDS: usize = 24;
const SCAN: usize = 4096;
const DEFAULT_DIALOGUE: [&str; 10] = ["layer", "start", "end", "style", "name", "marginl", "marginr", "marginv", "effect", "text"];

/// How one cue is drawn.
#[derive(Clone, Debug, PartialEq)]
pub struct CueStyle {
    /// 0xRRGGBB.
    pub color: u32,
    pub bold: bool,
    pub italic: bool,
    /// The numeric-keypad alignment, 1 (bottom left) to 9 (top right); 2 is the default, bottom centre.
    pub align: u8,
    /// The anchor point as fractions of the picture (0 to 1), from `\pos`; None: placed by `align`.
    pub pos: Option<(f32, f32)>,
    /// A multiplier of the normal line height, 0.5 to 2.5.
    pub size: f32,
    /// A font family (fontconfig resolves it; an unknown name falls back to the default font).
    pub font: String,
    /// `\fad(in, out)` in ms.
    pub fade: (u32, u32),
}

impl Default for CueStyle {
    fn default() -> Self {
        CueStyle { color: 0xFF_FFFF, bold: false, italic: false, align: 2, pos: None, size: 1.0, font: String::new(), fade: (0, 0) }
    }
}

impl CueStyle {
    /// The cue's opacity at `ms` (0 to 1) given its times: `\fad`'s linear ramps.
    pub fn opacity(&self, c: &Cue, ms: u64) -> f32 {
        let (fi, fo) = (u64::from(self.fade.0), u64::from(self.fade.1));
        let up = if fi == 0 { 1.0 } else { (ms.saturating_sub(c.start_ms) as f32 / fi as f32).min(1.0) };
        let down = if fo == 0 { 1.0 } else { (c.end_ms.saturating_sub(ms) as f32 / fo as f32).min(1.0) };
        up.min(down).clamp(0.0, 1.0)
    }
}

/// A number of at most 9 digits with an optional fraction ("12", "-3.5"); None for anything else.
fn num(s: &str) -> Option<f32> {
    let s = s.trim();
    let body = s.strip_prefix('-').unwrap_or(s);
    let (i, f) = body.split_once('.').unwrap_or((body, ""));
    let ok = |p: &str| p.len() <= 9 && p.bytes().all(|b| b.is_ascii_digit());
    (ok(i) && ok(f) && !(i.is_empty() && f.is_empty())).then(|| s.parse().ok()).flatten()
}

/// `&HAABBGGRR`, `&HBBGGRR&` or a decimal number (the BGR integer), as 0xRRGGBB. The alpha byte is ignored.
fn colour(s: &str) -> Option<u32> {
    let s = s.trim();
    let v = match s.strip_prefix("&H").or_else(|| s.strip_prefix("&h")) {
        Some(h) => u32::from_str_radix(h.trim_end_matches('&').get(..h.trim_end_matches('&').len().min(8))?, 16).ok()?,
        None => s.parse::<i64>().ok().and_then(|v| u32::try_from(v & 0xFFFF_FFFF).ok())?,
    };
    let (b, g, r) = ((v >> 16) & 0xFF, (v >> 8) & 0xFF, v & 0xFF);
    Some(r << 16 | g << 8 | b)
}

/// A V4+ alignment (numpad) as is; SSA's legacy `\a` (1-3 bottom, 5-7 top, 9-11 middle) converted.
fn legacy_align(a: u8) -> Option<u8> {
    match a {
        1..=3 => Some(a),
        5..=7 => Some(a + 2),
        9..=11 => Some(a - 5),
        _ => None,
    }
}

/// A font size in script pixels against the normal line: 20 px of a 288-line script.
fn relative(px: f32, res_y: f32) -> f32 {
    (px / res_y * 288.0 / 20.0).clamp(0.5, 2.5)
}

fn family(s: &str) -> String {
    s.trim().chars().filter(|c| c.is_ascii_alphanumeric() || " _-".contains(*c)).take(48).collect()
}

fn flag(v: &str) -> bool {
    num(v).is_some_and(|n| n == 1.0 || n == -1.0 || n >= 600.0)
}

/// Applies the override tags of one `{...}` block. `first`: only the first of a kind is taken (`seen`), and the
/// formatting tags count only while no text has come yet (`at_start`).
fn apply(block: &str, st: &mut CueStyle, seen: &mut [bool; 8], at_start: bool, res: (f32, f32)) {
    // Inside `\t(...)` (an animation) the tags are the end state of a transition, not the start: skipped to the `)`.
    let mut animated = false;
    for tag in block.split('\\').skip(1) {
        if animated || tag.starts_with("t(") {
            animated = !tag.contains(')');
            continue;
        }
        let mut once = |i: usize| !std::mem::replace(&mut seen[i], true);
        let tag = tag.trim();
        if let Some(a) = tag.strip_prefix("an") {
            if let Some(n) = num(a).filter(|n| (1.0..=9.0).contains(n)) && once(0) {
                st.align = n as u8;
            }
        } else if let Some(a) = tag.strip_prefix('a').filter(|a| a.bytes().next().is_some_and(|b| b.is_ascii_digit())) {
            if let Some(n) = num(a).and_then(|n| legacy_align(n as u8)) && once(0) {
                st.align = n;
            }
        } else if let Some(a) = tag.strip_prefix("pos(").and_then(|a| a.strip_suffix(')')) {
            if let Some((x, y)) = a.split_once(',').and_then(|(x, y)| Some((num(x)?, num(y)?))) && once(1) {
                st.pos = Some(((x / res.0).clamp(0.0, 1.0), (y / res.1).clamp(0.0, 1.0)));
            }
        } else if let Some(a) = tag.strip_prefix("fad(").and_then(|a| a.strip_suffix(')')) {
            if let Some((i, o)) = a.split_once(',').and_then(|(i, o)| Some((num(i)?, num(o)?))) && once(2) {
                st.fade = (i.clamp(0.0, 5000.0) as u32, o.clamp(0.0, 5000.0) as u32);
            }
        } else if !at_start {
            continue;
        } else if let Some(c) = tag.strip_prefix("1c").or_else(|| tag.strip_prefix('c')).filter(|c| c.starts_with('&')) {
            if let Some(c) = colour(c) && once(3) {
                st.color = c;
            }
        } else if let Some(v) = tag.strip_prefix('b').filter(|v| v.bytes().next().is_some_and(|b| b.is_ascii_digit())) {
            if once(4) {
                st.bold = flag(v);
            }
        } else if let Some(v) = tag.strip_prefix('i').filter(|v| v.bytes().next().is_some_and(|b| b.is_ascii_digit())) {
            if once(5) {
                st.italic = flag(v);
            }
        } else if let Some(v) = tag.strip_prefix("fs").filter(|v| v.bytes().next().is_some_and(|b| b.is_ascii_digit())) {
            if let (Some(n), true) = (num(v), once(6)) {
                st.size = relative(n, res.1);
            }
        } else if let Some(f) = tag.strip_prefix("fn")
            && once(7)
        {
            st.font = family(f);
        }
    }
}

/// One style line's values. `legacy`: an SSA `[V4 Styles]` section, whose alignment codes are not the keypad's.
fn style_of(fields: &[&str], format: &[String], legacy: bool, res_y: f32) -> CueStyle {
    let get = |n: &str| format.iter().position(|f| f == n).and_then(|i| fields.get(i)).map(|f| f.trim());
    let mut st = CueStyle::default();
    if let Some(c) = get("primarycolour").and_then(colour) {
        st.color = c;
    }
    st.bold = get("bold").is_some_and(flag);
    st.italic = get("italic").is_some_and(flag);
    if let Some(a) = get("alignment").and_then(num).map(|n| n as i64).filter(|n| (1..=11).contains(n)) {
        st.align = if legacy { legacy_align(a as u8).unwrap_or(2) } else if a <= 9 { a as u8 } else { 2 };
    }
    if let Some(n) = get("fontsize").and_then(num) {
        st.size = relative(n, res_y);
    }
    if let Some(f) = get("fontname") {
        st.font = family(f);
    }
    st
}

/// The `Dialogue:` lines of an ASS or SSA file with their styles, at most 100,000.
pub fn parse_ass_styled(bytes: &[u8]) -> Vec<(Cue, CueStyle)> {
    let text = decode_text(&bytes[..bytes.len().min(FILE_BYTES)]);
    #[derive(PartialEq)]
    enum Sec {
        Other,
        Info,
        Styles,
        Events,
    }
    let (mut sec, mut legacy) = (Sec::Other, false);
    let (mut res_x, mut res_y) = (384.0f32, 288.0f32);
    let mut style_format: Vec<String> = ["name", "fontname", "fontsize", "primarycolour", "bold", "italic", "alignment"].map(String::from).to_vec();
    let mut styles: Vec<(String, CueStyle)> = Vec::new();
    let mut format: Vec<String> = DEFAULT_DIALOGUE.map(String::from).to_vec();
    let mut out = Vec::new();
    for line in text.lines().map(str::trim_start) {
        if line.starts_with('[') {
            let l = line.trim_end().to_ascii_lowercase();
            legacy = l == "[v4 styles]";
            sec = match l.as_str() {
                "[script info]" => Sec::Info,
                "[v4+ styles]" | "[v4 styles]" => Sec::Styles,
                "[events]" => Sec::Events,
                _ => Sec::Other,
            };
            continue;
        }
        match sec {
            Sec::Info => {
                for (k, dst) in [("playresx:", &mut res_x), ("playresy:", &mut res_y)] {
                    if let Some(v) = after(line, k).and_then(num).filter(|v| (1.0..=16384.0).contains(v)) {
                        *dst = v;
                    }
                }
            }
            Sec::Styles => {
                if let Some(f) = after(line, "format:") {
                    style_format = f.split(',').take(FIELDS).map(|f| f.trim().to_ascii_lowercase()).collect();
                } else if let Some(s) = after(line, "style:") {
                    let fields: Vec<&str> = s.splitn(style_format.len().max(1), ',').collect();
                    if styles.len() < STYLES
                        && let Some(name) = style_format.iter().position(|f| f == "name").and_then(|i| fields.get(i))
                    {
                        styles.push((name.trim().to_ascii_lowercase(), style_of(&fields, &style_format, legacy, res_y)));
                    }
                }
            }
            Sec::Events => {
                if let Some(f) = after(line, "format:") {
                    format = f.split(',').take(FIELDS).map(|f| f.trim().to_ascii_lowercase()).collect();
                } else if let Some(d) = after(line, "dialogue:") {
                    if out.len() >= CUES {
                        break;
                    }
                    let fields: Vec<&str> = d.splitn(format.len(), ',').collect();
                    let field = |name: &str| format.iter().position(|f| f == name).and_then(|i| fields.get(i)).map(|f| f.trim());
                    let (Some(start_ms), Some(end_ms)) = (field("start").and_then(time), field("end").and_then(time)) else { continue };
                    let raw = fields.get(format.iter().position(|f| f == "text").unwrap_or(9)).copied().unwrap_or("");
                    let name = field("style").unwrap_or("").trim_start_matches('*').to_ascii_lowercase();
                    let mut st = styles.iter().find(|(n, _)| *n == name).or_else(|| styles.iter().find(|(n, _)| n == "default")).map(|(_, s)| s.clone()).unwrap_or_default();
                    overrides(raw, &mut st, (res_x, res_y));
                    let plain = tidy(&strip_markup(raw).replace("\\N", "\n").replace("\\n", " ").replace("\\h", " "));
                    if start_ms <= end_ms && !plain.is_empty() {
                        out.push((Cue { start_ms, end_ms, text: plain }, st));
                    }
                }
            }
            Sec::Other => {}
        }
    }
    out
}

/// Walks the `{...}` blocks of the first 4 KiB of `raw`: position, alignment and fade anywhere; the look only before
/// any text.
fn overrides(raw: &str, st: &mut CueStyle, res: (f32, f32)) {
    let b = &raw.as_bytes()[..raw.len().min(SCAN)];
    let mut seen = [false; 8];
    let (mut i, mut text_seen) = (0, false);
    while i < b.len() {
        if b[i] == b'{' {
            let Some(j) = b[i + 1..].iter().position(|&c| c == b'}').map(|p| p + i + 1) else { break };
            if let Ok(block) = std::str::from_utf8(&b[i + 1..j]) {
                apply(block, st, &mut seen, !text_seen, res);
            }
            i = j + 1;
        } else {
            text_seen |= !b[i].is_ascii_whitespace();
            i += 1;
        }
    }
}
