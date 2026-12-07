// SPDX-License-Identifier: GPL-3.0-or-later
//! Named regions: a bounding box each (west, south, east, north in degrees) and the Geofabrik extract that holds it.
//! The boxes are rectangles drawn by hand, rounded outward to 0.1 degree: they are neither borders nor a statement
//! about borders. A box takes in tiles of the neighbours, which is wanted (a map that stops at the state line is no use
//! in a car). States and union territories of India have no Geofabrik extract of their own, only six zones whose member
//! states this table does not guess at, so they use the whole of India (`asia/india`, about 2 GB), downloaded once and
//! kept in the cache for every later state or city.

use oneauto_navtypes::Bbox;

pub struct Region {
    pub name: &'static str,
    pub kind: &'static str,
    pub bbox: [f64; 4],
    /// Geofabrik path of the extract that holds the whole box.
    pub pbf: &'static str,
}

const IN: &str = "asia/india";

macro_rules! r {
    ($n:expr, $k:expr, $w:expr, $s:expr, $e:expr, $nn:expr, $p:expr) => {
        Region { name: $n, kind: $k, bbox: [$w, $s, $e, $nn], pbf: $p }
    };
}

pub const REGIONS: &[Region] = &[
    // States of India.
    r!("Andhra Pradesh", "state", 76.7, 12.6, 84.8, 19.9, IN),
    r!("Arunachal Pradesh", "state", 91.5, 26.6, 97.4, 29.5, IN),
    r!("Assam", "state", 89.7, 24.1, 96.0, 28.2, IN),
    r!("Bihar", "state", 83.3, 24.3, 88.3, 27.5, IN),
    r!("Chhattisgarh", "state", 80.2, 17.8, 84.4, 24.1, IN),
    r!("Goa", "state", 73.6, 14.9, 74.4, 15.8, IN),
    r!("Gujarat", "state", 68.1, 20.1, 74.5, 24.7, IN),
    r!("Haryana", "state", 74.4, 27.6, 77.6, 31.0, IN),
    r!("Himachal Pradesh", "state", 75.6, 30.4, 79.0, 33.2, IN),
    r!("Jharkhand", "state", 83.3, 21.9, 87.9, 25.4, IN),
    r!("Karnataka", "state", 74.0, 11.5, 78.6, 18.5, IN),
    r!("Kerala", "state", 74.8, 8.2, 77.5, 12.8, IN),
    r!("Madhya Pradesh", "state", 74.0, 21.0, 82.8, 26.9, IN),
    r!("Maharashtra", "state", 72.6, 15.6, 80.9, 22.1, IN),
    r!("Manipur", "state", 93.0, 23.8, 94.8, 25.7, IN),
    r!("Meghalaya", "state", 89.8, 25.0, 92.8, 26.2, IN),
    r!("Mizoram", "state", 92.2, 21.9, 93.5, 24.5, IN),
    r!("Nagaland", "state", 93.3, 25.2, 95.3, 27.0, IN),
    r!("Odisha", "state", 81.3, 17.8, 87.5, 22.6, IN),
    r!("Punjab", "state", 73.8, 29.5, 76.9, 32.6, IN),
    r!("Rajasthan", "state", 69.5, 23.0, 78.3, 30.2, IN),
    r!("Sikkim", "state", 88.0, 27.0, 88.9, 28.2, IN),
    r!("Tamil Nadu", "state", 76.2, 8.0, 80.4, 13.6, IN),
    r!("Telangana", "state", 77.2, 15.8, 81.8, 19.9, IN),
    r!("Tripura", "state", 91.1, 22.9, 92.3, 24.6, IN),
    r!("Uttar Pradesh", "state", 77.0, 23.8, 84.7, 30.5, IN),
    r!("Uttarakhand", "state", 77.5, 28.7, 81.1, 31.5, IN),
    r!("West Bengal", "state", 85.8, 21.5, 89.9, 27.3, IN),
    // Union territories.
    r!("Andaman and Nicobar Islands", "ut", 92.1, 6.7, 94.3, 13.7, IN),
    r!("Chandigarh", "ut", 76.6, 30.6, 76.9, 30.8, IN),
    r!("Dadra and Nagar Haveli and Daman and Diu", "ut", 70.8, 20.0, 73.3, 20.9, IN),
    r!("Delhi", "ut", 76.8, 28.4, 77.4, 28.9, IN),
    r!("Jammu and Kashmir", "ut", 73.0, 32.2, 75.8, 37.1, IN),
    r!("Ladakh", "ut", 75.2, 32.2, 80.4, 36.0, IN),
    r!("Lakshadweep", "ut", 71.6, 8.0, 74.0, 12.5, IN),
    r!("Puducherry", "ut", 79.6, 11.8, 79.9, 12.1, IN),
    // Cities (their metropolitan area).
    r!("Bengaluru", "city", 77.3, 12.7, 77.9, 13.2, IN),
    r!("Mumbai", "city", 72.7, 18.8, 73.2, 19.4, IN),
    r!("Chennai", "city", 80.1, 12.8, 80.4, 13.3, IN),
    r!("Hyderabad", "city", 78.2, 17.2, 78.7, 17.6, IN),
    r!("Kolkata", "city", 88.2, 22.4, 88.5, 22.8, IN),
    r!("Pune", "city", 73.7, 18.4, 74.0, 18.7, IN),
    r!("Ahmedabad", "city", 72.4, 22.9, 72.8, 23.2, IN),
    r!("Jaipur", "city", 75.6, 26.8, 76.0, 27.1, IN),
    r!("Kochi", "city", 76.2, 9.9, 76.4, 10.1, IN),
    r!("Lucknow", "city", 80.8, 26.7, 81.1, 27.0, IN),
    r!("Mysuru", "city", 76.5, 12.2, 76.8, 12.5, IN),
    r!("Coimbatore", "city", 76.9, 10.9, 77.1, 11.1, IN),
    // Countries (the mainland and near islands as a rectangle).
    r!("India", "country", 68.1, 6.7, 97.4, 37.1, IN),
    r!("Sri Lanka", "country", 79.6, 5.9, 81.9, 9.9, "asia/sri-lanka"),
    r!("Nepal", "country", 80.0, 26.3, 88.2, 30.5, "asia/nepal"),
    r!("Bangladesh", "country", 88.0, 20.7, 92.7, 26.7, "asia/bangladesh"),
    r!("Bhutan", "country", 88.7, 26.7, 92.1, 28.4, "asia/bhutan"),
    r!("Pakistan", "country", 60.8, 23.6, 77.9, 37.1, "asia/pakistan"),
    r!("Thailand", "country", 97.3, 5.6, 105.7, 20.5, "asia/thailand"),
    r!("Vietnam", "country", 102.1, 8.4, 109.5, 23.4, "asia/vietnam"),
    r!("Indonesia", "country", 95.0, -11.1, 141.1, 6.1, "asia/indonesia"),
    r!("Philippines", "country", 116.9, 4.5, 126.7, 21.2, "asia/philippines"),
    r!("Japan", "country", 122.9, 24.0, 146.0, 45.6, "asia/japan"),
    r!("Turkey", "country", 26.0, 35.8, 44.9, 42.2, "europe/turkey"),
    r!("Germany", "country", 5.8, 47.2, 15.1, 55.1, "europe/germany"),
    r!("France", "country", -5.3, 41.3, 9.6, 51.2, "europe/france"),
    r!("Spain", "country", -9.4, 35.9, 3.4, 43.9, "europe/spain"),
    r!("Italy", "country", 6.6, 36.6, 18.6, 47.1, "europe/italy"),
    r!("Great Britain", "country", -8.7, 49.8, 1.8, 60.9, "europe/great-britain"),
    r!("Ireland", "country", -10.7, 51.3, -5.3, 55.5, "europe/ireland-and-northern-ireland"),
    r!("Netherlands", "country", 3.3, 50.7, 7.3, 53.6, "europe/netherlands"),
    r!("Switzerland", "country", 5.9, 45.8, 10.5, 47.9, "europe/switzerland"),
    r!("Austria", "country", 9.5, 46.3, 17.2, 49.1, "europe/austria"),
    r!("Poland", "country", 14.1, 49.0, 24.2, 54.9, "europe/poland"),
    r!("Portugal", "country", -9.6, 36.9, -6.1, 42.2, "europe/portugal"),
    r!("Norway", "country", 4.5, 57.9, 31.2, 71.2, "europe/norway"),
    r!("Sweden", "country", 11.0, 55.3, 24.2, 69.1, "europe/sweden"),
    r!("Canada", "country", -141.0, 41.6, -52.6, 83.2, "north-america/canada"),
    r!("Mexico", "country", -118.5, 14.5, -86.7, 32.8, "north-america/mexico"),
    r!("United States", "country", -179.2, 18.9, -66.9, 71.5, "north-america/us"),
    r!("Brazil", "country", -74.0, -33.8, -34.7, 5.3, "south-america/brazil"),
    r!("Argentina", "country", -73.6, -55.1, -53.6, -21.8, "south-america/argentina"),
    r!("Chile", "country", -75.7, -56.0, -66.4, -17.5, "south-america/chile"),
    r!("Australia", "country", 112.9, -43.7, 153.7, -10.6, "australia-oceania/australia"),
    r!("New Zealand", "country", 166.4, -47.3, 178.6, -34.4, "australia-oceania/new-zealand"),
    r!("South Africa", "country", 16.4, -34.9, 32.9, -22.1, "africa/south-africa"),
    r!("Kenya", "country", 33.9, -4.8, 41.9, 5.1, "africa/kenya"),
    r!("Egypt", "country", 24.6, 21.9, 37.0, 31.7, "africa/egypt"),
];

