// SPDX-License-Identifier: GPL-3.0-or-later
use oneauto::video::pacer::{Pacer, Stats, CAPACITY, MAX_DEPTH, START_DEPTH};
use std::time::{Duration, Instant};

const R_US: u64 = 16_667;
const R: Duration = Duration::from_micros(R_US);
const FRAMES: u64 = 18_000;
const WARMUP: u64 = 60;
const SEEDS: u64 = 20;

fn us(base: Instant, us: i64) -> Instant {
    if us >= 0 { base + Duration::from_micros(us as u64) } else { base - Duration::from_micros(-us as u64) }
}

// ---- deterministic G2 simulations -------------------------------------------------

struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self {
        let mut r = Rng(0x9E37_79B9_7F4A_7C15 ^ seed.wrapping_mul(0x2545_F491_4F6C_DD1D));
        for _ in 0..4 {
            r.next();
        }
        r
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn unif(&mut self, lo: i64, hi: i64) -> i64 {
        lo + (self.next() % (hi - lo + 1) as u64) as i64
    }
}

/// (arrival_us, pts_us) pairs, arrivals never reorder.
type Arrivals = Vec<(i64, u64)>;

/// Feeds arrivals and vblanks (every `vper` us from `phase`) in time order. Returns
/// (bad = repeats + drops, shown) per block of `block` vblanks, ignoring the warm-up.
fn simulate(arr: &Arrivals, phase: i64, vper: i64, block: u64) -> Vec<(u64, u64)> {
    let t0 = Instant::now();
    let mut p = Pacer::new(R);
    let end = arr.last().unwrap().0;
    let (mut i, mut v, mut n, mut out) = (0, phase, 0u64, Vec::new());
    while v < end {
        while i < arr.len() && arr[i].0 < v {
            p.push(arr[i].1, (), us(t0, arr[i].0));
            i += 1;
        }
        p.on_vblank(us(t0, v));
        n += 1;
        if n == WARMUP {
            p.take_stats();
        }
        if n % block == 0 {
            let s = p.take_stats();
            out.push((s.repeats + s.drops, s.shown));
        }
        v += vper;
    }
    let s = p.take_stats();
    out.push((s.repeats + s.drops, s.shown));
    out
}

fn assert_g2(name: &str, arr: &Arrivals, phase: i64, vper: i64) {
    let (bad, _) = simulate(arr, phase, vper, u64::MAX)[0];
    let rate = bad as f64 / arr.len() as f64;
    assert!(rate < 0.005, "{name}: bad rate {:.3}% ({bad} bad frames)", rate * 100.0);
}

fn steady(n: u64, jitter: i64, rng: &mut Rng) -> Arrivals {
    steady_step(n, R_US, jitter, rng)
}

fn steady_step(n: u64, step: u64, jitter: i64, rng: &mut Rng) -> Arrivals {
    let mut last = i64::MIN;
    (0..n)
        .map(|k| {
            let a = ((k * step) as i64 + 20_000 + rng.unif(-jitter, jitter)).max(last);
            last = a;
            (a, k * step)
        })
        .collect()
}

/// Bursts of `sizes` frames delivered together when the last of them is produced, plus jitter.
fn bursty(sizes: &[u64], jitter: i64, rng: &mut Rng) -> Arrivals {
    let (mut v, mut k, mut last) = (Vec::new(), 0u64, i64::MIN);
    while k < FRAMES {
        let n = sizes[(rng.next() % sizes.len() as u64) as usize];
        let a = (((k + n - 1) * R_US) as i64 + 20_000 + rng.unif(-jitter, jitter)).max(last);
        last = a;
        v.extend((k..k + n).map(|f| (a, f * R_US)));
        k += n;
    }
    v
}

#[test]
fn g2_every_arrival_phase() {
    for off in (0..16_500).step_by(500) {
        let arr = (0..FRAMES).map(|k| ((k * R_US) as i64 + off + 1, k * R_US)).collect();
        assert_g2(&format!("phase {off}"), &arr, 0, R_US as i64);
    }
}

#[test]
fn g2_steady_jitter() {
    for seed in 1..=SEEDS {
        let mut rng = Rng::new(seed);
        let arr = steady(FRAMES, 8_000, &mut rng);
        assert_g2(&format!("seed {seed}"), &arr, rng.unif(0, R_US as i64 - 1), R_US as i64);
    }
}

