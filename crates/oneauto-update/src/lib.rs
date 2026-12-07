// SPDX-License-Identifier: GPL-3.0-or-later
//! Safe updates (docs/design/updates-design.md): two system slots, A and B, chosen by the Pi 4 firmware's one-shot tryboot
//! flag. A new slot boots once as a trial and becomes the default only after the first frame and N healthy seconds.
//!
//! Load tier 3. Nothing here runs before the first frame: a normal boot costs one 4-byte read of the tryboot flag,
//! after `ui-up`, and the rest runs only when the user asks for an update or a drive with an update file is mounted.
//! This crate is the pure logic; the root helper that does the writes (`oneauto-update`, design §8) is not built yet.

pub mod format;
pub mod bootopts;
pub mod disk;
pub mod download;
pub mod health;
pub mod helper;
pub mod index;
pub mod install;
pub mod slots;
pub mod source;
pub mod ui;

/// Everything that can stop an update. None of them leaves the card unbootable (design §7).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("not a OneAuto update file")]
    Magic,
    #[error("the update file is cut short")]
    Truncated,
    #[error("manifest of {0} bytes")]
    ManifestLen(u32),
    #[error("not signed by a trusted key")]
    Signature,
    #[error("manifest line {line}: {why}")]
    Manifest { line: usize, why: &'static str },
    #[error("{0}: contents don't match the manifest")]
    Hash(String),
    #[error("{0}")]
    Config(&'static str),
    #[error("no slot can be written now: finish or undo the trial first")]
    Busy,
    #[error("{0}")]
    Refused(String),
    #[error("{0}")]
    Io(String),
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        if e.kind() == std::io::ErrorKind::UnexpectedEof { Error::Truncated } else { Error::Io(e.to_string()) }
    }
}
