// SPDX-License-Identifier: GPL-3.0-or-later
//! The two builders `build` calls for a pack's road graph and place index, behind a trait so this crate does not
//! need them to compile. `oneauto-route` and `oneauto-search` were written on their own branches; in this branch the
//! cargo feature `with-route-search` is OFF and `build` writes a tiles-only pack and says so. After they are merged:
//! add the two optional dependencies named in Cargo.toml, make the feature `["dep:oneauto-route", "dep:oneauto-search"]`,
//! make it a default feature, and the `Real` below calls `oneauto_route::build` and `oneauto_search::build` with the
//! signatures of docs/design/offline-maps.md section 3. Nothing else changes.

use std::path::Path;

use oneauto_navtypes::Bbox;

pub trait Builders {
    /// Whether this build can make route.oar and search.oas at all.
    fn available(&self) -> bool;
    fn route(&self, pbf: &Path, out: &Path, bbox: Bbox, progress: &mut dyn FnMut(&str)) -> Result<(), String>;
    fn search(&self, pbf: &Path, out: &Path, bbox: Bbox, progress: &mut dyn FnMut(&str)) -> Result<(), String>;
}

pub struct Real;

#[cfg(not(feature = "with-route-search"))]
impl Builders for Real {
    fn available(&self) -> bool {
        false
    }
    fn route(&self, _: &Path, _: &Path, _: Bbox, _: &mut dyn FnMut(&str)) -> Result<(), String> {
        Err("this oneauto-mappack was built without the with-route-search feature".into())
    }
    fn search(&self, _: &Path, _: &Path, _: Bbox, _: &mut dyn FnMut(&str)) -> Result<(), String> {
        Err("this oneauto-mappack was built without the with-route-search feature".into())
    }
}

#[cfg(feature = "with-route-search")]
impl Builders for Real {
    fn available(&self) -> bool {
        true
    }
    fn route(&self, pbf: &Path, out: &Path, bbox: Bbox, progress: &mut dyn FnMut(&str)) -> Result<(), String> {
        oneauto_route::build(pbf, out, bbox, progress).map(|_| ())
    }
    fn search(&self, pbf: &Path, out: &Path, bbox: Bbox, progress: &mut dyn FnMut(&str)) -> Result<(), String> {
        oneauto_search::build(pbf, out, bbox, progress).map(|_| ())
    }
}
