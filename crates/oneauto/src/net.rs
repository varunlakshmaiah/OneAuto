// SPDX-License-Identifier: GPL-3.0-or-later
//! N-1: OneAuto's end of Wi-Fi internet (docs/design/network-design.md). OneAuto stays unprivileged: it asks root's
//! `oneauto-power` to start the network helper (its FIFO's `w`), sends the helper the closed set of commands
//! (oneauto_net::proto::Cmd) over its socket, and reads its status file for the Network page. All of it runs on one
//! thread of its own, started only when Wi-Fi internet is on, after ui-up (tier 3); the display thread never waits on
//! it. With the switch off nothing here runs, opens or allocates beyond this handle.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oneauto_net::proto::{Cmd, STATUS_MAX, Status};

/// Where the helper is, and root's request FIFO that starts it.
#[derive(Clone, Debug)]
pub struct NetConfig {
    pub socket: PathBuf,
    pub status: PathBuf,
    pub request: PathBuf,
    /// The status file is read this often.
    pub every: Duration,
    /// Root's record of this boot's switch as ui-up said it (oneauto-modules'): "on", or root won't start the helper
    /// this boot (M2, security review 0.10.0).
    pub boot_switch: PathBuf,
}

impl Default for NetConfig {
    fn default() -> Self {
        NetConfig { socket: oneauto_net::SOCKET.into(), status: oneauto_net::STATUS.into(), request: crate::power::REQUEST_PATH.into(), every: Duration::from_secs(1), boot_switch: "/run/oneauto-late/internet".into() }
    }
}

/// What the Network page shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NetView {
    /// The maintainer's switch.
    pub on: bool,
    /// ui-up has been written: before it nothing starts.
    pub up: bool,
    /// This boot's ui-up said internet=on: the Wi-Fi modules came with it, and root starts the helper only then (M2).
    /// Otherwise the switch takes effect at the next start-up.
    pub loaded: bool,
    /// The helper's last status; `None` while it isn't running or hasn't answered yet.
    pub status: Option<Status>,
    /// pre2: the network the maintainer last asked to join, and when: "Connecting…" at once, until the helper answers; and
    /// the step OneAuto itself is at around a hotspot move (pausing wireless Android Auto, calling the phone back).
    pub connecting: Option<(Vec<u8>, std::time::Instant)>,
    pub step: Option<String>,
}

/// pre2 (the maintainer's ruling, the router's channel wins): what OneAuto does around a hotspot move while wireless Android
/// Auto runs. `pausing`: the session was asked to end at `age` ago, and whether the phone has been called back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PauseDo {
    Nothing,
    /// Ask the phone to end the session (the network needs the hotspot on its channel).
    End,
    /// The move is done (or over): call the phone back.
    Call,
    /// The phone is back: done.
    Back,
    /// It didn't come back in time: stop waiting, say so.
    GiveUp,
}

/// How long the phone has to come back after the pause began.
pub const PAUSE_FOR: Duration = Duration::from_secs(180);
/// The latest the phone is called back, the move done or not.
pub const CALL_BY: Duration = Duration::from_secs(90);

/// `needs`: the helper waits for the session to end (Waiting, why session); `session`: a wireless session runs;
/// `settled`: the helper is past the move (an address, online, or a definite failure); `pausing`: (age, called).
pub fn pause_step(pausing: Option<(Duration, bool)>, needs: bool, session: bool, settled: bool) -> PauseDo {
    match pausing {
        None if needs && session => PauseDo::End,
        None => PauseDo::Nothing,
        Some((age, _)) if age >= PAUSE_FOR => PauseDo::GiveUp,
        Some((_, true)) if session => PauseDo::Back,
        Some((age, false)) if !session && (settled || age >= CALL_BY) => PauseDo::Call,
        Some(_) => PauseDo::Nothing,
    }
}

struct Inner {
    cfg: NetConfig,
    view: Mutex<NetView>,
    tx: Mutex<Option<Sender<Cmd>>>,
    country: Mutex<String>,
    session: Mutex<bool>,
}

