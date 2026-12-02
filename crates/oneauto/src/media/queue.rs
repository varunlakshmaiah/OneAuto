// SPDX-License-Identifier: GPL-3.0-or-later
//! The play queue: items in folder order, a play order (shuffled or not), the position in it, and the repeat mode.

use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::resume::BadFiles;

/// The most items a queue holds: R148's files per volume.
pub const MAX_ITEMS: usize = 50_000;

/// A file on a source: the source's id and the path under its root.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct QItem {
    pub source: String,
    #[serde(serialize_with = "ser_rel", deserialize_with = "de_rel")]
    pub rel: PathBuf,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

/// What `Queue::prev` did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prev {
    /// The current item from its start.
    Restart,
    /// The item before it is now current.
    Previous,
}

#[derive(Clone, Debug)]
pub struct Queue {
    items: Vec<QItem>,
    /// Indexes into `items`, in play order.
    order: Vec<usize>,
    /// Where in `order` the current item is.
    pos: usize,
    shuffle: bool,
    repeat: Repeat,
    seed: u64,
}

impl Queue {
    /// `items` in their order (at most `MAX_ITEMS`), `start` current (the first if past the end), shuffle and repeat off.
    pub fn new(mut items: Vec<QItem>, start: usize, seed: u64) -> Queue {
        items.truncate(MAX_ITEMS);
        let order = (0..items.len()).collect();
        Queue { pos: if start < items.len() { start } else { 0 }, items, order, shuffle: false, repeat: Repeat::Off, seed }
    }

    /// A saved queue; `order` and `pos` are taken only if they fit `items` (resume checked them).
    pub(super) fn restore(items: Vec<QItem>, order: Vec<usize>, pos: usize, shuffle: bool, repeat: Repeat, seed: u64) -> Queue {
        let mut q = Queue::new(items, 0, seed);
        if order.len() == q.items.len() && pos < order.len() {
            (q.order, q.pos, q.shuffle) = (order, pos, shuffle);
        }
        q.repeat = repeat;
        q
    }

    pub fn current(&self) -> Option<&QItem> {
        self.order.get(self.pos).map(|&i| &self.items[i])
    }

    /// The next item: `auto` (a track's end) repeats under `Repeat::One` and skips bad files (R148); a manual next
    /// does neither. `None` at the end with repeat off, or when nothing good is left; the current item is kept then.
    pub fn advance(&mut self, auto: bool, bad: &BadFiles) -> Option<&QItem> {
        if auto && self.repeat == Repeat::One {
            return self.current();
        }
        self.forward(if auto { Some(bad) } else { None })
    }

    /// The next item after the current one not in `bad`, wrapping unless repeat is off.
    pub(super) fn forward(&mut self, bad: Option<&BadFiles>) -> Option<&QItem> {
        let n = self.order.len();
        let mut p = self.pos;
        for _ in 0..n {
            p += 1;
            if p == n {
                if self.repeat == Repeat::Off {
                    return None;
                }
                p = 0;
            }
            if !bad.is_some_and(|b| b.has(&self.items[self.order[p]])) {
                self.pos = p;
                return self.current();
            }
        }
        None
    }

    /// More than 3 s in, or at the first item with repeat off: the current item again. Otherwise the one before.
    pub fn prev(&mut self, position_ms: u64) -> Prev {
        if position_ms > 3000 || self.order.is_empty() {
            return Prev::Restart;
        }
        if self.pos > 0 {
            self.pos -= 1;
        } else if self.repeat != Repeat::Off {
            self.pos = self.order.len() - 1;
        } else {
            return Prev::Restart;
        }
        Prev::Previous
    }

    /// On: the current item first, the rest in a random order from the seed. Off: folder order, at the same item.
    pub fn set_shuffle(&mut self, on: bool) {
        if on == self.shuffle {
            return;
        }
        let current = self.order.get(self.pos).copied();
        if on {
            let mut rest: Vec<usize> = (0..self.items.len()).filter(|&i| Some(i) != current).collect();
            for i in (1..rest.len()).rev() {
                rest.swap(i, (splitmix(&mut self.seed) % (i as u64 + 1)) as usize);
            }
            self.order = current.into_iter().chain(rest).collect();
            self.pos = 0;
        } else {
            self.order = (0..self.items.len()).collect();
            self.pos = current.unwrap_or(0);
        }
        self.shuffle = on;
    }

    pub fn set_repeat(&mut self, r: Repeat) {
        self.repeat = r;
    }

    /// The `i`th item in play order (as `in_order` lists them) becomes current; past the end, nothing changes.
    pub fn jump(&mut self, i: usize) {
        if i < self.order.len() {
            self.pos = i;
        }
    }

    /// The items in play order.
    pub fn in_order(&self) -> impl Iterator<Item = &QItem> {
        self.order.iter().map(|&i| &self.items[i])
    }

    pub fn items(&self) -> &[QItem] {
        &self.items
    }

    pub fn order(&self) -> &[usize] {
        &self.order
    }

    /// The current item's place in play order.
    pub fn pos(&self) -> usize {
        self.pos
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn shuffle(&self) -> bool {
        self.shuffle
    }

    pub fn repeat(&self) -> Repeat {
        self.repeat
    }
}

/// SplitMix64: a small, good enough generator for a shuffle.
fn splitmix(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// A path's bytes as one line of text: `%`, ASCII controls (a newline, a tab) and, in a name that is not UTF-8,
/// every byte from 0x80 are `%XX`. Media names are untrusted (R148): any name round-trips through a line or TOML.
pub(super) fn escape(p: &Path) -> String {
    let bytes = p.as_os_str().as_bytes();
    let hex = |b: u8| format!("%{b:02X}");
    match std::str::from_utf8(bytes) {
        Ok(text) => text.chars().map(|c| if c == '%' || c.is_ascii_control() { hex(c as u8) } else { c.to_string() }).collect(),
        Err(_) => bytes.iter().map(|&b| if b == b'%' || b.is_ascii_control() || b >= 0x80 { hex(b) } else { (b as char).to_string() }).collect(),
    }
}

/// `escape`'s inverse. `None` for a bad escape, an empty path, or one that could leave its source: absolute or
/// with a `..`.
pub(super) fn unescape(s: &str) -> Option<PathBuf> {
    let (mut out, b) = (Vec::with_capacity(s.len()), s.as_bytes());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    let p = PathBuf::from(std::ffi::OsString::from_vec(out));
    let inside = !p.as_os_str().is_empty() && p.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    inside.then_some(p)
}

fn ser_rel<S: Serializer>(p: &Path, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&escape(p))
}

fn de_rel<'de, D: Deserializer<'de>>(d: D) -> Result<PathBuf, D::Error> {
    let s = String::deserialize(d)?;
    unescape(&s).ok_or_else(|| serde::de::Error::custom(format!("not a relative path: {s:?}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn escape_round_trips_any_name() {
        for b in [&b"plain/name.mp3"[..], b"a\nb", b"100%", b"caf\xe9", "日本/歌.flac".as_bytes(), b"\x7f\x01"] {
            let p = PathBuf::from(OsStr::from_bytes(b));
            let e = escape(&p);
            assert!(!e.contains('\n') && !e.contains('\t'), "{e}");
            assert_eq!(unescape(&e), Some(p), "{e}");
        }
        assert_eq!(escape(Path::new("日本")), "日本", "UTF-8 stays readable");
        for bad in ["%", "%4", "%zz", "", "/abs", "a/../b", ".."] {
            assert_eq!(unescape(bad), None, "{bad}");
        }
    }
}
