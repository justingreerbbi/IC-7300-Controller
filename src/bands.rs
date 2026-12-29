//! Amateur bands offered as buttons.

use crate::radio::{Mode, ModeSet};

pub struct Band {
    pub label: &'static str,
    pub low: u64,
    pub high: u64,
    /// The radio's own band number, used to recall where it was last tuned.
    pub memory: Option<u8>,
}

const fn band(label: &'static str, low: u64, high: u64, memory: Option<u8>) -> Band {
    Band { label, low, high, memory }
}

pub const BANDS: [Band; 11] = [
    band("160", 1_800_000, 2_000_000, Some(1)),
    band("80", 3_500_000, 4_000_000, Some(2)),
    band("60", 5_330_500, 5_406_500, None),
    band("40", 7_000_000, 7_300_000, Some(3)),
    band("30", 10_100_000, 10_150_000, Some(4)),
    band("20", 14_000_000, 14_350_000, Some(5)),
    band("17", 18_068_000, 18_168_000, Some(6)),
    band("15", 21_000_000, 21_450_000, Some(7)),
    band("12", 24_890_000, 24_990_000, Some(8)),
    band("10", 28_000_000, 29_700_000, Some(9)),
    band("6", 50_000_000, 54_000_000, Some(10)),
];

/// The radio keeps no memory for 60 m, so start on its first US channel.
pub const SIXTY_METERS: (u64, ModeSet) = (5_330_500, ModeSet { mode: Mode::Usb, data: false, filter: 2 });

pub fn band_at(hz: u64) -> Option<usize> {
    BANDS.iter().position(|b| (b.low..=b.high).contains(&hz))
}