/// The handle the ui-up thread, the display thread and the UI share.
#[derive(Clone)]
pub struct Net(Arc<Inner>);

impl Default for Net {
    fn default() -> Self {
        Net::new(NetConfig::default())
    }
}

/// A poisoned lock still holds a whole value.
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Net {
    pub fn new(cfg: NetConfig) -> Net {
        Net(Arc::new(Inner { cfg, view: Mutex::default(), tx: Mutex::default(), country: Mutex::new("IN".into()), session: Mutex::default() }))
    }

    pub fn view(&self) -> NetView {
        lock(&self.0.view).clone()
    }

    /// ui-up is written: `loaded` says whether it said internet=on. Starts the helper if `on`.
    pub fn ui_up(&self, on: bool, loaded: bool, country: &str) {
        {
            let mut v = lock(&self.0.view);
            // M2: a OneAuto restarted later in the boot goes by root's record of the boot's ui-up, once root wrote it.
            let root = crate::data::read_text(&self.0.cfg.boot_switch, 8).ok().map(|t| t.trim() == "on");
            (v.up, v.loaded) = (true, root.unwrap_or(loaded));
        }
        *lock(&self.0.country) = country.to_string();
        self.set_on(on);
    }

    /// The switch moved (or ui-up came): the helper's thread started, or told to stop.
    pub fn set_on(&self, on: bool) {
        let (up, loaded) = {
            let mut v = lock(&self.0.view);
            v.on = on;
            // ui-up said so, or root's record does (a OneAuto restarted later in the boot).
            v.loaded |= v.up && crate::data::read_text(&self.0.cfg.boot_switch, 8).is_ok_and(|t| t.trim() == "on");
            (v.up, v.loaded)
        };
        let mut tx = lock(&self.0.tx);
        if on && up && loaded && tx.is_none() {
            let (t, rx) = mpsc::channel();
            let first = vec![Cmd::Country(lock(&self.0.country).clone()), Cmd::Session(*lock(&self.0.session))];
            let inner = self.0.clone();
            match std::thread::Builder::new().name("net".into()).spawn(move || run(&inner, &rx, first)) {
                Ok(_) => *tx = Some(t),
                Err(e) => log::warn!("net: no thread: {e}"),
            }
        } else if !on && let Some(t) = tx.take() {
            let _ = t.send(Cmd::Off);
        }
    }

    /// A command from the Network page; dropped while Wi-Fi internet is off.
    pub fn send(&self, c: Cmd) {
        if let Cmd::Country(code) = &c {
            *lock(&self.0.country) = code.clone();
        }
        if let Cmd::Join { ssid, .. } | Cmd::Connect(ssid) = &c {
            lock(&self.0.view).connecting = Some((ssid.clone(), std::time::Instant::now()));
        }
        if let Some(t) = lock(&self.0.tx).as_ref() {
            let _ = t.send(c);
        }
    }

    /// pre2: the step OneAuto is at around a hotspot move, for the Network page's line.
    pub fn set_step(&self, step: Option<&str>) {
        lock(&self.0.view).step = step.map(str::to_string);
    }

    /// A wireless Android Auto session started or ended (N1); sent only on a change.
    pub fn session(&self, on: bool) {
        let changed = std::mem::replace(&mut *lock(&self.0.session), on) != on;
        if changed {
            self.send(Cmd::Session(on));
        }
    }
}

/// One command to the helper: a connection, the line, the answer (`ok`, or `no <why>`, logged).
fn deliver(socket: &Path, c: &Cmd) -> std::io::Result<()> {
    let mut s = UnixStream::connect(socket)?;
    s.set_read_timeout(Some(Duration::from_secs(2)))?;
    s.set_write_timeout(Some(Duration::from_secs(2)))?;
    s.write_all(format!("{}\n", c.line()).as_bytes())?;
    let mut answer = String::new();
    BufReader::new((&s).take(64)).read_line(&mut answer)?;
    if answer.trim() != "ok" {
        // The command's words, never its arguments (a name, a passphrase).
        log::warn!("net: the helper refused {:?}: {}", c.line().split(' ').next().unwrap_or(""), answer.trim());
    }
    Ok(())
}

