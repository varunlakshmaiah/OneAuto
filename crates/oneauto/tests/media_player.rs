// SPDX-License-Identifier: GPL-3.0-or-later
//! M6 Task 10: the queue, the player state machine, resume (R157) and the bad-file list (R148). Pure: no
//! GStreamer, no device; files only in a temp directory.

use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use oneauto::media::pipeline::PipeEvent;
use oneauto::media::player::{Cmd, Effect, Player, State};
use oneauto::media::queue::{Prev, QItem, Queue, Repeat};
use oneauto::media::resume::{BadFiles, Resume, clear_crash_marker, load_resume, save_resume, take_crash_marker, write_crash_marker};

fn item(name: &str) -> QItem {
    QItem { source: "internal".into(), rel: PathBuf::from(format!("Album/{name}.flac")) }
}

fn items(n: usize) -> Vec<QItem> {
    (0..n).map(|i| item(&format!("{i:02}"))).collect()
}

fn names(q: &Queue) -> Vec<String> {
    q.in_order().map(|i| i.rel.file_stem().unwrap().to_string_lossy().into_owned()).collect()
}

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("oneauto-media-player-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Every item a run of auto advances visits, from the start.
fn auto_run(q: &mut Queue, bad: &BadFiles, max: usize) -> Vec<QItem> {
    let mut seen = vec![q.current().unwrap().clone()];
    while seen.len() < max {
        match q.advance(true, bad) {
            Some(i) => seen.push(i.clone()),
            None => break,
        }
    }
    seen
}

#[test]
fn queue_order_and_repeat_modes() {
    let none = BadFiles::default();
    let mut q = Queue::new(items(3), 1, 7);
    assert_eq!(q.current(), Some(&item("01")));
    assert_eq!(auto_run(&mut q, &none, 10), [item("01"), item("02")], "Off: to the end, then nothing");
    assert_eq!(q.current(), Some(&item("02")), "the end leaves the last one current");

    let mut q = Queue::new(items(3), 1, 7);
    q.set_repeat(Repeat::All);
    assert_eq!(auto_run(&mut q, &none, 5), [item("01"), item("02"), item("00"), item("01"), item("02")], "All wraps");

    let mut q = Queue::new(items(3), 1, 7);
    q.set_repeat(Repeat::One);
    assert_eq!(auto_run(&mut q, &none, 3), vec![item("01"); 3], "One repeats on its own");
    assert_eq!(q.advance(false, &none), Some(&item("02")), "a manual next still moves on");
    assert_eq!(q.advance(false, &none), Some(&item("00")), "and wraps");

    assert_eq!(Queue::new(vec![], 0, 1).current(), None);
    assert_eq!(Queue::new(items(2), 9, 1).current(), Some(&item("00")), "a start past the end is the first");
    let mut q = Queue::new(items(3), 0, 1);
    q.jump(2);
    assert_eq!(q.current(), Some(&item("02")));
    q.jump(3);
    assert_eq!(q.current(), Some(&item("02")), "a jump past the end is ignored");
}

#[test]
fn shuffle_is_a_permutation_and_keeps_current() {
    let mut q = Queue::new(items(20), 7, 42);
    q.set_shuffle(true);
    assert!(q.shuffle());
    assert_eq!(q.current(), Some(&item("07")), "the playing item stays current");
    assert_eq!(q.pos(), 0, "and comes first in the shuffled order");
    let mut order = names(&q);
    assert_ne!(order, names(&Queue::new(items(20), 0, 42)), "shuffled");
    order.sort();
    assert_eq!(order, names(&Queue::new(items(20), 0, 42)), "a permutation");
    let mut other = Queue::new(items(20), 7, 43);
    other.set_shuffle(true);
    assert_ne!(names(&q), names(&other), "the seed decides the order");
    q.advance(false, &BadFiles::default());
    let now = q.current().cloned();
    q.set_shuffle(false);
    assert_eq!(q.current().cloned(), now, "unshuffling keeps the current item");
    assert_eq!(names(&q), names(&Queue::new(items(20), 0, 42)), "in folder order again");
}

#[test]
fn prev_restarts_after_3s() {
    let mut q = Queue::new(items(3), 1, 1);
    assert_eq!(q.prev(3001), Prev::Restart);
    assert_eq!(q.current(), Some(&item("01")));
    assert_eq!(q.prev(3000), Prev::Previous);
    assert_eq!(q.current(), Some(&item("00")));
    assert_eq!(q.prev(0), Prev::Restart, "the first item has nothing before it");
    q.set_repeat(Repeat::All);
    assert_eq!(q.prev(0), Prev::Previous);
    assert_eq!(q.current(), Some(&item("02")), "Repeat All wraps back");

    // Through the player: a restart is a seek, a previous item is a new open.
    let mut p = Player::new(BadFiles::default(), 1);
    p.on_cmd(Cmd::PlayItems(items(3), 1));
    p.on_tick(Instant::now(), 5_000);
    assert_eq!(p.on_cmd(Cmd::Prev), [Effect::Seek(0), Effect::Save]);
    p.on_tick(Instant::now(), 1_000);
    let e = p.on_cmd(Cmd::Prev);
    assert!(e.contains(&Effect::Open { item: item("00"), start_ms: 0 }), "{e:?}");
}

#[test]
fn auto_advance_skips_bad() {
    let mut bad = BadFiles::default();
    bad.add(&item("01"));
    bad.add(&item("02"));
    let mut q = Queue::new(items(4), 0, 1);
    assert_eq!(auto_run(&mut q, &bad, 10), [item("00"), item("03")]);
    let mut q = Queue::new(items(3), 0, 1);
    q.set_repeat(Repeat::All);
    assert_eq!(auto_run(&mut q, &bad, 4), vec![item("00"); 4], "Repeat All over bad files comes back to the good one");
    let mut all = BadFiles::default();
    items(3).iter().for_each(|i| all.add(i));
    let mut q = Queue::new(items(3), 0, 1);
    q.set_repeat(Repeat::All);
    assert_eq!(q.advance(true, &all), None, "nothing good: no endless loop");
    let mut q = Queue::new(items(3), 0, 1);
    assert_eq!(q.advance(false, &bad), Some(&item("01")), "a manual next is not an automatic advance");

    // The player at the end of a track goes past them too.
    let mut p = Player::new(bad, 1);
    p.on_cmd(Cmd::PlayItems(items(4), 0));
    let e = p.on_event(&PipeEvent::Eos);
    assert!(e.contains(&Effect::Open { item: item("03"), start_ms: 0 }), "{e:?}");
}

#[test]
fn tap_plays_bad_file_anyway() {
    let mut bad = BadFiles::default();
    bad.add(&item("01"));
    let mut p = Player::new(bad, 1);
    let e = p.on_cmd(Cmd::PlayItems(items(3), 1));
    assert!(e.contains(&Effect::Open { item: item("01"), start_ms: 0 }), "{e:?}");
    assert_eq!(p.state(), State::Playing);
    let e = p.on_cmd(Cmd::Jump(0));
    assert!(e.contains(&Effect::Open { item: item("00"), start_ms: 0 }), "{e:?}");
    let e = p.on_cmd(Cmd::Jump(1));
    assert!(e.contains(&Effect::Open { item: item("01"), start_ms: 0 }), "a jump is a tap too: {e:?}");
    assert!(p.bad().has(&item("01")), "it stays marked");
}

#[test]
fn save_every_10s_and_on_events() {
    let mut p = Player::new(BadFiles::default(), 1);
    assert!(p.on_cmd(Cmd::PlayItems(items(3), 0)).contains(&Effect::Save), "a track change saves");
    let t0 = Instant::now();
    let saves = |p: &mut Player, at: u64| p.on_tick(t0 + Duration::from_secs(at), at * 1000).iter().filter(|e| **e == Effect::Save).count();
    let got: Vec<usize> = [0, 5, 9, 10, 15, 19, 20].into_iter().map(|s| saves(&mut p, s)).collect();
    assert_eq!(got, [0, 0, 0, 1, 0, 0, 1], "every 10 s while playing");
    assert_eq!(p.position_ms(), 20_000);
    assert_eq!(p.on_cmd(Cmd::Toggle), [Effect::Pause, Effect::Save], "a pause saves");
    assert_eq!(p.state(), State::Paused);
    assert_eq!(saves(&mut p, 40), 0, "nothing while paused");
    assert_eq!(p.on_cmd(Cmd::Toggle), [Effect::Play]);
    assert_eq!(p.on_cmd(Cmd::Seek(60_000)), [Effect::Seek(60_000), Effect::Save], "a seek saves");
    assert_eq!(p.position_ms(), 60_000);
    p.on_event(&PipeEvent::Duration(90_000));
    assert_eq!(p.on_cmd(Cmd::SeekBy(-70_000)), [Effect::Seek(0), Effect::Save], "not before the start");
    assert_eq!(p.on_cmd(Cmd::SeekBy(100_000)), [Effect::Seek(90_000), Effect::Save], "nor past the end");
    assert!(p.on_cmd(Cmd::Shuffle(true)).contains(&Effect::Save));
    assert!(p.on_cmd(Cmd::Repeat(Repeat::All)).contains(&Effect::Save));
    assert!(p.on_cmd(Cmd::Stop).contains(&Effect::Save), "a stop saves");
    assert_eq!(p.state(), State::Stopped);
}

#[test]
fn resume_roundtrip_and_bad_toml_defaults() {
    let d = tmp("resume");
    let path = d.join("media/resume.toml");
    assert_eq!(load_resume(&path), Resume::default(), "no file");
    let mut p = Player::new(BadFiles::default(), 9);
    p.on_cmd(Cmd::PlayItems(items(5), 2));
    p.on_cmd(Cmd::Shuffle(true));
    p.on_cmd(Cmd::Repeat(Repeat::One));
    p.on_tick(Instant::now(), 61_000);
    let r = Resume { local: true, ..p.to_resume() };
    save_resume(&path, &r).unwrap();
    let back = load_resume(&path);
    assert_eq!(back, r);
    assert!(back.local && back.shuffle && back.repeat == Repeat::One && back.position_ms == 61_000);
    let mut again = Player::from_resume(back, BadFiles::default(), 9);
    assert_eq!(again.queue().current(), Some(&item("02")));
    assert_eq!(names(again.queue()), names(p.queue()), "the same shuffled order");
    assert_eq!(again.resume_play(), [Effect::Mark(item("02")), Effect::Open { item: item("02"), start_ms: 61_000 }, Effect::Play]);

    // Names a file system allows but a line or TOML would break: a newline, a tab, a percent, bytes not UTF-8.
    let odd = [b"a\nb.mp3".to_vec(), b"tab\there%41.mp3".to_vec(), b"caf\xe9.mp3".to_vec(), "日本.flac".as_bytes().to_vec()];
    let odd: Vec<QItem> = odd.iter().map(|b| QItem { source: "usb-1234".into(), rel: PathBuf::from(std::ffi::OsStr::from_bytes(b)) }).collect();
    let r = Resume { items: odd.clone(), order: (0..odd.len()).collect(), ..Resume::default() };
    save_resume(&path, &r).unwrap();
    assert_eq!(load_resume(&path).items, odd);

    for text in ["not toml at all [", "items = 3", "index = \"x\"", "position_ms = -5"] {
        std::fs::write(&path, text).unwrap();
        assert_eq!(load_resume(&path), Resume::default(), "{text}");
    }
    // Inconsistent but parseable: repaired, not trusted.
    std::fs::write(&path, "index = 7\norder = [0, 0]\nshuffle = true\n[[items]]\nsource = \"internal\"\nrel = \"a.mp3\"\n[[items]]\nsource = \"internal\"\nrel = \"b.mp3\"\n").unwrap();
    let r = load_resume(&path);
    assert_eq!((r.index, r.order.clone(), r.shuffle), (0, vec![0, 1], false), "{r:?}");
    // A path out of its source is dropped.
    std::fs::write(&path, "[[items]]\nsource = \"internal\"\nrel = \"../../etc/passwd\"\n[[items]]\nsource = \"internal\"\nrel = \"/etc/passwd\"\n").unwrap();
    assert_eq!(load_resume(&path), Resume::default());
    std::fs::create_dir_all(d.join("dir.toml")).unwrap();
    assert_eq!(load_resume(&d.join("dir.toml")), Resume::default(), "not a regular file");
}

#[test]
fn resume_skips_bad_file() {
    let mut bad = BadFiles::default();
    bad.add(&item("01"));
    let r = Resume { local: true, items: items(3), order: vec![0, 1, 2], index: 1, position_ms: 30_000, ..Resume::default() };
    let mut p = Player::from_resume(r.clone(), bad.clone(), 1);
    let e = p.resume_play();
    assert_eq!(e, [Effect::Mark(item("02")), Effect::Open { item: item("02"), start_ms: 0 }, Effect::Play], "the next good one, from its start");
    // Repeat One does not hold resume on a bad file.
    let mut p = Player::from_resume(Resume { repeat: Repeat::One, ..r.clone() }, bad.clone(), 1);
    assert!(p.resume_play().contains(&Effect::Open { item: item("02"), start_ms: 0 }));
    bad.add(&item("02"));
    let mut p = Player::from_resume(r, bad, 1);
    assert_eq!(p.resume_play(), [], "nothing good after it: no resume");
    assert_eq!(p.state(), State::Stopped);
}

#[test]
fn crash_marker_marks_file_bad() {
    let run = tmp("marker");
    let media = run.join("data/media");
    assert_eq!(take_crash_marker(&run), None, "no marker: a clean last run");
    let odd = QItem { source: "usb-ab12".into(), rel: PathBuf::from("Live\nAlbum/01 %.mp3") };
    write_crash_marker(&run, &odd).unwrap();
    // Start-up: the last OneAuto died while decoding it.
    let mut bad = BadFiles::load(&media.join("bad.txt"));
    let crashed = take_crash_marker(&run).expect("the marker");
    assert_eq!(crashed, odd);
    bad.add(&crashed);
    std::fs::create_dir_all(&media).unwrap();
    bad.save(&media.join("bad.txt")).unwrap();
    assert!(!run.join("media-playing").exists(), "the marker is taken");
    assert_eq!(take_crash_marker(&run), None);
    assert!(BadFiles::load(&media.join("bad.txt")).has(&odd), "saved");
    write_crash_marker(&run, &item("00")).unwrap();
    clear_crash_marker(&run);
    assert_eq!(take_crash_marker(&run), None, "a clean close clears it");
    clear_crash_marker(&run); // nothing to clear: no error
    std::fs::write(run.join("media-playing"), b"garbage without a tab").unwrap();
    assert_eq!(take_crash_marker(&run), None);
    assert!(!run.join("media-playing").exists(), "a marker that does not parse is removed too");
}

#[test]
fn bad_files_capped_200_oldest_dropped() {
    let d = tmp("bad");
    let path = d.join("bad.txt");
    let mut bad = BadFiles::default();
    let many = items(250);
    many.iter().for_each(|i| bad.add(i));
    bad.add(&many[249]); // again: no duplicate
    bad.save(&path).unwrap();
    let back = BadFiles::load(&path);
    assert!(!back.has(&many[49]) && back.has(&many[50]) && back.has(&many[249]));
    assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 200);
    assert!(!BadFiles::load(&d.join("none.txt")).has(&many[0]));
}

