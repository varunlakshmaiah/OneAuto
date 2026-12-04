// SPDX-License-Identifier: GPL-3.0-or-later
//! The on-screen keyboard (R163), for any screen that takes text: search, a playlist's name, and later the Wi-Fi
//! setup and the phone's dialler. This is its model: the layouts, the text typed, and the arrow keys' moves over the
//! keys; `ui/keyboard.slint` draws it. A key is two twentieths of the keyboard's width (77 px at 800x480) and a row as
//! tall as a media row, `max(64px, height / 8)`, so every key is a car's touch target (R40). N-1: a secret (a Wi-Fi
//! passphrase) shows as dots, with a Show/Hide key in the bottom row; Shift twice is caps lock, for passphrases.

use super::UiKey;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Layout {
    /// Letters, with Shift for one capital.
    Qwerty,
    /// Digits and the common symbols: a phone number, a PIN.
    Numeric,
    /// The rest of printable ASCII (underscore, `% ^ ~ < > [ ] { } |`, backslash and backtick), for a Wi-Fi password,
    /// with the common ones again.
    Symbols,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    Char(char),
    Shift,
    Backspace,
    Space,
    /// To the digits from the letters ("123"), to the letters from the others ("ABC").
    Layout,
    /// Between the digits and the symbols ("#+=", "123").
    Symbols,
    /// N-1: a secret shown or hidden.
    Show,
    Done,
}

/// Shift's state: off, one capital, or caps lock (Shift pressed again).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Caps {
    Off,
    Once,
    Lock,
}

/// A key as drawn: its label, and its place in twentieths of a row's width (`x`, `w`) and in rows from the top.
#[derive(Clone, Debug, PartialEq)]
pub struct Cap {
    pub key: Key,
    pub label: String,
    pub row: u8,
    pub x: u8,
    pub w: u8,
}

/// Each row's keys: a run of characters two twentieths wide each, with an offset (in twentieths) before it, between
/// wider keys on either side.
struct Row {
    before: &'static [(Key, u8)],
    offset: u8,
    chars: &'static str,
    after: &'static [(Key, u8)],
}

const LAST: [(Key, u8); 2] = [(Key::Space, 10), (Key::Done, 6)];
/// N-1: the bottom rows for a secret, with Show/Hide.
const LAST_SECRET: [(Key, u8); 3] = [(Key::Show, 4), (Key::Space, 6), (Key::Done, 6)];
const LAST_SHORT_SECRET: [(Key, u8); 3] = [(Key::Show, 3), (Key::Space, 3), (Key::Done, 6)];
const QWERTY: [Row; 4] = [
    Row { before: &[], offset: 0, chars: "qwertyuiop", after: &[] },
    Row { before: &[], offset: 1, chars: "asdfghjkl", after: &[] },
    Row { before: &[(Key::Shift, 3)], offset: 0, chars: "zxcvbnm", after: &[(Key::Backspace, 3)] },
    Row { before: &[(Key::Layout, 4)], offset: 0, chars: "", after: &LAST },
];
/// The digits' and symbols' bottom row: ABC, the other of the two, a narrower Space, Done.
const SWITCH: [(Key, u8); 2] = [(Key::Layout, 4), (Key::Symbols, 4)];
const LAST_SHORT: [(Key, u8); 2] = [(Key::Space, 6), (Key::Done, 6)];
const NUMERIC: [Row; 4] = [
    Row { before: &[], offset: 0, chars: "1234567890", after: &[] },
    Row { before: &[], offset: 0, chars: "-/:;()$&@\"", after: &[] },
    Row { before: &[], offset: 0, chars: "#+*=.,?!'", after: &[(Key::Backspace, 2)] },
    Row { before: &SWITCH, offset: 0, chars: "", after: &LAST_SHORT },
];
const SYMBOLS: [Row; 4] = [
    Row { before: &[], offset: 0, chars: "[]{}#%^*+=", after: &[] },
    Row { before: &[], offset: 0, chars: "_\\|~<>`$&@", after: &[] },
    Row { before: &[], offset: 0, chars: ".,?!'\"-/:", after: &[(Key::Backspace, 2)] },
    Row { before: &SWITCH, offset: 0, chars: "", after: &LAST_SHORT },
];

/// The text being typed, the layout shown, and the key the arrows have reached, if any.
#[derive(Clone, Debug, PartialEq)]
pub struct Keyboard {
    text: String,
    layout: Layout,
    shift: Caps,
    max: usize,
    focus: Option<usize>,
    /// N-1: the text is a secret (dots until Show), and whether it is shown now.
    secret: bool,
    shown: bool,
}

