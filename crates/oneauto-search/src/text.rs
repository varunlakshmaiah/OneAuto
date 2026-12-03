// SPDX-License-Identifier: GPL-3.0-or-later
//! Text normalisation: lower-case, Latin accents folded (an NFKD-lite table, no Unicode crate), everything else (Kannada,
//! Devanagari, Tamil, Telugu, ...) kept as it is and split on whitespace and punctuation only.

/// Longest token kept, in bytes (a longer word is cut at a character boundary): bounds every dictionary string.
pub const MAX_TOKEN: usize = 48;

/// Folds one character to zero or more normalised ones, pushed on `out`.
fn fold(c: char, out: &mut String) {
    match c {
        // Combining marks (decomposed accents), the joiners Indic scripts use inside words and apostrophes: dropped.
        '\u{0300}'..='\u{036F}' | '\u{200C}' | '\u{200D}' | '\'' | '\u{2019}' | '\u{2018}' | '`' => {}
        'ß' => out.push_str("ss"),
        'æ' | 'Æ' => out.push_str("ae"),
        'œ' | 'Œ' => out.push_str("oe"),
        'þ' | 'Þ' => out.push_str("th"),
        _ if c.is_ascii() => out.push(c.to_ascii_lowercase()),
        // Latin-1 Supplement, Latin Extended-A/B and Latin Extended Additional: the base letter of the accented form.
        'À'..='ÿ' | 'Ā'..='ſ' | 'ǀ'..='ɏ' | 'Ḁ'..='ỿ' => {
            for l in c.to_lowercase() {
                out.push(latin_base(l));
            }
        }
        _ => out.extend(c.to_lowercase()),
    }
}

fn latin_base(c: char) -> char {
    const TABLE: [(&str, char); 20] = [
        ("àáâãäåāăąǎȁȃạảấầẩẫậắằẳẵặ", 'a'),
        ("çćĉċč", 'c'),
        ("ďđð", 'd'),
        ("èéêëēĕėęěȅȇẹẻẽếềểễệ", 'e'),
        ("ĝğġģ", 'g'),
        ("ĥħ", 'h'),
        ("ìíîïĩīĭįǐȉȋỉịı", 'i'),
        ("ĵ", 'j'),
        ("ķ", 'k'),
        ("ĺļľŀł", 'l'),
        ("ñńņňŉ", 'n'),
        ("òóôõöøōŏőǒȍȏọỏốồổỗộớờởỡợ", 'o'),
        ("ŕŗř", 'r'),
        ("śŝşšș", 's'),
        ("ţťŧț", 't'),
        ("ùúûüũūŭůűųǔȕȗụủứừửữự", 'u'),
        ("ŵ", 'w'),
        ("ýÿŷỳỵỷỹ", 'y'),
        ("źżž", 'z'),
        ("ǆǅ", 'd'),
    ];
    TABLE.iter().find(|(s, _)| s.contains(c)).map_or(c, |&(_, b)| b)
}

fn is_separator(c: char) -> bool {
    if matches!(c, '\u{200C}' | '\u{200D}' | '\u{2019}' | '\u{2018}' | '\'' | '`') {
        return false; // dropped by `fold`, they do not split a word
    }
    c.is_whitespace()
        || c.is_ascii_punctuation()
        || matches!(
            c,
            '\u{2000}'..='\u{206F}' | '\u{3000}'..='\u{303F}' | '\u{0964}' | '\u{0965}' | '·' | '«' | '»' | '¡' | '¿' | '،' | '\u{FF01}'..='\u{FF0F}'
        )
}

/// The normalised tokens of `s`, each at most [`MAX_TOKEN`] bytes, in order, duplicates kept.
pub fn tokens(s: &str) -> Vec<String> {
    fn flush(cur: &mut String, out: &mut Vec<String>) {
        if cur.is_empty() {
            return;
        }
        let mut t = std::mem::take(cur);
        if t.len() > MAX_TOKEN {
            let mut n = MAX_TOKEN;
            while !t.is_char_boundary(n) {
                n -= 1;
            }
            t.truncate(n);
        }
        out.push(t);
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in s.chars() {
        if is_separator(c) {
            flush(&mut cur, &mut out);
        } else {
            fold(c, &mut cur);
        }
    }
    flush(&mut cur, &mut out);
    out
}

/// True when `a` and `b` differ by at most one insertion, deletion or substitution (characters, not bytes).
pub fn within_one_edit(a: &str, b: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if a.len().abs_diff(b.len()) > 1 {
        return false;
    }
    let p = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let s = a[p..].iter().rev().zip(b[p..].iter().rev()).take_while(|(x, y)| x == y).count();
    a.len() - p - s <= 1 && b.len() - p - s <= 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_and_splits() {
        assert_eq!(tokens("Café  Münchën, St. Mark's Road"), ["cafe", "munchen", "st", "marks", "road"]);
        assert_eq!(tokens("Straße Łódź Ørsted"), ["strasse", "lodz", "orsted"]);
        assert_eq!(tokens("Cafe\u{301}"), ["cafe"]); // decomposed e + acute
        assert_eq!(tokens("ಕಬ್ಬನ್ ಪಾರ್ಕ್"), ["ಕಬ್ಬನ್", "ಪಾರ್ಕ್"]);
        assert_eq!(tokens("कब्बन पार्क। बेंगलुरु"), ["कब्बन", "पार्क", "बेंगलुरु"]);
        assert!(tokens("  ,, ").is_empty());
    }

    #[test]
    fn edits() {
        assert!(within_one_edit("indiranagar", "indranagar"));
        assert!(within_one_edit("bangalore", "bangalure"));
        assert!(within_one_edit("abcde", "abcde"));
        assert!(!within_one_edit("abcde", "abxye"));
        assert!(!within_one_edit("abcde", "abc"));
        assert!(within_one_edit("abcd", "abcde"));
    }
}
