// SPDX-License-Identifier: GPL-3.0-or-later
//! The stable `kind` strings, their order in the file (the code is the index; the order is also the order entries are
//! grouped in, most important first), their ranking importance, and the category words queries map to them.

/// (kind string, importance 0..1). The index is the kind code stored in the file: never reorder, only append.
pub const KINDS: [(&str, f32); 28] = [
    ("state", 1.0),
    ("district", 0.85),
    ("city", 0.95),
    ("town", 0.85),
    ("suburb", 0.7),
    ("village", 0.6),
    ("neighbourhood", 0.55),
    ("airport", 0.7),
    ("railway_station", 0.6),
    ("bus_station", 0.55),
    ("attraction", 0.5),
    ("park", 0.45),
    ("hospital", 0.45),
    ("college", 0.4),
    ("hotel", 0.3),
    ("shop", 0.3),
    ("restaurant", 0.2),
    ("cafe", 0.2),
    ("fuel", 0.25),
    ("charging", 0.25),
    ("parking", 0.15),
    ("pharmacy", 0.2),
    ("bank", 0.2),
    ("atm", 0.15),
    ("toilets", 0.1),
    ("worship", 0.3),
    ("road", 0.45),
    ("address", 0.1),
];

pub const KIND_COUNT: usize = KINDS.len();

/// Kind string of the virtual hit made from typed coordinates (never stored in a file).
pub const COORDINATE: &str = "coordinate";

pub fn code_of(kind: &str) -> Option<u8> {
    KINDS.iter().position(|k| k.0 == kind).map(|i| i as u8)
}

/// Category phrases (normalised, singular) and the kinds they stand for. A query that is exactly one of these (an
/// "s" plural also counts) lists those kinds nearest first.
pub const CATEGORIES: &[(&str, &[&str])] = &[
    ("petrol", &["fuel"]),
    ("petrol pump", &["fuel"]),
    ("petrol bunk", &["fuel"]),
    ("petrol station", &["fuel"]),
    ("gas", &["fuel"]),
    ("gas station", &["fuel"]),
    ("fuel", &["fuel"]),
    ("fuel station", &["fuel"]),
    ("diesel", &["fuel"]),
    ("pump", &["fuel"]),
    ("charging", &["charging"]),
    ("charging station", &["charging"]),
    ("charger", &["charging"]),
    ("ev charging", &["charging"]),
    ("ev", &["charging"]),
    ("parking", &["parking"]),
    ("car park", &["parking"]),
    ("hospital", &["hospital"]),
    ("emergency", &["hospital"]),
    ("pharmacy", &["pharmacy"]),
    ("chemist", &["pharmacy"]),
    ("medical", &["pharmacy", "hospital"]),
    ("restaurant", &["restaurant"]),
    ("food", &["restaurant", "cafe"]),
    ("eat", &["restaurant", "cafe"]),
    ("cafe", &["cafe"]),
    ("coffee", &["cafe"]),
    ("atm", &["atm"]),
    ("cash", &["atm"]),
    ("bank", &["bank"]),
    ("toilet", &["toilets"]),
    ("restroom", &["toilets"]),
    ("washroom", &["toilets"]),
    ("hotel", &["hotel"]),
    ("lodging", &["hotel"]),
    ("shop", &["shop"]),
    ("supermarket", &["shop"]),
    ("mall", &["shop"]),
    ("airport", &["airport"]),
    ("railway station", &["railway_station"]),
    ("railway", &["railway_station"]),
    ("train station", &["railway_station"]),
    ("bus station", &["bus_station"]),
    ("bus stand", &["bus_station"]),
    ("bus stop", &["bus_station"]),
    ("park", &["park"]),
    ("temple", &["worship"]),
    ("mosque", &["worship"]),
    ("church", &["worship"]),
    ("college", &["college"]),
    ("university", &["college"]),
    ("attraction", &["attraction"]),
    ("tourist", &["attraction"]),
];