#[test]
fn g2_bursts_of_2() {
    for seed in 1..=SEEDS {
        let mut rng = Rng::new(seed);
        let arr = bursty(&[2], 8_000, &mut rng);
        assert_g2(&format!("seed {seed}"), &arr, rng.unif(0, R_US as i64 - 1), R_US as i64);
    }
}

#[test]
fn g2_display_59_94hz() {
    for seed in 1..=SEEDS {
        let mut rng = Rng::new(seed);
        let arr = steady(FRAMES, 2_000, &mut rng);
        assert_g2(&format!("seed {seed}"), &arr, rng.unif(0, 16_682), 16_683);
    }
}

#[test]
fn g2_clock_drift_50ppm() {
    let n = 216_000; // 60 minutes
    for ppm in [-50.0, 50.0] {
        for seed in 1..=SEEDS {
            let mut rng = Rng::new(seed);
            // the phone's clock runs `ppm` fast or slow against the head unit's
            let arr: Arrivals = (0..n)
                .map(|k| (((k * R_US) as f64 * (1.0 - ppm * 1e-6)) as i64 + 20_000 + rng.unif(-2_000, 2_000), k * R_US))
                .collect();
            let arr: Arrivals = arr.iter().scan(i64::MIN, |l, &(a, p)| { *l = a.max(*l); Some((*l, p)) }).collect();
            for (b, (bad, _)) in simulate(&arr, rng.unif(0, R_US as i64 - 1), R_US as i64, 18_000).into_iter().enumerate() {
                let rate = bad as f64 / 18_000.0;
                assert!(rate < 0.005, "{ppm} ppm seed {seed} block {b}: {:.3}%", rate * 100.0);
            }
        }
    }
}

#[test]
fn g2_bursts_of_3() {
    for seed in 1..=SEEDS {
        let mut rng = Rng::new(seed);
        let arr = bursty(&[3], 8_000, &mut rng);
        assert_g2(&format!("seed {seed}"), &arr, rng.unif(0, R_US as i64 - 1), R_US as i64);
    }
}

#[test]
fn g2_30fps_jitter() {
    for seed in 1..=10 * SEEDS {
        let mut rng = Rng::new(seed);
        let arr = steady_step(9_000, 33_333, 8_000, &mut rng);
        assert_g2(&format!("seed {seed}"), &arr, rng.unif(0, R_US as i64 - 1), R_US as i64);
    }
}

/// Drift makes the queue grow; the pacer must trim back to the target depth (low latency) and
/// keep G2 while doing it. Returns (bad rate, average depth over the last 10 minutes).
fn drift_run(arr: &Arrivals, vper: i64) -> (f64, f64) {
    let t0 = Instant::now();
    let mut p = Pacer::new(R);
    let end = arr.last().unwrap().0;
    let (mut i, mut v, mut n) = (0, 3_000, 0u64);
    let (mut sum, mut cnt) = (0u64, 0u64);
    while v < end {
        while i < arr.len() && arr[i].0 < v {
            p.push(arr[i].1, (), us(t0, arr[i].0));
            i += 1;
        }
        if v > end - 600_000_000 {
            sum += p.depth() as u64;
            cnt += 1;
        }
        p.on_vblank(us(t0, v));
        n += 1;
        if n == WARMUP {
            p.take_stats();
        }
        v += vper;
    }
    let s = p.take_stats();
    ((s.repeats + s.drops) as f64 / arr.len() as f64, sum as f64 / cnt as f64)
}

#[test]
fn latency_returns_to_target_under_drift() {
    let n = 80_000; // 22 minutes
    for (what, ppm, vper) in [("+50 ppm", 50.0, 16_667), ("59.94 Hz", 0.0, 16_683), ("-50 ppm", -50.0, 16_667)] {
        for seed in 1..=5 {
            let mut rng = Rng::new(seed);
            let arr: Arrivals = (0..n)
                .map(|k| (((k * R_US) as f64 * (1.0 - ppm * 1e-6)) as i64 + 20_000 + rng.unif(-2_000, 2_000), k * R_US))
                .scan(i64::MIN, |l, (a, p)| { *l = a.max(*l); Some((*l, p)) })
                .collect();
            let (rate, depth) = drift_run(&arr, vper);
            eprintln!("{what} seed {seed}: bad {:.3}% avg depth {depth:.2}", rate * 100.0);
            assert!(rate < 0.005, "{what} seed {seed}: bad rate {:.3}%", rate * 100.0);
            assert!(depth <= (START_DEPTH + 1) as f64, "{what} seed {seed}: avg depth {depth:.2}");
        }
    }
}

