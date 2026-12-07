// SPDX-License-Identifier: GPL-3.0-or-later
//! Satellite passes (docs/design/radio-hobby.md): offline, from two-line element sets the owner puts on the media
//! partition (`satellites.tle`), with the unit's own clock and GNSS position. No network.
//!
//! - [`parse_tles`]: a TLE file (3-line with names or 2-line), bounded, checksums verified.
//! - [`Sat::propagate`]: SGP4 for near-Earth satellites (period under 225 minutes: the ISS, weather and amateur
//!   satellites; the deep-space branch is not implemented and such elements are refused), WGS-72 constants as the
//!   TLEs are fitted with, written from Spacetrack Report #3 as revised by Vallado (2006) and checked against its
//!   published verification vectors (tests).
//! - [`look`], [`passes`]: azimuth, elevation and range from an observer; the next passes with a sky track.

use std::f64::consts::{PI, TAU};

const RE: f64 = 6378.135;
const XKE: f64 = 0.074_366_916_133_173_41;
const J2: f64 = 0.001_082_616;
const J3: f64 = -0.000_002_538_81;
const J4: f64 = -0.000_001_655_97;
const MAX_FILE: usize = 256 * 1024;
pub const MAX_SATS: usize = 200;

/// Julian date of 1 Jan 00:00 UT of `year` (Gregorian).
fn jd_jan1(year: i32) -> f64 {
    let y = f64::from(year - 1);
    1_721_424.5 + (365.0 * y).floor() + (y / 4.0).floor() - (y / 100.0).floor() + (y / 400.0).floor()
}

pub fn jd_of_unix(t: f64) -> f64 {
    2_440_587.5 + t / 86_400.0
}

#[derive(Clone, Debug)]
pub struct Sat {
    pub name: String,
    pub norad: u32,
    /// Julian date of the epoch.
    pub epoch: f64,
    bstar: f64,
    inclo: f64,
    nodeo: f64,
    ecco: f64,
    argpo: f64,
    mo: f64,
    // sgp4init's results.
    isimp: bool,
    aycof: f64,
    con41: f64,
    cc1: f64,
    cc4: f64,
    cc5: f64,
    d2: f64,
    d3: f64,
    d4: f64,
    delmo: f64,
    eta: f64,
    argpdot: f64,
    omgcof: f64,
    sinmao: f64,
    t2cof: f64,
    t3cof: f64,
    t4cof: f64,
    t5cof: f64,
    x1mth2: f64,
    x7thm1: f64,
    mdot: f64,
    nodedot: f64,
    xlcof: f64,
    xmcof: f64,
    nodecf: f64,
    /// The mean motion corrected (rad/min).
    no_unkozai: f64,
}

