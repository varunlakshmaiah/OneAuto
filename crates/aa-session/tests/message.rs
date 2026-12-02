// SPDX-License-Identifier: GPL-3.0-or-later
use aa_session::frame::*;
use aa_session::message::*;

fn frame(ch: u8, flags: u8, total: Option<u32>, payload: &[u8]) -> Frame {
    Frame { channel: ch, flags, total_len: total, payload: payload.to_vec() }
}

#[test]
fn single_frame_is_one_message() {
    let f = frame(3, FLAG_FIRST | FLAG_LAST | FLAG_ENCRYPTED, None, b"x");
    let m = Reassembler::default().push(&f, vec![0x80, 0x01, 7]).unwrap().unwrap();
    assert_eq!((m.channel, m.encrypted, m.id(), m.payload()), (3, true, Some(0x8001), &[7u8][..]));
}

#[test]
fn fragments_join_per_channel_even_when_interleaved() {
    let mut r = Reassembler::default();
    assert_eq!(r.push(&frame(3, FLAG_FIRST, Some(6), b""), vec![0x00, 0x00, 1]).unwrap(), None);
    assert!(r.push(&frame(0, FLAG_FIRST | FLAG_LAST, None, b""), vec![0x00, 0x0B]).unwrap().is_some());
    assert_eq!(r.push(&frame(3, 0, None, b""), vec![2]).unwrap(), None);
    let m = r.push(&frame(3, FLAG_LAST, None, b""), vec![3, 4]).unwrap().unwrap();
    assert_eq!(m.body, vec![0x00, 0x00, 1, 2, 3, 4]);
}

#[test]
fn oversized_reassembly_is_rejected() {
    let mut r = Reassembler::default();
    r.push(&frame(3, FLAG_FIRST, Some(16), b""), vec![0; 16]).unwrap();
    let chunk = vec![0u8; 1 << 20];
    let mut res = Ok(None);
    for _ in 0..9 { res = r.push(&frame(3, 0, None, b""), chunk.clone()); if res.is_err() { break; } }
    assert!(matches!(res, Err(FrameError::TooLarge(_))));
}

#[test]
fn continuation_without_first_is_dropped() {
    assert_eq!(Reassembler::default().push(&frame(3, FLAG_LAST, None, b""), vec![1, 2]).unwrap(), None);
}

#[test]
fn outgoing_flags_follow_the_notes() {
    let m = Message::new(2, true, true, 0x0008, &[]);
    assert_eq!(frame_flags(&m), FLAG_FIRST | FLAG_LAST | FLAG_ENCRYPTED | FLAG_CONTROL);
}

#[test]
fn total_partial_memory_is_bounded() {
    let mut r = Reassembler::default();
    let chunk = || vec![0u8; 3 << 20];
    assert_eq!(r.push(&frame(1, FLAG_FIRST, Some(16), b""), chunk()).unwrap(), None);
    assert_eq!(r.push(&frame(2, FLAG_FIRST, Some(16), b""), chunk()).unwrap(), None);
    assert!(matches!(r.push(&frame(3, FLAG_FIRST, Some(16), b""), chunk()), Err(FrameError::TooLarge(_))));
    let m = r.push(&frame(1, FLAG_LAST, None, b""), vec![9]).unwrap().unwrap();
    assert_eq!(m.body.len(), (3 << 20) + 1);
    assert!(r.push(&frame(2, FLAG_LAST, None, b""), vec![9]).unwrap().is_some());
}

#[test]
fn single_frame_discards_an_open_partial() {
    let mut r = Reassembler::default();
    r.push(&frame(3, FLAG_FIRST, Some(6), b""), vec![0, 0, 1]).unwrap();
    assert!(r.push(&frame(3, FLAG_FIRST | FLAG_LAST, None, b""), vec![0, 1, 2]).unwrap().is_some());
    assert_eq!(r.push(&frame(3, FLAG_LAST, None, b""), vec![5]).unwrap(), None);
}