// ---- unit tests ---------------------------------------------------------------------

fn pacer() -> (Pacer<u64>, Instant) {
    (Pacer::new(R), Instant::now())
}

fn vb(p: &mut Pacer<u64>, t: Instant, n: u64) -> Option<u64> {
    p.on_vblank(us(t, (n * R_US) as i64))
}

fn push_n(p: &mut Pacer<u64>, t: Instant, range: std::ops::Range<u64>) {
    for k in range {
        p.push(k * R_US, k, t);
    }
}

#[test]
fn frames_come_out_in_pts_order_one_per_vblank() {
    let (mut p, t) = pacer();
    push_n(&mut p, t, 0..4);
    let out: Vec<_> = (0..4).map(|n| vb(&mut p, t, n)).collect();
    assert_eq!(out, [Some(0), Some(1), Some(2), Some(3)]);
    assert_eq!(p.take_stats(), Stats { shown: 4, repeats: 0, drops: 0, idle: 0, late: 0 });
}

#[test]
fn a_lone_first_frame_waits_start_depth_vblanks() {
    assert_eq!(START_DEPTH, 2);
    let (mut p, t) = pacer();
    push_n(&mut p, t, 0..1);
    assert_eq!(vb(&mut p, t, 0), None);
    assert_eq!(p.take_stats(), Stats::default()); // buffering at the start is not a repeat
    assert_eq!(vb(&mut p, t, 1), Some(0)); // the prebuffer timeout: no second frame needed
}

/// A phone sends one frame on a screen change: on time after a still screen it shows at the next vblank, no
/// re-buffer (B-M3), and the vblanks it waited for are idle, not judder.
#[test]
fn lone_frame_after_a_still_screen_shows_at_the_next_vblank() {
    let (mut p, t) = pacer();
    push_n(&mut p, t, 0..2);
    assert_eq!(vb(&mut p, t, 0), Some(0));
    assert_eq!(vb(&mut p, t, 1), Some(1));
    for n in 2..20 {
        assert_eq!(vb(&mut p, t, n), None); // a still screen, under the resync gap
    }
    push_n(&mut p, t, 20..21); // one frame, on time
    assert_eq!(vb(&mut p, t, 20), Some(20), "the next vblank: no re-buffer for a sparse stream");
    assert_eq!(p.take_stats(), Stats { shown: 3, repeats: 0, drops: 0, idle: 18, late: 0 });
}

#[test]
fn thirty_fps_content_holds_two_vblanks_without_repeats() {
    let (mut p, t) = pacer();
    for k in 0..4u64 {
        p.push(k * 2 * R_US, k, t);
    }
    let out: Vec<_> = (0..7).map(|n| vb(&mut p, t, n)).collect();
    assert_eq!(out, [Some(0), None, Some(1), None, Some(2), None, Some(3)]);
    assert_eq!(p.take_stats(), Stats { shown: 4, repeats: 0, drops: 0, idle: 0, late: 0 });
}

#[test]
fn underrun_repeats_once_per_empty_vblank_then_rebuffers() {
    let (mut p, t) = pacer();
    push_n(&mut p, t, 0..2);
    assert_eq!(vb(&mut p, t, 0), Some(0));
    assert_eq!(vb(&mut p, t, 1), Some(1));
    assert_eq!(vb(&mut p, t, 2), None); // empty
    assert_eq!(vb(&mut p, t, 3), None); // empty again
    assert_eq!(p.take_stats(), Stats { shown: 2, repeats: 0, drops: 0, idle: 0, late: 0 }, "late or idle: not known yet");
    push_n(&mut p, t, 2..3); // frame 2 was due at vblank 2: both were repeats
    assert_eq!(p.take_stats(), Stats { shown: 0, repeats: 2, drops: 0, idle: 0, late: 1 });
    assert_eq!(vb(&mut p, t, 4), None); // one frame waits START_DEPTH vblanks to restart
    assert_eq!(p.take_stats().repeats, 1, "frame 2 came late: its wait is a repeat");
    push_n(&mut p, t, 3..4);
    assert_eq!(vb(&mut p, t, 5), Some(2));
    assert_eq!(vb(&mut p, t, 6), Some(3));
}