impl Sat {
    /// From the TLE's elements (angles in degrees, motion in revolutions a day, bstar in 1/earth radii).
    #[allow(clippy::too_many_arguments)]
    pub fn new(name: &str, norad: u32, epoch: f64, bstar: f64, inc: f64, raan: f64, ecc: f64, argp: f64, m: f64, revs: f64) -> Option<Sat> {
        // NaN and infinity pass every range check below (comparisons with them are false), and then poison the orbit.
        if ![epoch, bstar, inc, raan, ecc, argp, m, revs].iter().all(|v| v.is_finite()) {
            return None;
        }
        let (inclo, nodeo, argpo, mo) = (inc.to_radians(), raan.to_radians(), argp.to_radians(), m.to_radians());
        let no = revs * TAU / 1440.0;
        if !(0.0..1.0).contains(&ecc) || no <= 0.0 || !(0.0..=PI).contains(&inclo) {
            return None;
        }
        let eccsq = ecc * ecc;
        let omeosq = 1.0 - eccsq;
        let rteosq = omeosq.sqrt();
        let cosio = inclo.cos();
        let cosio2 = cosio * cosio;
        let ak = (XKE / no).powf(2.0 / 3.0);
        let d1 = 0.75 * J2 * (3.0 * cosio2 - 1.0) / (rteosq * omeosq);
        let mut del = d1 / (ak * ak);
        let adel = ak * (1.0 - del * del - del * (1.0 / 3.0 + 134.0 * del * del / 81.0));
        del = d1 / (adel * adel);
        let no = no / (1.0 + del);
        if TAU / no >= 225.0 {
            return None; // deep space
        }
        let ao = (XKE / no).powf(2.0 / 3.0);
        let sinio = inclo.sin();
        let po = ao * omeosq;
        let con42 = 1.0 - 5.0 * cosio2;
        let con41 = 3.0 * cosio2 - 1.0;
        let posq = po * po;
        let rp = ao * (1.0 - ecc);
        if rp < 1.0 {
            return None; // decayed
        }
        let ss = 78.0 / RE + 1.0;
        let qzms2t = ((120.0 - 78.0) / RE).powi(4);
        let perige = (rp - 1.0) * RE;
        let (mut sfour, mut qzms24) = (ss, qzms2t);
        if perige < 156.0 {
            sfour = if perige < 98.0 { 20.0 } else { perige - 78.0 };
            qzms24 = ((120.0 - sfour) / RE).powi(4);
            sfour = sfour / RE + 1.0;
        }
        let pinvsq = 1.0 / posq;
        let tsi = 1.0 / (ao - sfour);
        let eta = ao * ecc * tsi;
        let etasq = eta * eta;
        let eeta = ecc * eta;
        let psisq = (1.0 - etasq).abs();
        let coef = qzms24 * tsi.powi(4);
        let coef1 = coef / psisq.powf(3.5);
        let cc2 = coef1 * no * (ao * (1.0 + 1.5 * etasq + eeta * (4.0 + etasq)) + 0.375 * J2 * tsi / psisq * con41 * (8.0 + 3.0 * etasq * (8.0 + etasq)));
        let cc1 = bstar * cc2;
        let j3oj2 = J3 / J2;
        let cc3 = if ecc > 1.0e-4 { -2.0 * coef * tsi * j3oj2 * no * sinio / ecc } else { 0.0 };
        let x1mth2 = 1.0 - cosio2;
        let cc4 = 2.0 * no * coef1 * ao * omeosq * (eta * (2.0 + 0.5 * etasq) + ecc * (0.5 + 2.0 * etasq) - J2 * tsi / (ao * psisq) * (-3.0 * con41 * (1.0 - 2.0 * eeta + etasq * (1.5 - 0.5 * eeta)) + 0.75 * x1mth2 * (2.0 * etasq - eeta * (1.0 + etasq)) * (2.0 * argpo).cos()));
        let cc5 = 2.0 * coef1 * ao * omeosq * (1.0 + 2.75 * (etasq + eeta) + eeta * etasq);
        let cosio4 = cosio2 * cosio2;
        let temp1 = 1.5 * J2 * pinvsq * no;
        let temp2 = 0.5 * temp1 * J2 * pinvsq;
        let temp3 = -0.46875 * J4 * pinvsq * pinvsq * no;
        let mdot = no + 0.5 * temp1 * rteosq * con41 + 0.0625 * temp2 * rteosq * (13.0 - 78.0 * cosio2 + 137.0 * cosio4);
        let argpdot = -0.5 * temp1 * con42 + 0.0625 * temp2 * (7.0 - 114.0 * cosio2 + 395.0 * cosio4) + temp3 * (3.0 - 36.0 * cosio2 + 49.0 * cosio4);
        let xhdot1 = -temp1 * cosio;
        let nodedot = xhdot1 + (0.5 * temp2 * (4.0 - 19.0 * cosio2) + 2.0 * temp3 * (3.0 - 7.0 * cosio2)) * cosio;
        let omgcof = bstar * cc3 * argpo.cos();
        let xmcof = if ecc > 1.0e-4 { -(2.0 / 3.0) * coef * bstar / eeta } else { 0.0 };
        let nodecf = 3.5 * omeosq * xhdot1 * cc1;
        let t2cof = 1.5 * cc1;
        let xlcof = if (cosio + 1.0).abs() > 1.5e-12 { -0.25 * j3oj2 * sinio * (3.0 + 5.0 * cosio) / (1.0 + cosio) } else { -0.25 * j3oj2 * sinio * (3.0 + 5.0 * cosio) / 1.5e-12 };
        let aycof = -0.5 * j3oj2 * sinio;
        let delmo = (1.0 + eta * mo.cos()).powi(3);
        let sinmao = mo.sin();
        let x7thm1 = 7.0 * cosio2 - 1.0;
        let isimp = rp < 220.0 / RE + 1.0;
        let (mut d2, mut d3, mut d4, mut t3cof, mut t4cof, mut t5cof) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
        if !isimp {
            let cc1sq = cc1 * cc1;
            d2 = 4.0 * ao * tsi * cc1sq;
            let temp = d2 * tsi * cc1 / 3.0;
            d3 = (17.0 * ao + sfour) * temp;
            d4 = 0.5 * temp * ao * tsi * (221.0 * ao + 31.0 * sfour) * cc1;
            t3cof = d2 + 2.0 * cc1sq;
            t4cof = 0.25 * (3.0 * d3 + cc1 * (12.0 * d2 + 10.0 * cc1sq));
            t5cof = 0.2 * (3.0 * d4 + 12.0 * cc1 * d3 + 6.0 * d2 * d2 + 15.0 * cc1sq * (2.0 * d2 + cc1sq));
        }
        Some(Sat {
            name: name.into(),
            norad,
            epoch,
            bstar,
            inclo,
            nodeo,
            ecco: ecc,
            argpo,
            mo,
            isimp,
            aycof,
            con41,
            cc1,
            cc4,
            cc5,
            d2,
            d3,
            d4,
            delmo,
            eta,
            argpdot,
            omgcof,
            sinmao,
            t2cof,
            t3cof,
            t4cof,
            t5cof,
            x1mth2,
            x7thm1,
            mdot,
            nodedot,
            xlcof,
            xmcof,
            nodecf,
            no_unkozai: no,
        })
    }