/// A name as typed, reduced for matching: lowercase letters and digits only.
fn norm(s: &str) -> String {
    s.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect()
}

pub fn find(name: &str) -> Option<&'static Region> {
    let n = norm(name);
    REGIONS.iter().find(|r| norm(r.name) == n)
}

pub fn bbox(r: &Region) -> Bbox {
    Bbox { west: r.bbox[0], south: r.bbox[1], east: r.bbox[2], north: r.bbox[3] }
}

/// A pack id from a name: lowercase, runs of other characters as one hyphen.
pub fn slug(name: &str) -> String {
    let mut s = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            s.push(c.to_ascii_lowercase());
        } else if !s.ends_with('-') && !s.is_empty() {
            s.push('-');
        }
    }
    s.trim_end_matches('-').to_string()
}

pub fn pbf_url(path: &str) -> String {
    format!("https://download.geofabrik.de/{path}-latest.osm.pbf")
}

/// "W,S,E,N" parsed and range-checked.
pub fn parse_bbox(s: &str) -> Result<Bbox, String> {
    let v: Vec<f64> = s.split(',').map(|p| p.trim().parse::<f64>().map_err(|_| format!("bad number {p:?} in --bbox"))).collect::<Result<_, _>>()?;
    let [west, south, east, north] = v[..] else { return Err("--bbox needs four numbers: W,S,E,N".into()) };
    if ![west, east].iter().all(|x| (-180.0..=180.0).contains(x)) || ![south, north].iter().all(|x| (-90.0..=90.0).contains(x)) || west >= east || south >= north {
        return Err("--bbox is out of range or empty (W<E, S<N, longitude +-180, latitude +-90)".into());
    }
    Ok(Bbox { west, south, east, north })
}