#[test]
fn overrun_beyond_max_depth_drops_the_oldest() {
    assert_eq!(MAX_DEPTH, 5);
    let (mut p, t) = pacer();
    push_n(&mut p, t, 0..6); // CAPACITY frames, no drop yet
    assert_eq!(p.take_stats().drops, 0);
    assert_eq!(vb(&mut p, t, 0), Some(1)); // frame 0 dropped to get back to MAX_DEPTH
    assert_eq!(p.take_stats(), Stats { shown: 1, repeats: 0, drops: 1, idle: 0, late: 0 });
    assert_eq!(vb(&mut p, t, 1), Some(2));
    assert_eq!(p.take_stats(), Stats { shown: 1, repeats: 0, drops: 0, idle: 0, late: 0 });
}

#[test]
fn full_queue_drops_the_oldest_on_push() {
    assert_eq!(CAPACITY, 6);
    let (mut p, t) = pacer();
    push_n(&mut p, t, 0..7);
    assert_eq!(p.take_stats().drops, 1);
    // frames 1..=6 are queued; the vblank trims the oldest again and shows 2
    assert_eq!(vb(&mut p, t, 0), Some(2));
    assert_eq!(p.take_stats(), Stats { shown: 1, repeats: 0, drops: 1, idle: 0, late: 0 });
}

fn assert_resyncs(new_pts: [u64; 2]) {
    let (mut p, t) = pacer();
    for k in 0..4u64 {
        // 30 fps, so the current frame has a hold pending; from pts 10 R, so a backwards resync
        // lands below the shown pts
        p.push((10 + k * 2) * R_US, k, t);
    }
    assert_eq!(vb(&mut p, t, 0), Some(0));
    p.take_stats();
    p.push(new_pts[0], 100, t);
    p.push(new_pts[1], 101, t);
    assert_eq!(p.take_stats().drops, 3); // the 3 queued old frames are flushed
    let out: Vec<_> = (1..=3).map(|n| vb(&mut p, t, n)).collect();
    assert_eq!(out[0], Some(100)); // flush also cleared the hold
    assert_eq!(out[1], Some(101));
    p.push(new_pts[1] + R_US, 102, t); // due at vblank 3, so that empty vblank was a repeat
    assert_eq!(p.take_stats().repeats, 1); // only the empty vblank after both
}

#[test]
fn backwards_pts_resyncs() {
    assert_resyncs([0, R_US]);
}

#[test]
fn forward_10s_jump_resyncs() {
    assert_resyncs([10_000_000, 10_000_000 + R_US]);
}

#[test]
fn reset_clears_everything_but_the_counters() {
    let (mut p, t) = pacer();
    push_n(&mut p, t, 0..4);
    assert_eq!(vb(&mut p, t, 0), Some(0));
    p.reset();
    assert_eq!(vb(&mut p, t, 1), None); // queue gone, and no repeat: nothing shown since reset
    assert_eq!(p.take_stats(), Stats { shown: 1, repeats: 0, drops: 0, idle: 0, late: 0 });
    push_n(&mut p, t, 0..2); // pts restarts without counting as a resync
    assert_eq!(vb(&mut p, t, 2), Some(0));
    assert_eq!(p.take_stats().drops, 0);
}

#[test]
fn duplicate_pts_is_dropped_not_flushed() {
    let (mut p, t) = pacer();
    push_n(&mut p, t, 0..2);
    p.push(R_US, 99, t);
    assert_eq!(p.depth(), 2);
    assert_eq!(p.take_stats().drops, 1);
    assert_eq!(vb(&mut p, t, 0), Some(0));
    assert_eq!(vb(&mut p, t, 1), Some(1));
    assert_eq!(vb(&mut p, t, 2), None);
}

#[test]
fn forward_jump_under_500ms_holds_at_most_4() {
    let (mut p, t) = pacer();
    p.push(0, 0, t);
    p.push(R_US, 1, t);
    p.push(R_US + 300_000, 2, t);
    p.push(2 * R_US + 300_000, 3, t);
    let out: Vec<_> = (0..7).map(|n| vb(&mut p, t, n)).collect();
    // frame 1 is on screen for vblanks 1..=4, then the stream plays one per vblank
    assert_eq!(out, [Some(0), Some(1), None, None, None, Some(2), Some(3)]);
    assert_eq!(p.take_stats().drops, 0);
}