    /// Position (km) and velocity (km/s) in the TEME frame `tsince` minutes after the epoch; `None` if the orbit has
    /// decayed or the elements are out of range.
    pub fn propagate(&self, t: f64) -> Option<([f64; 3], [f64; 3])> {
        let xmdf = self.mo + self.mdot * t;
        let argpdf = self.argpo + self.argpdot * t;
        let nodedf = self.nodeo + self.nodedot * t;
        let (mut argpm, mut mm) = (argpdf, xmdf);
        let t2 = t * t;
        let mut nodem = nodedf + self.nodecf * t2;
        let mut tempa = 1.0 - self.cc1 * t;
        let mut tempe = self.bstar * self.cc4 * t;
        let mut templ = self.t2cof * t2;
        if !self.isimp {
            let delomg = self.omgcof * t;
            let delm = self.xmcof * ((1.0 + self.eta * xmdf.cos()).powi(3) - self.delmo);
            let temp = delomg + delm;
            mm = xmdf + temp;
            argpm = argpdf - temp;
            let (t3, t4) = (t2 * t, t2 * t2);
            tempa = tempa - self.d2 * t2 - self.d3 * t3 - self.d4 * t4;
            tempe += self.bstar * self.cc5 * (mm.sin() - self.sinmao);
            templ += self.t3cof * t3 + t4 * (self.t4cof + t * self.t5cof);
        }
        let mut nm = self.no_unkozai;
        let inclm = self.inclo;
        let am = (XKE / nm).powf(2.0 / 3.0) * tempa * tempa;
        nm = XKE / am.powf(1.5);
        let mut em = self.ecco - tempe;
        if !(-0.001..1.0).contains(&em) || am < 0.95 {
            return None;
        }
        em = em.max(1.0e-6);
        mm += self.no_unkozai * templ;
        let xlm = mm + argpm + nodem;
        nodem %= TAU;
        argpm %= TAU;
        let xlm = xlm % TAU;
        mm = (xlm - argpm - nodem) % TAU;
        let (sinip, cosip) = (inclm.sin(), inclm.cos());
        let axnl = em * argpm.cos();
        let temp = 1.0 / (am * (1.0 - em * em));
        let aynl = em * argpm.sin() + temp * self.aycof;
        let xl = mm + argpm + nodem + temp * self.xlcof * axnl;
        let u = (xl - nodem) % TAU;
        let mut eo1 = u;
        let (mut sineo1, mut coseo1) = (0.0, 0.0);
        for _ in 0..10 {
            (sineo1, coseo1) = eo1.sin_cos();
            let mut tem5 = 1.0 - coseo1 * axnl - sineo1 * aynl;
            tem5 = (u - aynl * coseo1 + axnl * sineo1 - eo1) / tem5;
            tem5 = tem5.clamp(-0.95, 0.95);
            eo1 += tem5;
            if tem5.abs() < 1.0e-12 {
                break;
            }
        }
        let ecose = axnl * coseo1 + aynl * sineo1;
        let esine = axnl * sineo1 - aynl * coseo1;
        let el2 = axnl * axnl + aynl * aynl;
        let pl = am * (1.0 - el2);
        if pl < 0.0 {
            return None;
        }
        let rl = am * (1.0 - ecose);
        let rdotl = am.sqrt() * esine / rl;
        let rvdotl = pl.sqrt() / rl;
        let betal = (1.0 - el2).sqrt();
        let temp = esine / (1.0 + betal);
        let sinu = am / rl * (sineo1 - aynl - axnl * temp);
        let cosu = am / rl * (coseo1 - axnl + aynl * temp);
        let mut su = sinu.atan2(cosu);
        let sin2u = 2.0 * cosu * sinu;
        let cos2u = 1.0 - 2.0 * sinu * sinu;
        let temp = 1.0 / pl;
        let temp1 = 0.5 * J2 * temp;
        let temp2 = temp1 * temp;
        let mrt = rl * (1.0 - 1.5 * temp2 * betal * self.con41) + 0.5 * temp1 * self.x1mth2 * cos2u;
        su -= 0.25 * temp2 * self.x7thm1 * sin2u;
        let xnode = nodem + 1.5 * temp2 * cosip * sin2u;
        let xinc = inclm + 1.5 * temp2 * cosip * sinip * cos2u;
        let mvt = rdotl - nm * temp1 * self.x1mth2 * sin2u / XKE;
        let rvdot = rvdotl + nm * temp1 * (self.x1mth2 * cos2u + 1.5 * self.con41) / XKE;
        let (sinsu, cossu) = su.sin_cos();
        let (snod, cnod) = xnode.sin_cos();
        let (sini, cosi) = xinc.sin_cos();
        let (xmx, xmy) = (-snod * cosi, cnod * cosi);
        let (ux, uy, uz) = (xmx * sinsu + cnod * cossu, xmy * sinsu + snod * cossu, sini * sinsu);
        let (vx, vy, vz) = (xmx * cossu - cnod * sinsu, xmy * cossu - snod * sinsu, sini * cossu);
        if mrt < 1.0 {
            return None;
        }
        let mr = mrt * RE;
        let vk = RE * XKE / 60.0;
        let (r, v) = ([mr * ux, mr * uy, mr * uz], [(mvt * ux + rvdot * vx) * vk, (mvt * uy + rvdot * vy) * vk, (mvt * uz + rvdot * vz) * vk]);
        r.iter().chain(&v).all(|x| x.is_finite()).then_some((r, v))
    }