impl Keyboard {
    /// A keyboard showing `layout`, editing `text`, which takes at most `max` characters.
    pub fn new(layout: Layout, text: &str, max: usize) -> Keyboard {
        Keyboard { text: text.chars().take(max).collect(), layout, shift: Caps::Off, max, focus: None, secret: false, shown: false }
    }

    /// N-1: the same keyboard for a secret: dots in the field, and a Show/Hide key.
    pub fn secret(mut self) -> Keyboard {
        self.secret = true;
        self
    }

    /// The field's text: the text, or a dot a character while a secret is hidden.
    pub fn shown_text(&self) -> String {
        if self.secret && !self.shown { "\u{2022}".repeat(self.text.chars().count()) } else { self.text.clone() }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// The key the arrows have reached: none until one is pressed.
    pub fn focus(&self) -> Option<usize> {
        self.focus
    }

    /// The keys shown, top row first, each row left to right.
    pub fn caps(&self) -> Vec<Cap> {
        let rows = match self.layout {
            Layout::Qwerty => &QWERTY,
            Layout::Numeric => &NUMERIC,
            Layout::Symbols => &SYMBOLS,
        };
        let mut caps = Vec::new();
        for (r, row) in rows.iter().enumerate() {
            let mut x = 0;
            let mut add = |key: Key, w: u8, x: &mut u8| {
                caps.push(Cap { key, label: self.label(key), row: r as u8, x: *x, w });
                *x += w;
            };
            for &(k, w) in row.before {
                add(k, w, &mut x);
            }
            x += row.offset;
            for c in row.chars.chars() {
                add(Key::Char(c), 2, &mut x);
            }
            let after: &[(Key, u8)] = match (self.secret, r, self.layout) {
                (true, 3, Layout::Qwerty) => &LAST_SECRET,
                (true, 3, _) => &LAST_SHORT_SECRET,
                _ => row.after,
            };
            for &(k, w) in after {
                add(k, w, &mut x);
            }
        }
        caps
    }

    fn label(&self, key: Key) -> String {
        match key {
            Key::Char(c) if self.shift != Caps::Off => c.to_uppercase().collect(),
            Key::Char(c) => c.to_string(),
            Key::Shift if self.shift == Caps::Once => "SHIFT".into(),
            Key::Shift if self.shift == Caps::Lock => "CAPS".into(),
            Key::Shift => "Shift".into(),
            Key::Show if self.shown => "Hide".into(),
            Key::Show => "Show".into(),
            Key::Backspace => "Delete".into(),
            Key::Space => "Space".into(),
            Key::Layout if self.layout == Layout::Qwerty => "123".into(),
            Key::Layout => "ABC".into(),
            Key::Symbols if self.layout == Layout::Numeric => "#+=".into(),
            Key::Symbols => "123".into(),
            Key::Done => "Done".into(),
        }
    }

    /// Presses the key `i` of `caps()`: types, deletes, or changes the layout or Shift. True for Done.
    pub fn press(&mut self, i: usize) -> bool {
        let Some(cap) = self.caps().into_iter().nth(i) else { return false };
        match cap.key {
            Key::Char(_) | Key::Space if self.text.chars().count() >= self.max => {}
            Key::Char(_) => {
                self.text.push_str(&cap.label);
                if self.shift == Caps::Once {
                    self.shift = Caps::Off; // one capital, as a phone's keyboard; caps lock stays
                }
            }
            Key::Space => self.text.push(' '),
            Key::Backspace => {
                self.text.pop();
            }
            Key::Shift => {
                self.shift = match self.shift {
                    Caps::Off => Caps::Once,
                    Caps::Once => Caps::Lock,
                    Caps::Lock => Caps::Off,
                }
            }
            Key::Show => self.shown = !self.shown,
            Key::Layout | Key::Symbols => {
                self.layout = match (cap.key, self.layout) {
                    (Key::Layout, Layout::Qwerty) => Layout::Numeric,
                    (Key::Layout, _) => Layout::Qwerty,
                    (_, Layout::Numeric) => Layout::Symbols,
                    _ => Layout::Numeric,
                };
                self.shift = Caps::Off;
                // The knob stays on the key pressed, in the new layout.
                self.focus = self.focus.and_then(|_| self.caps().iter().position(|c| c.key == cap.key));
            }
            Key::Done => return true,
        }
        false
    }

    /// An arrow: Left and Right along the row, Up and Down to the key above or below the middle of this one (the
    /// nearest, where a gap is). The first arrow reaches the first key.
    pub fn arrow(&mut self, k: UiKey) {
        let caps = self.caps();
        let Some(i) = self.focus.filter(|&i| i < caps.len()) else {
            self.focus = Some(0);
            return;
        };
        // In fortieths of the width: twice a key's middle.
        let mid = |c: &Cap| u16::from(c.x) * 2 + u16::from(c.w);
        let (row, at) = (caps[i].row, mid(&caps[i]));
        let in_row = |r: u8| caps.iter().enumerate().filter(move |(_, c)| c.row == r).map(|(j, _)| j);
        let under = |j: usize| (u16::from(caps[j].x) * 2..u16::from(caps[j].x + caps[j].w) * 2).contains(&at);
        let nearest = |r: u8| in_row(r).find(|&j| under(j)).or_else(|| in_row(r).min_by_key(|&j| mid(&caps[j]).abs_diff(at)));
        let to = match k {
            UiKey::Left => in_row(row).rfind(|&j| j < i),
            UiKey::Right => in_row(row).find(|&j| j > i),
            UiKey::Up => row.checked_sub(1).and_then(nearest),
            UiKey::Down => nearest(row + 1),
            _ => None,
        };
        self.focus = Some(to.unwrap_or(i));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every row is the keyboard's full width, and no key is narrower than two twentieths: a secret's too.
    #[test]
    fn rows_fill_the_width() {
        for (layout, secret) in [Layout::Qwerty, Layout::Numeric, Layout::Symbols].into_iter().flat_map(|l| [(l, false), (l, true)]) {
            let k = Keyboard::new(layout, "", 10);
            let caps = if secret { k.secret().caps() } else { k.caps() };
            for r in 0..4 {
                let row: Vec<&Cap> = caps.iter().filter(|c| c.row == r).collect();
                let end = row.iter().map(|c| c.x + c.w).max().unwrap();
                assert!((19..=20).contains(&end), "{layout:?} row {r} ends at {end}");
                assert!(row.windows(2).all(|p| p[0].x + p[0].w <= p[1].x), "{layout:?} row {r} overlaps");
            }
            assert!(caps.iter().all(|c| c.w >= 2));
        }
    }

    fn press(k: &mut Keyboard, label: &str) {
        let i = k.caps().iter().position(|c| c.label == label).unwrap_or_else(|| panic!("no {label} key"));
        k.press(i);
    }

    /// N-1: Shift once is one capital; twice is caps lock until Shift again.
    #[test]
    fn shift_once_and_caps_lock() {
        let mut k = Keyboard::new(Layout::Qwerty, "", 64);
        press(&mut k, "Shift");
        press(&mut k, "A");
        press(&mut k, "b");
        press(&mut k, "Shift");
        press(&mut k, "SHIFT");
        assert!(k.caps().iter().any(|c| c.label == "CAPS"));
        press(&mut k, "C");
        press(&mut k, "D");
        press(&mut k, "CAPS");
        press(&mut k, "e");
        assert_eq!(k.text(), "AbCDe");
    }

    /// N-1: a secret shows as dots until Show; Hide hides it again; every printable ASCII character can be typed.
    #[test]
    fn secrets_hidden_until_shown() {
        let mut k = Keyboard::new(Layout::Qwerty, "", 64).secret();
        press(&mut k, "p");
        press(&mut k, "w");
        assert_eq!(k.shown_text(), "\u{2022}\u{2022}");
        press(&mut k, "Show");
        assert_eq!(k.shown_text(), "pw");
        press(&mut k, "Hide");
        assert_eq!(k.shown_text(), "\u{2022}\u{2022}");
        assert_eq!(Keyboard::new(Layout::Qwerty, "abc", 9).shown_text(), "abc", "not a secret: as typed");
        let mut typed: std::collections::BTreeSet<char> = std::collections::BTreeSet::new();
        for layout in [Layout::Qwerty, Layout::Numeric, Layout::Symbols] {
            for shift in [false, true] {
                let mut k = Keyboard::new(layout, "", 64).secret();
                if shift && layout == Layout::Qwerty {
                    press(&mut k, "Shift");
                    press(&mut k, "SHIFT");
                }
                typed.extend(k.caps().iter().filter(|c| matches!(c.key, Key::Char(_))).flat_map(|c| c.label.chars()));
            }
        }
        typed.insert(' ');
        let missing: String = (0x20u8..0x7f).map(char::from).filter(|c| !typed.contains(c)).collect();
        assert!(missing.is_empty(), "can't type {missing:?}");
    }
}