#[test]
fn resync_threshold_is_500ms() {
    let (mut p, t) = pacer();
    p.push(0, 0, t);
    p.push(500_000, 1, t);
    assert_eq!((p.depth(), p.take_stats().drops), (2, 0));
    let (mut p, t) = pacer();
    p.push(0, 0, t);
    p.push(500_001, 1, t);
    assert_eq!((p.depth(), p.take_stats().drops), (1, 1));
}

#[test]
fn single_frame_after_resync_forward_shows_at_once() {
    let (mut p, t) = pacer();
    push_n(&mut p, t, 0..2);
    assert_eq!(vb(&mut p, t, 0), Some(0));
    assert_eq!(vb(&mut p, t, 1), Some(1));
    p.take_stats();
    p.push(10_000_000, 100, t);
    // 10 s on: the phone had nothing new before it, so it came on time, and plays at the next vblank (B-M3).
    assert_eq!(vb(&mut p, t, 2), Some(100));
    assert_eq!(p.take_stats(), Stats { shown: 1, repeats: 0, drops: 0, idle: 0, late: 0 });
    p.push(10_000_000 + R_US, 101, t);
    assert_eq!(vb(&mut p, t, 3), Some(101));
    // A pts that goes back is a new stream: it buffers again, START_DEPTH vblanks.
    p.push(0, 200, t);
    assert_eq!(vb(&mut p, t, 4), None);
    assert_eq!(vb(&mut p, t, 5), Some(200));
}

// ---- B-M3: late frames, in frames, and sparse streams --------------------------------------

/// An idle screen over Wi-Fi: about 11 fps with 0 to 10 ms of jitter. Each frame shows at the first vblank after it
/// arrives (no re-buffer), and almost none counts late: the jitter is under a vblank.
#[test]
fn sparse_11fps_with_jitter_shows_each_frame_at_the_next_vblank() {
    for seed in 1..=SEEDS {
        let mut rng = Rng::new(seed);
        let t0 = Instant::now();
        let mut p: Pacer<i64> = Pacer::new(R);
        let step = 90_909u64;
        let arr: Vec<(i64, u64)> = (0..2_000u64).map(|k| ((k * step) as i64 + 20_000 + rng.unif(0, 10_000), k * step)).collect();
        let (phase, mut i, mut v, mut worst) = (rng.unif(0, R_US as i64 - 1), 0, 0i64, 0i64);
        let end = arr.last().unwrap().0;
        v += phase;
        while v < end {
            while i < arr.len() && arr[i].0 < v {
                p.push(arr[i].1, arr[i].0, us(t0, arr[i].0));
                i += 1;
            }
            if let Some(arrived) = p.on_vblank(us(t0, v))
                && i > 10
            {
                worst = worst.max(v - arrived);
            }
            v += R_US as i64;
        }
        let s = p.take_stats();
        assert!(worst <= R_US as i64, "seed {seed}: a frame waited {worst} us after it arrived");
        assert!(s.late * 100 <= s.shown * 2, "seed {seed}: {} of {} frames late", s.late, s.shown);
        assert_eq!(s.drops, 0, "seed {seed}");
    }
}

/// The count is in frames: a 60 fps stream that stops arriving for 5 vblanks (more than its buffer holds) makes one
/// late frame, however many vblanks repeated; then it re-buffers and plays smoothly again.
#[test]
fn late_counts_frames_not_vblanks() {
    let (mut p, t) = pacer();
    push_n(&mut p, t, 0..3);
    let mut next = 3;
    for n in 0..30 {
        if !(10..15).contains(&n) {
            push_n(&mut p, t, next..next + 1);
            next += 1;
        }
        vb(&mut p, t, n);
    }
    let s = p.take_stats();
    assert_eq!((s.late, s.drops), (1, 0), "{s:?}");
    assert!(s.repeats >= 2, "{s:?}");
    for n in 30..110 {
        push_n(&mut p, t, next..next + 1);
        next += 1;
        vb(&mut p, t, n);
    }
    let s = p.take_stats();
    assert_eq!((s.repeats, s.late), (0, 0), "smooth after it: {s:?}");
}

#[test]
fn hold_rounds_to_nearest() {
    for (step, shown_at) in [(33_333, [0, 2]), (25_001, [0, 2]), (24_000, [0, 1]), (16_667, [0, 1])] {
        let (mut p, t) = pacer();
        p.push(0, 0, t);
        p.push(step, 1, t);
        let at: Vec<u64> = (0..3).filter(|&n| vb(&mut p, t, n).is_some()).collect();
        assert_eq!(at, shown_at, "step {step}");
    }
}

