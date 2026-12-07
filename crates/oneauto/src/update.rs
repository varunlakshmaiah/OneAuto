// SPDX-License-Identifier: GPL-3.0-or-later
//! N-2: over-the-air updates, OneAuto's side (docs/design/ota-design.md §4, §7). Load tier 3: no thread, read or allocation
//! until the Software update page first opens, or (with "Check when online") until after ui-up; a trial boot's
//! healthy report runs only when the firmware's tryboot flag is set.
//! - The worker: the check (the signed index online, `*.oaupd` on the drives under /run/media), the download into the
//!   data partition, and the requests to the root helper, which checks everything again itself.
//! - `report_healthy`: OneAuto's half of the trial's health rule (D11).
//!
//! The network: `NetFetch`, net's shared HTTPS client (oneauto_net::https: rustls with the image's CA bundle, HTTPS
//! only, at most 3 redirects, a size limit and a deadline) and its "online" check (the network helper's status). The
//! download runs here, in OneAuto (uid oneauto, no capabilities, seccomp), not in the network helper (uid net, with
//! NET_ADMIN and SYS_TIME): what parses the server's bytes holds the least, and root's re-verification of the
//! signature and every hash stays the only thing trusted (docs/design/ota-design.md D5).

use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use oneauto_update::download::{self, CheckError, DlError, Fetch, FetchError, FileFetch};
use oneauto_update::format::{Release, hex32};
use oneauto_update::helper::{MAX_STATUS, State, Status};
use oneauto_update::ui::{Button, Model, Offer, Source, Step};

pub const STATUS: &str = "/run/oneauto-update/status";
pub const REQUEST: &str = "/run/oneauto-update/request";
const RELEASE: &str = "/etc/oneauto/release";
const KEYS: &str = "/etc/oneauto/update-keys";
const URL: &str = "/etc/oneauto/update-url";
const DOWNLOADS: &str = "/var/lib/oneauto/download";
const MEDIA: &str = "/run/media";
const HEALTHY: &str = "/run/oneauto/healthy";
const DT_TRYBOOT: &str = "/proc/device-tree/chosen/bootloader/tryboot";

/// net's HTTPS client behind the updater's `Fetch` (N-1 + N-2). The clock plays no part: rustls checks a certificate's
/// dates against the clock, so a unit whose clock is far off (no RTC, before net's SNTP answered) gets a TLS refusal
/// and checks again later; the bundle's own signature and hashes never look at the time.
pub struct NetFetch;

/// A bundle's download may take this long in one request (52 MB at 0.25 Mbit/s); a longer one resumes.
const DOWNLOAD_TIME: Duration = Duration::from_secs(30 * 60);

/// What an answer means for the download: the rest, or a definite refusal (no retry), or a passing failure.
fn answer(status: u16, from: u64) -> Result<(), FetchError> {
    match status {
        200 if from == 0 => Ok(()),
        206 if from > 0 => Ok(()),
        200 => Err(FetchError::Refused("the server ignored the range".into())),
        500..=599 => Err(FetchError::Network(format!("HTTP {status}"))),
        s => Err(FetchError::Refused(format!("HTTP {s}"))),
    }
}

/// net's errors: an address, certificate or redirect problem is definite; a name, connection or timeout one passes.
fn net_error(e: oneauto_net::https::Error) -> FetchError {
    use oneauto_net::https::Error as E;
    match e {
        E::Name | E::Connect(_) | E::Timeout | E::Http(_) => FetchError::Network(e.to_string()),
        E::Url | E::Tls(_) | E::Redirect | E::NoRoots | E::TooBig => FetchError::Refused(e.to_string()),
    }
}

impl Fetch for NetFetch {
    fn reachable(&self) -> bool {
        oneauto_net::https::online()
    }

    fn get(&self, url: &str, from: u64, limit: u64, out: &mut dyn Write) -> Result<u64, FetchError> {
        let l = oneauto_net::https::Limits { connect: Duration::from_secs(10), total: DOWNLOAD_TIME, max_bytes: limit };
        let mut r = oneauto_net::https::get_from(url, from, &l).map_err(net_error)?;
        answer(r.status, from)?;
        std::io::copy(&mut r, out).map_err(|e| match e.kind() {
            std::io::ErrorKind::FileTooLarge => FetchError::Refused("longer than the index says".into()),
            _ => FetchError::Network(e.to_string()),
        })
    }
}

