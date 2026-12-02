// SPDX-License-Identifier: GPL-3.0-or-later
//! Logs (spec 7.11, R43): stderr in env_logger's default format (the hardware checklist's greps
//! match its `[<time> <LEVEL> <module>]` header), a RAM ring for the diagnostics page, and a capped
//! file. A log call never waits: the file is fed through a bounded channel and a full one drops the line.

use log::{Level, LevelFilter, Log, Metadata, Record};
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Under systemd's StateDirectory=oneauto.
pub const LOG_PATH: &str = "/var/lib/oneauto/oneauto.log";
pub const RING_LINES: usize = 500;
pub const RING_LINE_BYTES: usize = 512;
pub const FILE_CAP: u64 = 1 << 20;
const QUEUE: usize = 4096;

/// The last log lines, newest last. Cheap to clone.
#[derive(Clone, Default)]
pub struct LogRing(Arc<Mutex<VecDeque<String>>>);

impl LogRing {
    pub fn push(&self, line: &str) {
        let mut end = line.len().min(RING_LINE_BYTES);
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        let mut q = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if q.len() == RING_LINES {
            q.pop_front();
        }
        q.push_back(line[..end].to_owned());
    }

    /// The last `n` lines, oldest first.
    pub fn tail(&self, n: usize) -> Vec<String> {
        let q = self.0.lock().unwrap_or_else(|e| e.into_inner());
        q.iter().skip(q.len().saturating_sub(n)).cloned().collect()
    }
}

/// `RUST_LOG`: a bare level, `module=level`, or a bare module (all its levels), comma-separated.
/// shortcut: no `/regex` message filter, no env_logger-style `RUST_LOG=` fallbacks beyond that.
pub struct Filter {
    default: LevelFilter,
    modules: Vec<(String, LevelFilter)>,
}

impl Filter {
    pub fn parse(spec: &str) -> Filter {
        let mut f = Filter { default: LevelFilter::Off, modules: Vec::new() };
        for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            match part.split_once('=') {
                Some((m, l)) => match l.parse() {
                    Ok(l) => f.modules.push((m.trim().to_owned(), l)),
                    Err(_) => eprintln!("RUST_LOG: ignoring {part:?}"),
                },
                None => match part.parse() {
                    Ok(l) => f.default = l,
                    Err(_) => f.modules.push((part.to_owned(), LevelFilter::Trace)),
                },
            }
        }
        f
    }

    /// The most verbose level any directive lets through (for `log::set_max_level`).
    pub fn max(&self) -> LevelFilter {
        self.modules.iter().map(|m| m.1).fold(self.default, Ord::max)
    }

    pub fn enabled(&self, module: &str, level: Level) -> bool {
        // The longest matching module prefix (on a `::` boundary) wins, as in env_logger.
        let hit = self.modules.iter().filter(|(m, _)| module == m || module.strip_prefix(m.as_str()).is_some_and(|r| r.starts_with("::"))).max_by_key(|(m, _)| m.len());
        level <= hit.map_or(self.default, |h| h.1)
    }
}

/// `2026-11-28T10:00:00Z`, as env_logger prints it (UTC, whole seconds).
fn timestamp(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (days, rem) = ((secs / 86400) as i64, secs % 86400);
    // Civil date from a day count (H. Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem / 60 % 60, rem % 60)
}

/// env_logger's default line, without the newline.
pub fn format_line(time: SystemTime, r: &Record) -> String {
    // Target, not module path: that is what env_logger prints, and the macros default it to the module. Lines after the first are indented 4 as there.
    format!("[{} {:<5} {}] {}", timestamp(time), r.level(), r.target(), r.args().to_string().replace('\n', "\n    "))
}

pub struct Logger {
    filter: Filter,
    out: Mutex<Box<dyn Write + Send>>,
    ring: LogRing,
    file: Option<SyncSender<String>>,
    dropped: AtomicU64,
    /// L10: the second (since `born`), the file's lines in it, and the lines left out since the last note.
    rate: Mutex<(u64, u32, u64)>,
    born: Instant,
}

/// L10: info and lower lines past this many in a second stay out of the file (the ring and stderr still take them), so
/// a phone that spams messages can't keep the SD card writing at its full rate; warnings and errors always go in.
pub const FILE_LINES_PER_SECOND: u32 = 50;

impl Logger {
    pub fn new(filter: Filter, out: Box<dyn Write + Send>, file: Option<SyncSender<String>>) -> Logger {
        Logger { filter, out: Mutex::new(out), ring: LogRing::default(), file, dropped: AtomicU64::new(0), rate: Mutex::new((0, 0, 0)), born: Instant::now() }
    }

    /// Whether a line at `level` goes to the file now, and the count left out to say first (a new second began).
    fn rate(&self, level: Level) -> (bool, Option<u64>) {
        let sec = self.born.elapsed().as_secs();
        let mut g = self.rate.lock().unwrap_or_else(|e| e.into_inner());
        let mut note = None;
        if g.0 != sec {
            note = (g.2 > 0).then_some(g.2);
            *g = (sec, 0, 0);
        }
        g.1 = g.1.saturating_add(1);
        let send = level <= Level::Warn || g.1 <= FILE_LINES_PER_SECOND;
        g.2 += u64::from(!send);
        (send, note)
    }

    pub fn ring(&self) -> LogRing {
        self.ring.clone()
    }

    /// File lines dropped because the writer could not keep up.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

impl Log for Logger {
    fn enabled(&self, m: &Metadata) -> bool {
        self.filter.enabled(m.target(), m.level())
    }

