// SPDX-License-Identifier: GPL-3.0-or-later
//! Tyre pressure from aftermarket 433 MHz TPMS sensors, heard by an RTL-SDR (the maintainer's RTL-SDR Blog V4) through
//! `rtl_433 -F json`. Its output is untrusted (anyone can transmit on 433 MHz): a line is at most `MAX` bytes, only
//! TPMS records with an id and a pressure pass, and values outside a tyre's range are dropped. Which id is which
//! corner is OneAuto's setting (the pairing page), so the sensor process keeps no state.

use crate::chan::Line;

pub const MAX: usize = 1024;
const PSI: f64 = 6.894_757;

/// One rtl_433 JSON line to a `Line::Tpms`, or `None`.
pub fn parse(line: &str) -> Option<Line> {
    if line.len() > MAX {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    let o = v.as_object()?;
    if o.get("type")?.as_str()? != "TPMS" {
        return None;
    }
    let num = |k: &str| o.get(k).and_then(serde_json::Value::as_f64).filter(|x| x.is_finite());
    let kpa = num("pressure_kPa").or_else(|| num("pressure_PSI").map(|p| p * PSI)).or_else(|| num("pressure_bar").map(|b| b * 100.0))?;
    let temp_c = num("temperature_C").or_else(|| num("temperature_F").map(|f| (f - 32.0) / 1.8)).filter(|t| (-40.0..=150.0).contains(t));
    let id = match o.get("id")? {
        serde_json::Value::String(s) => s.trim_start_matches("0x").to_ascii_lowercase(),
        serde_json::Value::Number(n) => format!("{:x}", n.as_u64()?),
        _ => return None,
    };
    let model: String = o.get("model").and_then(|m| m.as_str()).unwrap_or("tpms").chars().filter(char::is_ascii_alphanumeric).take(10).collect();
    let id = format!("{model}-{id}");
    let ok = id.len() <= 24 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') && (0.0..=700.0).contains(&kpa);
    ok.then(|| Line::Tpms { id, kpa: (kpa * 10.0).round() / 10.0, temp_c: temp_c.map(|t| (t * 10.0).round() / 10.0) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtl_433_records_to_tyre_lines() {
        let fixture = include_str!("../tests/fixtures/rtl_433.jsonl");
        let got: Vec<Line> = fixture.lines().filter_map(parse).collect();
        assert_eq!(
            got,
            [
                Line::Tpms { id: "Toyota-1c2d3e4f".into(), kpa: 224.1, temp_c: Some(31.0) },
                Line::Tpms { id: "Abarth124S-ab12cd".into(), kpa: 230.0, temp_c: Some(25.0) },
                Line::Tpms { id: "PMV107J-5a6b7c".into(), kpa: 238.0, temp_c: None },
            ]
        );
        assert_eq!(parse(r#"{"type":"TPMS","id":"x","pressure_kPa":9000}"#), None, "out of range");
        assert_eq!(parse(r#"{"model":"Acurite","type":"weather","id":5,"temperature_C":20}"#), None);
        assert_eq!(parse(&format!(r#"{{"type":"TPMS","id":"{}","pressure_kPa":200}}"#, "a".repeat(40))), None);
    }
}
