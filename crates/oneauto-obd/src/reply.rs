// SPDX-License-Identifier: GPL-3.0-or-later
//! An ELM327 reply, from the text before its `>` prompt to each ECU's message.

use crate::elm::Error;

/// One ECU's answer: its address (the CAN ID, or K-line source byte; 0 without headers) and its data from the service
/// byte on (0x41 for mode 01).
#[derive(Debug, Clone, PartialEq)]
pub struct Msg {
    pub ecu: u32,
    pub data: Vec<u8>,
}

/// The reply's lines, upper case and trimmed, without the echo of `cmd`, `SEARCHING...` and a good `BUS INIT`.
/// Data lines (hex, spaces, a frame number's colon) come back; with none, the first status line is the error.
pub fn classify(raw: &str, cmd: &str) -> Result<Vec<String>, Error> {
    let squash = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_uppercase();
    let echo = squash(cmd);
    let (mut data, mut err) = (Vec::new(), None);
    for line in raw.split(['\r', '\n']).map(|l| l.trim().to_ascii_uppercase()) {
        if line.is_empty() || squash(&line) == echo || line.starts_with("SEARCHING") {
            continue;
        }
        let status = match line.as_str() {
            "NO DATA" => Error::NoData,
            "?" => Error::Unknown,
            "STOPPED" => Error::Stopped,
            l if l.starts_with("UNABLE TO CONNECT") || (l.starts_with("BUS INIT") && l.contains("ERROR")) => Error::NoCar,
            l if l.starts_with("BUS INIT") => continue,
            l if l.bytes().all(|b| b.is_ascii_hexdigit() || b == b' ' || b == b':') => {
                data.push(line);
                continue;
            }
            _ => Error::Adapter(line),
        };
        err.get_or_insert(status);
    }
    if data.is_empty() { Err(err.unwrap_or(Error::NoData)) } else { Ok(data) }
}

fn nibble(b: u8) -> Option<u8> {
    (b as char).to_digit(16).map(|d| d as u8)
}

/// Hex digit pairs as bytes; `None` for an odd count or a non-hex digit.
fn bytes(hex: &[u8]) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    hex.chunks(2).map(|p| Some(nibble(p[0])? << 4 | nibble(p[1])?)).collect()
}

fn number(hex: &[u8]) -> Option<u32> {
    if hex.is_empty() || hex.len() > 8 {
        return None;
    }
    hex.iter().try_fold(0u32, |n, &b| Some(n << 4 | nibble(b)? as u32))
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Can11,
    Can29,
    KLine,
}

/// ATDPN's protocol: 1–5 are J1850 and the K-line (three header bytes and a checksum), 7, 9 and A are 29-bit CAN, the
/// rest 11-bit CAN, the likeliest when it is not known.
fn kind(protocol: Option<u8>) -> Kind {
    match protocol {
        Some(1..=5) => Kind::KLine,
        Some(7 | 9 | 10) => Kind::Can29,
        _ => Kind::Can11,
    }
}

/// A CAN frame with its header: the ECU and the bytes from the PCI on.
fn can_frame(hex: &[u8], k: Kind) -> Option<(u32, Vec<u8>)> {
    match k {
        // "7E8 06 41 00 ...": an odd digit count is what tells a header line from a clone's headerless one.
        Kind::Can11 if !hex.len().is_multiple_of(2) && hex.len() >= 5 => Some((number(&hex[..3])?, bytes(&hex[3..])?)),
        Kind::Can29 if hex.len() >= 10 => {
            let b = bytes(hex)?;
            (b[0] == 0x18 && b[1] == 0xDA).then(|| (u32::from_be_bytes([b[0], b[1], b[2], b[3]]), b[4..].to_vec()))
        }
        _ => None,
    }
}

/// A K-line or J1850 frame with its header ("48 6B 10 41 0C 1A F8 cs"): the source byte and the data, the checksum
/// left off. The second header byte is the tester's address (6B, or F1 on KWP), and the data starts with a reply's
/// service byte (0x40–0x7F).
fn kline_frame(hex: &[u8]) -> Option<(u32, Vec<u8>)> {
    let b = bytes(hex)?;
    (b.len() >= 5 && matches!(b[1], 0x6B | 0xF1) && b[3] & 0xC0 == 0x40).then(|| (b[2] as u32, b[3..b.len() - 1].to_vec()))
}

/// The ECUs' messages in `lines` (from [`classify`]), ISO-TP's multi-frame answers put back together. Lines that fit
/// no format are skipped. `protocol` is ATDPN's; `headers` says ATH1 was accepted.
pub fn messages(lines: &[String], protocol: Option<u8>, headers: bool) -> Vec<Msg> {
    let k = kind(protocol);
    let mut out = Vec::new();
    // ISO-TP first frames waiting for their consecutive frames: (ECU, total length, data so far).
    let mut pending: Vec<(u32, usize, Vec<u8>)> = Vec::new();
    // Headerless CAN: "00A", then "0: 43 ...", "1: ...": the byte count, and the numbered lines' data.
    let mut numbered: Option<(Option<usize>, Vec<u8>)> = None;
    let mut count = None;
    for line in lines {
        let hex: Vec<u8> = line.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
        if let Some(colon) = hex.iter().position(|&b| b == b':') {
            if let (Some(_), Some(b)) = (number(&hex[..colon]), bytes(&hex[colon + 1..])) {
                numbered.get_or_insert((count, Vec::new())).1.extend(b);
            }
            continue;
        }
        // Too short for any frame: the byte count before numbered lines.
        if hex.len() == 3 {
            count = number(&hex).map(|n| n as usize);
            continue;
        }
        let framed = if !headers {
            None
        } else if k == Kind::KLine {
            kline_frame(&hex)
        } else {
            can_frame(&hex, k)
        };
        let Some((ecu, b)) = framed else {
            // A clone that ignores ATH1, or headers off: the line is the data.
            if let Some(b) = bytes(&hex).filter(|b| !b.is_empty()) {
                out.push(Msg { ecu: 0, data: b });
            }
            continue;
        };
        if k == Kind::KLine {
            out.push(Msg { ecu, data: b });
            continue;
        }
        let Some(&pci) = b.first() else { continue };
        let low = (pci & 0x0F) as usize;
        match pci >> 4 {
            0 if low >= 1 && b.len() > low => out.push(Msg { ecu, data: b[1..=low].to_vec() }),
            1 if b.len() >= 2 => {
                pending.retain(|p| p.0 != ecu);
                pending.push((ecu, low << 8 | b[1] as usize, b[2..].to_vec()));
            }
            2 => {
                let Some(i) = pending.iter().position(|p| p.0 == ecu) else { continue };
                pending[i].2.extend(&b[1..]);
                if pending[i].2.len() >= pending[i].1 {
                    let (ecu, total, mut data) = pending.remove(i);
                    data.truncate(total);
                    out.push(Msg { ecu, data });
                }
            }
            _ => {}
        }
    }
    if let Some((total, mut data)) = numbered {
        data.truncate(total.unwrap_or(data.len()));
        if !data.is_empty() {
            out.push(Msg { ecu: 0, data });
        }
    }
    out
}
