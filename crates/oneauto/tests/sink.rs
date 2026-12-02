// SPDX-License-Identifier: GPL-3.0-or-later
//! `PipelineSink`: the session's video on its way to the display thread.

use aa_channels::{Projection, projection};
use oneauto::video::VideoMsg::{Config, Frame, Start, Stop};
use oneauto::video::{FRAME_ROOM, PipelineSink, VideoMsg, VideoRx, VideoSink};

fn p() -> Projection {
    projection(1024, 600)
}

fn received(rx: &VideoRx) -> Vec<VideoMsg> {
    std::iter::from_fn(|| rx.try_recv().ok()).collect()
}

#[test]
fn pipeline_sink_forwards_in_order_and_stop_is_last() {
    let (mut sink, rx) = PipelineSink::new();
    sink.start(&p());
    sink.config(&[0, 0, 0, 1, 0x67]);
    sink.frame(1, &[1]);
    sink.frame(2, &[2]);
    sink.stop();
    assert_eq!(received(&rx), [Start(p()), Config(vec![0, 0, 0, 1, 0x67]), Frame(1, vec![1]), Frame(2, vec![2]), Stop]);
}

#[test]
fn sink_survives_a_dropped_display_thread() {
    let (mut sink, rx) = PipelineSink::new();
    std::thread::spawn(move || drop(rx)).join().unwrap();
    sink.start(&p());
    sink.config(&[0, 0, 0, 1, 0x67]);
    for pts in 0..2 * FRAME_ROOM as u64 {
        sink.frame(pts, &[0]);
    }
    sink.stop();
}

/// Frames past `FRAME_ROOM` are dropped and counted; control messages always get through, in order.
#[test]
fn full_channel_drops_frames_not_control() {
    let (mut sink, rx) = PipelineSink::new();
    sink.start(&p());
    for pts in 0..FRAME_ROOM as u64 + 10 {
        sink.frame(pts, &[0]);
    }
    sink.config(&[9]);
    sink.stop();
    let got = received(&rx);
    assert_eq!(got.len(), 1 + FRAME_ROOM + 2);
    assert_eq!((&got[0], &got[FRAME_ROOM]), (&Start(p()), &Frame(FRAME_ROOM as u64 - 1, vec![0])));
    assert_eq!(got[FRAME_ROOM + 1..], [Config(vec![9]), Stop]);
    assert_eq!(rx.dropped(), 10);
    // Once the display thread has taken them, there is room again.
    sink.frame(1000, &[0]);
    assert_eq!(received(&rx), [Frame(1000, vec![0])]);
    assert_eq!(rx.dropped(), 10);
}

/// A phone may send messages up to 8 MiB: the waiting frames are bounded by bytes, not only by
/// count, and a codec config still gets through behind them.
#[test]
fn byte_budget_bounds_queued_frames() {
    let (mut sink, rx) = PipelineSink::new();
    let mib = vec![0u8; 1 << 20];
    sink.start(&p());
    for pts in 0..FRAME_ROOM as u64 {
        sink.frame(pts, &mib);
    }
    sink.config(&[0, 0, 0, 1, 0x67]);
    sink.stop();
    let got = received(&rx);
    let queued: usize = got.iter().map(|m| if let Frame(_, b) = m { b.len() } else { 0 }).sum();
    assert!(queued <= 32 << 20, "{} MiB of frames queued", queued >> 20);
    assert_eq!(rx.dropped() as usize, FRAME_ROOM - queued / mib.len());
    assert_eq!(got[got.len() - 2..], [Config(vec![0, 0, 0, 1, 0x67]), Stop], "control messages get through");
    // Hostile configs are bounded too.
    for _ in 0..64 {
        sink.config(&mib);
    }
    let configs: usize = received(&rx).iter().map(|m| if let Config(b) = m { b.len() } else { 0 }).sum();
    assert!(configs <= 32 << 20, "{} MiB of configs queued", configs >> 20);
    // Taken messages give their bytes back.
    sink.frame(1000, &mib);
    assert_eq!(received(&rx), [Frame(1000, mib)]);
}