#[test]
fn reset_clears_hold() {
    let (mut p, t) = pacer();
    p.push(10 * R_US, 10, t);
    p.push(12 * R_US, 12, t);
    assert_eq!(vb(&mut p, t, 0), Some(10)); // frame 10 is held for a second vblank
    p.reset();
    push_n(&mut p, t, 0..2); // the new stream starts below the old shown pts
    let out: Vec<_> = (1..3).map(|n| vb(&mut p, t, n)).collect();
    assert_eq!(out, [Some(0), Some(1)]);
}

#[test]
fn reset_forgets_the_last_pts() {
    let (mut p, t) = pacer();
    push_n(&mut p, t, 0..1);
    p.reset();
    push_n(&mut p, t, 0..2); // the new stream's pts 0 is not a duplicate of the old one's
    assert_eq!((p.depth(), p.take_stats().drops), (2, 0));
}

#[test]
fn empty_queue_during_a_hold_is_not_an_underrun() {
    let (mut p, t) = pacer();
    p.push(0, 0, t);
    p.push(2 * R_US, 1, t);
    let out: Vec<_> = (0..4).map(|n| vb(&mut p, t, n)).collect();
    assert_eq!(out, [Some(0), None, Some(1), None]); // at 3 the queue is empty, but frame 1 is held for 2
    p.push(4 * R_US, 2, t);
    assert_eq!(vb(&mut p, t, 4), Some(2));
    assert_eq!(p.take_stats(), Stats { shown: 3, repeats: 0, drops: 0, idle: 0, late: 0 });
}

#[test]
fn huge_pts_does_not_panic() {
    let (mut p, t) = pacer();
    p.push(u64::MAX, 1, t);
    p.push(0, 2, t);
    p.push(R_US, 3, t);
    p.push(u64::MAX, 4, t);
    p.push(0, 5, t);
    p.push(R_US, 6, t);
    assert_eq!((0..3).find_map(|n| vb(&mut p, t, n)), Some(5));
}

/// A phone sends frames only when its screen changes: the vblanks in between are idle, not repeats.
#[test]
fn static_screen_is_idle_not_repeats() {
    let (mut p, t) = pacer();
    push_n(&mut p, t, 0..2);
    assert_eq!(vb(&mut p, t, 0), Some(0));
    assert_eq!(vb(&mut p, t, 1), Some(1));
    for n in 2..121 {
        assert_eq!(vb(&mut p, t, n), None); // 2 s with nothing new
    }
    push_n(&mut p, t, 121..124); // then something moves: a new run, 2 s on (a resync)
    let out: Vec<_> = (121..124).map(|n| vb(&mut p, t, n)).collect();
    assert_eq!(out, [Some(121), Some(122), Some(123)]);
    assert_eq!(p.take_stats(), Stats { shown: 5, repeats: 0, drops: 0, idle: 119, late: 0 });
    // A shorter pause, without a resync.
    for n in 124..144 {
        assert_eq!(vb(&mut p, t, n), None);
    }
    push_n(&mut p, t, 144..146);
    assert_eq!((144..146).map(|n| vb(&mut p, t, n)).collect::<Vec<_>>(), [Some(144), Some(145)]);
    assert_eq!(p.take_stats(), Stats { shown: 2, repeats: 0, drops: 0, idle: 20, late: 0 });
}

#[test]
fn take_stats_resets_counters() {
    let (mut p, t) = pacer();
    push_n(&mut p, t, 0..2);
    vb(&mut p, t, 0);
    vb(&mut p, t, 1);
    vb(&mut p, t, 2);
    push_n(&mut p, t, 2..3); // due at vblank 2: a repeat
    assert_eq!(p.take_stats(), Stats { shown: 2, repeats: 1, drops: 0, idle: 0, late: 1 });
    assert_eq!(p.take_stats(), Stats::default());
}

// ---- R10 latency catch-up: playing vblanks are counted in windows of 120 ------------------

/// Pushes the next 60 fps frame (`*next`) before each vblank in `vblanks`. Returns the vblanks
/// at which frames were dropped, once per drop; a repeat fails the test.
fn drops_at(p: &mut Pacer<u64>, t: Instant, next: &mut u64, vblanks: std::ops::Range<u64>) -> Vec<u64> {
    let mut at = Vec::new();
    for n in vblanks {
        push_n(p, t, *next..*next + 1);
        *next += 1;
        vb(p, t, n);
        let s = p.take_stats();
        assert_eq!(s.repeats, 0, "vblank {n}");
        at.extend(std::iter::repeat_n(n, s.drops as usize));
    }
    at
}