    /// TEME position (km) at Unix time `t`.
    pub fn at_unix(&self, t: f64) -> Option<[f64; 3]> {
        self.propagate((jd_of_unix(t) - self.epoch) * 1440.0).map(|p| p.0)
    }
}

fn checksum_ok(l: &str) -> bool {
    let b = l.as_bytes();
    if b.len() != 69 {
        return false;
    }
    let s: u32 = b[..68].iter().map(|&c| if c.is_ascii_digit() { u32::from(c - b'0') } else { u32::from(c == b'-') }).sum();
    b[68].is_ascii_digit() && s % 10 == u32::from(b[68] - b'0')
}

fn num(l: &str, a: usize, b: usize) -> Option<f64> {
    l.get(a..b)?.trim().parse().ok()
}

/// A TLE's "implied decimal point and exponent" field: ` 28098-4` is 0.28098e-4.
fn expo(s: &str) -> Option<f64> {
    let s = s.trim();
    let (m, e) = s.split_at(s.len().checked_sub(2)?);
    let m: f64 = if m.contains('.') { m.parse().ok()? } else { format!("0.{}", m.trim_start_matches(['+', '-'])).parse::<f64>().ok()? * if m.starts_with('-') { -1.0 } else { 1.0 } };
    Some(m * 10f64.powi(e.parse().ok()?))
}