    fn log(&self, r: &Record) {
        if !self.filter.enabled(r.target(), r.level()) {
            return;
        }
        let line = format_line(SystemTime::now(), r);
        // The ring and the file first: a stalled journal pipe must not starve them.
        self.ring.push(&line);
        if let Some(tx) = &self.file {
            let (send, left) = self.rate(r.level());
            if let Some(n) = left {
                let note = format!("logging: {n} lines left out of the file (over {FILE_LINES_PER_SECOND} a second)");
                let _ = tx.try_send(format_line(SystemTime::now(), &Record::builder().level(Level::Warn).target("oneauto::logging").args(format_args!("{note}")).build()));
            }
            if send && tx.try_send(line.clone()).is_err() {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
        // One write, so a line cannot interleave with GStreamer's or a panic's output.
        let _ = self.out.lock().unwrap_or_else(|e| e.into_inner()).write_all(format!("{line}\n").as_bytes());
    }

    fn flush(&self) {}
}

/// An append-only file that moves to `<path>.1` (replacing the old one) when `cap` would be passed.
pub struct CappedFile {
    path: PathBuf,
    file: BufWriter<File>,
    size: u64,
    cap: u64,
}

impl CappedFile {
    /// Through `data::open_or_aside`: a FIFO, link or directory planted at the log neither holds the writer thread nor
    /// stops the log for good (re-review F-M2): it is moved aside and the log opened afresh.
    pub fn open(path: &Path, cap: u64) -> std::io::Result<CappedFile> {
        let file = crate::data::open_or_aside(path, OpenOptions::new().create(true).append(true))?;
        let size = file.metadata()?.len();
        Ok(CappedFile { path: path.to_owned(), file: BufWriter::new(file), size, cap })
    }

    pub fn write_line(&mut self, line: &str) -> std::io::Result<()> {
        let n = line.len() as u64 + 1;
        if self.size > 0 && self.size + n > self.cap {
            self.file.flush()?;
            let mut old = self.path.clone().into_os_string();
            old.push(".1");
            // A directory planted at the old log's name is moved aside rather than stopping the rotation (F-M2).
            crate::data::rename_or_aside(&self.path, Path::new(&old))?;
            self.file = BufWriter::new(crate::data::open_or_aside(&self.path, OpenOptions::new().create(true).append(true))?);
            self.size = 0;
        }
        writeln!(self.file, "{line}")?;
        self.size += n;
        Ok(())
    }

    pub fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

/// Opens the file on its own thread (G1: no file I/O on the caller, so none before the first
/// commit), then writes what arrives on `rx`, flushing once a second. Lines logged before the open
/// wait in the channel. `before_open` runs first (a test hook). If the file can't be opened, or a
/// write fails (a full data partition, or ext4 remounted read-only), the thread says why once and
/// tries the file again every `REOPEN` (B-L1): meanwhile the channel fills and drops, and the lines
/// still in it reach the file when it works again. Spawn it after the logger is installed, or that
/// line is lost.
pub fn spawn_file_writer(path: PathBuf, rx: Receiver<String>, before_open: impl FnOnce() + Send + 'static) {
    spawn_file_writer_every(path, rx, before_open, REOPEN)
}

/// How often a log file that failed is tried again (B-L1).
pub const REOPEN: Duration = Duration::from_secs(60);

/// `spawn_file_writer`, trying the file again every `reopen`.
pub fn spawn_file_writer_every(path: PathBuf, rx: Receiver<String>, before_open: impl FnOnce() + Send + 'static, reopen: Duration) {
    let run = move || {
        before_open();
        let mut said = false;
        let mut failed = |e: std::io::Error| {
            if !std::mem::replace(&mut said, true) {
                log::error!("log file {}: {e}; logging to stderr only; trying the file again every {reopen:?}", path.display());
            }
            std::thread::sleep(reopen);
        };
        loop {
            let mut file = match CappedFile::open(&path, FILE_CAP) {
                Ok(f) => f,
                Err(e) => {
                    failed(e);
                    continue;
                }
            };
            let mut flushed = Instant::now();
            let e = loop {
                match rx.recv_timeout(Duration::from_secs(1)) {
                    Ok(line) => {
                        if let Err(e) = file.write_line(&line) {
                            break e;
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                }
                if flushed.elapsed() >= Duration::from_secs(1) {
                    if let Err(e) = file.flush() {
                        break e;
                    }
                    flushed = Instant::now();
                }
            };
            failed(e);
        }
    };
    let _ = std::thread::Builder::new().name("logfile".into()).spawn(run);
}

/// Comes before `RUST_LOG`, which may override it: lofty warns on every malformed tag, and a library scan of a big
/// drive would flood the data partition's log (M6).
pub const QUIET: &str = "lofty=error";

/// Installs the global logger (level from `RUST_LOG`, default info, after `QUIET`) and returns its ring.
pub fn init(file: Option<PathBuf>) -> LogRing {
    let spec = format!("{QUIET},{}", std::env::var("RUST_LOG").unwrap_or_else(|_| "info".into()));
    let (tx, rx) = sync_channel(QUEUE);
    let filter = Filter::parse(&spec);
    let max = filter.max();
    let logger = Logger::new(filter, Box::new(std::io::stderr()), file.is_some().then_some(tx));
    let ring = logger.ring();
    if log::set_boxed_logger(Box::new(logger)).is_ok() {
        log::set_max_level(max);
    }
    if let Some(path) = file {
        spawn_file_writer(path, rx, || {}); // after the install: its open error is logged, not lost
    }
    ring
}
