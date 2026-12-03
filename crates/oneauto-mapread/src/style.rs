// SPDX-License-Identifier: GPL-3.0-or-later
//! The map's styles, as data: a palette per style (colours as constants a theme can map later) and the per-zoom width and
//! visibility of each road class. Made for a glance from a driver's seat: thick roads that grow quickly with zoom, a
//! quiet background, few small things. Targets the Protomaps basemap schema v4 (layers earth, water, landuse, natural,
//! roads, buildings, boundaries, places, pois, transit; `roads.kind` highway, major_road, medium_road, minor_road, other,
//! path, rail, ferry; `boundaries.kind` country, region, ...). Features of other kinds are not drawn.

use oneauto_maps::proto::Style;

pub type Rgb = [u8; 3];

#[derive(Clone, Copy, Debug)]
pub struct RoadColors {
    pub fill: Rgb,
    pub casing: Rgb,
}

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub earth: Rgb,
    pub water: Rgb,
    pub park: Rgb,
    pub building: Rgb,
    pub boundary: Rgb,
    pub rail: Rgb,
    /// Label text and its halo (the halo is what makes the text readable over any fill).
    pub text: Rgb,
    pub halo: Rgb,
    /// By `Road` class: path, other, minor, medium, major, highway.
    pub road: [RoadColors; 6],
}

pub const DAY: Palette = Palette {
    earth: [0xf2, 0xef, 0xe9],
    water: [0x9d, 0xc8, 0xe8],
    park: [0xc8, 0xe0, 0xb4],
    building: [0xdd, 0xd6, 0xcc],
    boundary: [0xa0, 0x8f, 0xb0],
    rail: [0x90, 0x90, 0x98],
    text: [0x22, 0x24, 0x2e],
    halo: [0xfc, 0xfa, 0xf6],
    road: [
        RoadColors { fill: [0xf8, 0xf8, 0xf4], casing: [0xc8, 0xc4, 0xbc] },
        RoadColors { fill: [0xff, 0xff, 0xff], casing: [0xc0, 0xbc, 0xb4] },
        RoadColors { fill: [0xff, 0xff, 0xff], casing: [0xb4, 0xb0, 0xa8] },
        RoadColors { fill: [0xff, 0xf2, 0xc0], casing: [0xc9, 0xa8, 0x5c] },
        RoadColors { fill: [0xff, 0xdc, 0x80], casing: [0xc0, 0x8a, 0x30] },
        RoadColors { fill: [0xff, 0xb0, 0x58], casing: [0xb8, 0x62, 0x1c] },
    ],
};

pub const NIGHT: Palette = Palette {
    earth: [0x1c, 0x1f, 0x26],
    water: [0x14, 0x2a, 0x45],
    park: [0x1f, 0x33, 0x2a],
    building: [0x2a, 0x2e, 0x38],
    boundary: [0x6a, 0x5a, 0x80],
    rail: [0x55, 0x58, 0x62],
    text: [0xee, 0xf0, 0xf6],
    halo: [0x0e, 0x10, 0x16],
    road: [
        RoadColors { fill: [0x4a, 0x4e, 0x5a], casing: [0x16, 0x18, 0x1e] },
        RoadColors { fill: [0x58, 0x5d, 0x6a], casing: [0x16, 0x18, 0x1e] },
        RoadColors { fill: [0x6e, 0x74, 0x84], casing: [0x16, 0x18, 0x1e] },
        RoadColors { fill: [0x9a, 0x92, 0x70], casing: [0x16, 0x18, 0x1e] },
        RoadColors { fill: [0xc8, 0x9a, 0x44], casing: [0x16, 0x18, 0x1e] },
        RoadColors { fill: [0xe0, 0x7a, 0x2c], casing: [0x16, 0x18, 0x1e] },
    ],
};

pub fn palette(s: Style) -> &'static Palette {
    match s {
        Style::Day => &DAY,
        Style::Night => &NIGHT,
    }
}

