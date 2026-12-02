// SPDX-License-Identifier: GPL-3.0-or-later
//! Log output a person debugging the first hardware run relies on.
use std::panic::Location;
use std::sync::{Mutex, Once};
use std::time::Duration;

use aa_transport::error::TransportError;
use aa_transport::usb::Link;
use oneauto::panics::{log_panics, panic_line, restarting};
use oneauto::session::{run_m0, run_once};

static RECORDS: Mutex<Vec<(log::Level, String)>> = Mutex::new(Vec::new());

struct Capture;
impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata) -> bool { true }
    fn log(&self, r: &log::Record) { RECORDS.lock().unwrap().push((r.level(), r.args().to_string())); }
    fn flush(&self) {}
}
static CAPTURE: Capture = Capture;

/// The log lines so far that contain `about`; the first call installs the capture.
fn logs(about: &str) -> Vec<(log::Level, String)> {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        log::set_logger(&CAPTURE).unwrap();
        log::set_max_level(log::LevelFilter::Trace);
    });
    RECORDS.lock().unwrap().iter().filter(|(_, m)| m.contains(about)).cloned().collect()
}

struct NeverLink;
impl Link for NeverLink {
    fn read(&mut self) -> Result<Vec<u8>, TransportError> { unreachable!() }
    fn write(&mut self, _: &[u8]) -> Result<(), TransportError> { unreachable!() }
}

#[test]
fn ignored_switch_is_logged_as_a_warning() {
    logs("");
    run_once::<NeverLink>(|| Err(TransportError::NoAccessory(Duration::from_secs(5))), |link| run_m0(link, &mut |_| {}));
    let records = logs("docs/protocol/checked-values.md");
    assert!(records.iter().any(|(l, _)| *l == log::Level::Warn), "{records:?}");
}

/// I3: a thread that panics on what a phone or device sent runs again, after a back-off, and says so.
#[test]
fn restarting_runs_a_panicking_body_again_until_it_returns() {
    logs("");
    let mut calls = 0;
    restarting("flaky", || {
        calls += 1;
        assert!(calls > 2, "panic number {calls}");
    });
    assert_eq!(calls, 3);
    let restarts = logs("flaky thread restarted after a panic");
    assert_eq!(restarts.len(), 2, "{restarts:?}");
    assert!(restarts.iter().all(|(l, _)| *l == log::Level::Error));
}

/// R43, B-L1: a log file that fails says so once, and the writer keeps going: it tries the file again every so often
/// (a full data partition, or one ext4 remounted read-only, comes back), so the lines after it reach the file again.
/// /dev/full takes the open and fails every write.
#[test]
fn file_writer_keeps_trying_after_a_write_error() {
    logs("");
    let (tx, rx) = std::sync::mpsc::sync_channel(4096);
    oneauto::logging::spawn_file_writer_every("/dev/full".into(), rx, || {}, Duration::from_millis(50));
    for _ in 0..100 {
        let _ = tx.try_send("x".repeat(200)); // 20 kB: past the writer's 8 KiB buffer
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while logs("log file /dev/full: ").is_empty() {
        assert!(std::time::Instant::now() < deadline, "the writer stopped without a word");
        std::thread::sleep(Duration::from_millis(20));
    }
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(60)); // a few tries more, each failing again
        for _ in 0..50 {
            let _ = tx.try_send("y".repeat(200));
        }
    }
    let lines = logs("log file /dev/full: ");
    assert!(matches!(&lines[..], [(log::Level::Error, m)] if m.contains("logging to stderr only; trying the file again every")), "said once: {lines:?}");
    assert!(!matches!(tx.try_send("z".into()), Err(std::sync::mpsc::TrySendError::Disconnected(_))), "the writer ended");
}