/// The kind codes a normalised query (its tokens) stands for, if it is a category phrase.
pub fn category(words: &[String]) -> Option<Vec<u8>> {
    let phrase = words.join(" ");
    let singular = phrase.strip_suffix('s').unwrap_or(&phrase);
    let (_, kinds) = CATEGORIES.iter().find(|(p, _)| *p == phrase || *p == singular)?;
    Some(kinds.iter().filter_map(|k| code_of(k)).collect())
}

/// Maps OSM tags to (kind, is it a place-like node that names a locality). `None`: not indexed as a point of interest.
/// The non-empty value of tag `k`.
pub fn tag<'a>(tags: &'a [(String, String)], k: &str) -> Option<&'a str> {
    tags.iter().find(|t| t.0 == k).map(|t| t.1.as_str()).filter(|v| !v.trim().is_empty())
}

pub fn poi_kind(tags: &[(String, String)]) -> Option<&'static str> {
    if let Some(p) = tag(tags, "place") {
        match p {
            "city" | "metropolis" => return Some("city"),
            "town" => return Some("town"),
            "village" | "hamlet" | "isolated_dwelling" => return Some("village"),
            "suburb" | "quarter" | "borough" | "city_block" => return Some("suburb"),
            "neighbourhood" | "locality" => return Some("neighbourhood"),
            "state" | "province" => return Some("state"),
            "county" | "district" | "region" => return Some("district"),
            _ => {}
        }
    }
    if let Some(a) = tag(tags, "amenity") {
        match a {
            "fuel" => return Some("fuel"),
            "charging_station" => return Some("charging"),
            "parking" => return Some("parking"),
            "hospital" => return Some("hospital"),
            "clinic" | "doctors" => return Some("hospital"),
            "pharmacy" => return Some("pharmacy"),
            "restaurant" | "fast_food" | "food_court" => return Some("restaurant"),
            "cafe" => return Some("cafe"),
            "atm" => return Some("atm"),
            "bank" => return Some("bank"),
            "toilets" => return Some("toilets"),
            "bus_station" => return Some("bus_station"),
            "college" | "university" => return Some("college"),
            "place_of_worship" => return Some("worship"),
            _ => {}
        }
    }
    if matches!(tag(tags, "aeroway"), Some("aerodrome")) {
        return Some("airport");
    }
    if matches!(tag(tags, "railway"), Some("station")) || (matches!(tag(tags, "public_transport"), Some("station")) && tag(tags, "train") == Some("yes")) {
        return Some("railway_station");
    }
    if let Some(t) = tag(tags, "tourism") {
        match t {
            "hotel" | "motel" | "guest_house" | "hostel" | "resort" => return Some("hotel"),
            "attraction" | "museum" | "viewpoint" | "zoo" | "theme_park" | "gallery" | "aquarium" => return Some("attraction"),
            _ => {}
        }
    }
    if matches!(tag(tags, "historic"), Some("monument" | "fort" | "castle" | "memorial" | "ruins" | "palace" | "archaeological_site")) {
        return Some("attraction");
    }
    if matches!(tag(tags, "leisure"), Some("park" | "garden" | "nature_reserve" | "stadium")) {
        return Some("park");
    }
    if matches!(tag(tags, "shop"), Some("supermarket" | "mall" | "department_store" | "convenience" | "bakery" | "hardware" | "electronics")) {
        return Some("shop");
    }
    None
}

/// Admin boundary level to kind: 4 = state, 5 and 6 = district (India's usage).
pub fn admin_kind(level: &str) -> Option<&'static str> {
    match level {
        "4" => Some("state"),
        "5" | "6" => Some("district"),
        _ => None,
    }
}

pub fn is_named_road(highway: &str) -> bool {
    matches!(
        highway,
        "motorway" | "trunk" | "primary" | "secondary" | "tertiary" | "unclassified" | "residential" | "living_street" | "motorway_link"
            | "trunk_link" | "primary_link" | "secondary_link" | "tertiary_link"
    )
}