/// `b` grown by `km` on every side (clamped to the globe), so neighbouring packs overlap: routes cross between packs
/// only where their boxes overlap and both road graphs hold the road.
pub fn grow(b: Bbox, km: f64) -> Bbox {
    let dlat = km / 111.0;
    let dlon = km / (111.0 * b.south.abs().max(b.north.abs()).min(85.0).to_radians().cos());
    Bbox { west: (b.west - dlon).max(-180.0), south: (b.south - dlat).max(-90.0), east: (b.east + dlon).min(180.0), north: (b.north + dlat).min(90.0) }
}

/// The smallest listed extract that holds `b` whole, for a box given by hand.
pub fn pbf_for_bbox(b: &Bbox) -> Option<&'static str> {
    REGIONS.iter().filter(|r| r.bbox[0] <= b.west && r.bbox[1] <= b.south && r.bbox[2] >= b.east && r.bbox[3] >= b.north).min_by(|x, y| area(x).total_cmp(&area(y))).map(|r| r.pbf)
}

fn area(r: &Region) -> f64 {
    (r.bbox[2] - r.bbox[0]) * (r.bbox[3] - r.bbox[1])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_sane_and_names_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for r in REGIONS {
            assert!(r.bbox[0] < r.bbox[2] && r.bbox[1] < r.bbox[3], "{}", r.name);
            assert!((-180.0..=180.0).contains(&r.bbox[0]) && (-90.0..=90.0).contains(&r.bbox[3]), "{}", r.name);
            assert!(seen.insert(norm(r.name)), "duplicate {}", r.name);
            assert!(!slug(r.name).is_empty() && slug(r.name).len() <= 40);
        }
        assert!(REGIONS.iter().filter(|r| r.kind == "state").count() == 28);
        assert!(REGIONS.iter().filter(|r| r.kind == "ut").count() == 8);
    }

    #[test]
    fn lookup_and_boxes() {
        assert_eq!(find("tamil-nadu").unwrap().name, "Tamil Nadu");
        assert_eq!(find("BENGALURU").unwrap().kind, "city");
        assert!(find("atlantis").is_none());
        assert_eq!(slug("Dadra and Nagar Haveli and Daman and Diu"), "dadra-and-nagar-haveli-and-daman-and-diu");
        assert_eq!(slug("  St. John's -- Bay "), "st-john-s-bay");
        assert_eq!(parse_bbox("77.3, 12.7,77.9,13.2").unwrap().east, 77.9);
        let g = grow(parse_bbox("77,12,78,13").unwrap(), 5.0);
        assert!((12.0 - g.south - 5.0 / 111.0).abs() < 1e-9 && g.west < 77.0 - 0.04 && g.east > 78.04);
        assert_eq!(grow(parse_bbox("179,89,180,90").unwrap(), 50.0).east, 180.0);
        for bad in ["1,2,3", "5,1,4,2", "a,b,c,d", "0,0,200,1"] {
            assert!(parse_bbox(bad).is_err(), "{bad}");
        }
        // Bengaluru sits inside Karnataka's box and India's; a box by hand in it finds the smallest extract.
        let b = bbox(find("Bengaluru").unwrap());
        assert_eq!(pbf_for_bbox(&b), Some("asia/india"));
        assert_eq!(pbf_for_bbox(&parse_bbox("8,50,9,51").unwrap()), Some("europe/germany"));
        assert_eq!(pbf_for_bbox(&parse_bbox("-30,-30,30,30").unwrap()), None);
        assert_eq!(pbf_url("asia/india"), "https://download.geofabrik.de/asia/india-latest.osm.pbf");
    }
}
