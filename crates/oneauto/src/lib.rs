// SPDX-License-Identifier: GPL-3.0-or-later
//! OneAuto head unit library: boot timing, the session loop, the M1 session with its video sink and
//! outbox, the display, touch, mouse and keyboard input, local media, the values it shares with other threads, the UI,
//! what a thread's panic does, the reliability layer (watchdog, crash counts, safe mode), and the vehicle's OBD-II
//! telemetry.

pub mod about;
pub mod art;
pub mod audio;
pub mod boot;
/// f-install: the reverse camera on the display thread.
pub mod camera;
pub mod dashcam;
pub mod clock;
pub mod diagnostics;
pub mod display;
pub mod hardware;
pub mod health;
pub mod input;
pub mod logging;
pub mod m1;
pub mod media;
pub mod metadata;
pub mod net;
pub mod outbox;
/// The optional vehicle parts: second knob, ring, fan, and their settings table.
pub mod parts;
/// The one way OneAuto reads and writes files on the data partition (its own crate, so aa-wireless and oneauto-obd share it).
pub use oneauto_data as data;
pub mod panics;
#[cfg(target_os = "linux")]
pub use oneauto_data::sandbox;
pub mod phone;
pub mod performance;
pub mod phones;
pub mod power;
// f-radio: the radio process's link, the radio pages' model (tier 3).
pub mod radio;
pub mod screen;
pub mod session;
/// Offline spoken directions (docs/design/offline-maps.md): the speech queue on the mixer's Speech stream.
pub mod speech;
/// Offline route and place search (docs/design/offline-maps.md): the client of the navigation helper.
pub mod nav;
pub mod settings;
/// f-install: the support bundle (Settings › System › About).
pub mod support;
pub mod ui;
pub mod units;
pub mod update;
pub mod vehicle;
pub mod video;