/// B-L1: a file that can't be opened at all (its directory missing) is tried again, and the lines waiting for it get there.
#[test]
fn file_writer_opens_the_file_once_it_can() {
    let dir = std::env::temp_dir().join(format!("oneauto-log-later-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("oneauto.log");
    let (tx, rx) = std::sync::mpsc::sync_channel(4096);
    oneauto::logging::spawn_file_writer_every(path.clone(), rx, || {}, Duration::from_millis(50));
    tx.send("written once the directory is there".into()).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    std::fs::create_dir_all(&dir).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !std::fs::read_to_string(&path).is_ok_and(|t| t.contains("written once the directory is there")) {
        assert!(std::time::Instant::now() < deadline, "the line never reached the file");
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// I3: a panic reaches the log as one line the checklist's greps find, naming the thread.
#[test]
fn panic_hook_logs_the_thread_name() {
    let at = Location::caller();
    assert_eq!(panic_line(Some("audio"), &"boom", Some(at)), format!("audio thread panicked: boom at {at}"));
    assert_eq!(panic_line(None, &String::from("bang"), None), "unnamed thread panicked: bang at an unknown place");
    logs("");
    log_panics();
    let t = std::thread::Builder::new().name("mic".into()).spawn(|| panic!("index {} out of range", 7)).unwrap();
    assert!(t.join().is_err());
    let lines = logs("mic thread panicked: index 7 out of range at ");
    assert!(matches!(&lines[..], [(log::Level::Error, m)] if m.contains("tests/logging.rs:")), "{lines:?}");
}

// R43: stderr, the RAM ring and the capped file. These use a `Logger` instance, not the global one.
mod r43 {
    use oneauto::logging::{CappedFile, spawn_file_writer, Filter, LogRing, Logger, QUIET, RING_LINES, format_line};
    use std::io::Write;
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Instant, SystemTime};

    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);
    impl Write for Buf {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }
    impl Buf {
        fn text(&self) -> String { String::from_utf8(self.0.lock().unwrap().clone()).unwrap() }
    }

    fn emit(l: &dyn log::Log, level: log::Level, module: &str, msg: &str) {
        l.log(&log::Record::builder().level(level).target(module).args(format_args!("{msg}")).build());
    }

    /// L10: a phone that spams messages can't keep the SD card writing: past FILE_LINES_PER_SECOND info lines in a
    /// second, the rest stay out of the file (the ring still has them), and one warning says how many; warnings and
    /// errors always reach it.
    #[test]
    fn the_file_takes_at_most_50_info_lines_a_second() {
        let (tx, rx) = mpsc::sync_channel(4096);
        let (l, _) = logger("info", Some(tx));
        for i in 0..200 {
            emit(&l, log::Level::Info, "aa_session", &format!("battery status {i}"));
        }
        for _ in 0..5 {
            emit(&l, log::Level::Warn, "aa_session", "a warning");
        }
        std::thread::sleep(std::time::Duration::from_millis(1100));
        emit(&l, log::Level::Info, "t", "a second later");
        let lines: Vec<String> = rx.try_iter().collect();
        let info = lines.iter().filter(|l| l.contains("battery status")).count();
        let left: usize = lines.iter().filter_map(|l| l.split("logging: ").nth(1)?.split(' ').next()?.parse::<usize>().ok()).sum();
        assert!((50..=100).contains(&info), "{info} info lines in the file");
        assert_eq!(info + left, 200, "every line counted: {lines:?}");
        assert_eq!(lines.iter().filter(|l| l.contains("a warning")).count(), 5);
        assert!(lines.last().unwrap().contains("a second later"));
        assert_eq!(l.ring().tail(500).iter().filter(|l| l.contains("battery status")).count(), 200, "the ring has them all");
        let _ = oneauto::logging::FILE_LINES_PER_SECOND;
    }

    fn logger(spec: &str, file: Option<mpsc::SyncSender<String>>) -> (Logger, Buf) {
        let buf = Buf::default();
        (Logger::new(Filter::parse(spec), Box::new(buf.clone()), file), buf)
    }

    #[test]
    fn stderr_format_matches_env_logger() {
        let (l, buf) = logger("info", None);
        emit(&l, log::Level::Info, "oneauto::m1", "display: up");
        emit(&l, log::Level::Warn, "oneauto::m1", "two\nlines");
        let ours = buf.text();
        let header = |s: &str| {
            let (h, _) = s.split_once("] ").unwrap();
            h.starts_with('[') && h.split(' ').count() >= 3
        };
        assert!(header(&ours), "{ours}");
        // Byte for byte against env_logger itself, past the time (whole seconds, so the same unless a second ticks).
        let theirs = Buf::default();
        let e = env_logger::Builder::new().filter_level(log::LevelFilter::Info).write_style(env_logger::WriteStyle::Never).target(env_logger::Target::Pipe(Box::new(theirs.clone()))).build();
        emit(&e, log::Level::Info, "oneauto::m1", "display: up");
        emit(&e, log::Level::Warn, "oneauto::m1", "two\nlines");
        log::Log::flush(&e);
        let after_time = |s: String| s.lines().map(|l| l.split_once(' ').map_or(l, |x| x.1).to_owned()).collect::<Vec<_>>();
        assert_eq!(after_time(ours.clone()), after_time(theirs.text()));
        assert_eq!(ours.lines().next().unwrap().len(), theirs.text().lines().next().unwrap().len());
        let re_ok = ours.lines().next().unwrap();
        assert!(re_ok.ends_with("INFO  oneauto::m1] display: up"), "{re_ok}");
        let r = log::Record::builder().level(log::Level::Error).target("a").args(format_args!("x")).build();
        assert!(format_line(SystemTime::UNIX_EPOCH, &r).starts_with("[1970-01-01T00:00:00Z ERROR a] x"));
    }

    #[test]
    fn ring_keeps_last_500() {
        let (l, _) = logger("info", None);
        for i in 0..700 {
            emit(&l, log::Level::Info, "t", &format!("line {i}"));
        }
        emit(&l, log::Level::Info, "t", &"é".repeat(400));
        let ring: LogRing = l.ring();
        let all = ring.tail(10_000);
        assert_eq!(all.len(), RING_LINES);
        assert!(all[0].ends_with("line 201"), "{}", all[0]);
        assert!(all.last().unwrap().len() <= 512);
        assert_eq!(ring.tail(2).len(), 2);
    }

    #[test]
    fn file_rotates_at_1mib_and_keeps_one_old() {
        let dir = std::env::temp_dir().join(format!("oneauto-log-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("oneauto.log");
        let mut f = CappedFile::open(&path, 1 << 20).unwrap();
        let line = "x".repeat(99);
        for _ in 0..25_000 {
            f.write_line(&line).unwrap(); // 2.5 MB: two rotations
        }
        f.flush().unwrap();
        let len = |p: &std::path::Path| std::fs::metadata(p).unwrap().len();
        assert!(len(&path) <= 1 << 20 && len(&path) > 0);
        assert!(len(&dir.join("oneauto.log.1")) <= 1 << 20 && len(&dir.join("oneauto.log.1")) > 900_000);
        assert!(!dir.join("oneauto.log.2").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn logger_never_blocks_when_file_is_stuck() {
        let (tx, _stuck_rx) = mpsc::sync_channel(4096); // nobody ever reads
        let (l, buf) = logger("info", Some(tx));
        let start = Instant::now();
        for i in 0..10_000 {
            // Warnings: info lines past 50 a second stay out of the file before the channel (L10).
            emit(&l, log::Level::Warn, "t", &format!("line {i}"));
        }
        // 1 s for 10 000 debug-build calls on a loaded machine; a call that waited on the stuck file would never return.
        assert!(start.elapsed().as_millis() < 1000, "{:?}", start.elapsed());
        assert_eq!(l.dropped(), 10_000 - 4096);
        assert_eq!(buf.text().lines().count(), 10_000);
    }

    #[test]
    fn rust_log_filter_respected() {
        let (l, buf) = logger("warn", None);
        emit(&l, log::Level::Info, "t", "quiet");
        emit(&l, log::Level::Warn, "t", "loud");
        assert!(!buf.text().contains("quiet") && buf.text().contains("loud"));
        let f = Filter::parse("warn,oneauto::audio=debug,aa_session");
        assert!(f.enabled("oneauto::audio::out", log::Level::Debug));
        assert!(!f.enabled("oneauto::audiox", log::Level::Debug));
        assert!(f.enabled("aa_session::tls", log::Level::Trace));
        assert!(!f.enabled("oneauto::m1", log::Level::Info));
        assert_eq!(f.max(), log::LevelFilter::Trace);
    }

    /// M6: lofty's tag warnings are off by default, and RUST_LOG, which follows QUIET, can turn them back on.
    #[test]
    fn lofty_quiet_unless_asked() {
        let f = Filter::parse(&format!("{QUIET},info"));
        assert!(!f.enabled("lofty::id3::v2", log::Level::Warn) && f.enabled("lofty::id3::v2", log::Level::Error));
        assert!(f.enabled("oneauto::media", log::Level::Info));
        assert!(Filter::parse(&format!("{QUIET},info,lofty=debug")).enabled("lofty::flac", log::Level::Debug));
    }

    #[test]
    fn init_does_no_file_io_on_the_caller() {
        let dir = std::env::temp_dir().join(format!("oneauto-log-late-{}", std::process::id()));
        let path = dir.join("oneauto.log"); // the directory does not exist yet: opening fails until it does
        let (go, wait) = mpsc::channel::<()>();
        let start = Instant::now();
        let (tx, rx) = mpsc::sync_channel(4096);
        spawn_file_writer(path.clone(), rx, move || {
            let _ = wait.recv();
        });
        let (l, _) = logger("info", Some(tx));
        emit(&l, log::Level::Info, "t", "before the open");
        assert!(start.elapsed().as_millis() < 100 && !dir.exists());
        std::fs::create_dir_all(&dir).unwrap();
        go.send(()).unwrap();
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        while !std::fs::read_to_string(&path).is_ok_and(|t| t.contains("before the open")) {
            assert!(Instant::now() < deadline, "line never reached the file");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