/// The fetch for `url`: a file on a drive, or the network's.
fn fetcher(url: &str) -> Box<dyn Fetch + Send> {
    if url.starts_with("file://") { Box::new(FileFetch) } else { Box::new(NetFetch) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cmd {
    /// "Check when online": once the internet is reachable.
    CheckWhenOnline,
    Press(Button),
}

struct Inner {
    model: Mutex<Model>,
    version: AtomicU64,
    tx: OnceLock<SyncSender<Cmd>>,
    cancel: AtomicBool,
    /// The page is shown: the helper's status is read twice a second.
    shown: AtomicBool,
    url: Mutex<String>,
}

/// The display thread's handle: cheap to clone, nothing runs until `open` or `check_when_online`.
#[derive(Clone)]
pub struct UpdateLink(Arc<Inner>);

impl Default for UpdateLink {
    fn default() -> Self {
        UpdateLink(Arc::new(Inner {
            model: Mutex::new(Model::default()),
            version: AtomicU64::new(0),
            tx: OnceLock::new(),
            cancel: AtomicBool::new(false),
            shown: AtomicBool::new(false),
            url: Mutex::new(String::new()),
        }))
    }
}

impl UpdateLink {
    /// The model and its version (changes bump it).
    pub fn model(&self) -> (u64, Model) {
        (self.0.version.load(Relaxed), self.0.model.lock().unwrap_or_else(PoisonError::into_inner).clone())
    }

    fn edit(&self, f: impl FnOnce(&mut Model)) {
        let mut m = self.0.model.lock().unwrap_or_else(PoisonError::into_inner);
        let before = m.clone();
        f(&mut m);
        if *m != before {
            self.0.version.fetch_add(1, Relaxed);
        }
    }

    /// The page is shown or left; the settings' update URL (empty: the image's) and "check when online".
    pub fn shown(&self, on: bool, url: &str, auto: bool) {
        self.0.shown.store(on, Relaxed);
        *self.0.url.lock().unwrap_or_else(PoisonError::into_inner) = url.into();
        self.edit(|m| m.auto = auto);
        if on {
            self.worker();
        }
    }

    /// OBD-II's speed above 0 (design D9).
    pub fn set_moving(&self, moving: bool) {
        self.edit(|m| m.moving = moving);
    }

    pub fn press(&self, b: Button) {
        if b == Button::Stop {
            self.0.cancel.store(true, Relaxed);
        }
        let _ = self.worker().try_send(Cmd::Press(b));
    }

    /// "Check when online" (after ui-up): one check this boot once the internet is reachable; Home says what it found.
    pub fn check_when_online(&self, url: &str) {
        *self.0.url.lock().unwrap_or_else(PoisonError::into_inner) = url.into();
        self.edit(|m| m.auto = true);
        let _ = self.worker().try_send(Cmd::CheckWhenOnline);
    }

    fn worker(&self) -> &SyncSender<Cmd> {
        self.0.tx.get_or_init(|| {
            let (tx, rx) = sync_channel(4);
            let me = self.clone();
            if let Err(e) = std::thread::Builder::new().name("update".into()).spawn(move || me.run(rx)) {
                log::error!("update: no worker thread: {e}");
            }
            tx
        })
    }

    fn run(&self, rx: Receiver<Cmd>) {
        // "Check when online" waiting: the next look at the internet, and the pause after it (1 minute doubling to 15).
        let mut online: Option<(Instant, Duration)> = None;
        self.poll();
        loop {
            match rx.recv_timeout(Duration::from_millis(500)) {
                Ok(Cmd::CheckWhenOnline) => online = Some((Instant::now(), Duration::from_secs(60))),
                Ok(Cmd::Press(Button::Check)) => self.check(),
                Ok(Cmd::Press(Button::Install)) => self.install(),
                Ok(Cmd::Press(Button::Restart)) => self.request("restart"),
                Ok(Cmd::Press(Button::Stop)) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => return,
            }
            if let Some((at, wait)) = online
                && Instant::now() >= at
            {
                online = if fetcher(&self.url()).reachable() {
                    self.check();
                    None
                } else {
                    Some((Instant::now() + wait, (wait * 2).min(Duration::from_secs(15 * 60))))
                };
            }
            if self.0.shown.load(Relaxed) {
                self.poll();
            }
        }
    }

    /// The root helper's status file: root's, in root's /run directory, small.
    fn poll(&self) {
        let status = crate::data::read_text(Path::new(STATUS), MAX_STATUS).ok().and_then(|s| Status::parse(&s));
        self.edit(|m| {
            if let (Step::Handed(o), Some(State::Failed(_) | State::Ready { .. })) = (&m.step, status.as_ref().map(|s| &s.state)) {
                // Written into the slot (or refused): the download's 35-41 MB go back to the data partition.
                if matches!(o.source, Source::Online(_)) {
                    for f in [download::NAME.to_string(), format!("{}.part", download::NAME), format!("{}.want", download::NAME)] {
                        let _ = std::fs::remove_file(Path::new(DOWNLOADS).join(f));
                    }
                }
                m.step = Step::Idle;
            }
            m.helper = status;
        });
    }

    fn url(&self) -> String {
        let set = self.0.url.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if !set.is_empty() {
            return set;
        }
        crate::data::read_text(Path::new(URL), 1024).map(|s| s.trim().to_string()).unwrap_or_default()
    }

    fn check(&self) {
        self.edit(|m| m.step = Step::Checking);
        let step = check(&self.url());
        log::info!("update: check: {step:?}");
        self.edit(|m| m.step = step);
    }

    fn install(&self) {
        let Step::Found(offer) = self.model().1.step else { return };
        let path = match &offer.source {
            Source::Drive(p) => p.clone(),
            Source::Online(want) => {
                self.0.cancel.store(false, Relaxed);
                self.edit(|m| {
                    m.step = Step::Downloading { offer: offer.clone(), done: 0, total: want.size };
                    m.samples.clear();
                });
                let dir = Path::new(DOWNLOADS);
                let r = std::fs::create_dir_all(dir).map_err(|e| DlError::Io(e.to_string())).and_then(|()| {
                    let o = offer.clone();
                    download::download(
                        fetcher(&want.url).as_ref(),
                        want,
                        dir,
                        || download::free_space(dir),
                        &mut |done, total| self.edit(|m| m.progress(Instant::now(), &o, done, total)),
                        &self.0.cancel,
                        &mut std::thread::sleep,
                    )
                });
                match r {
                    Ok(p) => p,
                    Err(DlError::Cancelled) => return self.edit(|m| m.step = Step::Found(offer)),
                    Err(e) => return self.edit(|m| m.step = Step::Failed(e.to_string())),
                }
            }
        };
        self.edit(|m| m.step = Step::Handed(offer));
        self.request(&format!("install {}", path.display()));
    }

    /// One request line to the root helper's FIFO, without waiting: no reader means no helper.
    fn request(&self, line: &str) {
        let r = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(REQUEST)
            .and_then(|mut f| f.write_all(format!("{line}\n").as_bytes()));
        if let Err(e) = r {
            log::warn!("update: {REQUEST}: {e}");
            self.edit(|m| m.step = Step::Failed("the update helper isn't taking requests".into()));
        }
    }
}

fn release() -> Option<Release> {
    let s = crate::data::read_text(Path::new(RELEASE), 1024).ok()?;
    let lines: Vec<&str> = s.lines().collect();
    Release::parse(&lines, 1).ok()
}

fn keys() -> Vec<[u8; 32]> {
    crate::data::read_text(Path::new(KEYS), 4096).unwrap_or_default().lines().filter_map(|l| hex32(l.trim())).collect()
}

/// The drives' top directories: each mount under /run/media (root's, read-only), but not the dashcam's drive: oneauto can
/// write to that one, so a signed update file on it could be swapped between the check and the apply.
fn drives() -> Vec<PathBuf> {
    drives_in(Path::new(MEDIA))
}

fn drives_in(media: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(media).map(|d| d.flatten().filter(|e| e.file_name() != crate::media::sources::DASHCAM).map(|e| e.path()).take(16).collect()).unwrap_or_default()
}

/// One check: the drives first (no download), then the index at `url`. The newest acceptable wins.
fn check(url: &str) -> Step {
    let (Some(running), keys) = (release(), keys()) else { return Step::Nothing("this system has no release file: an image from before updates".into()) };
    if keys.is_empty() {
        return Step::Nothing("this system has no update key, so it can't take an update".into());
    }
    let dirs = drives();
    let refs: Vec<&Path> = dirs.iter().map(PathBuf::as_path).collect();
    let drive = oneauto_update::source::scan_why(&refs, &keys, &running).map(|f| {
        let size = std::fs::metadata(&f.path).map_or(0, |m| m.len());
        Offer { release: f.release, source: Source::Drive(f.path), notes: Vec::new(), size }
    });
    let fetch = fetcher(url);
    let online = if url.is_empty() {
        Err("no update address is set".to_string())
    } else if !fetch.reachable() && !url.starts_with("file://") {
        Err("no internet connection".into())
    } else {
        download::check_index(fetch.as_ref(), url, &keys).map_err(|e: CheckError| e.to_string()).and_then(|i| {
            let r = &i.release;
            if r.kind != running.kind || r.version <= running.version || r.from > running.version {
                return Err(format!("OneAuto {} is the newest", running.version));
            }
            Ok(Offer { release: i.release.clone(), source: Source::Online(download::Want { url: i.url, size: i.size, sha256: i.sha256 }), notes: i.notes, size: i.size })
        })
    };
    choose(drive, online)
}

/// The drive's offer unless the index has a newer one (a drive needs no download); else why there is none, the
/// drives' reason too.
fn choose(drive: Result<Offer, String>, online: Result<Offer, String>) -> Step {
    match (drive, online) {
        (Ok(d), Ok(o)) if o.release.version > d.release.version => Step::Found(o),
        (Ok(d), _) => Step::Found(d),
        (Err(_), Ok(o)) => Step::Found(o),
        (Err(drives), Err(why)) => Step::Nothing(format!("{why}. {drives}")),
    }
}

/// OneAuto's half of the trial's health rule (D11), after the health layer has started: in a tryboot boot only, and
/// not in safe mode, it waits up to a minute for the audio output to open (or finds the board has no card), then
/// writes /run/oneauto/healthy. The root helper counts OneAuto's restarts itself and waits its 30 s.
pub fn report_healthy(safe: bool, audio_out: String) {
    if safe || std::fs::read(DT_TRYBOOT).ok().as_deref() != Some(&[0, 0, 0, 1]) {
        return;
    }
    let run = move || {
        for _ in 0..30 {
            if let Some(audio) = crate::audio::out::probe(&audio_out) {
                let tmp = format!("{HEALTHY}.tmp");
                match std::fs::write(&tmp, format!("audio={audio}\n")).and_then(|()| std::fs::rename(&tmp, HEALTHY)) {
                    Ok(()) => log::info!("update: trial: healthy (audio {audio}) written for the root helper"),
                    Err(e) => log::warn!("update: {HEALTHY}: {e}"),
                }
                return;
            }
            std::thread::sleep(Duration::from_secs(2));
        }
        log::warn!("update: trial: no audio output opened within a minute; the new version will be rolled back");
    };
    if let Err(e) = std::thread::Builder::new().name("trial-health".into()).spawn(run) {
        log::warn!("update: no trial-health thread: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oneauto_update::format::{Kind, Version};

    fn offer(v: &str, drive: bool) -> Offer {
        let release = Release { version: Version::parse(v).unwrap(), build: "b".into(), kind: Kind::Car, from: Version::parse("0.1.0").unwrap() };
        let source = if drive { Source::Drive("/run/media/usb/x.oaupd".into()) } else { Source::Online(download::Want { url: String::new(), size: 1, sha256: [0; 32] }) };
        Offer { release, source, notes: Vec::new(), size: 1 }
    }

    /// M4 (cameras review): the update scan lists the drives root mounted read-only, never the dashcam's writable one.
    #[test]
    fn the_update_scan_skips_the_dashcam_drive() {
        let m = std::env::temp_dir().join(format!("oneauto-update-drives-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&m);
        for d in ["internal", "usb-1234-abcd", "dashcam"] {
            std::fs::create_dir_all(m.join(d)).unwrap();
        }
        let mut names: Vec<String> = drives_in(&m).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, ["internal", "usb-1234-abcd"]);
        let _ = std::fs::remove_dir_all(m);
    }

    #[test]
    fn a_drive_wins_unless_online_is_newer() {
        assert_eq!(choose(Ok(offer("0.10.0", true)), Ok(offer("0.10.0", false))), Step::Found(offer("0.10.0", true)), "no download for the same");
        assert_eq!(choose(Ok(offer("0.10.0", true)), Ok(offer("0.11.0", false))), Step::Found(offer("0.11.0", false)));
        assert_eq!(choose(Ok(offer("0.10.0", true)), Err("offline".into())), Step::Found(offer("0.10.0", true)));
        assert_eq!(choose(Err("Checked 1 drive (KINGSTON): no .oaupd file at the top".into()), Err("Updates aren't published yet".into())), Step::Nothing("Updates aren't published yet. Checked 1 drive (KINGSTON): no .oaupd file at the top".into()));
    }

    /// The network's answers as the download's: a refusal ends the tries (a 404 is "not published yet"), a server
    /// error or a cut connection doesn't.
    #[test]
    fn net_answers_and_errors() {
        use oneauto_net::https::Error as E;
        assert_eq!(answer(200, 0), Ok(()));
        assert_eq!(answer(206, 7), Ok(()));
        assert!(matches!(answer(200, 7), Err(FetchError::Refused(_))), "a server ignoring the range");
        assert!(matches!(answer(206, 0), Err(FetchError::Refused(_))));
        assert_eq!(answer(404, 0), Err(FetchError::Refused("HTTP 404".into())));
        assert!(matches!(answer(503, 0), Err(FetchError::Network(_))));
        for e in [E::Name, E::Timeout, E::Connect("reset".into()), E::Http("not HTTP")] {
            assert!(matches!(net_error(e), FetchError::Network(_)));
        }
        for e in [E::Url, E::Tls("bad certificate".into()), E::Redirect, E::NoRoots, E::TooBig] {
            assert!(matches!(net_error(e), FetchError::Refused(_)));
        }
    }

    #[test]
    fn nothing_before_the_page_or_ui_up() {
        // Tier 3: a link made at start has no worker thread and reads nothing until asked.
        let link = UpdateLink::default();
        assert!(link.0.tx.get().is_none());
        assert_eq!(link.model().1, Model::default());
    }
}