#[test]
fn marker_written_before_open_cleared_on_close() {
    let mut p = Player::new(BadFiles::default(), 1);
    let e = p.on_cmd(Cmd::PlayItems(items(3), 0));
    assert_eq!(e, [Effect::Mark(item("00")), Effect::Open { item: item("00"), start_ms: 0 }, Effect::Play, Effect::Save]);
    let e = p.on_cmd(Cmd::Next);
    assert_eq!(e, [Effect::Close, Effect::Unmark, Effect::Mark(item("01")), Effect::Open { item: item("01"), start_ms: 0 }, Effect::Play, Effect::Save]);
    assert_eq!(p.on_cmd(Cmd::Stop), [Effect::Close, Effect::Unmark, Effect::Save]);
    assert_eq!(p.on_cmd(Cmd::Stop), [Effect::Save], "nothing open: nothing to close");
    // The end of the queue closes cleanly; the next play starts from the top.
    p.on_cmd(Cmd::Jump(2));
    assert_eq!(p.on_event(&PipeEvent::Eos), [Effect::Close, Effect::Unmark, Effect::Save]);
    assert_eq!(p.state(), State::Stopped);
    assert_eq!(p.on_event(&PipeEvent::Eos), [], "a late end after the stop is ignored");
    assert_eq!(p.on_cmd(Cmd::Toggle), [Effect::Mark(item("00")), Effect::Open { item: item("00"), start_ms: 0 }, Effect::Play]);
}

