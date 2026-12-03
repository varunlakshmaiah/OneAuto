// SPDX-License-Identifier: GPL-3.0-or-later
//! Renders one tile of a PMTiles file to a PNG, for a person to look at (tools/render-tile.sh runs it in Docker):
//! `render-tile FILE.pmtiles Z X Y [day|night] OUT.png`, or `render-tile --fixture OUT.png` for the built-in tile.
//! A development tool: it opens any path, which the restricted process never does.

use oneauto_mapread::pmtiles::Archive;
use oneauto_mapread::pmtiles::Leaves;
use oneauto_mapread::{fixture, server};
use oneauto_maps::proto::Style;

fn main() -> Result<(), String> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let usage = "usage: render-tile FILE.pmtiles Z X Y [day|night] OUT.png | render-tile --fixture OUT.png";
    let (rgb, out) = if a.len() == 2 && a[0] == "--fixture" {
        (server::draw(&fixture::vector_tile(), Style::Day, (14, 0, 0), 14).map_err(|e| e.to_string())?, &a[1])
    } else if a.len() == 5 || a.len() == 6 {
        let n = |i: usize| a[i].parse::<u32>().map_err(|_| usage.to_string());
        let (z, x, y) = (u8::try_from(n(1)?).map_err(|_| usage.to_string())?, n(2)?, n(3)?);
        let style = if a.len() == 6 && a[4] == "night" { Style::Night } else { Style::Day };
        let mut arch = Archive::new(std::fs::File::open(&a[0]).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        let mut leaves = Leaves::default();
        let rgb = server::tile_rgb(&mut arch, &mut leaves, (z, x, y), style).map_err(|e| e.to_string())?.ok_or("the file has no such tile")?;
        (rgb, &a[a.len() - 1])
    } else {
        return Err(usage.into());
    };
    std::fs::write(out, fixture::png(&rgb)).map_err(|e| e.to_string())
}
