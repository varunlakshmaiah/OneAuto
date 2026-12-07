// SPDX-License-Identifier: GPL-3.0-or-later
//! Local media (M6): the sources and the folder browser (R144, R148), the queue and player, resume and the bad-file
//! list, the music arbiter against Android Auto, the GStreamer pipelines, video (R152), the library (R156), subtitles
//! (R155), playlists (R161) and album art (Task 24), and the media thread that runs them (`run`). Tier 3: nothing here
//! runs before the Media screen is first used.
#![deny(clippy::all)]

/// The media files on the data partition: the library indexes, `art/` (the rows' thumbnails) and `playlists/` (saved queues).
pub const MEDIA_DIR: &str = "/var/lib/oneauto/media";

pub mod arbiter;
pub mod ass;
pub mod art;
pub mod browse;
pub mod library;
pub mod pipeline;
pub mod player;
pub mod playlist;
pub mod queue;
#[cfg(target_os = "linux")]
pub mod remote;
pub mod resume;
pub mod run;
pub mod scan;
pub mod sources;
pub mod subs;
pub mod tags;
pub mod vchoice;
