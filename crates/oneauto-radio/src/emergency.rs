// SPDX-License-Identifier: GPL-3.0-or-later
//! The Emergency page's channel groups (docs/design/radio-design.md §12, emergency and off-grid receiving): open voice and
//! broadcast services only. Each group is off until the maintainer switches it on, having read that they are responsible
//! for holding whatever licence the law requires for receiving that service where they are (in India, beyond
//! broadcast radio, the position is the maintainer's to confirm). Nothing here decodes pagers, phones, cordless phones,
//! trunked or encrypted systems, key fobs, alarms or meters: those stay out (§12), and the receiver has no such mode.
//!
//! The frequencies are the international ones (marine VHF, the aeronautical emergency channels) and the amateur
//! calling frequencies of IARU Region 3; the maintainer checks them against the local band plan.

use crate::arbiter::{Demod, Mode};

/// One channel: its name and where it is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Channel {
    pub name: &'static str,
    pub mode: Mode,
}

/// A group: its id (the settings'), its name, what it is for, and its channels (the emergency one first).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Group {
    pub id: &'static str,
    pub name: &'static str,
    pub about: &'static str,
    pub channels: &'static [Channel],
}

const fn ch(name: &'static str, hz: u32, demod: Demod) -> Channel {
    Channel { name, mode: Mode::General { hz, demod } }
}

const fn am(name: &'static str, hz: u32) -> Channel {
    Channel { name, mode: Mode::Am { hz } }
}

pub const GROUPS: [Group; 5] = [
    Group {
        id: "broadcast",
        name: "Broadcast (All India Radio)",
        about: "Official news and warnings on medium and short wave; FM is on the Radio page",
        channels: &[am("Medium wave: scan the band", 1_035_000), am("Shortwave 31 m", 9_650_000), am("Shortwave 41 m", 7_300_000), am("Shortwave 49 m", 6_000_000), am("Shortwave 25 m", 11_800_000)],
    },
    Group {
        id: "marine",
        name: "Marine VHF",
        about: "Coastal and river traffic; channel 16 is distress and calling",
        channels: &[
            ch("Ch 16 distress and calling", 156_800_000, Demod::Nfm),
            ch("Ch 6 ship to ship, safety", 156_300_000, Demod::Nfm),
            ch("Ch 9 calling", 156_450_000, Demod::Nfm),
            ch("Ch 12 port operations", 156_600_000, Demod::Nfm),
            ch("Ch 13 bridge to bridge", 156_650_000, Demod::Nfm),
            ch("Ch 67 search and rescue", 156_375_000, Demod::Nfm),
        ],
    },
    Group {
        id: "air",
        name: "Airband",
        about: "Search-and-rescue activity; 121.5 MHz is the aeronautical emergency channel",
        channels: &[ch("121.5 emergency", 121_500_000, Demod::Am), ch("123.1 search and rescue", 123_100_000, Demod::Am), ch("243.0 military emergency", 243_000_000, Demod::Am)],
    },
    Group {
        id: "amateur",
        name: "Amateur radio",
        about: "Volunteers carry disaster traffic when other links fail (IARU Region 3 calling frequencies)",
        channels: &[
            ch("2 m FM calling", 145_500_000, Demod::Nfm),
            ch("70 cm FM calling", 433_500_000, Demod::Nfm),
            ch("40 m voice", 7_100_000, Demod::Lsb),
            ch("20 m voice", 14_200_000, Demod::Usb),
            ch("80 m voice", 3_700_000, Demod::Lsb),
        ],
    },
    Group {
        id: "weather",
        name: "Weather",
        about: "Weather balloons' carriers (400 to 406 MHz) to listen for; 433 MHz stations come with the tyres",
        channels: &[ch("Radiosondes 403.0", 403_000_000, Demod::Nfm), ch("Radiosondes 404.0", 404_000_000, Demod::Nfm), ch("Radiosondes 405.0", 405_000_000, Demod::Nfm)],
    },
];

/// The sentence the maintainer reads before a group is switched on.
pub fn licence_text(g: &Group) -> String {
    format!(
        "{}: you are responsible for holding any licence the law requires for receiving this service where you are. \
         In India, the position for receiving anything beyond broadcast radio is yours to confirm. The radio only \
         receives; nothing is transmitted.",
        g.name
    )
}

pub fn group(id: &str) -> Option<&'static Group> {
    GROUPS.iter().find(|g| g.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_emergency_channels_come_first_and_all_are_receivable() {
        assert_eq!(group("marine").unwrap().channels[0].mode, Mode::General { hz: 156_800_000, demod: Demod::Nfm });
        assert_eq!(group("air").unwrap().channels[0].mode, Mode::General { hz: 121_500_000, demod: Demod::Am });
        for g in GROUPS {
            assert!(licence_text(&g).contains("licence"));
            for c in g.channels {
                // The V4's range: about 500 kHz (HF through its upconverter) to 1766 MHz.
                assert!(c.mode.hz().is_some_and(|hz| (500_000..=1_766_000_000).contains(&hz)), "{}", c.name);
            }
        }
    }
}
