// SPDX-License-Identifier: GPL-3.0-or-later
//! Call audio (docs/design/bluetooth-calls-and-music.md section 4): the CVSD and mSBC codecs at 16 kHz on OneAuto's side, and the bridge
//! between an SCO link, the mixer and the mic. The kernel socket itself is a hardware item (B-1, B-2).
use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex};

use aa_wireless::sco::*;

fn le(samples: &[i16]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_le_bytes()).collect()
}

fn samples(bytes: &[u8]) -> Vec<i16> {
    bytes.as_chunks::<2>().0.iter().map(|&b| i16::from_le_bytes(b)).collect()
}

#[test]
fn cvsd_decode_doubles_the_rate_linearly() {
    let mut c = Cvsd::default();
    let mut pcm = Vec::new();
    c.decode(&le(&[100, 200]), &mut pcm);
    assert_eq!(pcm, [50, 100, 150, 200], "the midpoint from the sample before, then the sample");
    pcm.clear();
    c.decode(&le(&[-200]), &mut pcm);
    assert_eq!(pcm, [0, -200], "the midpoint carries across packets");
}

#[test]
fn cvsd_odd_byte_carried() {
    let mut c = Cvsd::default();
    let mut pcm = Vec::new();
    let b = le(&[1000, 2000]);
    c.decode(&b[..3], &mut pcm);
    assert_eq!(pcm, [500, 1000]);
    c.decode(&b[3..], &mut pcm);
    assert_eq!(pcm, [500, 1000, 1500, 2000]);
}

#[test]
fn cvsd_encode_halves_the_rate_and_pads() {
    let mut c = Cvsd::default();
    let mut mic: VecDeque<i16> = [10, 20, 30, 40, 50].into_iter().collect();
    assert_eq!(samples(&c.encode(&mut mic, 4)), [15, 35], "pairs averaged");
    assert_eq!(mic.len(), 1);
    assert_eq!(c.encode(&mut mic, 5), [25, 0, 0, 0, 0], "short: silence; an odd length padded");
    assert!(mic.is_empty());
}

/// An SBC stand-in: a frame is 0xad, then the first sample's bytes, then filler; it decodes to 120 copies.
#[derive(Default)]
struct FakeSbc {
    fail: bool,
}

impl Sbc for FakeSbc {
    fn decode(&mut self, frame: &[u8], pcm: &mut [i16; MSBC_SAMPLES]) -> bool {
        if self.fail || frame.len() != SBC_LEN || frame[0] != 0xad {
            return false;
        }
        pcm.fill(i16::from_le_bytes([frame[1], frame[2]]));
        true
    }
    fn encode(&mut self, pcm: &[i16; MSBC_SAMPLES], frame: &mut [u8; SBC_LEN]) -> bool {
        frame.fill(0x55);
        frame[0] = 0xad;
        frame[1..3].copy_from_slice(&pcm[0].to_le_bytes());
        true
    }
}

fn mic_frames(values: &[i16]) -> VecDeque<i16> {
    values.iter().flat_map(|&v| std::iter::repeat_n(v, MSBC_SAMPLES)).collect()
}

#[test]
fn msbc_h2_frames_with_sequence_numbers() {
    let mut m = Msbc::new(FakeSbc::default());
    let mut mic = mic_frames(&[1, 2, 3, 4, 5]);
    let out = m.encode(&mut mic, 5 * MSBC_FRAME);
    let heads: Vec<_> = out.chunks(MSBC_FRAME).map(|f| (f[0], f[1], f[2], f[MSBC_FRAME - 1])).collect();
    assert_eq!(heads, [(1, 0x08, 0xad, 0), (1, 0x38, 0xad, 0), (1, 0xc8, 0xad, 0), (1, 0xf8, 0xad, 0), (1, 0x08, 0xad, 0)]);
    assert!(mic.is_empty());
}

#[test]
fn msbc_round_trip_across_any_packet_size() {
    for packet in [24, 48, 60, 72] {
        let mut tx = Msbc::new(FakeSbc::default());
        let mut rx = Msbc::new(FakeSbc::default());
        let mut mic = mic_frames(&[100, -200, 300, 400]);
        let mut pcm = Vec::new();
        for _ in 0..(4 * MSBC_FRAME / packet + 2) {
            let p = tx.encode(&mut mic, packet);
            assert_eq!(p.len(), packet);
            rx.decode(&p, &mut pcm);
        }
        let firsts: Vec<_> = pcm.chunks(MSBC_SAMPLES).map(|f| f[0]).take(4).collect();
        assert_eq!(firsts, [100, -200, 300, 400], "packet size {packet}");
        assert_eq!(rx.errors(), 0);
    }
}