#[test]
fn catch_up_drops_one_frame_per_window_until_back_at_start_depth() {
    let (mut p, t) = pacer();
    push_n(&mut p, t, 0..3);
    let mut next = 3;
    // play starts at vblank 0, so windows end at 120, 240, ...; depth before them is 4, 3, 2
    assert_eq!(drops_at(&mut p, t, &mut next, 0..600), [120, 240]);
}

#[test]
fn catch_up_window_restarts_after_resync_and_reset() {
    for reset in [false, true] {
        let (mut p, t) = pacer();
        push_n(&mut p, t, 0..3);
        let mut next = 3;
        assert!(drops_at(&mut p, t, &mut next, 0..100).is_empty()); // 99 vblanks into a window at depth 4
        if reset {
            p.reset();
        }
        next = 1_000; // a 16 s jump: a resync, unless reset came first
        push_n(&mut p, t, next..next + 3);
        next += 3;
        p.take_stats(); // the resync flush
        // play restarts at vblank 100, so its windows end at 220 and 340, not 120
        assert_eq!(drops_at(&mut p, t, &mut next, 100..400), [220, 340], "reset {reset}");
    }
}

#[test]
fn resync_and_reset_cancel_a_pending_catch_up_drop() {
    for reset in [false, true] {
        let (mut p, t) = pacer();
        push_n(&mut p, t, 0..3);
        let mut next = 3;
        assert!(drops_at(&mut p, t, &mut next, 0..117).is_empty());
        next += 1; // a missing pts: frame 119 is held for vblanks 119 and 120
        // the window ends at 120 inside that hold, so its drop waits for the next frame shown
        assert!(drops_at(&mut p, t, &mut next, 117..121).is_empty());
        if reset {
            p.reset();
        }
        push_n(&mut p, t, 1_000..1_003);
        p.take_stats(); // the resync flush
        assert_eq!(vb(&mut p, t, 121), Some(1_000), "reset {reset}");
        assert_eq!(p.take_stats(), Stats { shown: 1, repeats: 0, drops: 0, idle: 0, late: 0 }, "reset {reset}");
    }
}

/// Bursts of 2 every other vblank with one frame of slack: depth before a vblank alternates 3 and
/// 2, so the minimum is START_DEPTH and catch-up never drops, whichever depth a window ends on.
#[test]
fn bursts_of_2_with_one_frame_of_slack_never_trigger_catch_up() {
    // (frames queued before vblank 0, parity of the burst vblanks): windows end on depth 3, then 2
    for (first, burst) in [(1, 0), (2, 1)] {
        let (mut p, t) = pacer();
        push_n(&mut p, t, 0..first);
        let mut next = first;
        for n in 0..600 {
            if n % 2 == burst {
                push_n(&mut p, t, next..next + 2);
                next += 2;
            }
            vb(&mut p, t, n);
        }
        assert_eq!(p.take_stats(), Stats { shown: 600, repeats: 0, drops: 0, idle: 0, late: 0 }, "burst parity {burst}");
    }
}

// M6 Task 17: local video's clock pacer (R151). The clock is the audio's (or a wall clock), in µs on the file's
// timeline; at each vblank the newest frame due by it goes on screen.

use oneauto::video::clock_pacer::{ClockPacer, LEAD_US};

/// 30 fps pts.
fn f30(k: u64) -> u64 {
    k * 33_333
}

#[test]
fn pacer_picks_newest_due() {
    let mut p = ClockPacer::new();
    for k in 0..4 {
        p.push(f30(k), k);
    }
    assert!(!p.wants(), "four queued: full");
    assert_eq!(p.on_vblank(Some(70_000)), Some(2), "the newest due: 66,666 µs, not the two before it");
    assert_eq!(p.on_vblank(Some(70_000)), None, "nothing new is due: the frame stays up");
    assert_eq!(p.on_vblank(Some(f30(3) - LEAD_US)), Some(3), "due within the lead");
    let s = p.take_stats();
    assert_eq!((s.shown, s.drops), (2, 2));
}