/// A file that fails to open is skipped like a finished one; a queue where every file fails stops once round.
#[test]
fn errors_skip_and_stop_after_one_round() {
    let mut p = Player::new(BadFiles::default(), 1);
    p.on_cmd(Cmd::PlayItems(items(3), 0));
    p.on_cmd(Cmd::Repeat(Repeat::All));
    let err = PipeEvent::Error("no decoder".into());
    assert!(p.on_event(&err).contains(&Effect::Open { item: item("01"), start_ms: 0 }));
    assert!(p.on_event(&err).contains(&Effect::Open { item: item("02"), start_ms: 0 }));
    assert_eq!(p.on_event(&err), [Effect::Close, Effect::Unmark, Effect::Save], "all three failed: stop, not loop");
    assert_eq!(p.state(), State::Stopped);
    p.on_cmd(Cmd::Toggle);
    p.on_event(&err);
    p.on_event(&PipeEvent::Format { codec: "FLAC".into(), native_rate: 44_100, bits: 16, channels: 2, out_rate: 44_100 });
    assert!(p.on_event(&err).contains(&Effect::Open { item: item("02"), start_ms: 0 }), "a file that opened resets the count");
}

#[test]
fn video_positions_capped_200() {
    let mut r = Resume::default();
    let v = items(205);
    v.iter().enumerate().for_each(|(i, it)| r.set_video(it, 1000 * i as u64));
    assert_eq!(r.videos.len(), 200);
    assert_eq!(r.video(&v[4]), None, "the oldest dropped");
    assert_eq!(r.video(&v[5]), Some(5000));
    r.set_video(&v[5], 99);
    assert_eq!((r.videos.len(), r.video(&v[5])), (200, Some(99)), "updated in place, now the newest");
    assert_eq!(r.videos.last().map(|p| p.item.clone()), Some(v[5].clone()));
    let d = tmp("videos");
    save_resume(&d.join("r.toml"), &r).unwrap();
    assert_eq!(load_resume(&d.join("r.toml")).videos, r.videos);
    // A file with more than the cap keeps the newest 200.
    let mut big = r.clone();
    big.videos.extend(items(300).into_iter().map(|item| oneauto::media::resume::VideoPos { item, ms: 1 }));
    save_resume(&d.join("big.toml"), &big).unwrap();
    assert_eq!(load_resume(&d.join("big.toml")).videos.len(), 200);
}