/// One element set from its two lines.
pub fn parse_tle(name: &str, l1: &str, l2: &str) -> Option<Sat> {
    if !(l1.starts_with("1 ") && l2.starts_with("2 ") && checksum_ok(l1) && checksum_ok(l2) && l1.is_ascii() && l2.is_ascii()) {
        return None;
    }
    let norad: u32 = l1.get(2..7)?.trim().parse().ok()?;
    if l2.get(2..7)?.trim().parse::<u32>().ok()? != norad {
        return None;
    }
    let yy: i32 = l1.get(18..20)?.trim().parse().ok()?;
    let day = num(l1, 20, 32)?;
    if !(1.0..367.0).contains(&day) {
        return None;
    }
    let year = if yy < 57 { 2000 + yy } else { 1900 + yy };
    let epoch = jd_jan1(year) + day - 1.0;
    let bstar = expo(l1.get(53..61)?)?;
    let ecc: f64 = format!("0.{}", l2.get(26..33)?.trim()).parse().ok()?;
    let name: String = name.trim().chars().filter(|c| c.is_ascii_graphic() || *c == ' ').take(24).collect();
    Sat::new(&name, norad, epoch, bstar, num(l2, 8, 16)?, num(l2, 17, 25)?, ecc, num(l2, 34, 42)?, num(l2, 43, 51)?, num(l2, 52, 63)?)
}

