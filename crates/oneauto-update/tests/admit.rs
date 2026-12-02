// SPDX-License-Identifier: GPL-3.0-or-later
//! Root's own admission rule (docs/design/ota-design.md D2, D6; security audit L9): kind, firmware, `from` and version are
//! checked against what the helper reads from its own root and p1, whatever OneAuto's scan said.

mod common;

use common::{FIRMWARE, SEED, bundle_with, release};
use oneauto_update::Error;
use oneauto_update::format::{Kind, public_key, read_header};
use oneauto_update::install::{Running, admit};

fn manifest(version: &str, kind: Kind, from: &str) -> oneauto_update::format::Manifest {
    read_header(&mut bundle_with(&release(version, kind, from), b"r", &SEED).as_slice(), &[public_key(&SEED)]).unwrap().manifest
}

fn running(version: &str, kind: Kind) -> Running {
    Running { release: release(version, kind, "0.1.0"), firmware: FIRMWARE }
}

#[test]
fn newer_same_kind_same_firmware_and_from_met() {
    assert_eq!(admit(&manifest("0.10.0", Kind::Car, "0.9.0"), &running("0.9.0", Kind::Car), false), Ok(()));
    let refused = |m, r, older| match admit(&m, &r, older) {
        Err(Error::Refused(why)) => why,
        other => panic!("{other:?}"),
    };
    assert!(refused(manifest("0.10.0", Kind::Dev, "0.9.0"), running("0.9.0", Kind::Car), false).contains("dev image"));
    assert!(refused(manifest("0.10.0", Kind::Car, "0.9.0"), running("0.9.0", Kind::Dev), true).contains("car image"));
    assert!(refused(manifest("0.10.0", Kind::Car, "0.9.5"), running("0.9.0", Kind::Car), false).contains("install that first"));
    let mut fw = running("0.9.0", Kind::Car);
    fw.firmware[1][0] ^= 1;
    assert!(refused(manifest("0.10.0", Kind::Car, "0.9.0"), fw, false).contains("firmware"));
    // Older or the same: never on the car, even if OneAuto says the maintainer confirmed; on dev only with that word.
    for v in ["0.9.0", "0.8.0"] {
        assert!(refused(manifest(v, Kind::Car, "0.1.0"), running("0.9.0", Kind::Car), true).contains("not newer"));
        assert!(refused(manifest(v, Kind::Dev, "0.1.0"), running("0.9.0", Kind::Dev), false).contains("not newer"));
        assert_eq!(admit(&manifest(v, Kind::Dev, "0.1.0"), &running("0.9.0", Kind::Dev), true), Ok(()));
    }
}