/// R148: resume.toml, bad.txt and the marker sit on the data partition and /run, which a bad write can garble: never a panic.
#[test]
fn resume_random_toml_never_panics() {
    let d = tmp("random");
    let mut seed = 0x1234_5678_9abc_def0u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let pieces = ["[[items]]\n", "source = \"internal\"\n", "rel = \"%", "%zz", "a.mp3\"\n", "order = [", "9, ", "18446744073709551615", "]\n", "index = ", "-1\n", "[[videos]]\n", "ms = 5\n", "repeat = \"One\"\n", "\t", "\u{0}", "\n"];
    for i in 0..3000 {
        let bytes: Vec<u8> = if i % 2 == 0 {
            (0..next() % 300).map(|_| next() as u8).collect()
        } else {
            (0..next() % 30).flat_map(|_| pieces[next() as usize % pieces.len()].bytes()).collect()
        };
        let p = d.join("x.toml");
        std::fs::write(&p, &bytes).unwrap();
        let r = load_resume(&p);
        let mut player = Player::from_resume(r, BadFiles::load(&p), next());
        player.resume_play();
        std::fs::write(d.join("media-playing"), &bytes).unwrap();
        take_crash_marker(&d);
    }
    assert!(Path::new(&d).exists());
}

// M6 Task 18: seek, a video's own position (R157) and its tracks.