/// A TLE file (3-line sets with names, or 2-line); bad sets, deep-space ones and anything beyond `MAX_SATS` are skipped.
pub fn parse_tles(text: &str) -> Vec<Sat> {
    if text.len() > MAX_FILE {
        return Vec::new();
    }
    let lines: Vec<&str> = text.lines().map(str::trim_end).filter(|l| !l.trim().is_empty()).collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 1 < lines.len() && out.len() < MAX_SATS {
        if lines[i].starts_with("1 ") && lines[i + 1].starts_with("2 ") {
            if let Some(s) = parse_tle("", lines[i], lines[i + 1]) {
                out.push(Sat { name: format!("NORAD {}", s.norad), ..s });
            }
            i += 2;
        } else if i + 2 < lines.len() && lines[i + 1].starts_with("1 ") && lines[i + 2].starts_with("2 ") {
            if let Some(s) = parse_tle(lines[i].strip_prefix("0 ").unwrap_or(lines[i]), lines[i + 1], lines[i + 2]) {
                out.push(s);
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    out
}

/// Elements older than this are not trusted for passes (SGP4 drifts by kilometres a day).
pub const MAX_AGE_DAYS: f64 = 30.0;

/// One element set a satellite (the newest epoch of a NORAD id), none older than `MAX_AGE_DAYS` at Unix time `now`.
pub fn prune(sats: Vec<Sat>, now: f64) -> Vec<Sat> {
    let jd = jd_of_unix(now);
    let mut out: Vec<Sat> = Vec::new();
    for s in sats.into_iter().filter(|s| jd - s.epoch <= MAX_AGE_DAYS) {
        match out.iter_mut().find(|o| o.norad == s.norad) {
            Some(o) if o.epoch >= s.epoch => {}
            Some(o) => *o = s,
            None => out.push(s),
        }
    }
    out
}

// --- the observer ---

/// Greenwich mean sidereal time in radians at a Julian date (UT1 taken as UTC).
pub fn gmst(jd: f64) -> f64 {
    let t = (jd - 2_451_545.0) / 36_525.0;
    let s = 67_310.548_41 + (876_600.0 * 3600.0 + 8_640_184.812_866) * t + 0.093_104 * t * t - 6.2e-6 * t * t * t;
    ((s % 86_400.0) * PI / 43_200.0).rem_euclid(TAU)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    /// Degrees clockwise from north, 0 to 360.
    pub az: f64,
    /// Degrees above the horizon (negative: below).
    pub el: f64,
    pub range_km: f64,
}

fn observer_ecef(lat: f64, lon: f64, alt_m: f64) -> [f64; 3] {
    let (f, a) = (1.0 / 298.257_223_563, 6378.137);
    let e2 = f * (2.0 - f);
    let (la, lo) = (lat.to_radians(), lon.to_radians());
    let n = a / (1.0 - e2 * la.sin().powi(2)).sqrt();
    let h = alt_m / 1000.0;
    [(n + h) * la.cos() * lo.cos(), (n + h) * la.cos() * lo.sin(), (n * (1.0 - e2) + h) * la.sin()]
}

/// Where the satellite is in the observer's sky at Unix time `t`.
pub fn look(s: &Sat, lat: f64, lon: f64, alt_m: f64, t: f64) -> Option<Look> {
    let teme = s.at_unix(t)?;
    let g = gmst(jd_of_unix(t));
    let (sg, cg) = g.sin_cos();
    let ecef = [cg * teme[0] + sg * teme[1], -sg * teme[0] + cg * teme[1], teme[2]];
    let o = observer_ecef(lat, lon, alt_m);
    let d = [ecef[0] - o[0], ecef[1] - o[1], ecef[2] - o[2]];
    let (la, lo) = (lat.to_radians(), lon.to_radians());
    let e = -lo.sin() * d[0] + lo.cos() * d[1];
    let n = -la.sin() * lo.cos() * d[0] - la.sin() * lo.sin() * d[1] + la.cos() * d[2];
    let u = la.cos() * lo.cos() * d[0] + la.cos() * lo.sin() * d[1] + la.sin() * d[2];
    let range = (e * e + n * n + u * u).sqrt();
    Some(Look { az: e.atan2(n).to_degrees().rem_euclid(360.0), el: (u / range).asin().to_degrees(), range_km: range })
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pass {
    pub sat: usize,
    pub aos: f64,
    pub los: f64,
    pub max_el: f64,
    pub max_at: f64,
    pub aos_az: f64,
    pub los_az: f64,
}

/// The passes of `sats` above `min_el` degrees in the next `hours` from `from` (Unix seconds), soonest first, at most
/// `max`. A pass already under way starts at `from`.
#[allow(clippy::too_many_arguments)]
pub fn passes(sats: &[Sat], lat: f64, lon: f64, alt_m: f64, from: f64, hours: f64, min_el: f64, max: usize) -> Vec<Pass> {
    let mut all = Vec::new();
    let step = 30.0;
    for (i, s) in sats.iter().enumerate() {
        // About 2,900 propagations a satellite: a pause between satellites keeps a slow core's other work going
        // (the caller's thread is also niced).
        std::thread::sleep(std::time::Duration::from_millis(1));
        let el = |t: f64| look(s, lat, lon, alt_m, t).map_or(-90.0, |l| l.el);
        let mut t = from;
        let end = from + hours * 3600.0;
        while t < end {
            if el(t) < 0.0 {
                t += step;
                continue;
            }
            // Up: refine the rise by bisection (unless under way), then walk to the set.
            let aos = if t > from && el(t - step) < 0.0 {
                let (mut a, mut b) = (t - step, t);
                for _ in 0..12 {
                    let m = (a + b) / 2.0;
                    if el(m) < 0.0 { a = m } else { b = m }
                }
                b
            } else {
                t
            };
            let (mut best, mut best_t) = (-90.0, aos);
            let mut u = aos;
            while u < end + 3600.0 && el(u) >= 0.0 {
                let e = el(u);
                if e > best {
                    (best, best_t) = (e, u);
                }
                u += 10.0;
            }
            let (mut a, mut b) = (u - 10.0, u);
            for _ in 0..12 {
                let m = (a + b) / 2.0;
                if el(m) >= 0.0 { a = m } else { b = m }
            }
            let los = a;
            if best >= min_el
                && let (Some(x), Some(y)) = (look(s, lat, lon, alt_m, aos), look(s, lat, lon, alt_m, los))
            {
                all.push(Pass { sat: i, aos, los, max_el: best, max_at: best_t, aos_az: x.az, los_az: y.az });
            }
            t = u + 60.0;
        }
    }
    all.sort_by(|a, b| a.aos.total_cmp(&b.aos));
    all.truncate(max);
    all
}

/// The pass's track across the sky: (azimuth, elevation) every `step` seconds.
pub fn track(s: &Sat, lat: f64, lon: f64, alt_m: f64, p: &Pass, step: f64) -> Vec<(f64, f64)> {
    let mut v = Vec::new();
    let mut t = p.aos;
    while t <= p.los + 0.5 && v.len() < 400 {
        if let Some(l) = look(s, lat, lon, alt_m, t) {
            v.push((l.az, l.el.max(0.0)));
        }
        t += step;
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    // Vallado's SGP4-VER.TLE, satellite 00005 (near-Earth, e = 0.186).
    const L1: &str = "1 00005U 58002B   00179.78495062  .00000023  00000-0  28098-4 0  4753";
    const L2: &str = "2 00005  34.2682 348.7242 1859667 331.7664  19.3264 10.82419157413667";

    fn close(a: [f64; 3], b: [f64; 3], tol: f64) {
        assert!((0..3).all(|i| (a[i] - b[i]).abs() < tol), "{a:?} vs {b:?}");
    }

    #[test]
    fn sgp4_matches_the_published_verification_vectors() {
        let s = parse_tle("VANGUARD 1", L1, L2).expect("parsed");
        let (r, v) = s.propagate(0.0).unwrap();
        close(r, [7022.46529266, -1400.08296755, 0.03995155], 1e-5);
        close(v, [1.893841015, 6.405893759, 4.534807250], 1e-7);
        let (r, v) = s.propagate(360.0).unwrap();
        close(r, [-7154.03120202, -3783.17682504, -3536.19412294], 1e-5);
        close(v, [4.741887409, -4.151817765, -2.093935425], 1e-7);
    }

    #[test]
    fn tle_files_are_parsed_defensively() {
        let text = format!("VANGUARD 1\n{L1}\n{L2}\n{L1}\n{L2}\njunk\n");
        let v = parse_tles(&text);
        assert_eq!(v.len(), 2);
        assert_eq!((v[0].name.as_str(), v[0].norad, v[1].name.as_str()), ("VANGUARD 1", 5, "NORAD 5"));
        // A changed digit breaks the checksum; truncated or binary input gives nothing; deep space is refused.
        let bad = L1.replace("28098", "28099");
        assert!(parse_tle("x", &bad, L2).is_none());
        assert!(parse_tles("1 2\n2 3\n").is_empty() && parse_tles("\u{0}\u{1}\u{2}").is_empty());
        assert!(parse_tles(&"A".repeat(300_000)).is_empty());
        let geo = "2 00005  34.2682 348.7242 1859667 331.7664  19.3264  1.00271557413661";
        assert!(parse_tle("g", L1, geo).is_none(), "checksum or deep space");
        assert!(Sat::new("g", 1, 2_451_545.0, 0.0, 0.1, 0.0, 0.0, 0.0, 0.0, 1.0027).is_none(), "geostationary: deep space");
    }

    #[test]
    fn an_overhead_pass_looks_overhead_and_passes_are_found_in_order() {
        // An ISS-like orbit, built to pass: epoch now-ish; find the subpoint, stand there.
        let s = Sat::new("ISS", 25544, jd_of_unix(1_764_000_000.0), 3.0e-5, 51.64, 100.0, 0.0006, 90.0, 0.0, 15.5).unwrap();
        let t = 1_764_000_000.0 + 3000.0;
        let teme = s.at_unix(t).unwrap();
        let g = gmst(jd_of_unix(t));
        let (x, y, z) = (g.cos() * teme[0] + g.sin() * teme[1], -g.sin() * teme[0] + g.cos() * teme[1], teme[2]);
        let (lat, lon, h) = crate::sonde::geodetic(x * 1000.0, y * 1000.0, z * 1000.0);
        assert!((350.0..450.0).contains(&(h / 1000.0)) && lat.abs() <= 51.7, "alt {h} lat {lat}");
        let l = look(&s, lat, lon, 0.0, t).unwrap();
        assert!(l.el > 89.0, "{l:?}");
        // From Chennai: several passes in a day, soonest first, each with sane numbers.
        let p = passes(std::slice::from_ref(&s), 13.08, 80.27, 10.0, 1_764_000_000.0, 24.0, 10.0, 20);
        assert!(p.len() >= 2, "{p:?}");
        assert!(p.windows(2).all(|w| w[0].aos <= w[1].aos));
        for x in &p {
            assert!(x.los > x.aos && x.los - x.aos < 15.0 * 60.0 && (10.0..=90.0).contains(&x.max_el), "{x:?}");
            let tr = track(&s, 13.08, 80.27, 10.0, x, 10.0);
            assert!(tr.len() >= 2 && tr.iter().all(|(a, e)| (0.0..360.0).contains(a) && (0.0..=90.0).contains(e)));
        }
    }
}
