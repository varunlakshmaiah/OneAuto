// SPDX-License-Identifier: GPL-3.0-or-later
//! Wireless Android Auto (docs/protocol/wireless.md): the WPP link that hands the phone the access point,
//! the HFP link the phone needs before it starts wireless AA and that carries its calls, the calls' SCO audio, and
//! BlueZ over D-Bus, and Bluetooth music (A2DP sink, AVRCP).

pub mod a2dp;
pub mod avrcp;
pub mod bluez;
pub mod calllog;
pub mod hfp;
pub mod run;
pub mod sco;
pub mod wpp;

pub use a2dp::{Decoding, MusicAudio, MusicView};
pub use avrcp::{MusicCmd, Track};
pub use hfp::{Command, History, PhoneState};
pub use run::{BOND_BROKEN, BOND_BROKEN_PAIRING, Confirmation, NO_AA, PAIR_UNFINISHED, Phone, PhoneSide, ScoFactory, Wireless, WirelessConfig, WirelessState, WirelessStatus, bonded};
pub use sco::CallAudio;