use oneauto::media::pipeline::{TrackInfo, track_label};
use oneauto::media::player::keep_video_position;

fn video(name: &str) -> QItem {
    QItem { source: "usb-1".into(), rel: PathBuf::from(format!("Films/{name}.mkv")) }
}

#[test]
fn seek_by_10s_clamped() {
    let mut p = Player::new(BadFiles::default(), 1);
    p.on_cmd(Cmd::PlayItems(vec![video("a")], 0));
    p.on_event(&PipeEvent::Duration(95_000));
    p.on_tick(Instant::now(), 4_000);
    assert_eq!(p.on_cmd(Cmd::SeekBy(-10_000)), [Effect::Seek(0), Effect::Save], "−10 s at 4 s: the start");
    assert_eq!(p.on_cmd(Cmd::SeekBy(10_000)), [Effect::Seek(10_000), Effect::Save]);
    p.on_cmd(Cmd::Seek(90_000));
    assert_eq!(p.on_cmd(Cmd::SeekBy(10_000)), [Effect::Seek(95_000), Effect::Save], "+10 s near the end: the end");
}

/// R157: a video starts where it stopped when that is past its first 10 s and before its last 30 s; otherwise from
/// the start. Music never does.
#[test]
fn video_resume_rule() {
    assert!(!keep_video_position(9_999, Some(600_000)), "under 10 s");
    assert!(keep_video_position(10_001, Some(600_000)));
    assert!(keep_video_position(569_999, Some(600_000)));
    assert!(!keep_video_position(570_000, Some(600_000)), "within the last 30 s");
    assert!(keep_video_position(3_600_000, None), "length unknown: kept");
    assert!(!keep_video_position(5_000, None));

    let mut p = Player::new(BadFiles::default(), 1);
    let (a, b) = (video("a"), video("b"));
    p.on_cmd(Cmd::PlayItems(vec![a.clone(), b.clone()], 0));
    p.on_event(&PipeEvent::Duration(600_000));
    let t0 = Instant::now();
    p.on_tick(t0, 0);
    p.on_tick(t0 + Duration::from_secs(10), 125_000);
    assert_eq!(p.to_resume().video(&a), Some(125_000), "noted at the 10 s save");
    p.on_cmd(Cmd::Next); // b
    p.on_event(&PipeEvent::Duration(60_000));
    p.on_tick(t0, 50_000);
    assert!(p.on_cmd(Cmd::Prev).contains(&Effect::Seek(0)), "> 3 s in: restart b");
    p.on_tick(t0, 2_000);
    let open = p.on_cmd(Cmd::Prev); // a again
    assert!(open.contains(&Effect::Open { item: a.clone(), start_ms: 125_000 }), "a where it stopped: {open:?}");
    assert_eq!(p.to_resume().video(&b), None, "b at 2 s: from the start next time");
    p.on_event(&PipeEvent::Duration(600_000));
    p.on_tick(t0, 590_000);
    p.on_event(&PipeEvent::Eos);
    assert_eq!(p.to_resume().video(&a), None, "watched to the end: from the start next time");

    let song = item("01");
    let mut p = Player::new(BadFiles::default(), 1);
    p.on_cmd(Cmd::PlayItems(vec![song.clone()], 0));
    p.on_event(&PipeEvent::Duration(600_000));
    p.on_tick(t0, 0);
    p.on_tick(t0 + Duration::from_secs(10), 100_000);
    p.on_cmd(Cmd::Stop);
    assert_eq!(p.to_resume().video(&song), None, "music has no per-file position");
}

