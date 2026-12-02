// SPDX-License-Identifier: GPL-3.0-or-later
use aa_session::frame::*;
use aa_session::reader::FrameReader;

#[test]
fn decodes_a_single_frame() {
    let bytes = [0x00, 0x03, 0x00, 0x04, 0x00, 0x02, 0xAB, 0xCD];
    let (f, used) = decode(&bytes).unwrap().unwrap();
    assert_eq!(used, 8);
    assert_eq!(
        f,
        Frame { channel: 0, flags: 0x03, total_len: None, payload: vec![0x00, 0x02, 0xAB, 0xCD] }
    );
    assert_eq!(message_id(&f.payload), Some(0x0002));
}

#[test]
fn first_fragment_carries_total_length() {
    let bytes = [0x03, 0x01, 0x00, 0x02, 0x00, 0x00, 0x10, 0x00, 0xAA, 0xBB];
    let (f, used) = decode(&bytes).unwrap().unwrap();
    assert_eq!((f.channel, f.total_len, used), (3, Some(0x1000), 10));
}

#[test]
fn incomplete_input_needs_more() {
    assert_eq!(decode(&[0x00, 0x03, 0x00]).unwrap(), None);
    assert_eq!(decode(&[0x00, 0x03, 0x00, 0x05, 0x01]).unwrap(), None);
}

#[test]
fn oversized_total_len_is_rejected() {
    let bytes = [0x03, 0x01, 0x00, 0x01, 0x7F, 0xFF, 0xFF, 0xFF, 0x00];
    assert_eq!(decode(&bytes), Err(FrameError::TooLarge(0x7FFF_FFFF)));
}

#[test]
fn encode_round_trips_and_rejects_fragments() {
    let bytes = encode(5, FLAG_FIRST | FLAG_LAST | FLAG_ENCRYPTED, &[1, 2, 3]).unwrap();
    assert_eq!(bytes, vec![5, 0x0B, 0x00, 0x03, 1, 2, 3]);
    assert_eq!(encode(5, FLAG_FIRST, &[1]), Err(FrameError::NotSingleFrame(FLAG_FIRST)));
    assert!(matches!(encode(0, 0x03, &vec![0; 70_000]), Err(FrameError::PayloadTooLarge(70_000))));
}

#[test]
fn reader_handles_split_and_joined_frames() {
    let a = encode(0, 0x03, &[0x00, 0x02, 1]).unwrap();
    let b = encode(1, 0x03, &[0x00, 0x05]).unwrap();
    let mut joined = a.clone();
    joined.extend(&b);
    let mut r = FrameReader::default();
    r.push(&joined[..2]);
    assert_eq!(r.next_frame().unwrap(), None);
    r.push(&joined[2..]);
    assert_eq!(r.next_frame().unwrap().unwrap().channel, 0);
    assert_eq!(r.next_frame().unwrap().unwrap().channel, 1);
    assert_eq!(r.next_frame().unwrap(), None);
    assert_eq!(r.buffered(), 0);
}

#[test]
fn random_bytes_never_panic() {
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    for _ in 0..10_000 {
        let mut buf = vec![0u8; (x % 80) as usize];
        for b in buf.iter_mut() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = x as u8;
        }
        let mut r = FrameReader::default();
        r.push(&buf);
        while let Ok(Some(_)) = r.next_frame() {}
    }
}