#[test]
fn msbc_resyncs_after_garbage() {
    let mut tx = Msbc::new(FakeSbc::default());
    let frame = tx.encode(&mut mic_frames(&[7]), MSBC_FRAME);
    let mut rx = Msbc::new(FakeSbc::default());
    let mut pcm = Vec::new();
    rx.decode(&[0x01, 0x08, 0x00, 0xad, 0x01, 0x99, 0xff], &mut pcm);
    rx.decode(&frame, &mut pcm);
    assert_eq!(pcm, vec![7; MSBC_SAMPLES]);
}

#[test]
fn msbc_bad_frame_is_silence_and_counted() {
    let mut tx = Msbc::new(FakeSbc::default());
    let frame = tx.encode(&mut mic_frames(&[7]), MSBC_FRAME);
    let mut rx = Msbc::new(FakeSbc { fail: true });
    let mut pcm = Vec::new();
    rx.decode(&frame, &mut pcm);
    assert_eq!(pcm, vec![0; MSBC_SAMPLES]);
    assert_eq!(rx.errors(), 1);
}

struct Rnd(u64);
impl Rnd {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

#[test]
fn random_packets_never_panic_and_stay_bounded() {
    let mut r = Rnd(0x2545_f491_4f6c_dd1d);
    let mut msbc = Msbc::new(FakeSbc::default());
    let mut cvsd = Cvsd::default();
    for _ in 0..10_000 {
        let n = (r.next() % 256) as usize;
        // Bias towards sync bytes so frames are found and cut.
        let p: Vec<u8> = (0..n).map(|_| match r.next() % 5 { 0 => 0x01, 1 => 0x08, 2 => 0xad, _ => r.next() as u8 }).collect();
        let mut pcm = Vec::new();
        msbc.decode(&p, &mut pcm);
        assert_eq!(pcm.len() % MSBC_SAMPLES, 0);
        assert!(msbc.held() < MSBC_FRAME, "{} bytes held", msbc.held());
        pcm.clear();
        cvsd.decode(&p, &mut pcm);
        assert!(pcm.len() <= p.len() + 2);
        let mut mic: VecDeque<i16> = (0..(r.next() % 400)).map(|_| r.next() as i16).collect();
        assert_eq!(msbc.encode(&mut mic, n).len(), n);
        assert_eq!(cvsd.encode(&mut mic, n).len(), n);
    }
}

/// libsbc itself, where it is installed (CI's Linux image has Debian's libsbc1); skipped elsewhere.
#[test]
fn libsbc_msbc_round_trip() {
    let (Some(enc), Some(dec)) = (LibSbc::new(), LibSbc::new()) else {
        eprintln!("libsbc.so.1 not here: skipped");
        return;
    };
    let (mut tx, mut rx) = (Msbc::new(enc), Msbc::new(dec));
    let tone: Vec<i16> = (0..MSBC_SAMPLES * 20).map(|i| (8000.0 * (i as f64 * 2.0 * std::f64::consts::PI * 1000.0 / 16000.0).sin()) as i16).collect();
    let mut mic: VecDeque<i16> = tone.iter().copied().collect();
    let mut pcm = Vec::new();
    for _ in 0..20 {
        rx.decode(&tx.encode(&mut mic, MSBC_FRAME), &mut pcm);
    }
    assert_eq!(rx.errors(), 0, "libsbc read its own frames");
    assert_eq!(pcm.len(), tone.len());
    let rms = |s: &[i16]| (s.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>() / s.len() as f64).sqrt();
    let (a, b) = (rms(&tone[MSBC_SAMPLES * 4..]), rms(&pcm[MSBC_SAMPLES * 4..]));
    assert!((b / a - 1.0).abs() < 0.2, "a 1 kHz tone keeps its level through mSBC: {a} in, {b} out");
}

/// The phone's side of an SCO link: packets to hand over, and what was sent back.
struct FakeLink {
    incoming: VecDeque<io::Result<Vec<u8>>>,
    sent: Arc<Mutex<Vec<Vec<u8>>>>,
    /// Called before each read: the test's hook to feed the mic or flip a switch.
    before: Box<dyn FnMut(usize) + Send>,
    reads: usize,
}

impl ScoLink for FakeLink {
    fn recv(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        (self.before)(self.reads);
        self.reads += 1;
        match self.incoming.pop_front() {
            Some(Ok(p)) => {
                buf[..p.len()].copy_from_slice(&p);
                Ok(p.len())
            }
            Some(Err(e)) => Err(e),
            None => Ok(0),
        }
    }
    fn send(&mut self, packet: &[u8]) -> io::Result<usize> {
        self.sent.lock().unwrap().push(packet.to_vec());
        Ok(packet.len())
    }
}

#[derive(Default)]
struct FakeAudio {
    log: Mutex<Vec<String>>,
    played: Mutex<Vec<i16>>,
    tap: Mutex<Option<SyncSender<Vec<i16>>>>,
}

impl CallAudio for FakeAudio {
    fn start(&self) {
        self.log.lock().unwrap().push("start".into());
    }
    fn play(&self, pcm: &[i16]) {
        self.played.lock().unwrap().extend_from_slice(pcm);
    }
    fn stop(&self) {
        self.log.lock().unwrap().push("stop".into());
    }
    fn mic(&self, tap: Option<SyncSender<Vec<i16>>>) {
        self.log.lock().unwrap().push(if tap.is_some() { "mic on" } else { "mic off" }.into());
        *self.tap.lock().unwrap() = tap;
    }
}

fn controls() -> Arc<Controls> {
    Arc::new(Controls { gain: AtomicU8::new(15), ..Controls::default() })
}

#[test]
fn bridge_writes_one_packet_per_packet_read() {
    let audio = Arc::new(FakeAudio::default());
    let sent = Arc::new(Mutex::new(Vec::new()));
    let a = audio.clone();
    let mut link = FakeLink {
        incoming: [Ok(le(&[1000; 24])), Err(io::ErrorKind::WouldBlock.into()), Ok(le(&[2000; 24])), Ok(le(&[0; 30]))].into(),
        sent: sent.clone(),
        before: Box::new(move |i| {
            if i == 1 {
                // The mic's 10 ms period arrives while the first packet is out.
                let _ = a.tap.lock().unwrap().as_ref().unwrap().try_send(vec![300; 160]);
            }
        }),
        reads: 0,
    };
    let ctl = controls();
    let (inp, out) = bridge(&mut link, &mut Cvsd::default(), audio.as_ref(), &ctl);
    assert_eq!((inp, out), (3, 3), "a quiet read sends nothing");
    let sent = sent.lock().unwrap();
    assert_eq!(sent.iter().map(Vec::len).collect::<Vec<_>>(), [48, 48, 60], "the size of each packet read");
    assert_eq!(samples(&sent[0]), [0; 24], "no mic yet: silence");
    assert_eq!(samples(&sent[1]), [300; 24], "then the mic, at 8 kHz");
    assert_eq!(samples(&sent[2]), [300; 30], "60 of the 112 mic samples left");
    assert_eq!(audio.played.lock().unwrap().len(), (24 + 24 + 30) * 2, "16 kHz into the mixer");
    assert_eq!(*audio.log.lock().unwrap(), ["mic on", "start", "stop", "mic off"]);
}

#[test]
fn bridge_mutes_scales_and_stops() {
    let audio = Arc::new(FakeAudio::default());
    let ctl = controls();
    ctl.gain.store(5, Relaxed);
    ctl.muted.store(true, Relaxed);
    let (a, c) = (audio.clone(), ctl.clone());
    let sent = Arc::new(Mutex::new(Vec::new()));
    let mut link = FakeLink {
        incoming: std::iter::repeat_with(|| Ok(le(&[9000; 24]))).take(100).collect(),
        sent: sent.clone(),
        before: Box::new(move |i| {
            let _ = a.tap.lock().unwrap().as_ref().unwrap().try_send(vec![300; 160]);
            if i == 3 {
                c.stop.store(true, Relaxed);
            }
        }),
        reads: 0,
    };
    let (inp, _) = bridge(&mut link, &mut Cvsd::default(), audio.as_ref(), &ctl);
    assert_eq!(inp, 4, "stop ends the call's audio");
    assert!(sent.lock().unwrap().iter().all(|p| p.iter().all(|&b| b == 0)), "muted: silence to the phone");
    let played = audio.played.lock().unwrap();
    assert_eq!(played[1], 1000, "gain 5 of 15 is a ninth: (5/15)^2");
}

#[test]
fn bridge_drops_old_mic_samples() {
    let audio = Arc::new(FakeAudio::default());
    let a = audio.clone();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let mut link = FakeLink {
        incoming: [Ok(le(&[0; 24])), Ok(le(&[0; 24]))].into(),
        sent: sent.clone(),
        before: Box::new(move |i| {
            if i == 0 {
                let tap = a.tap.lock().unwrap();
                for v in 0..16 {
                    let _ = tap.as_ref().unwrap().try_send(vec![v; 160]);
                }
            }
        }),
        reads: 0,
    };
    bridge(&mut link, &mut Cvsd::default(), audio.as_ref(), &controls());
    let first = samples(&sent.lock().unwrap()[0])[0];
    assert!(first >= 8, "at most 80 ms of mic waits: the oldest periods went ({first})");
}