#[test]
fn pacer_drops_late_counts() {
    let mut p = ClockPacer::new();
    p.push(f30(5), 5);
    p.push(f30(1), 1); // out of order: queued by pts
    p.push(f30(3), 3);
    assert_eq!(p.on_vblank(Some(f30(4))), Some(3));
    assert_eq!(p.on_vblank(Some(f30(9))), Some(5));
    for k in 6..11 {
        p.push(f30(k), k); // a fifth while four wait: the oldest goes
    }
    assert_eq!(p.take_stats().drops, 2, "frame 1, late, and frame 6, pushed out");
    assert_eq!(p.on_vblank(Some(f30(7))), Some(7));
}

#[test]
fn pacer_repeats_when_none_due() {
    let mut p = ClockPacer::new();
    p.push(0, 0);
    p.push(f30(1), 1);
    assert_eq!(p.on_vblank(Some(0)), Some(0));
    assert_eq!(p.on_vblank(Some(16_667)), None, "frame 1 not due yet: a hold");
    assert_eq!(p.take_stats().repeats, 0, "a hold is no repeat");
    assert_eq!(p.on_vblank(Some(f30(1))), Some(1));
    assert_eq!(p.on_vblank(Some(f30(2))), None, "nothing decoded: the last frame again");
    assert_eq!(p.on_vblank(Some(f30(2) + 16_667)), None);
    assert_eq!(p.take_stats().repeats, 2, "each vblank the decoder was late for");
    p.push(f30(3), 3);
    assert_eq!(p.on_vblank(Some(f30(3))), Some(3));
    assert_eq!(p.take_stats().late, 1, "B-M3: the frame that came late, once");
    p.reset();
    assert_eq!(p.on_vblank(Some(f30(3))), None);
    assert_eq!(p.take_stats().repeats, 0, "after a reset nothing was shown: waiting, not repeating");
}

#[test]
fn pacer_holds_without_clock() {
    let mut p = ClockPacer::new();
    p.push(0, 0);
    p.push(f30(1), 1);
    for _ in 0..10 {
        assert_eq!(p.on_vblank(None), None, "no clock yet (nothing playing): hold");
    }
    let s = p.take_stats();
    assert_eq!((s.shown, s.drops, s.repeats), (0, 0, 0));
    assert_eq!(p.on_vblank(Some(0)), Some(0), "kept for the clock");
}

/// 24 fps on 60 Hz: each frame up for 3 then 2 vblanks (3:2), none dropped.
#[test]
fn pacer_24p_cadence() {
    let mut p = ClockPacer::new();
    let (mut next, mut shown_at) = (0u64, Vec::new());
    for v in 0..600u64 {
        while p.wants() {
            p.push(next * 41_667, next);
            next += 1;
        }
        if p.on_vblank(Some(v * 16_667)).is_some() {
            shown_at.push(v);
        }
    }
    let gaps: Vec<u64> = shown_at.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(gaps.iter().all(|&g| g == 2 || g == 3), "{gaps:?}");
    assert!(gaps.windows(2).all(|w| w[0] != w[1]), "alternating: {gaps:?}");
    assert_eq!(p.take_stats().drops, 0);
}

/// R151: a banner when more than 10 % of frames drop over 5 s of playing; once, until the pacer is made anew.
#[test]
fn pacer_too_heavy_after_10_percent_over_5s() {
    // 30 fps whose every `late`th frame is decoded late, with the next one: it is dropped.
    let run = |late: u64, secs: u64| {
        let (mut p, mut next, mut raised_at) = (ClockPacer::new(), 0u64, None);
        for v in 0..secs * 60 {
            let clock = v * 16_667;
            while next * 33_333 <= clock + LEAD_US {
                if next % late == late - 1 && (next + 1) * 33_333 > clock + LEAD_US {
                    break; // late: it comes with the next frame
                }
                p.push(next * 33_333, next);
                next += 1;
            }
            p.on_vblank(Some(clock));
            if p.too_heavy() && raised_at.is_none() {
                raised_at = Some(clock);
            }
        }
        (p, raised_at)
    };
    let (p, at) = run(5, 7);
    let at = at.expect("20 % dropped: the banner");
    assert!((5_000_000..6_000_000).contains(&at), "raised at {at} µs");
    assert!(p.too_heavy(), "and kept");
    let (mut p, at) = run(20, 12);
    assert_eq!(at, None, "5 % dropped: no banner");
    p.reset();
    assert!(!p.too_heavy());
}
