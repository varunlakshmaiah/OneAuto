// SPDX-License-Identifier: GPL-3.0-or-later
//! Small values shared between threads: the display's size, the session's projection, the
//! mouse cursor and the first commit.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use aa_channels::Projection;

/// The size of the last display that opened, published by the display thread; `None` until one has.
#[derive(Clone)]
pub struct ScreenSize(Arc<AtomicU64>);

impl Default for ScreenSize {
    fn default() -> Self {
        Self::new()
    }
}

impl ScreenSize {
    pub fn new() -> Self {
        Self(Arc::new(AtomicU64::new(0)))
    }

    pub fn set(&self, w: u32, h: u32) {
        self.0.store(pack(w, h), Relaxed);
    }

    /// A zero width or height (no display yet) reads as `None`.
    pub fn get(&self) -> Option<(u32, u32)> {
        let (w, h) = unpack(self.0.load(Relaxed));
        (w > 0 && h > 0).then_some((w, h))
    }
}

/// The running session's projection, set by `run_m1` from its config; `None` between sessions.
/// Touches are mapped with it, as the video is cropped with it.
#[derive(Clone)]
pub struct SessionProjection(Arc<Mutex<Option<Projection>>>);

impl Default for SessionProjection {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionProjection {
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(None)))
    }

    pub fn set(&self, p: Option<Projection>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = p;
    }

    pub fn get(&self) -> Option<Projection> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Where the mouse cursor is on screen (it may be off the top or left edge), or `None` when hidden.
#[derive(Clone)]
pub struct CursorPos(Arc<AtomicU64>);

/// "No cursor": (i32::MIN, i32::MIN), which is never a real position.
const NO_CURSOR: u64 = pack(i32::MIN as u32, i32::MIN as u32);

impl Default for CursorPos {
    fn default() -> Self {
        Self::new()
    }
}

impl CursorPos {
    pub fn new() -> Self {
        Self(Arc::new(AtomicU64::new(NO_CURSOR)))
    }

    pub fn set(&self, pos: Option<(i32, i32)>) {
        self.0.store(pos.map_or(NO_CURSOR, |(x, y)| pack(x as u32, y as u32)), Relaxed);
    }

    pub fn get(&self) -> Option<(i32, i32)> {
        let v = self.0.load(Relaxed);
        let (x, y) = unpack(v);
        (v != NO_CURSOR).then_some((x as i32, y as i32))
    }
}

/// How long audio, mic and input wait for the splash (`FirstCommit`) before they start anyway.
pub const SPLASH_WAIT: Duration = Duration::from_secs(3);

/// Opened by the display thread once its first frame is on screen (G1): audio, mic and input wait
/// for it before they start, so they never hold up the splash.
#[derive(Clone)]
pub struct FirstCommit(Arc<(Mutex<bool>, Condvar)>);

impl Default for FirstCommit {
    fn default() -> Self {
        Self::new()
    }
}

impl FirstCommit {
    pub fn new() -> Self {
        Self(Arc::new((Mutex::new(false), Condvar::new())))
    }

    /// Opens the gate for every waiter, now and later. Idempotent.
    pub fn signal(&self) {
        let (open, cv) = &*self.0;
        *open.lock().unwrap_or_else(PoisonError::into_inner) = true;
        cv.notify_all();
    }

    /// True once the gate is open; false if `timeout` passed first.
    pub fn wait(&self, timeout: Duration) -> bool {
        let (open, cv) = &*self.0;
        let open = open.lock().unwrap_or_else(PoisonError::into_inner);
        *cv.wait_timeout_while(open, timeout, |open| !*open).unwrap_or_else(PoisonError::into_inner).0
    }
}

const fn pack(a: u32, b: u32) -> u64 {
    (a as u64) << 32 | b as u64
}

fn unpack(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, v as u32)
}