#[test]
fn start_over_offered_5s() {
    let mut r = Resume::default();
    r.set_video(&video("a"), 300_000);
    let mut p = Player::from_resume(r, BadFiles::default(), 1);
    p.on_cmd(Cmd::PlayItems(vec![video("a")], 0));
    let t0 = Instant::now();
    assert!(p.start_over(t0), "from the open");
    p.on_tick(t0, 300_000);
    assert!(p.start_over(t0 + Duration::from_millis(4_900)));
    assert!(!p.start_over(t0 + Duration::from_millis(5_100)), "5 s after it started");
    p.on_cmd(Cmd::Stop);
    p.on_cmd(Cmd::PlayItems(vec![video("a")], 0));
    assert!(p.start_over(t0), "again at the next open where it stopped");
    assert_eq!(p.on_cmd(Cmd::Seek(0)), [Effect::Seek(0), Effect::Save], "Start over is a seek to 0");
    assert!(!p.start_over(t0), "and then gone");
    p.on_cmd(Cmd::PlayItems(vec![video("b")], 0));
    assert!(!p.start_over(t0), "a video opened from its start");
}

/// Task 18: a track switch reopens at the position with the new track; a new file starts on its default.
#[test]
fn track_choice_effects() {
    let mut p = Player::new(BadFiles::default(), 1);
    assert_eq!(p.on_cmd(Cmd::AudioTrack(1)), [], "nothing open");
    p.on_cmd(Cmd::PlayItems(vec![video("a"), video("b")], 0));
    assert_eq!(p.audio_track(), None, "the file's default");
    p.on_event(&PipeEvent::Tracks(vec![TrackInfo::default(), TrackInfo::default()], 0));
    assert_eq!(p.audio_track(), Some(0), "what the pipeline chose");
    p.on_tick(Instant::now(), 42_000);
    assert_eq!(p.on_cmd(Cmd::AudioTrack(1)), [Effect::Reopen { start_ms: 42_000 }]);
    assert_eq!(p.audio_track(), Some(1));
    assert_eq!(p.on_cmd(Cmd::Subtitle(Some(2))), [Effect::Subtitle(Some(2))]);
    assert_eq!(p.subtitle(), Some(2));
    p.on_cmd(Cmd::Next);
    assert_eq!((p.audio_track(), p.subtitle()), (None, None), "the next file: its defaults");
}

