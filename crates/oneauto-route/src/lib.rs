// SPDX-License-Identifier: GPL-3.0-or-later
//! `oneauto-route`: the road graph file `route.oar`, its builder and the router (docs/design/offline-maps.md).
//!
//! The reader (`Graph`) uses std and `oneauto-navtypes` only. The builder (`build`, feature `build`, host only) adds
//! the `osmpbf` crate; the image's `oneauto-navd` depends on this crate without the feature.
//!
//! # The model
//!
//! Junctions (OSM nodes where ways meet, ways end, signals stand or the data leaves the box) are the graph's nodes.
//! A **segment** is the road between two junctions with its shape points; segment `i` gives two **directed edges**,
//! `2i` (a to b) and `2i+1` (b to a), each drivable or not (one-ways). The contraction hierarchy is built over the
//! directed edges, not the junctions: an arc `e -> f` is a transition at the junction, its weight the turn penalty
//! (signals, crossing the oncoming lane, U-turns off dead ends only, roundabouts cheap) plus the whole of `f`, and a
//! forbidden transition (turn restriction) is simply no arc. Turn restrictions and turn costs are therefore exact
//! without any special query logic. Weights are centiseconds (u32).
//!
//! # The file (version 2; version 1 files, without limits, still open, little-endian, no alignment needed)
//!
//! ```text
//! header, 96 bytes
//!    0  magic "ONEAUTOR"                  8  version u32 = 2          12  flags u32 (bit 0 left-hand traffic)
//!   16  bbox west, south, east, north as i32 in 1e-7 degrees          32  n_nodes u32      36  n_segs u32
//!   40  grid cols u32   44 grid rows u32  48 grid cell u32 (1e-7 deg) 52  n_sections u32
//!   56  file length u64                  88  FNV-1a 64 of bytes 0..88
//! section table at 96: n_sections x 32 bytes
//!   id u32, 0 u32, offset u64, length u64, FNV-1a 64 of the section
//! sections (each id once; element counts follow from the header and are checked against the lengths)
//!    1 NODES        n_nodes x (lat i32, lon i32) 1e-7 degrees
//!    2 NODE_FLAGS   n_nodes x u8 (bit 0 traffic signals)
//!    3 ADJ_OFF      (n_nodes+1) x u32     starts at 0, ends at the length of ADJ
//!    4 ADJ          u32 directed edge ids leaving each node (drivable or not)
//!    5 SEGS         n_segs x 24 bytes: a u32, b u32, length in decimetres u32, name id u32, first shape point u32
//!                   (into GEOM; the segment's points end where the next segment's begin), speed km/h u8, class u8
//!                   (0 motorway, 1 trunk, 2 primary, 3 secondary, 4 tertiary, 5 unclassified, 6 residential,
//!                   7 service, 8 living street), flags u8 (1 a->b drivable, 2 b->a, 4 roundabout, 8 toll,
//!                   16 slip road, 32 bridge), posted limit km/h u8 (0 none; v1: always 0)
//!    6 GEOM         shape points between a and b, (lat i32, lon i32) each
//!    7 NAME_OFF     (names+1) x u32; name 0 is empty ("no name"); ends at the length of NAME_BYTES
//!    8 NAME_BYTES   UTF-8, each distinct street name once
//!    9 RESTR        sorted (edge in u32, edge out u32) pairs that may not be driven (turn restrictions)
//!   10 UP_OFF       (2*n_segs+1) x u32      for each directed edge, its arcs to higher-ranked edges
//!   11 UP           arcs, 12 bytes: other edge u32, weight u32, middle edge u32 (0xFFFFFFFF for an original arc)
//!   12 DOWN_OFF     (2*n_segs+1) x u32      for each edge, the arcs coming in from higher-ranked edges
//!   13 DOWN         arcs as above (other = the tail of the arc)
//!   14 RANK         2*n_segs x u32          contraction order
//!   15 GRID_OFF     (cols*rows+1) x u32     cells of `cell` degrees from the box's south-west corner, row-major
//!   16 GRID_ITEMS   u32 segment ids per cell (a segment is listed in every cell it crosses)
//! ```
//!
//! A query reads the header and table once, then only the few records it needs: a snap reads grid cells and the
//! segments in them, a route reads the arcs of the edges the two searches reach (hundreds to thousands) and the
//! shortcuts it unpacks. `ByteSource` is any `AsRef<[u8]>` (a `Vec`, a memory-mapped slice) or a `FileSource`
//! (pread through a bounded page cache). `Graph::open` checks the magic, version, header checksum, the section table
//! (inside the file, no overlap with the table, every id once), every section's size against the counts and that each
//! offset table spans its data, in constant reads. Values inside sections are range-checked when read (a bad one ends
//! the query with `RouteError::NoGraph`, never a panic or an unbounded allocation); `Graph::verify` reads everything
//! (checksums and every index) and belongs on a computer, not at boot.
//!
//! # Limits (also in the changelog)
//!
//! - Via restrictions that go through a way (`via` = way) are ignored; conditional restrictions are ignored;
//!   `maxspeed:forward/backward`, lane data and live traffic are not used.
//! - Pruning keeps the largest component of the undirected junction graph: a one-way trap inside it can still exist.
//! - A route's start or end snapped onto a one-way is only offered in its direction; a loop back behind you on the
//!   same one-way edge is found through the hierarchy as any other route.
//! - Builder memory: about 150 bytes per directed edge in the hierarchy phase plus the node tables (see the changelog
//!   for measured numbers).

mod format;
mod query;
mod reader;
mod stitch;

pub use reader::{ByteSource, FileSource, Graph, Snap, MAX_SNAP_M};
pub use format::{fnv64, FNV_START, HEADER_LEN, MIN_VERSION, VERSION};
pub use stitch::{join_routes, route_chain};

#[cfg(feature = "build")]
mod ch;
#[cfg(feature = "build")]
pub mod build;
#[cfg(feature = "build")]
pub use build::{build, BuildOptions, BuildStats};

/// Segment flag bits and class numbers, for tools that read the graph.
pub mod consts {
    pub use crate::format::{F_BRIDGE, F_BWD, F_FWD, F_LINK, F_ROUNDABOUT, F_TOLL};
}
