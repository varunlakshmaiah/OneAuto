// SPDX-License-Identifier: GPL-3.0-or-later
//! Realtime safety: once made, the stage allocates nothing while it processes, takes changes, fades, switches rate
//! or goes off. This thread's allocations are counted; the crate takes no lock (it has no sync primitive at all).

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use oneauto_dsp::{Cmd, Dsp, DspSettings, Field};

struct Counting;

thread_local! {
    static ALLOCS: Cell<usize> = const { Cell::new(0) };
}

fn count() {
    let _ = ALLOCS.try_with(|c| c.set(c.get() + 1));
}

// SAFETY: forwards to the system allocator; the count is a const thread-local with no destructor, so it allocates nothing.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc_zeroed(l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, size: usize) -> *mut u8 {
        count();
        unsafe { System.realloc(p, l, size) }
    }
}

#[global_allocator]
static A: Counting = Counting;

#[test]
fn nothing_allocated_on_the_audio_path() {
    let mut on = DspSettings { on: true, ..Default::default() };
    on.apply(Cmd::Preset("Bass".into()));
    let mut moved = on.clone();
    moved.apply(Cmd::Set(Field::Delay(0), 12.0));
    moved.apply(Cmd::Set(Field::Highpass(1), 80.0));
    moved.loudness = true;
    let off = DspSettings::default();
    let made = ALLOCS.with(Cell::get);
    let mut d = Dsp::new(48_000, &on, 50);
    let mut period = vec![1 << 28; 1920 * 2];
    let before = ALLOCS.with(Cell::get);
    assert!(before > made, "the count works: making the stage allocates");
    for i in 0..400 {
        match i % 50 {
            10 => d.set(&moved, 30 + i / 10),
            20 => d.set_rate([44_100, 96_000, 192_000, 48_000][i as usize / 50 % 4]),
            30 => d.set(&off, 50),
            31 => d.set(&on, 50), // during the fade out: waits for it
            _ => {}
        }
        d.process(&mut period);
    }
    assert_eq!(ALLOCS.with(Cell::get) - before, 0, "allocations on the audio path");
}
