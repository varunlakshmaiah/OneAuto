// SPDX-License-Identifier: GPL-3.0-or-later
//! Web Mercator (the tiles' projection, EPSG:3857) in world pixels: at zoom z the world is 256·2^z pixels square, x
//! east from 180° W, y south from 85.05° N. Distances and bearings on the sphere ("as the crow flies"), the scale bar,
//! and coordinates as an owner reads them out in an emergency.

use std::f64::consts::PI;

/// The projection's edge: past it there are no tiles.
pub const MAX_LAT: f64 = 85.051_128_78;
/// The mean Earth radius (IUGG), metres.
const R: f64 = 6_371_008.8;

/// The world's side in pixels at zoom `z`.
pub fn world(z: u8) -> f64 {
    256.0 * f64::from(1u32 << z.min(30))
}

/// Latitude and longitude to world pixels at zoom `z`.
pub fn to_px(lat: f64, lon: f64, z: u8) -> (f64, f64) {
    let lat = lat.clamp(-MAX_LAT, MAX_LAT).to_radians();
    let n = world(z);
    ((lon + 180.0) / 360.0 * n, (1.0 - (lat.tan() + 1.0 / lat.cos()).ln() / PI) / 2.0 * n)
}

/// World pixels at zoom `z` to latitude and longitude (x wrapped into the world).
pub fn to_lat_lon(x: f64, y: f64, z: u8) -> (f64, f64) {
    let n = world(z);
    let lon = x.rem_euclid(n) / n * 360.0 - 180.0;
    let lat = (PI * (1.0 - 2.0 * y.clamp(0.0, n) / n)).sinh().atan().to_degrees();
    (lat, lon)
}

/// Metres on the ground one pixel covers at `lat`, zoom `z`.
pub fn metres_per_px(lat: f64, z: u8) -> f64 {
    2.0 * PI * 6_378_137.0 * lat.to_radians().cos() / world(z)
}

/// The great-circle distance in metres (haversine).
pub fn distance_m(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (p1, p2) = (a.0.to_radians(), b.0.to_radians());
    let (dp, dl) = (p2 - p1, (b.1 - a.1).to_radians());
    let h = (dp / 2.0).sin().powi(2) + p1.cos() * p2.cos() * (dl / 2.0).sin().powi(2);
    2.0 * R * h.sqrt().min(1.0).asin()
}

/// The initial bearing from `a` to `b`, degrees clockwise from true north, 0 to 360.
pub fn bearing(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (p1, p2, dl) = (a.0.to_radians(), b.0.to_radians(), (b.1 - a.1).to_radians());
    let y = dl.sin() * p2.cos();
    let x = p1.cos() * p2.sin() - p1.sin() * p2.cos() * dl.cos();
    y.atan2(x).to_degrees().rem_euclid(360.0)
}

/// A bearing as one of 16 compass points.
pub fn compass(deg: f64) -> &'static str {
    const P: [&str; 16] = ["N", "NNE", "NE", "ENE", "E", "ESE", "SE", "SSE", "S", "SSW", "SW", "WSW", "W", "WNW", "NW", "NNW"];
    P[((deg.rem_euclid(360.0) / 22.5).round() as usize) % 16]
}

/// A distance as text: metres below a kilometre, then km with one decimal below 100.
pub fn distance_text(m: f64) -> String {
    match m {
        m if m < 1000.0 => format!("{:.0} m", m),
        m if m < 100_000.0 => format!("{:.1} km", m / 1000.0),
        m => format!("{:.0} km", m / 1000.0),
    }
}

/// The scale bar: the longest round distance (1, 2 or 5 times a power of ten) at most `max_px` long, and its length.
pub fn scale_bar(m_per_px: f64, max_px: f64) -> (f64, String) {
    let most = m_per_px * max_px;
    if !(most.is_finite() && most > 0.0) {
        return (0.0, String::new());
    }
    let ten = 10f64.powf(most.log10().floor());
    let round = [5.0, 2.0, 1.0].into_iter().map(|k| k * ten).find(|&d| d <= most).unwrap_or(ten);
    (round / m_per_px, distance_text(round))
}

fn hemi(v: f64, pos: char, neg: char) -> char {
    if v < 0.0 { neg } else { pos }
}

/// Decimal degrees: "13.08268° N, 80.27072° E" (five decimals: about a metre).
pub fn dd(lat: f64, lon: f64) -> String {
    format!("{:.5}° {}, {:.5}° {}", lat.abs(), hemi(lat, 'N', 'S'), lon.abs(), hemi(lon, 'E', 'W'))
}

/// Degrees and decimal minutes: "13° 04.961′ N, 80° 16.243′ E", as radios and rescuers read them.
pub fn dm(lat: f64, lon: f64) -> String {
    let one = |v: f64, pos, neg| {
        let thousandths = (v.abs() * 60_000.0).round() as u64;
        format!("{}° {:02}.{:03}′ {}", thousandths / 60_000, thousandths / 1000 % 60, thousandths % 1000, hemi(v, pos, neg))
    };
    format!("{}, {}", one(lat, 'N', 'S'), one(lon, 'E', 'W'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mercator_round_trips_and_matches_the_tile_grid() {
        // Chennai's Marina beach, and the tile it falls in at z12 (the usual slippy-map formula).
        let (x, y) = to_px(13.0500, 80.2824, 12);
        assert_eq!(((x / 256.0) as u32, (y / 256.0) as u32), (2961, 1898));
        let (lat, lon) = to_lat_lon(x, y, 12);
        assert!((lat - 13.05).abs() < 1e-9 && (lon - 80.2824).abs() < 1e-9);
        assert_eq!(to_px(0.0, 0.0, 0), (128.0, 128.0));
        assert!((metres_per_px(0.0, 0) - 156_543.034).abs() < 0.01);
    }

    #[test]
    fn distance_and_bearing_as_the_crow_flies() {
        let chennai = (13.0827, 80.2707);
        let bengaluru = (12.9716, 77.5946);
        let d = distance_m(chennai, bengaluru);
        assert!((d - 290_000.0).abs() < 3_000.0, "{d}");
        let b = bearing(chennai, bengaluru);
        assert!((265.0..270.0).contains(&b), "{b}");
        assert_eq!(compass(b), "W");
        assert_eq!((compass(0.0), compass(359.0), compass(45.0), compass(200.0)), ("N", "N", "NE", "SSW"));
        assert_eq!(bearing((0.0, 0.0), (1.0, 0.0)), 0.0);
    }

    #[test]
    fn coordinates_read_out() {
        assert_eq!(dd(13.082_68, 80.270_72), "13.08268° N, 80.27072° E");
        assert_eq!(dm(13.082_68, 80.270_72), "13° 04.961′ N, 80° 16.243′ E");
        assert_eq!(dm(-33.856_78, -151.215_3), "33° 51.407′ S, 151° 12.918′ W");
        assert_eq!(dm(10.999_999_9, 0.0), "11° 00.000′ N, 0° 00.000′ E", "rounding carries into the degrees");
    }

    #[test]
    fn the_scale_bar_is_round() {
        assert_eq!(scale_bar(1.0, 120.0), (100.0, "100 m".into()));
        assert_eq!(scale_bar(10.0, 120.0), (100.0, "1.0 km".into()));
        assert_eq!(scale_bar(3.0, 120.0), (66.666_666_666_666_67, "200 m".into()));
        assert_eq!(distance_text(150_000.0), "150 km");
        assert_eq!(scale_bar(0.0, 120.0).0, 0.0);
    }
}