#[test]
fn track_label_format() {
    let t = |codec: &str, lang: Option<&str>, channels| TrackInfo { codec: codec.into(), language: lang.map(Into::into), channels };
    assert_eq!(track_label(&t("AC-3", Some("eng"), 6)), "ENG · AC-3 5.1");
    assert_eq!(track_label(&t("AAC", None, 2)), "AAC stereo");
    assert_eq!(track_label(&t("AAC", Some("und"), 1)), "AAC mono", "undetermined is no language");
    assert_eq!(track_label(&t("DTS", Some("fra"), 8)), "FRA · DTS 7.1");
    assert_eq!(track_label(&t("Opus", Some("de"), 3)), "DE · Opus 3 ch");
    assert_eq!(track_label(&t("SRT", Some("spa"), 0)), "SPA · SRT", "a subtitle track");
    assert_eq!(track_label(&t("E-AC-3", Some("a\u{7}very-long-language"), 2)), "AVERYLON · E-AC-3 stereo", "an odd tag: letters only, cut short");
}

/// g-batch: each file opened goes to the history ("Recently played"), once, the newest last, at most `MAX_RECENT`;
/// it is saved with the resume file and comes back from it.
#[test]
fn played_files_are_remembered() {
    use oneauto::media::resume::MAX_RECENT;
    let mut p = Player::new(BadFiles::default(), 9);
    p.on_cmd(Cmd::PlayItems(items(3), 1));
    p.on_cmd(Cmd::PlayItems(items(3), 0));
    p.on_cmd(Cmd::PlayItems(items(3), 1));
    assert_eq!(p.recent(), [item("00"), item("01")], "once each, the newest last");
    let many: Vec<QItem> = (0..MAX_RECENT + 20).map(|i| item(&format!("x{i}"))).collect();
    let r = Resume { recent: many, ..p.to_resume() };
    let back = Player::from_resume(r, BadFiles::default(), 9);
    assert_eq!(back.recent().len(), MAX_RECENT, "an outsized file is cut to the cap");
    assert_eq!(back.recent().last(), Some(&item(&format!("x{}", MAX_RECENT + 19))));
    let d = tmp("recent");
    let path = d.join("media/resume.toml");
    save_resume(&path, &p.to_resume()).unwrap();
    assert_eq!(load_resume(&path).recent, [item("00"), item("01")]);
}