/// The thread: root asked for the helper (again after a backoff while it doesn't answer), the commands delivered in
/// order, the status file read each `every`. `Off` (the switch, or the handle gone) is delivered, then it ends.
fn run(inner: &Inner, rx: &Receiver<Cmd>, first: Vec<Cmd>) {
    let cfg = &inner.cfg;
    let mut pending: VecDeque<Cmd> = first.into();
    let (mut ask_at, mut gap) = (Instant::now(), Duration::from_secs(2));
    let mut read_at = Instant::now();
    let mut ending = false;
    log::info!("net: Wi-Fi internet on");
    loop {
        match rx.recv_timeout(cfg.every.min(Duration::from_millis(500))) {
            Ok(c) => pending.push_back(c),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => pending.push_back(Cmd::Off),
        }
        while let Ok(c) = rx.try_recv() {
            pending.push_back(c);
        }
        while let Some(c) = pending.front() {
            let off = *c == Cmd::Off;
            match deliver(&cfg.socket, c) {
                Ok(()) => {
                    pending.pop_front();
                    ending |= off;
                }
                Err(_) if off => {
                    ending = true; // no helper to stop
                    pending.clear();
                }
                Err(_) => {
                    if Instant::now() >= ask_at {
                        match crate::power::request(&cfg.request, crate::power::Request::StartNet) {
                            Ok(()) => log::info!("net: asked root for the network helper"),
                            Err(e) => log::warn!("net: can't ask root for the network helper ({e}); again in {gap:?}"),
                        }
                        ask_at = Instant::now() + gap;
                        gap = (gap * 2).min(Duration::from_secs(30));
                    }
                    // Scans are only worth it now; the rest waits for the helper.
                    pending.retain(|c| *c != Cmd::Scan);
                    break;
                }
            }
        }
        if ending {
            lock(&inner.view).status = None;
            log::info!("net: Wi-Fi internet off");
            return;
        }
        if Instant::now() >= read_at {
            read_at = Instant::now() + cfg.every;
            // The helper removes it as it stops; a helper that died leaves its last word, and the next command asks
            // root for a new one.
            lock(&inner.view).status = crate::data::read_text(&cfg.status, STATUS_MAX as u64).ok().and_then(|t| Status::parse(&t));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("oneauto-net-client-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn cfg(d: &Path) -> NetConfig {
        NetConfig { socket: d.join("sock"), status: d.join("status"), request: d.join("request"), every: Duration::from_millis(50), boot_switch: d.join("internet") }
    }

    /// A stand-in helper: answers each line `ok` and keeps it.
    fn helper(socket: &Path) -> Arc<Mutex<Vec<String>>> {
        let l = UnixListener::bind(socket).unwrap();
        let got = Arc::new(Mutex::new(Vec::new()));
        let keep = got.clone();
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let mut line = String::new();
                BufReader::new(&s).read_line(&mut line).unwrap();
                lock(&keep).push(line.trim_end().to_string());
                (&s).write_all(b"ok\n").unwrap();
            }
        });
        got
    }

    fn until(what: &str, mut f: impl FnMut() -> bool) {
        let t = Instant::now();
        while !f() {
            assert!(t.elapsed() < Duration::from_secs(5), "{what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// pre2: around a hotspot move with wireless Android Auto running: end the session only when the helper waits for
    /// it, call the phone back once the move is done (or after CALL_BY), done when it is back, never stuck.
    #[test]
    fn pause_wireless_android_auto_for_a_move() {
        let s = Duration::from_secs;
        assert_eq!(pause_step(None, true, true, false), PauseDo::End);
        assert_eq!(pause_step(None, true, false, false), PauseDo::Nothing, "no session: the helper moves by itself");
        assert_eq!(pause_step(None, false, true, false), PauseDo::Nothing);
        assert_eq!(pause_step(Some((s(2), false)), true, true, false), PauseDo::Nothing, "the phone hasn't let go yet");
        assert_eq!(pause_step(Some((s(20), false)), false, false, false), PauseDo::Nothing, "moving");
        assert_eq!(pause_step(Some((s(30), false)), false, false, true), PauseDo::Call, "joined on the new channel");
        assert_eq!(pause_step(Some((CALL_BY, false)), false, false, false), PauseDo::Call, "called back anyway");
        assert_eq!(pause_step(Some((s(40), true)), false, false, true), PauseDo::Nothing, "waiting for the phone");
        assert_eq!(pause_step(Some((s(50), true)), false, true, true), PauseDo::Back);
        assert_eq!(pause_step(Some((PAUSE_FOR, true)), false, false, true), PauseDo::GiveUp);
    }

    #[test]
    fn nothing_runs_before_ui_up_or_while_off() {
        let d = dir("off");
        let net = Net::new(cfg(&d));
        net.set_on(true);
        net.send(Cmd::Scan);
        std::thread::sleep(Duration::from_millis(200));
        assert!(!d.join("request").exists() && lock(&net.0.tx).is_none(), "before ui-up");
        net.ui_up(false, true, "IN");
        assert!(lock(&net.0.tx).is_none(), "off at ui-up");
        net.ui_up(true, false, "IN");
        assert!(lock(&net.0.tx).is_none(), "the Wi-Fi modules weren't loaded this boot");
        assert_eq!(net.view(), NetView { on: true, up: true, loaded: false, ..Default::default() });
        // M2: a OneAuto restarted later in the boot goes by root's record of ui-up.
        std::fs::write(d.join("internet"), "off\n").unwrap();
        net.set_on(true);
        assert!(!net.view().loaded, "root's record says off: the next start-up");
        std::fs::write(d.join("internet"), "on\n").unwrap();
        net.set_on(true);
        assert!(net.view().loaded, "root's record says on");
        net.set_on(false);
        std::fs::write(d.join("internet"), "off\n").unwrap();
        let again = Net::new(cfg(&d));
        again.ui_up(true, true, "IN");
        assert!(!again.view().loaded, "restarted after the switch went on: root's record of the boot's ui-up decides");
    }

    #[test]
    fn asks_root_then_delivers_in_order_and_off_ends_it() {
        let d = dir("deliver");
        // Root's FIFO, held open for reading as oneauto-power holds it.
        rustix::fs::mknodat(rustix::fs::CWD, &d.join("request"), rustix::fs::FileType::Fifo, rustix::fs::Mode::from_raw_mode(0o600), 0).unwrap();
        let mut fifo = std::fs::OpenOptions::new().read(true).custom_flags_nonblock().open(d.join("request")).unwrap();
        let net = Net::new(cfg(&d));
        net.session(true);
        net.ui_up(true, true, "GB");
        net.send(Cmd::Connect(b"Home".to_vec()));
        let mut b = [0u8; 1];
        until("root asked for the helper", || fifo.read(&mut b).is_ok_and(|n| n == 1));
        assert_eq!(&b, b"w");
        let got = helper(&d.join("sock"));
        until("delivered", || lock(&got).len() >= 3);
        assert_eq!(lock(&got)[..3], ["country GB", "session 1", &Cmd::Connect(b"Home".to_vec()).line()]);
        std::fs::write(d.join("status"), "v1\nphase online\n").unwrap();
        until("the status read", || net.view().status.is_some_and(|s| s.phase == oneauto_net::proto::Phase::Online));
        net.session(true);
        net.set_on(false);
        until("off delivered", || lock(&got).last().map(String::as_str) == Some("off"));
        until("the view cleared", || net.view().status.is_none());
        assert_eq!(lock(&got).iter().filter(|l| l.starts_with("session")).count(), 1, "the same session flag isn't sent twice");
    }

    trait NonBlock {
        fn custom_flags_nonblock(&mut self) -> &mut Self;
    }
    impl NonBlock for std::fs::OpenOptions {
        fn custom_flags_nonblock(&mut self) -> &mut Self {
            use std::os::unix::fs::OpenOptionsExt;
            self.custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        }
    }
}
