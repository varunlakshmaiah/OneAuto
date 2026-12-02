// SPDX-License-Identifier: GPL-3.0-or-later
//! The media clock (R151): the pts of the local sample at the speaker, published by the audio thread after each
//! period it writes. Frozen while local is paused, `None` while no local audio plays.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const NONE: u64 = u64::MAX;

/// µs; `u64::MAX` is None.
#[derive(Clone)]
pub struct MediaClock(Arc<AtomicU64>);

impl Default for MediaClock {
    fn default() -> Self {
        MediaClock(Arc::new(AtomicU64::new(NONE)))
    }
}

impl MediaClock {
    pub fn get(&self) -> Option<u64> {
        Some(self.0.load(Relaxed)).filter(|&v| v != NONE)
    }

    pub fn set(&self, us: Option<u64>) {
        self.0.store(us.map_or(NONE, |v| v.min(NONE - 1)), Relaxed);
    }
}
