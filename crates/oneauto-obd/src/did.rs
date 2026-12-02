// SPDX-License-Identifier: GPL-3.0-or-later
//! vehnet 6: manufacturer values by identifier (UDS service 0x22, ReadDataByIdentifier), from a table the maintainer fills:
//! one line a value, `<DID> | <name> | <formula> | <unit> | <channel>`, for example
//! `F40C | Engine speed | (A*256+B)/4 | rpm | engine.rpm`. The formula is arithmetic (+ - * / and brackets) over the
//! answer's bytes A to H and numbers. `#` starts a comment. OneAuto ships the table empty: no Ford identifier is
//! invented (CHANGELOG.md says how to find them). Only reads: the broker forwards `22` with exactly the
//! table's identifiers, never a write (0x2E), a routine (0x31) or a session change (0x10).

/// The table's bounds.
pub const MAX_DIDS: usize = 32;
pub const MAX_LINE: usize = 200;
pub const TABLE_PATH: &str = "/var/lib/oneauto/did.table";

#[derive(Clone, Debug, PartialEq)]
pub struct Did {
    pub id: u16,
    pub name: String,
    pub formula: String,
    pub unit: String,
    /// A OneAuto channel name, or "" for none (shown, not published).
    pub channel: String,
}

/// The table's identifiers, validated: a line that isn't right (or whose formula doesn't evaluate) is skipped and
/// counted. The channel is checked by the caller (`ok_channel`).
pub fn parse(text: &str, ok_channel: &dyn Fn(&str) -> bool) -> (Vec<Did>, usize) {
    let (mut out, mut skipped) = (Vec::new(), 0);
    for l in text.lines().take(512) {
        let l = l.split('#').next().unwrap_or("").trim();
        if l.is_empty() {
            continue;
        }
        let f: Vec<&str> = l.split('|').map(str::trim).collect();
        let ok = l.len() <= MAX_LINE
            && f.len() == 5
            && f[0].len() == 4
            && f[1].len() <= 32
            && !f[1].chars().any(char::is_control)
            && f[3].len() <= 8
            && (f[4].is_empty() || ok_channel(f[4]))
            && eval(f[2], &[0x55; 8]).is_some();
        match (ok, u16::from_str_radix(f.first().copied().unwrap_or(""), 16)) {
            (true, Ok(id)) if out.len() < MAX_DIDS && !out.iter().any(|d: &Did| d.id == id) => out.push(Did { id, name: f[1].into(), formula: f[2].into(), unit: f[3].into(), channel: f[4].into() }),
            _ => skipped += 1,
        }
    }
    (out, skipped)
}

/// The formula's value for these bytes (A is the first after `62 hi lo`); `None` for a bad formula, a byte the answer
/// hasn't, or a division by zero. Bounded: 64 tokens, brackets 8 deep.
pub fn eval(formula: &str, b: &[u8]) -> Option<f64> {
    let mut toks = Vec::new();
    let c: Vec<char> = formula.chars().filter(|c| !c.is_whitespace()).collect();
    let mut i = 0;
    while i < c.len() {
        if toks.len() >= 64 {
            return None;
        }
        if c[i].is_ascii_digit() || c[i] == '.' {
            let start = i;
            while i < c.len() && (c[i].is_ascii_digit() || c[i] == '.') {
                i += 1;
            }
            toks.push(Tok::Num(c[start..i].iter().collect::<String>().parse().ok()?));
            continue;
        }
        toks.push(match c[i] {
            'A'..='H' => Tok::Num(f64::from(*b.get(c[i] as usize - 'A' as usize)?)),
            '+' | '-' | '*' | '/' | '(' | ')' => Tok::Op(c[i]),
            _ => return None,
        });
        i += 1;
    }
    let mut p = Pars { t: &toks, at: 0, depth: 0 };
    let v = p.sum()?;
    (p.at == toks.len() && v.is_finite()).then_some(v)
}

#[derive(Clone, Copy, Debug)]
enum Tok {
    Num(f64),
    Op(char),
}

struct Pars<'a> {
    t: &'a [Tok],
    at: usize,
    depth: u8,
}

impl Pars<'_> {
    fn op(&mut self, c: char) -> bool {
        let ok = matches!(self.t.get(self.at), Some(Tok::Op(x)) if *x == c);
        self.at += usize::from(ok);
        ok
    }

    fn sum(&mut self) -> Option<f64> {
        let mut v = self.product()?;
        loop {
            if self.op('+') {
                v += self.product()?;
            } else if self.op('-') {
                v -= self.product()?;
            } else {
                return Some(v);
            }
        }
    }

    fn product(&mut self) -> Option<f64> {
        let mut v = self.atom()?;
        loop {
            if self.op('*') {
                v *= self.atom()?;
            } else if self.op('/') {
                let d = self.atom()?;
                if d == 0.0 {
                    return None;
                }
                v /= d;
            } else {
                return Some(v);
            }
        }
    }

    fn atom(&mut self) -> Option<f64> {
        if self.op('-') {
            return Some(-self.atom()?);
        }
        if self.op('(') {
            self.depth += 1;
            if self.depth > 8 {
                return None;
            }
            let v = self.sum()?;
            self.depth -= 1;
            return self.op(')').then_some(v);
        }
        match self.t.get(self.at)? {
            Tok::Num(n) => {
                self.at += 1;
                Some(*n)
            }
            Tok::Op(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formulas_evaluate_and_bad_ones_are_refused() {
        assert_eq!(eval("(A*256+B)/4", &[0x1A, 0xF8]), Some(1726.0));
        assert_eq!(eval("A - 40", &[125]), Some(85.0));
        assert_eq!(eval("-A+2*(B-1)", &[3, 5]), Some(5.0));
        assert_eq!(eval("A/0.5", &[3]), Some(6.0));
        for bad in ["", "A+", "(A", "A)", "A/0", "B", "Z", "A**2", "1.2.3", "((((((((((A))))))))))", "A;rm"] {
            assert_eq!(eval(bad, &[1]), None, "{bad:?}");
        }
        let mut r = 9u64;
        for _ in 0..20_000 {
            r ^= r << 13;
            r ^= r >> 7;
            r ^= r << 17;
            let s: String = (0..(r % 24)).map(|k| b"AB0123+-*/()  .H"[((r >> (k * 3 % 60)) % 16) as usize] as char).collect();
            let _ = eval(&s, &[1, 2, 3, 4, 5, 6, 7, 8]);
        }
    }

    #[test]
    fn the_table_is_validated() {
        let ok = |c: &str| c == "engine.rpm";
        let (t, skipped) = parse("# DID | name | formula | unit | channel\nF40C | Engine speed | (A*256+B)/4 | rpm | engine.rpm\nF405 | Coolant | A-40 | °C |\nF40C | again | A | x |\nXYZW | bad | A | | \nF40D | Speed | A | km/h | nope.chan\nF40E | Bad formula | A+ | | \n", &ok);
        assert_eq!(t.len(), 2);
        assert_eq!(skipped, 4);
        assert_eq!(t[0], Did { id: 0xF40C, name: "Engine speed".into(), formula: "(A*256+B)/4".into(), unit: "rpm".into(), channel: "engine.rpm".into() });
        assert_eq!(parse("", &ok).0, []);
    }
}