/// A road class, lowest first (the draw order; the index into `Palette::road`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Road {
    Path,
    Other,
    Minor,
    Medium,
    Major,
    Highway,
}

pub const ROADS: [Road; 6] = [Road::Path, Road::Other, Road::Minor, Road::Medium, Road::Major, Road::Highway];

impl Road {
    /// `roads.kind` of schema v4; rail and ferry are not roads here.
    pub fn of(kind: &str) -> Option<Road> {
        Some(match kind {
            "highway" => Road::Highway,
            "major_road" => Road::Major,
            "medium_road" => Road::Medium,
            "minor_road" => Road::Minor,
            "other" => Road::Other,
            "path" => Road::Path,
            _ => return None,
        })
    }

    /// Fill width in pixels of a 256 px tile at zoom `z`, or None when the class is hidden there: linear between
    /// the zoom keys, flat beyond the last.
    pub fn width(self, z: u8) -> Option<f32> {
        interp(
            match self {
                Road::Highway => &[(4, 1.5), (8, 3.0), (11, 5.0), (14, 10.0), (16, 18.0), (18, 34.0), (22, 100.0)],
                Road::Major => &[(6, 1.0), (10, 2.5), (12, 4.5), (14, 8.0), (16, 15.0), (18, 28.0), (22, 90.0)],
                Road::Medium => &[(9, 1.0), (12, 3.0), (14, 6.0), (16, 12.0), (18, 24.0), (22, 80.0)],
                Road::Minor => &[(12, 1.5), (14, 4.0), (16, 9.0), (18, 20.0), (22, 64.0)],
                Road::Other => &[(15, 2.0), (16, 5.0), (18, 12.0), (22, 40.0)],
                Road::Path => &[(16, 1.5), (18, 3.0), (22, 8.0)],
            },
            z,
        )
    }
}

/// Casing: a wider line under the fill, from where the road is wide enough to show it.
pub fn casing(fill: f32) -> f32 {
    if fill >= 3.0 { 1.2 } else { 0.0 }
}

pub fn rail_width(z: u8) -> Option<f32> {
    interp(&[(8, 1.0), (14, 2.0), (18, 4.0), (22, 8.0)], z)
}

/// Rivers and streams (`water` lines).
pub fn waterway_width(kind: &str, z: u8) -> Option<f32> {
    match kind {
        "river" | "canal" => interp(&[(8, 1.0), (12, 2.5), (14, 5.0), (18, 16.0), (22, 60.0)], z),
        "stream" | "drain" | "ditch" => interp(&[(13, 1.0), (16, 2.5), (18, 6.0), (22, 24.0)], z),
        _ => None,
    }
}

/// `boundaries.kind`: countries from the start, regions (states) from 5; finer ones are clutter.
pub fn boundary_width(kind: &str, z: u8) -> Option<f32> {
    match kind {
        "country" if z >= 1 => Some(1.6),
        "region" if z >= 5 => Some(1.1),
        _ => None,
    }
}

pub const BUILDING_MIN_ZOOM: u8 = 14;

/// Parks, woods and other green ground (`landuse.kind`, `natural.kind`).
pub fn is_green(kind: &str) -> bool {
    matches!(
        kind,
        "park" | "forest" | "nature_reserve" | "national_park" | "golf_course" | "grass" | "garden" | "village_green" | "recreation_ground" | "pitch" | "playground" | "cemetery" | "zoo" | "wood" | "scrub" | "grassland" | "heath"
    )
}

fn interp(keys: &[(u8, f32)], z: u8) -> Option<f32> {
    let (first, last) = (keys.first()?, keys.last()?);
    if z < first.0 {
        return None;
    }
    if z >= last.0 {
        return Some(last.1);
    }
    keys.windows(2).find(|w| z < w[1].0).map(|w| w[0].1 + (w[1].1 - w[0].1) * f32::from(z - w[0].0) / f32::from(w[1].0 - w[0].0))
}
