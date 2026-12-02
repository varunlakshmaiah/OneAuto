// SPDX-License-Identifier: GPL-3.0-or-later
//! The wireless thread (docs/protocol/wireless.md section 2, R115, R125, R128, R131): waits for hci0,
//! registers with BlueZ, runs the pairing window, pages bonded phones, watches for the access point,
//! and serves each RFCOMM fd BlueZ hands over on its own thread (WPP or the HFP link).
//!
//! M5b (docs/design/bluetooth-calls-and-music.md): the HFP link carries calls, the UI's commands reach it through `Wireless::call`, and
//! the first established SLC opens the SCO listener (tier 2), whose calls run the audio bridge (tier 3).

use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::task::{Poll, Waker};
use std::thread::sleep;
use std::time::{Duration, Instant};

use aa_proto::ids::{WPP_INFO_RESPONSE, WPP_START_REQUEST};
use zbus::blocking::Connection;

use crate::bluez;
use crate::calllog::{CallLog, CallWatch};
use crate::hfp::{CODEC_CVSD, CODEC_MSBC, Command, Hf, LineReader, PhoneState};
use crate::sco::{CallAudio, Codec, Controls, Cvsd, LibSbc, Msbc, ScoSide, bridge};
use crate::wpp::{Ap, Wpp, WppIn, WppOut, WppReader};

/// How often the loops look at the clock, the commands and the fds.
const TICK: Duration = Duration::from_millis(100);
/// R125.
pub const PAIR_WINDOW: Duration = Duration::from_secs(120);
/// R131: an SLC that isn't up by then (the phone answered ERROR, say) is dropped until the next page.
pub const SLC_TIMEOUT: Duration = Duration::from_secs(10);
/// R115: a page every 2 s for 30 s, then every 30 s.
const PAGE_FAST: Duration = Duration::from_secs(2);
const PAGE_FAST_FOR: Duration = Duration::from_secs(30);
const PAGE_SLOW: Duration = Duration::from_secs(30);
/// A phone stuck without an AA link gets a fresh attempt this long after it is seen so, doubling per attempt up to
/// RETRY_MAX; a session starts the count again (`retry`).
const RETRY_FIRST: Duration = Duration::from_secs(2);
const RETRY_MAX: Duration = Duration::from_secs(60);
const AA_PORT: u16 = 5277;

pub type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;
/// Opens the SCO listener: the kernel's on the car, a fake in tests.
pub type ScoFactory = Arc<dyn Fn() -> std::io::Result<Box<dyn ScoSide>> + Send + Sync>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum WirelessState {
    #[default]
    Off,
    NoAdapter,
    /// BlueZ is gone, or the profiles and agent aren't registered with it (yet).
    Unavailable,
    Ready,
    Pairing { secs_left: u32, request: Option<Confirmation> },
    Connecting(&'static str),
    Projecting,
    Failed(String),
}

/// A bonded phone, for the paired-phones list: its name, its address, and whether it is on Bluetooth now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Phone {
    pub name: String,
    pub address: String,
    /// On Bluetooth now (hands-free), which is not Android Auto.
    pub connected: bool,
    /// Its Android Auto link is up now: the phone whose wireless session runs, or is starting.
    pub aa: bool,
    /// A Connect the user asked for this phone: how far it got ("Connecting: Bluetooth"), or why it failed
    /// ("Couldn't connect: ..."); empty with none.
    pub progress: String,
    /// From its hands-free link's indicators (round 2, G): signal 0 to 5, and the call state ("In a call",
    /// "Incoming call", "Calling", or empty).
    pub signal: Option<u8>,
    pub call: String,
    /// Its hands-free link's battery indicator (`battchg`, 0 to 5), while the link is up (bug audit L4).
    pub battery: Option<u8>,
    /// It never opens an Android Auto link (a tablet, or wireless Android Auto off in its settings): no fresh pages,
    /// its hands-free link is left up for calls.
    pub no_aa: bool,
    /// O-3: connected for music (an A2DP stream configured with it now), and its "Use for music" turned off.
    pub music: bool,
    pub music_off: bool,
}

/// A hands-free link's indicators that the UI shows: signal, call, callsetup, battchg.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct HfView {
    signal: Option<u8>,
    call: Option<u8>,
    setup: Option<u8>,
    battery: Option<u8>,
}

impl HfView {
    fn call_text(&self) -> &'static str {
        match (self.setup, self.call) {
            (Some(1), _) => "Incoming call",
            (Some(2 | 3), _) => "Calling",
            (_, Some(1)) => "In a call",
            _ => "",
        }
    }
}

/// A Connect asked by the user: the phone, since when, the stage it reached, and why it failed.
#[derive(Clone, Debug)]
struct Attempt {
    address: String,
    since: Instant,
    stage: &'static str,
    failed: Option<String>,
}

/// A Connect that brings no session within this has failed, with its stage's reason.
const CONNECT_WAIT: Duration = Duration::from_secs(20);

/// fb3: a bonded phone refused the car's authentication (its key no longer matches): its row's reason, in full under
/// the paired list.
pub const BOND_BROKEN: &str = "this phone's pairing is no longer valid. Remove OneAuto on the phone and pair again";
/// Bug audit M1: a page answered "br-connection-unknown" holds that phone's pages this long, and only the same answer
/// again after it (or at the user's Connect) marks its bond broken: one such answer may be a transient HCI error.
const UNKNOWN_AGAIN: Duration = Duration::from_secs(60);
/// The same seen while the pairing window is open (fb3, hardware): the lockout is held by the car's own controller
/// too, and only a restart cleared it.
pub const BOND_BROKEN_PAIRING: &str = "this phone's pairing is no longer valid. Remove OneAuto on the phone and pair again. If it keeps failing, restart the head unit";
/// fb3: a pairing the user confirmed with no bond this long after it: the phone's side didn't finish.
const PAIR_FINISH: Duration = Duration::from_secs(20);
pub const PAIR_UNFINISHED: &str = "Pairing didn't finish. On the phone, remove OneAuto from Bluetooth devices, then pair again. If it keeps failing, restart the head unit.";
/// The maintainer's tablet: hands-free with no Android Auto link after at least this many fresh pages, spanning at least
/// NO_AA_SPAN, is a device without it (bug audit L2: three in 14 s marked a phone slow to open its link).
const NO_AA_AFTER: u32 = 3;
const NO_AA_SPAN: Duration = Duration::from_secs(120);
/// How long a device stays marked without Android Auto before its fresh pages are tried again (its Connect, or its own
/// Android Auto link, any time): a day (L2: a week kept a phone whose wireless Android Auto was briefly off).
const NO_AA_FOR: u64 = 24 * 3600;
pub const NO_AA: &str = "Connected for calls. Android Auto isn't available on this device (or wireless Android Auto is off in its settings)";

/// How often the paired-phones list is read again from BlueZ while the UI asks for it.
const LIST_EVERY: Duration = Duration::from_secs(2);

/// A RequestConfirmation on screen: the UI hands it back with the user's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Confirmation {
    /// BlueZ's object path for the phone asking.
    pub device: String,
    /// The 6-digit code to compare with the phone's.
    pub code: u32,
}

impl Confirmation {
    pub fn address(&self) -> String {
        device_address(&self.device)
    }
}

/// What the UI shows; the wireless side writes it.
#[derive(Clone, Default)]
pub struct WirelessStatus(Arc<Mutex<WirelessState>>);

impl WirelessStatus {
    pub fn get(&self) -> WirelessState {
        lock(&self.0).clone()
    }
    fn set(&self, s: WirelessState) {
        *lock(&self.0) = s;
    }
}

pub struct WirelessConfig {
    /// A D-Bus address, or `None` for the system bus.
    pub bus: Option<String>,
    /// The launcher's `ip freq bssid` once hostapd is up, in its root-only directory.
    pub ap_ready: PathBuf,
    /// The launcher's `ssid=` and `psk=` (R120).
    pub ap_conf: PathBuf,
    /// Bonded phones, newest first, one address a line: the paging order.
    pub recent: PathBuf,
    /// RB5: mSBC is offered only while this file exists (and libsbc opens).
    pub msbc_flag: PathBuf,
    /// Devices found to have no Android Auto (a tablet), each with when: `ADDRESS SECONDS` lines.
    pub no_aa: PathBuf,
    /// The car's own record of calls (`calllog`, the maintainer's O-6).
    pub call_log: PathBuf,
    /// O-3, M5 (security review 0.12.0): devices the maintainer said to use for music ("Use for music" on), an address a line;
    /// any other device's A2DP stream is refused (music is off until the maintainer turns it on for that device).
    pub music: PathBuf,
    /// Where calls play and where their mic comes from; `None`: no SCO listener, calls stay on the phone (M5).
    pub call_audio: Option<Arc<dyn CallAudio>>,
    /// Where Bluetooth music plays (O-3); `None`: no A2DP sink endpoint is registered.
    pub music_audio: Option<Arc<dyn crate::a2dp::MusicAudio>>,
    pub sco: ScoFactory,
    pub clock: Clock,
}

impl Default for WirelessConfig {
    fn default() -> Self {
        Self {
            bus: None,
            ap_ready: "/run/oneauto-wireless/ap-ready".into(),
            // R138: root's copy of the data partition's ap.conf, root:oneauto 0640 in root's /run directory.
            ap_conf: "/run/oneauto-wireless/ap.conf".into(),
            // OneAuto's own file, beside its settings: wireless/ is root's (the launcher's ap.conf).
            recent: "/var/lib/oneauto/wireless-phones".into(),
            msbc_flag: "/var/lib/oneauto/hfp-msbc".into(),
            no_aa: "/var/lib/oneauto/wireless-no-aa".into(),
            call_log: "/var/lib/oneauto/call-log".into(),
            music: "/var/lib/oneauto/wireless-music".into(),
            call_audio: None,
            music_audio: None,
            sco: Arc::new(kernel_sco),
            clock: Arc::new(Instant::now),
        }
    }
}

/// What the wireless side needs from the session loop (oneauto's `Phones`).
pub struct PhoneSide {
    /// Opens TCP 5277 on the AP's address.
    pub listen: Box<dyn Fn(SocketAddrV4) -> std::io::Result<()> + Send>,
    /// A USB session runs: WPP sends no StartRequest (R123).
    pub wired: Arc<AtomicBool>,
    /// Any session runs: no paging (R115).
    pub session: Arc<AtomicBool>,
    /// A cable session got past its handshake since the wired flag rose (bug audit H4): only then is the cable's
    /// device leaving a phone leaving, for the hold after it (`after_cable`).
    pub cable_ran: Arc<AtomicBool>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Kind {
    Aa,
    Hfp,
}

/// The agent's pending RequestConfirmation: answered by the user, a Cancel or the window closing.
#[derive(Default)]
pub(crate) struct Pending(Mutex<(Option<bool>, Option<Waker>)>);

impl Pending {
    fn answer(&self, yes: bool) {
        let mut s = lock(&self.0);
        s.0.get_or_insert(yes);
        if let Some(w) = s.1.take() {
            w.wake();
        }
    }

    /// An async wait, so the zbus executor thread isn't blocked while the user decides.
    pub(crate) async fn wait(&self) -> bool {
        std::future::poll_fn(|cx| {
            let mut s = lock(&self.0);
            match s.0 {
                Some(yes) => Poll::Ready(yes),
                None => {
                    s.1 = Some(cx.waker().clone());
                    Poll::Pending
                }
            }
        })
        .await
    }
}

#[derive(Default)]
struct Inner {
    window_until: Option<Instant>,
    want_window: bool,
    want_close: bool,
    /// The paired-phones list (newest first), when it was read, whether the UI asked for it since; the phone to
    /// connect next, and the one to forget.
    phones: Vec<Phone>,
    listed_at: Option<Instant>,
    want_list: bool,
    want_connect: Option<String>,
    want_forget: Option<String>,
    /// The phone whose Android Auto link is up (its address), and the user's Connect in progress.
    aa_device: Option<String>,
    /// Each hands-free link's indicators, by the phone's address (at most 8).
    hf: Vec<(String, HfView)>,
    attempt: Option<Attempt>,
    /// After the cable's phone leaves: stay quiet until Connect (`after_cable`), and whether that is what to do.
    hold: bool,
    reconnect_after_cable: bool,
    want_power: Option<bool>,
    powered: bool,
    /// Profiles and agent registered with the BlueZ running now.
    live: bool,
    /// org.bluez's unique name, from NameOwnerChanged.
    owner: Option<String>,
    pending: Option<(Confirmation, Arc<Pending>)>,
    /// The device the user said yes to in this window: the only one trust_new trusts; and when (fb3: no bond 20 s
    /// after it is a pairing that didn't finish).
    confirmed: Option<String>,
    confirmed_at: Option<Instant>,
    /// fb3: bonded phones that refused the car's authentication (by address, at most 8): never paged again until they
    /// pair again, connect by themselves, are forgotten, or the user's Connect tries once more.
    broken: Vec<(String, &'static str)>,
    /// Bug audit M1: bonded phones whose last page came back with BlueZ's catch-all "br-connection-unknown", and when
    /// (at most 8): not paged for UNKNOWN_AGAIN; the same answer after that is a broken bond.
    suspect: Vec<(String, Instant)>,
    /// Devices that keep hands-free but never open Android Auto (the maintainer's tablet), with when that was found (Unix
    /// seconds): no fresh pages for NO_AA_FOR, or until Connect; at most 8, kept in `no_aa_path`.
    no_aa: Vec<(String, u64)>,
    /// O-3, M5: devices used for music (at most 8), kept in `music_path`.
    music: Vec<String>,
    ap: Option<Ap>,
    address: Option<String>,
    /// AA RFCOMM links being served now.
    aa_links: usize,
    /// Bug audit H2: every established HFP link, oldest first (at most 8), each with its own call; `current` is the one
    /// the Phone screen shows and the UI's commands go to.
    links: Vec<HfpLink>,
    /// The phone whose call's SCO link is up (its address).
    audio: Option<String>,
}

/// An established HFP link, as the UI and the SCO side reach it, and its call as its HF last published it.
#[derive(Clone)]
struct HfpLink {
    device: String,
    address: String,
    commands: mpsc::Sender<Command>,
    codec: Arc<AtomicU8>,
    controls: Arc<Controls>,
    /// Its recents are the phone's merged with the car's call log (O-6).
    state: PhoneState,
    /// When its SLC came up (O-2: a Connect's result).
    up: Instant,
}

impl Inner {
    /// The link a call belongs to (H2): the one whose call's audio plays in the car, else one ringing, else one with a
    /// call set up or running; with no call, the phone running Android Auto, else the newest that isn't a device
    /// without it (a tablet), else the newest.
    fn current(&self) -> Option<&HfpLink> {
        let newest = |f: &dyn Fn(&HfpLink) -> bool| self.links.iter().rev().find(|l| f(l));
        let is = |a: &Option<String>, l: &HfpLink| a.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(&l.address));
        newest(&|l| is(&self.audio, l))
            .or_else(|| newest(&|l| l.state.call.setup == crate::hfp::Setup::Incoming))
            .or_else(|| newest(&|l| !l.state.call.idle()))
            .or_else(|| newest(&|l| is(&self.aa_device, l)))
            .or_else(|| newest(&|l| !is_no_aa(self, &l.address)))
            .or_else(|| self.links.last())
    }
}

impl Shared {
    /// A phone on the cable, or the quiet after it (`after_cable`): no StartRequest and no fresh page. Pages go on only
    /// until a hands-free link is up (`page`), so calls reach the car wired or wireless (RB11).
    fn held(&self) -> bool {
        self.wired.load(Relaxed) || self.lock().hold
    }

    /// A phone's hands-free link is up, so its calls reach the car: a device without Android Auto's (a tablet) doesn't
    /// count, as the phone in the session still needs its own (bug audit H3).
    fn hands_free(&self) -> bool {
        let i = self.lock();
        i.links.iter().any(|l| !is_no_aa(&i, &l.address))
    }

    /// A call is set up or running on any hands-free link, or its audio plays: nothing may disconnect a phone then.
    fn calling(&self) -> bool {
        let i = self.lock();
        i.audio.is_some() || i.links.iter().any(|l| !l.state.call.idle())
    }
}

pub(crate) struct Shared {
    status: WirelessStatus,
    clock: Clock,
    wired: Arc<AtomicBool>,
    session: Arc<AtomicBool>,
    recent: PathBuf,
    conn: OnceLock<Connection>,
    inner: Mutex<Inner>,
    msbc_flag: PathBuf,
    msbc: OnceLock<bool>,
    call_audio: Option<Arc<dyn CallAudio>>,
    music_audio: Option<Arc<dyn crate::a2dp::MusicAudio>>,
    pub(crate) music: crate::a2dp::Music,
    sco: ScoFactory,
    sco_started: AtomicBool,
    /// `WirelessConfig::no_aa`, `music`.
    no_aa_path: PathBuf,
    music_path: PathBuf,
    /// `WirelessConfig::call_log`, and the log, read at the first hands-free link (tier 2).
    call_log_path: PathBuf,
    call_log: Mutex<Option<CallLog>>,
}

impl Shared {
    pub(crate) fn now(&self) -> Instant {
        (self.clock)()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        lock(&self.inner)
    }

    /// `f` on the call log, read from the data partition at its first use. Never with `inner` held by the caller.
    fn with_log<T>(&self, f: impl FnOnce(&mut CallLog) -> T) -> T {
        let mut log = lock(&self.call_log);
        f(log.get_or_insert_with(|| CallLog::load(&self.call_log_path)))
    }

    fn secs_left(&self, until: Instant) -> u32 {
        let left = until.saturating_duration_since(self.now());
        u32::try_from(left.as_millis().div_ceil(1000)).unwrap_or(u32::MAX)
    }

    /// A new pending confirmation, shown on screen; `None` outside the window (checked against the
    /// clock too, in case the wireless thread is late closing it) or while another one is pending (I1).
    pub(crate) fn confirmation(&self, device: String, code: u32) -> Option<Arc<Pending>> {
        let mut i = self.lock();
        let until = i.window_until.filter(|&u| self.now() < u)?;
        if i.pending.is_some() {
            log::info!("wireless: a second pairing request ({device}) while one is pending, rejected");
            return None;
        }
        let p = Arc::new(Pending::default());
        let request = Confirmation { device, code };
        i.pending = Some((request.clone(), p.clone()));
        self.status.set(WirelessState::Pairing { secs_left: self.secs_left(until), request: Some(request) });
        Some(p)
    }

    pub(crate) fn confirmation_over(&self, p: &Arc<Pending>) {
        let mut i = self.lock();
        if i.pending.as_ref().is_some_and(|(_, q)| Arc::ptr_eq(p, q)) {
            i.pending = None;
        }
        if let Some(until) = i.window_until {
            self.status.set(WirelessState::Pairing { secs_left: self.secs_left(until), request: None });
        }
    }

    pub(crate) fn cancel_confirmation(&self) {
        if let Some((_, p)) = self.lock().pending.take() {
            p.answer(false);
        }
    }

    /// NewConnection is honoured only from BlueZ itself.
    pub(crate) fn sent_by_bluez(&self, sender: Option<&str>) -> bool {
        let i = self.lock();
        i.owner.is_some() && i.owner.as_deref() == sender
    }

    fn ap(&self) -> Option<Ap> {
        self.lock().ap.clone()
    }

    pub(crate) fn music_audio(&self) -> Option<Arc<dyn crate::a2dp::MusicAudio>> {
        self.music_audio.clone()
    }

    /// O-3: `address`'s "Use for music" is off (M5: the default, until the maintainer turns it on).
    pub(crate) fn no_music(&self, address: &str) -> bool {
        !self.lock().music.iter().any(|a| a.eq_ignore_ascii_case(address))
    }

    /// `address` is the phone whose Android Auto link is up: its music is Android Auto's, not A2DP's.
    pub(crate) fn projecting(&self, address: &str) -> bool {
        self.lock().aa_device.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(address))
    }

    /// RB5: mSBC only with the opt-in file and libsbc; decided once, at the HFP profile's registration (tier 2).
    /// Without the file it costs one stat, and libsbc is never opened.
    pub(crate) fn msbc(&self) -> bool {
        *self.msbc.get_or_init(|| {
            if !self.msbc_flag.exists() {
                return false;
            }
            let ok = LibSbc::new().is_some();
            log::info!("call audio: {}", if ok { "mSBC offered (hfp-msbc)" } else { "mSBC wanted (hfp-msbc), but no libsbc: CVSD only" });
            ok
        })
    }
}

/// The handle the UI keeps: each call is a request the wireless thread carries out within a tick.
#[derive(Clone)]
pub struct Wireless(Arc<Shared>);

impl Wireless {
    pub fn spawn(cfg: WirelessConfig, phones: PhoneSide, status: WirelessStatus) -> Wireless {
        let inner = Mutex::new(Inner { powered: true, ..Inner::default() });
        let (wired, session, recent) = (phones.wired.clone(), phones.session.clone(), cfg.recent.clone());
        let sh = Arc::new(Shared {
            status,
            clock: cfg.clock.clone(),
            wired,
            session,
            recent,
            conn: OnceLock::new(),
            inner,
            msbc_flag: cfg.msbc_flag.clone(),
            msbc: OnceLock::new(),
            call_audio: cfg.call_audio.clone(),
            music_audio: cfg.music_audio.clone(),
            music: crate::a2dp::Music::default(),
            sco: cfg.sco.clone(),
            sco_started: AtomicBool::new(false),
            no_aa_path: cfg.no_aa.clone(),
            music_path: cfg.music.clone(),
            call_log_path: cfg.call_log.clone(),
            call_log: Mutex::new(None),
        });
        let run_sh = sh.clone();
        if let Err(e) = std::thread::Builder::new().name("wireless".into()).spawn(move || run(cfg, phones, run_sh)) {
            log::error!("wireless: no thread: {e}");
        }
        Wireless(sh)
    }

    /// Discoverable and pairable for 120 s (R125).
    pub fn pair_window(&self) {
        self.0.lock().want_window = true;
    }

    /// The bonded phones, newest first in the paging order, as last read from BlueZ (every LIST_EVERY while asked).
    pub fn phones(&self) -> Vec<Phone> {
        let mut i = self.0.lock();
        i.want_list = true;
        // The hands-free indicators as they are now, not as the last BlueZ read found them.
        let mut phones = i.phones.clone();
        for p in &mut phones {
            if let Some((_, hf)) = i.hf.iter().find(|(a, _)| a.eq_ignore_ascii_case(&p.address)) {
                (p.signal, p.call, p.battery) = (hf.signal, hf.call_text().to_string(), hf.battery);
            }
        }
        phones
    }

    /// Connect (the paired list, Home's card): wireless Android Auto with this phone now. It goes first in the paging
    /// order; on Bluetooth without an Android Auto link it gets a fresh page, else a page; `phones()` shows the progress,
    /// or why it failed. Not while a session runs (one phone projects at a time).
    pub fn connect_now(&self, address: &str) {
        self.0.lock().want_connect = Some(address.to_string());
    }

    /// What follows the cable's phone leaving (the `after_unplug` setting): `wait` keeps the wireless side quiet (no
    /// page, no StartRequest) until Connect or the next boot; else it pages again as before.
    pub fn after_cable(&self, wait: bool) {
        self.0.lock().reconnect_after_cable = !wait;
    }

    /// O-3: "Use for music" for this device, kept on the data partition: off (M5: every device's, until the maintainer turns
    /// it on), its A2DP stream is refused (it plays on its own speaker), and the one up now is dropped at the next tick.
    pub fn use_for_music(&self, address: &str, on: bool) {
        let list = {
            let mut i = self.0.lock();
            i.music.retain(|a| !a.eq_ignore_ascii_case(address));
            if on {
                if i.music.len() == 8 {
                    i.music.remove(0);
                }
                i.music.push(address.to_string());
            }
            i.listed_at = None;
            i.music.clone()
        };
        log::info!("music: {address} {} for music", if on { "used" } else { "not used" });
        let text: String = list.iter().map(|a| format!("{a}\n")).collect();
        if let Err(e) = oneauto_data::write_atomic(&self.0.music_path, text.as_bytes()) {
            log::warn!("wireless: {}: {e}", self.0.music_path.display());
        }
    }

    /// Forgets a phone: BlueZ removes its bond, and it leaves the paging order.
    pub fn forget(&self, address: &str) {
        self.0.lock().want_forget = Some(address.to_string());
    }

    /// Closes the pairing window now (the panel's Cancel, or leaving its page); nothing if it isn't open.
    pub fn close_pair_window(&self) {
        let mut i = self.0.lock();
        (i.want_window, i.want_close) = (false, true);
    }

    /// Answers the pending RequestConfirmation, if it is the one `shown`; any other pending one is rejected (I1).
    pub fn confirm(&self, shown: &Confirmation, yes: bool) {
        let mut i = self.0.lock();
        let Some((pending, p)) = i.pending.take() else { return };
        let yes = yes && pending == *shown;
        if &pending != shown {
            log::warn!("wireless: the answer was for another pairing request; {} rejected", pending.device);
        }
        if yes {
            (i.confirmed, i.confirmed_at) = (Some(pending.device), Some(self.0.now()));
        }
        p.answer(yes);
    }

    /// R126: off powers the adapter off at once.
    pub fn power(&self, on: bool) {
        self.0.lock().want_power = Some(on);
    }

    /// The adapter's address once hci0 is up: channel 10's `car_address` (R124).
    pub fn address(&self) -> Option<String> {
        self.0.lock().address.clone()
    }

    /// What the Phone screen shows (RB13): the call of the link it belongs to (`Inner::current`), its recents merged
    /// with the car's own call log (O-6) by its link's thread.
    pub fn phone(&self) -> PhoneState {
        let i = self.0.lock();
        let Some(l) = i.current() else { return PhoneState::default() };
        let audio = i.audio.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(&l.address));
        PhoneState { audio, muted: l.controls.muted.load(Relaxed), ..l.state.clone() }
    }

    /// Answer, hang up, dial, DTMF or fetch the recents, on the link the call belongs to, within a tick.
    pub fn call(&self, c: Command) {
        match self.0.lock().current() {
            Some(l) => drop(l.commands.send(c)),
            None => log::info!("phone: no phone connected"),
        }
    }

    /// w1-calls: the call's audio goes back to the handset: the car releases its SCO link, and the call goes on on the
    /// phone. Nothing without a call's audio in the car.
    pub fn audio_to_phone(&self) {
        let i = self.0.lock();
        let playing = |l: &&HfpLink| i.audio.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(&l.address));
        if let Some(l) = i.links.iter().find(playing) {
            log::info!("call audio: moved to the phone");
            l.controls.release.store(true, Relaxed);
        }
    }

    /// Bluetooth music's stream as the UI shows it (O-3): the one playing, else the newest configured.
    pub fn music(&self) -> Option<crate::a2dp::MusicView> {
        crate::a2dp::view(&self.0)
    }

    /// AVRCP: play, pause, next, previous, stop or a seek for the Bluetooth music phone, within a tick.
    pub fn music_cmd(&self, c: crate::avrcp::MusicCmd) {
        crate::a2dp::command(&self.0, c);
    }

    /// Absolute volume: OneAuto's volume (a percent) to the Bluetooth music phone, so its slider follows.
    pub fn music_volume(&self, pct: u8) {
        crate::a2dp::volume(&self.0, pct);
    }

    /// A call is set up or running on any hands-free link, or its audio plays.
    pub fn calling(&self) -> bool {
        self.0.calling()
    }

    /// The car's mic sends silence while on; each call starts unmuted.
    pub fn mute(&self, on: bool) {
        if let Some(l) = self.0.lock().current() {
            l.controls.muted.store(on, Relaxed);
        }
    }
}

static BONDED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Whether BlueZ holds a bond for `address` (channel 10's `already_paired`); a plain fn for `HeadUnitConfig`.
pub fn bonded(address: &str) -> bool {
    lock(&BONDED).iter().any(|a| a.eq_ignore_ascii_case(address))
}

/// R128: `wireless: <stage> <uptime>s`.
fn stage(name: &str) {
    let up = std::fs::read_to_string("/proc/uptime").ok().and_then(|s| s.split_whitespace().next().map(str::to_string));
    log::info!("wireless: {name} {}s", up.as_deref().unwrap_or("?"));
}

/// zbus has no method timeout of its own: a hung bluetoothd must not hang the wireless thread. Long
/// enough for a page (ConnectProfile), which can take several seconds.
const METHOD_TIMEOUT: Duration = Duration::from_secs(25);
/// I2: a failed registration is retried after 1 s, doubling up to 30 s.
const REGISTER_RETRY: Duration = Duration::from_secs(1);
const REGISTER_RETRY_MAX: Duration = Duration::from_secs(30);

fn bus(cfg: &WirelessConfig) -> zbus::Result<Connection> {
    let b = match &cfg.bus {
        Some(a) => zbus::blocking::connection::Builder::address(a.as_str())?,
        None => zbus::blocking::connection::Builder::system()?,
    };
    b.method_timeout(METHOD_TIMEOUT).build()
}

/// Follows org.bluez's owner (NameOwnerChanged), so a bluetoothd restart is seen.
fn watch_owner(conn: &Connection, sh: &Arc<Shared>) -> zbus::Result<()> {
    let dbus = zbus::blocking::fdo::DBusProxy::new(conn)?;
    let changes = dbus.receive_name_owner_changed_with_args(&[(0, "org.bluez")])?; // subscribed before the first look
    sh.lock().owner = dbus.get_name_owner("org.bluez".try_into()?).ok().map(|o| o.to_string());
    let sh = sh.clone();
    std::thread::Builder::new()
        .name("bt-owner".into())
        .spawn(move || {
            let owners = changes.filter_map(|c| c.args().ok().map(|a| a.new_owner().as_ref().map(|o| o.to_string())));
            follow_owner(owners, &sh);
        })
        .map(drop)
        .map_err(|e| zbus::Error::Failure(e.to_string()))
}

/// Keeps `owner` current; the stream ends only with the bus connection, after which nothing works.
// shortcut: no reconnect to the bus, Bluetooth stays Unavailable until a restart; reconnect if this shows up on hardware.
fn follow_owner(owners: impl Iterator<Item = Option<String>>, sh: &Shared) {
    for owner in owners {
        sh.lock().owner = owner;
    }
    log::error!("wireless: the D-Bus connection ended; Bluetooth unavailable until restart");
    sh.lock().owner = None;
    sh.status.set(WirelessState::Unavailable);
}

/// Registration with the BlueZ running now: done again whenever its owner changes (I2).
struct Registration {
    /// The maintainer the registrations were made with.
    with: Option<String>,
    retry_at: Option<Instant>,
    backoff: Duration,
    /// Real time: the no-adapter poll doesn't follow the injected clock.
    scan_at: std::time::Instant,
    said_no_adapter: bool,
    said_no_bluez: bool,
}

impl Registration {
    fn tick(&mut self, conn: &Connection, sh: &Arc<Shared>) {
        let owner = sh.lock().owner.clone();
        if owner == self.with {
            return;
        }
        if self.with.take().is_some() {
            log::warn!("wireless: BlueZ went away; registering again when it is back");
            let mut i = sh.lock();
            i.live = false;
            i.window_until = None;
            drop(i);
            sh.cancel_confirmation();
            crate::a2dp::reset(sh);
            self.retry_at = None;
            self.backoff = REGISTER_RETRY;
        }
        let Some(owner) = owner else {
            if !self.said_no_bluez {
                log::info!("wireless: BlueZ isn't on the bus; waiting");
                self.said_no_bluez = true;
            }
            sh.status.set(WirelessState::Unavailable);
            return;
        };
        if self.retry_at.is_some_and(|t| sh.now() < t) || std::time::Instant::now() < self.scan_at {
            return;
        }
        // shortcut: polls GetManagedObjects each second rather than waiting on InterfacesAdded; a signal stream if this shows up in a trace.
        let Some(scan) = bluez::scan(conn) else {
            if !self.said_no_adapter {
                log::info!("wireless: no Bluetooth adapter (hci0); waiting for one");
                self.said_no_adapter = true;
            }
            sh.status.set(WirelessState::NoAdapter);
            self.scan_at = std::time::Instant::now() + Duration::from_secs(1);
            return;
        };
        stage("hci0");
        if let Err(e) = bluez::register(conn, sh) {
            log::warn!("wireless: registering with BlueZ failed ({e}); again in {}s", self.backoff.as_secs());
            sh.status.set(WirelessState::Unavailable);
            self.retry_at = Some(sh.now() + self.backoff);
            self.backoff = (self.backoff * 2).min(REGISTER_RETRY_MAX);
            return;
        }
        // I3: outside the window the adapter is neither pairable nor discoverable, whatever BlueZ restored.
        for p in ["Discoverable", "Pairable"] {
            if let Err(e) = bluez::set_adapter(conn, p, false) {
                log::warn!("wireless: {p}=false: {e}");
            }
        }
        log::info!("wireless: profiles and agent registered");
        {
            let mut i = sh.lock();
            i.address = Some(scan.address.clone());
            i.powered = scan.powered;
            i.live = true;
        }
        sh.status.set(if scan.powered { WirelessState::Ready } else { WirelessState::Off });
        (self.with, self.retry_at, self.backoff, self.said_no_adapter, self.said_no_bluez) = (Some(owner), None, REGISTER_RETRY, false, false);
    }
}

fn run(cfg: WirelessConfig, phones: PhoneSide, sh: Arc<Shared>) {
    sh.status.set(WirelessState::Unavailable); // on, but no D-Bus yet: not Off
    sh.lock().no_aa = load_no_aa(&cfg.no_aa, unix_now());
    let music = oneauto_data::read_text(&cfg.music, RECENT_MAX).unwrap_or_default();
    sh.lock().music = music.lines().filter(|a| a.len() == 17).take(8).map(str::to_string).collect();
    let mut logged = false;
    let conn = loop {
        match bus(&cfg).and_then(|c| watch_owner(&c, &sh).map(|()| c)) {
            Ok(c) => break c,
            Err(e) if !logged => {
                log::info!("wireless: no D-Bus yet ({e}); waiting");
                logged = true;
            }
            Err(_) => {}
        }
        sleep(Duration::from_secs(1));
    };
    let _ = sh.conn.set(conn.clone());
    let (page_conn, page_sh) = (conn.clone(), sh.clone());
    if let Err(e) = std::thread::Builder::new().name("bt-page".into()).spawn(move || page(&page_conn, &page_sh)) {
        log::error!("wireless: no paging thread: {e}");
    }
    let mut reg = Registration {
        with: None,
        retry_at: None,
        backoff: REGISTER_RETRY,
        scan_at: std::time::Instant::now(),
        said_no_adapter: false,
        said_no_bluez: false,
    };
    let mut ap_logged = false;
    let mut ap_seen: Option<std::time::SystemTime> = None;
    let mut was_session = false;
    let mut was_wired = false;
    loop {
        reg.tick(&conn, &sh);
        if sh.lock().live {
            commands(&conn, &sh);
            window(&conn, &sh);
            crate::a2dp::tick(&conn, &sh);
        }
        let first = ap_seen.is_none();
        if let Some(read) = fresh_ap(&cfg, &mut ap_seen) {
            match read {
                Ok(ap) if first => listen(&phones, &sh, ap),
                // N-1 (docs/design/network-design.md N4): root moved the hotspot to Wi-Fi internet's channel between
                // sessions; WPP gives the next phone the new frequency. The listener's address stays.
                Ok(ap) => {
                    log::info!("wireless: the hotspot is on {} MHz now", ap.freq_mhz);
                    sh.lock().ap = Some(ap);
                }
                Err(e) if !ap_logged => {
                    log::warn!("wireless: access point details unreadable ({e}); retrying");
                    ap_logged = true;
                }
                Err(_) => {}
            }
        }
        let session = sh.session.load(Relaxed);
        if was_session && !session && matches!(sh.status.get(), WirelessState::Projecting | WirelessState::Connecting(_)) {
            sh.status.set(WirelessState::Ready);
        }
        was_session = session;
        // The maintainer (round 2): unplugging the cable is getting out of the car; wireless waits for Connect. Not after a
        // device that never ran Android Auto on it (a charging tablet the cable's side gave up on: bug audit H4).
        let wired = sh.wired.load(Relaxed);
        if was_wired && !wired && phones.cable_ran.swap(false, Relaxed) {
            let mut i = sh.lock();
            if !i.reconnect_after_cable && !i.hold {
                i.hold = true;
                log::info!("wireless: the cable's phone left; quiet until Connect (Settings: after unplugging)");
            }
        }
        was_wired = wired;
        sleep(TICK);
    }
}

fn listen(phones: &PhoneSide, sh: &Shared, ap: Ap) {
    let addr = match ap.ip.parse::<Ipv4Addr>() {
        Ok(ip) => SocketAddrV4::new(ip, AA_PORT),
        Err(e) => {
            log::error!("wireless: access point address {:?}: {e}", ap.ip);
            return;
        }
    };
    match (phones.listen)(addr) {
        Ok(()) => log::info!("wireless: listening on {addr}"),
        Err(e) => log::error!("wireless: can't listen on {addr}: {e}"),
    }
    sh.lock().ap = Some(ap);
}

/// The hotspot's details when `ap-ready` is new or root wrote it again since `seen` (its modification time; root
/// renames a whole new file over it), else `None`. One stat a tick.
fn fresh_ap(cfg: &WirelessConfig, seen: &mut Option<std::time::SystemTime>) -> Option<Result<Ap, String>> {
    let t = std::fs::metadata(&cfg.ap_ready).and_then(|m| m.modified()).ok()?;
    if *seen == Some(t) {
        return None;
    }
    let ap = read_ap(&cfg.ap_ready, &cfg.ap_conf);
    if ap.is_ok() {
        *seen = Some(t);
    }
    Some(ap)
}

/// `ap-ready` is `ip freq bssid`; `ap.conf` has `ssid=` and `psk=`. The psk is never in an error.
fn read_ap(ready: &Path, conf: &Path) -> Result<Ap, String> {
    let r = std::fs::read_to_string(ready).map_err(|e| format!("{}: {e}", ready.display()))?;
    let mut f = r.split_whitespace();
    let (Some(ip), Some(freq), Some(bssid)) = (f.next(), f.next(), f.next()) else { return Err(format!("{}: not `ip freq bssid`", ready.display())) };
    let freq_mhz = freq.parse().map_err(|_| format!("{}: frequency {freq:?}", ready.display()))?;
    let c = std::fs::read_to_string(conf).map_err(|e| format!("{}: {e}", conf.display()))?;
    let get = |k: &str| c.lines().find_map(|l| l.strip_prefix(k)).map(str::to_string);
    let (Some(ssid), Some(psk)) = (get("ssid="), get("psk=")) else { return Err(format!("{}: no ssid= or psk=", conf.display())) };
    Ok(Ap { ip: ip.into(), port: AA_PORT, ssid, psk, bssid: bssid.into(), freq_mhz })
}

fn commands(conn: &Connection, sh: &Shared) {
    let (want_window, want_power, want_close) = {
        let mut i = sh.lock();
        (std::mem::take(&mut i.want_window), i.want_power.take(), std::mem::take(&mut i.want_close))
    };
    phone_commands(conn, sh);
    if want_close && sh.lock().window_until.is_some() {
        close_window(conn, sh);
        sh.status.set(WirelessState::Ready);
    }
    if let Some(on) = want_power {
        if let Err(e) = bluez::set_adapter(conn, "Powered", on) {
            log::warn!("wireless: Powered={on}: {e}");
        }
        sh.lock().powered = on;
        if !on {
            close_window(conn, sh);
        }
        log::info!("wireless: adapter powered {}", if on { "on" } else { "off" });
        sh.status.set(if on { WirelessState::Ready } else { WirelessState::Off });
    }
    if want_window && sh.lock().powered {
        // The window first, then the adapter: a request BlueZ passes on as soon as it is pairable finds the window
        // open (it was rejected as outside it), and the status, written under the lock, never hides its code.
        let until = sh.now() + PAIR_WINDOW;
        {
            let mut i = sh.lock();
            i.window_until = Some(until);
            (i.confirmed, i.confirmed_at) = (None, None);
            sh.status.set(WirelessState::Pairing { secs_left: sh.secs_left(until), request: i.pending.as_ref().map(|(c, _)| c.clone()) });
        }
        for p in ["Pairable", "Discoverable"] {
            if let Err(e) = bluez::set_adapter(conn, p, true) {
                log::warn!("wireless: {p}=true: {e}");
            }
        }
        log::info!("wireless: pairing window open for {}s", PAIR_WINDOW.as_secs());
    }
}

/// The paired-phones list's commands, and the list itself while the UI asks for it.
fn phone_commands(conn: &Connection, sh: &Shared) {
    attempt_tick(sh);
    let (connect, forget, list) = {
        let mut i = sh.lock();
        let due = i.listed_at.is_none_or(|t| t.elapsed() >= LIST_EVERY);
        (i.want_connect.take(), i.want_forget.take(), std::mem::take(&mut i.want_list) && due)
    };
    if connect.is_none() && forget.is_none() && !list {
        return;
    }
    let Some(scan) = bluez::scan(conn) else { return };
    let device = |address: &str| scan.devices.iter().find(|d| d.paired && d.address.eq_ignore_ascii_case(address));
    if let Some(address) = connect {
        remember(&sh.recent, &address);
        let failed = |why: &str| Some(why.to_string());
        let mut attempt = Attempt { address: address.clone(), since: sh.now(), stage: "Bluetooth", failed: None };
        match device(&address) {
            // One phone projects at a time: a cable session, or another phone's, ends first.
            _ if sh.session.load(Relaxed) || sh.wired.load(Relaxed) => attempt.failed = failed("Android Auto is running already; end it first"),
            None => attempt.failed = failed("it isn't paired any more"),
            Some(d) => {
                log::info!("wireless: Connect {address}");
                {
                    let now = sh.now();
                    let mut i = sh.lock();
                    i.hold = false; // the user's choice ends the quiet after the cable
                    // It tries a refused bond once more: the same answer marks it again at once (M1).
                    if i.broken.iter().any(|(a, _)| a.eq_ignore_ascii_case(&address)) {
                        i.broken.retain(|(a, _)| !a.eq_ignore_ascii_case(&address));
                        suspect(&mut i, &address, now);
                    }
                }
                set_no_aa(sh, &address, false); // and a device without Android Auto too
                // On Bluetooth with no Android Auto link, the phone opens one only after a new hands-free connection.
                if d.connected && sh.lock().aa_links == 0 && !sh.calling() && let Err(e) = bluez::disconnect(conn, &d.path) {
                    log::info!("wireless: disconnect {address}: {e}");
                }
                match bluez::connect_profile(conn, &d.path, bluez::HFP_AG_UUID) {
                    Ok(()) => {
                        stage("paged");
                        page_ok(sh, &address);
                    }
                    Err(e) => match page_failed(sh, &address, &e, true) {
                        Some(why) => attempt.failed = Some(why.into()),
                        None => {
                            log::info!("wireless: page {address}: {e}");
                            attempt.failed = Some(format!("the phone didn't answer on Bluetooth ({})", page_error(&e)));
                        }
                    },
                }
            }
        }
        if let Some(why) = &attempt.failed {
            log::info!("wireless: Connect {address}: {why}");
        }
        sh.lock().attempt = Some(attempt);
    }
    if let Some(address) = forget {
        unremember(&sh.recent, &address);
        forget_state(&mut sh.lock(), &address);
        set_no_aa(sh, &address, false);
        sh.with_log(|log| {
            log.forget(&address);
            log.save(&sh.call_log_path);
        });
        match device(&address).map(|d| bluez::remove_device(conn, &d.path)) {
            Some(Ok(())) => log::info!("wireless: {address} forgotten"),
            Some(Err(e)) => log::warn!("wireless: forget {address}: {e}"),
            None => log::info!("wireless: forget {address}: not bonded"),
        }
    }
    let after = bluez::scan(conn); // a forgotten phone is gone from it
    publish(sh, &after.as_ref().unwrap_or(&scan).devices);
}

/// BlueZ's page error in words.
fn page_error(e: &zbus::Error) -> String {
    match e {
        zbus::Error::MethodError(name, text, _) if name.as_str().ends_with("Failed") && text.as_deref().is_some_and(|t| t.contains("page-timeout")) => {
            "out of range, or its Bluetooth is off".into()
        }
        zbus::Error::MethodError(name, _, _) if name.as_str().ends_with("InProgress") => "Bluetooth is still busy with it".into(),
        e => e.to_string().chars().take(80).collect(),
    }
}

/// The user's Connect: done once a session runs; failed, with its stage's reason, after CONNECT_WAIT without one. The
/// maintainer's O-2: a device it brought onto hands-free (a link up since the Connect began) that opened no Android Auto
/// link is no failure: it is connected for calls and marked as a device without Android Auto (its row says so), and the
/// attempt ends. A link from before (a call kept Connect from its fresh page) proves nothing.
fn attempt_tick(sh: &Shared) {
    let session = sh.session.load(Relaxed);
    let now = sh.now();
    let mut i = sh.lock();
    let Some(address) = i.attempt.as_ref().map(|a| a.address.clone()) else { return };
    let since = i.attempt.as_ref().map_or(now, |a| a.since);
    let on_hands_free = i.links.iter().any(|l| l.address.eq_ignore_ascii_case(&address) && l.up >= since);
    let Some(a) = i.attempt.as_mut() else { return };
    let over = a.failed.is_none() && now.saturating_duration_since(a.since) >= CONNECT_WAIT;
    let calls_only = over && a.stage == "Bluetooth" && on_hands_free;
    if session && a.failed.is_none() {
        log::info!("wireless: Connect {}: Android Auto runs", a.address);
        i.attempt = None;
    } else if calls_only {
        log::info!("wireless: Connect {address}: on hands-free, but no Android Auto link came; connected for calls");
        i.attempt = None;
        drop(i);
        set_no_aa(sh, &address, true);
        return;
    } else if over {
        let why = match a.stage {
            "Bluetooth" => "no Android Auto link came; is wireless Android Auto on in the phone's Android Auto settings?",
            "Android Auto" => "the phone didn't start Android Auto over the link",
            _ => "the phone didn't come over the car's Wi-Fi",
        };
        log::info!("wireless: Connect {}: {why}", a.address);
        a.failed = Some(why.into());
    } else {
        return;
    }
    i.listed_at = None; // the list shows it at once
}

/// The paired-phones list from a scan: the bonded phones, in the paging order, then the rest as BlueZ lists them.
fn publish(sh: &Shared, devices: &[bluez::Device]) {
    let order = recent(&sh.recent);
    let mut phones: Vec<&bluez::Device> = devices.iter().filter(|d| d.paired).collect();
    phones.sort_by_key(|d| order.iter().position(|a| a.eq_ignore_ascii_case(&d.address)).unwrap_or(usize::MAX));
    let music = crate::a2dp::configured(sh);
    let mut i = sh.lock();
    let is = |a: &Option<String>, d: &str| a.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(d));
    i.phones = phones
        .iter()
        .map(|d| {
            let progress = match i.attempt.as_ref().filter(|a| a.address.eq_ignore_ascii_case(&d.address)) {
                Some(Attempt { failed: Some(why), .. }) => format!("Couldn't connect: {why}"),
                Some(a) => format!("Connecting: {}", a.stage),
                None => match i.broken.iter().find(|(a, _)| a.eq_ignore_ascii_case(&d.address)) {
                    Some((_, why)) => format!("Couldn't connect: {why}"),
                    None => String::new(),
                },
            };
            let (on, off) = (music.iter().any(|a| a.eq_ignore_ascii_case(&d.address)), !i.music.iter().any(|a| a.eq_ignore_ascii_case(&d.address)));
            Phone { name: d.name.clone(), address: d.address.clone(), connected: d.connected, aa: is(&i.aa_device, &d.address), progress, no_aa: is_no_aa(&i, &d.address), music: on, music_off: off, ..Default::default() }
        })
        .collect();
    i.listed_at = Some(Instant::now()); // the wall's time, not the wireless clock: a rate, not a protocol timer
}

/// Counts the window down, trusts a phone that paired in it, and closes it at 120 s or on that pairing.
fn window(conn: &Connection, sh: &Shared) {
    let Some(until) = sh.lock().window_until else { return };
    let paired = trust_new(conn, sh);
    if paired || sh.now() >= until {
        close_window(conn, sh);
        sh.status.set(WirelessState::Ready);
        return;
    }
    let unfinished = {
        let mut i = sh.lock();
        let late = i.confirmed_at.is_some_and(|t| sh.now().saturating_duration_since(t) >= PAIR_FINISH);
        late.then(|| i.confirmed.take()).flatten()
    };
    if let Some(device) = unfinished {
        log::info!("wireless: pairing with {device} confirmed, but no bond followed in {} s", PAIR_FINISH.as_secs());
        close_window(conn, sh);
        sh.status.set(WirelessState::Failed(PAIR_UNFINISHED.into()));
        return;
    }
    // The request comes from `pending`, under the lock `confirmation` holds: one read back from the status could
    // miss a request set between that read and this write, and the code would never show.
    let i = sh.lock();
    if matches!(sh.status.get(), WirelessState::Pairing { .. }) {
        sh.status.set(WirelessState::Pairing { secs_left: sh.secs_left(until), request: i.pending.as_ref().map(|(c, _)| c.clone()) });
    }
}

fn close_window(conn: &Connection, sh: &Shared) {
    if sh.lock().window_until.take().is_none() {
        return;
    }
    sh.cancel_confirmation();
    for p in ["Discoverable", "Pairable"] {
        if let Err(e) = bluez::set_adapter(conn, p, false) {
            log::warn!("wireless: {p}=false: {e}");
        }
    }
    log::info!("wireless: pairing window closed");
}

/// Sets the phone the user confirmed Trusted once it is paired and puts it first in the paging order. One that was
/// trusted already (paired again, hardware run 2) is done at once: else the window stayed open, discoverable, 120 s.
fn trust_new(conn: &Connection, sh: &Shared) -> bool {
    let Some(confirmed) = sh.lock().confirmed.clone() else { return false };
    let Some(scan) = bluez::scan(conn) else { return false };
    let mut any = false;
    for d in scan.devices.iter().filter(|d| d.path == confirmed && d.paired) {
        if d.trusted {
            log::info!("wireless: paired again with {}, trusted already", d.address);
            remember(&sh.recent, &d.address);
            fresh_bond(sh, &d.address);
            any = true;
            continue;
        }
        match bluez::set_trusted(conn, &d.path) {
            Ok(()) => {
                log::info!("wireless: paired with {}, now trusted", d.address);
                remember(&sh.recent, &d.address);
                fresh_bond(sh, &d.address);
                any = true;
            }
            Err(e) => log::warn!("wireless: Trusted on {}: {e}", d.address),
        }
    }
    any
}

/// A phone that paired (again): the window's confirmation is used, and nothing of its old bond is left (fb3): no broken
/// mark, no Connect's old reason.
fn fresh_bond(sh: &Shared, address: &str) {
    let mut i = sh.lock();
    (i.confirmed, i.confirmed_at, i.listed_at) = (None, None, None);
    forget_state(&mut i, address);
}

/// What the wireless side keeps about a phone beyond its bond: its broken mark and a Connect's progress or reason.
fn forget_state(i: &mut Inner, address: &str) {
    i.broken.retain(|(a, _)| !a.eq_ignore_ascii_case(address));
    i.suspect.retain(|(a, _)| !a.eq_ignore_ascii_case(address));
    if i.attempt.as_ref().is_some_and(|a| a.address.eq_ignore_ascii_case(address)) {
        i.attempt = None;
    }
}

/// fb3: what BlueZ's answer to a page or a Connect says of the bond. Certain: the phone refused the car's
/// authentication: PIN or Key Missing (0x06, key-missing), BlueZ's own authentication errors, and the strerror texts
/// older BlueZ gave for Authentication Failure and Pairing Not Allowed (0x05, 0x18: EACCES) and Repeated Attempts (0x17,
/// ELOOP: the phone locks a peer out after failures, longer each time). Unknown: BlueZ 5.79 has no word for EACCES or
/// ELOOP, so both come back as its catch-all "br-connection-unknown", as does any errno it has no name for (bug audit
/// M1: Command Disallowed, Unsupported Remote Feature, the adapter resetting). The page failures that are not about the
/// bond (page timeout, refused, busy, aborted, timeout) each have their own word: neither.
#[derive(Debug, PartialEq, Eq)]
enum Refusal {
    Certain,
    Unknown,
    No,
}

fn refusal(e: &zbus::Error) -> Refusal {
    let zbus::Error::MethodError(name, text, _) = e else { return Refusal::No };
    let text = text.as_deref().unwrap_or_default();
    let certain = name.as_str().ends_with(".AuthenticationFailed")
        || name.as_str().ends_with(".AuthenticationRejected")
        || ["br-connection-key-missing", "Permission denied", "Too many levels of symbolic links"].iter().any(|t| text.contains(t));
    match () {
        _ if certain => Refusal::Certain,
        _ if text.contains("br-connection-unknown") => Refusal::Unknown,
        _ => Refusal::No,
    }
}

/// `address`'s page failed with `e` (M1): a certain refusal marks its bond broken at once; "br-connection-unknown" only
/// the second time in a row, UNKNOWN_AGAIN after the first (or at once at the user's Connect, `manual`), its pages held
/// meanwhile. Any other failure ends the count. The reason to show when it marked the bond broken.
fn page_failed(sh: &Shared, address: &str, e: &zbus::Error, manual: bool) -> Option<&'static str> {
    let now = sh.now();
    let mut i = sh.lock();
    let at = i.suspect.iter().position(|(a, _)| a.eq_ignore_ascii_case(address));
    match (refusal(e), at) {
        (Refusal::Certain, _) => {}
        (Refusal::Unknown, Some(at)) if manual || now.saturating_duration_since(i.suspect[at].1) >= UNKNOWN_AGAIN => {}
        (Refusal::Unknown, Some(_)) => return None,
        (Refusal::Unknown, None) => {
            log::info!("wireless: page {address}: {e}; its pages wait {} s, and a second answer like it means its pairing is no longer valid", UNKNOWN_AGAIN.as_secs());
            suspect(&mut i, address, now);
            return None;
        }
        (Refusal::No, _) => {
            i.suspect.retain(|(a, _)| !a.eq_ignore_ascii_case(address));
            return None;
        }
    }
    i.suspect.retain(|(a, _)| !a.eq_ignore_ascii_case(address));
    drop(i);
    Some(refused(sh, address, e))
}

/// A page of `address` got through: its catch-all answer before was nothing (M1).
fn page_ok(sh: &Shared, address: &str) {
    sh.lock().suspect.retain(|(a, _)| !a.eq_ignore_ascii_case(address));
}

fn suspect(i: &mut Inner, address: &str, now: Instant) {
    i.suspect.retain(|(a, _)| !a.eq_ignore_ascii_case(address));
    if i.suspect.len() == 8 {
        i.suspect.remove(0);
    }
    i.suspect.push((address.to_string(), now));
}

/// Marks `address`'s bond broken after `e`: no more pages to it (each one would lengthen the lockout). Returns the
/// reason to show: during the pairing window it also says to restart (the car's controller holds the lockout too).
fn refused(sh: &Shared, address: &str, e: &zbus::Error) -> &'static str {
    let mut i = sh.lock();
    let why = if i.window_until.is_some() { BOND_BROKEN_PAIRING } else { BOND_BROKEN };
    if !i.broken.iter().any(|(a, _)| a.eq_ignore_ascii_case(address)) && i.broken.len() < 8 {
        log::warn!("wireless: {address} refused the car's authentication ({e}): its pairing is no longer valid on the phone; no more pages to it until it pairs again");
        i.broken.push((address.to_string(), why));
    }
    i.listed_at = None;
    why
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The devices without Android Auto from an earlier boot: `ADDRESS SECONDS` lines younger than NO_AA_FOR, at most 8;
/// anything malformed is skipped, and so is a mark from a clock ahead of this one (L2: the Pi has none of its own, and
/// such a mark lasted until the clock caught up).
fn load_no_aa(path: &Path, now: u64) -> Vec<(String, u64)> {
    let text = oneauto_data::read_text(path, RECENT_MAX).unwrap_or_default();
    let fresh = |at: u64| at <= now && now - at < NO_AA_FOR;
    let entry = |l: &str| l.split_once(' ').and_then(|(a, t)| Some((a.to_string(), t.trim().parse().ok()?))).filter(|(a, at)| a.len() == 17 && fresh(*at));
    text.lines().filter_map(entry).take(8).collect()
}

fn save_no_aa(sh: &Shared, list: &[(String, u64)]) {
    let text: String = list.iter().map(|(a, at)| format!("{a} {at}\n")).collect();
    if let Err(e) = oneauto_data::write_atomic(&sh.no_aa_path, text.as_bytes()) {
        log::warn!("wireless: {}: {e}", sh.no_aa_path.display());
    }
}

fn is_no_aa(i: &Inner, address: &str) -> bool {
    i.no_aa.iter().any(|(a, _)| a.eq_ignore_ascii_case(address))
}

/// Marks (`on`) or clears `address` as a device without Android Auto, here and on the data partition.
fn set_no_aa(sh: &Shared, address: &str, on: bool) {
    let mut i = sh.lock();
    if is_no_aa(&i, address) == on {
        return;
    }
    i.no_aa.retain(|(a, _)| !a.eq_ignore_ascii_case(address));
    if on {
        if i.no_aa.len() == 8 {
            i.no_aa.remove(0);
        }
        i.no_aa.push((address.to_string(), unix_now()));
    }
    i.listed_at = None;
    let list = i.no_aa.clone();
    drop(i);
    save_no_aa(sh, &list);
}

/// The phones, newest first, from the data partition through its helper (re-review N-2): a FIFO, link or directory planted there by an
/// earlier boot reads as an empty list at once, never a wireless thread blocked for ever.
fn recent(path: &Path) -> Vec<String> {
    oneauto_data::read_text(path, RECENT_MAX).map(|s| s.lines().map(str::to_string).collect()).unwrap_or_default()
}
/// The paging order's cap: about 220 addresses; a bigger file reads as no order.
const RECENT_MAX: u64 = 4096;

/// Moves `address` to the front of the paging order, written atomically (G6).
fn remember(path: &Path, address: &str) {
    reorder(path, address, true);
}

/// Takes `address` out of the paging order (a forgotten phone).
fn unremember(path: &Path, address: &str) {
    reorder(path, address, false);
}

fn reorder(path: &Path, address: &str, first: bool) {
    // The wireless and bt-wpp threads both write it, right after a first pairing (M3).
    static WRITING: Mutex<()> = Mutex::new(());
    let _one = lock(&WRITING);
    let mut list = recent(path);
    list.retain(|a| !a.eq_ignore_ascii_case(address));
    if first {
        list.insert(0, address.to_string());
    }
    // The data partition's atomic write: a power cut leaves the old list or the new, and a FIFO, link or directory planted at the file
    // or its temp file neither blocks it nor stops it for good.
    let text = if list.is_empty() { String::new() } else { format!("{}\n", list.join("\n")) };
    if let Err(e) = oneauto_data::write_atomic(path, text.as_bytes()) {
        log::warn!("wireless: {}: {e}", path.display());
    }
}

/// Pages each bonded, trusted phone that isn't connected, newest first, every 2 s for 30 s, then every 30 s, while the
/// adapter is on (R115). A session's end starts the fast pages again. It looks every 2 s, so a phone stuck without an AA
/// link gets its fresh attempt (`retry`) on time whatever the page rhythm.
///
/// RB11 under the wired rules: while a session runs, or a cable phone (or the quiet after it) holds the wireless side,
/// pages go on only until a phone's hands-free link is up, for calls (not a tablet's: H3); WPP sends no StartRequest
/// then, and there is no fresh page.
fn page(conn: &Connection, sh: &Shared) {
    let mut burst: Option<(Instant, Instant)> = None; // (started, next page)
    let mut next_look: Option<Instant> = None;
    let mut stuck = Stuck::default();
    loop {
        sleep(TICK);
        let off = {
            let i = sh.lock();
            !i.powered || !i.live
        };
        let quiet = sh.session.load(Relaxed) || sh.held();
        if off || (quiet && sh.hands_free()) {
            (burst, next_look, stuck) = (None, None, Stuck::default());
            continue;
        }
        if quiet {
            stuck = Stuck::default(); // a fresh page is wireless Android Auto's, never while quiet
        }
        let now = sh.now();
        let look = next_look.get_or_insert(now);
        if now < *look {
            continue;
        }
        while *look <= now {
            *look += PAGE_FAST; // on the 2 s grid, however far the clock moved
        }
        let Some(scan) = bluez::scan(conn) else { continue };
        *lock(&BONDED) = scan.devices.iter().filter(|d| d.paired).map(|d| d.address.clone()).collect();
        publish(sh, &scan.devices);
        let order = recent(&sh.recent);
        let (broken, suspect) = {
            let i = sh.lock();
            (i.broken.clone(), i.suspect.clone())
        };
        // A suspect phone's pages wait UNKNOWN_AGAIN (M1), which also keeps a phone's lockout from growing.
        let held = |d: &bluez::Device| suspect.iter().any(|(a, at)| a.eq_ignore_ascii_case(&d.address) && now.saturating_duration_since(*at) < UNKNOWN_AGAIN);
        let mut phones: Vec<_> = scan.devices.iter().filter(|d| d.paired && d.trusted && !broken.iter().any(|(b, _)| b.eq_ignore_ascii_case(&d.address)) && !held(d)).collect();
        phones.sort_by_key(|d| order.iter().position(|a| a.eq_ignore_ascii_case(&d.address)).unwrap_or(usize::MAX));
        if !quiet && retry(conn, sh, &phones, &mut stuck, now) {
            burst = Some((now, now + PAGE_FAST)); // its page comes at the next look
            continue;
        }
        let (start, next) = *burst.get_or_insert((now, now));
        if now < next {
            continue;
        }
        burst = Some((start, now + if now.saturating_duration_since(start) < PAGE_FAST_FOR { PAGE_FAST } else { PAGE_SLOW }));
        // A connected phone is not paged: BlueZ answers that at once and nothing happens (hardware run 2). While quiet,
        // a device without Android Auto isn't either: the pages are for the session's phone's hands-free link (H3).
        let no_aa = sh.lock().no_aa.clone();
        let quiet_skip = |d: &&&bluez::Device| quiet && no_aa.iter().any(|(a, _)| a.eq_ignore_ascii_case(&d.address));
        for d in phones.iter().filter(|d| !d.connected).filter(|d| !quiet_skip(d)) {
            if (sh.session.load(Relaxed) || sh.held()) && sh.hands_free() {
                break;
            }
            match bluez::connect_profile(conn, &d.path, bluez::HFP_AG_UUID) {
                Ok(()) => {
                    stage("paged");
                    page_ok(sh, &d.address);
                }
                Err(e) if refusal(&e) != Refusal::No => drop(page_failed(sh, &d.address, &e, false)),
                Err(e) => {
                    page_ok(sh, &d.address); // another failure: the catch-all answer before was nothing (M1)
                    if busy(&e) {
                        stuck.busy = Some(d.path.clone());
                        stuck.since.get_or_insert(now);
                    }
                    log::debug!("wireless: page {}: {e}", d.address)
                }
            }
        }
    }
}

/// A phone that needs a fresh attempt: seen so since when, the attempts since the last session and when the first
/// was, and the phone BlueZ answered a page of with InProgress (or never answered: METHOD_TIMEOUT).
#[derive(Default)]
struct Stuck {
    since: Option<Instant>,
    tries: u32,
    first: Option<Instant>,
    busy: Option<String>,
}

impl Stuck {
    /// 2 s, then 4, 8, 16, 32, then 60 s.
    fn wait(&self) -> Duration {
        RETRY_FIRST.saturating_mul(1 << self.tries.min(5)).min(RETRY_MAX)
    }
}

/// BlueZ still holds an earlier connect to the phone (seen live on the Pi: every later page InProgress).
fn busy(e: &zbus::Error) -> bool {
    match e {
        zbus::Error::MethodError(name, _, _) => name.as_str() == "org.bluez.Error.InProgress",
        zbus::Error::InputOutput(e) => e.kind() == ErrorKind::TimedOut,
        _ => false,
    }
}

/// A phone on Bluetooth with no AA link while the AP is up and no session runs never opens one by itself: the phone
/// opens it after a new HFP connection, and a page of a connected phone is a no-op. Nor does a page of one BlueZ is
/// still connecting get through. So, `Stuck::wait` after it is seen so: Disconnect, which drops what BlueZ holds too,
/// and the next look pages it. Nothing while there is no AP: WPP would have nothing to offer; nor during a call, which
/// the disconnect would cut. True when it disconnected.
fn retry(conn: &Connection, sh: &Shared, phones: &[&bluez::Device], stuck: &mut Stuck, now: Instant) -> bool {
    let (links, ap, no_aa) = {
        let i = sh.lock();
        (i.aa_links, i.ap.is_some(), i.no_aa.clone())
    };
    // A device without Android Auto keeps its hands-free link, and never stands in another phone's way.
    let no_aa = |d: &bluez::Device| no_aa.iter().any(|(a, _)| a.eq_ignore_ascii_case(&d.address));
    let phone = phones.iter().filter(|d| !no_aa(d)).find(|d| d.connected || stuck.busy.as_deref() == Some(d.path.as_str()));
    let Some(d) = phone.filter(|_| links == 0 && ap && !sh.calling()) else {
        stuck.since = None;
        return false;
    };
    let since = *stuck.since.get_or_insert(now);
    if now.saturating_duration_since(since) < stuck.wait() {
        return false;
    }
    let span = stuck.first.map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
    if d.connected && stuck.tries >= NO_AA_AFTER && span >= NO_AA_SPAN {
        log::info!("wireless: {} keeps hands-free but opened no Android Auto link after {} fresh pages in {} s; left connected for calls", d.address, stuck.tries, span.as_secs());
        set_no_aa(sh, &d.address, true);
        *stuck = Stuck::default();
        return false;
    }
    let why = if d.connected { "on Bluetooth with no Android Auto link" } else { "still being connected by BlueZ" };
    log::info!("wireless: {} {why}; disconnecting it for a fresh page (attempt {})", d.address, stuck.tries + 1);
    if let Err(e) = bluez::disconnect(conn, &d.path) {
        log::info!("wireless: disconnect {}: {e}", d.address);
    }
    (stuck.since, stuck.busy, stuck.tries) = (None, None, stuck.tries + 1);
    stuck.first.get_or_insert(now);
    true
}

/// Runs one RFCOMM link on its own thread.
pub(crate) fn serve(kind: Kind, device: String, fd: OwnedFd, sh: Arc<Shared>) {
    let name = match kind {
        Kind::Aa => "bt-wpp",
        Kind::Hfp => "bt-slc",
    };
    let run = move || {
        // An RFCOMM socket is a stream socket: read, write and SO_RCVTIMEO work on it as on this type.
        let s = UnixStream::from(fd);
        if let Err(e) = tick_reads(&s) {
            log::warn!("wireless: {device}: {e}");
            return;
        }
        match kind {
            Kind::Aa => {
                // M1: the passphrase goes only to a bonded, trusted phone, whatever the D-Bus policy lets through.
                let confirmed = sh.lock().confirmed.clone();
                let trusted = sh.conn.get().and_then(bluez::scan).is_some_and(|scan| aa_allowed(&scan.devices, &device, confirmed.as_deref()));
                if !trusted {
                    log::warn!("wireless: AA link from {device}, which isn't bonded and trusted; closed");
                    return;
                }
                remember(&sh.recent, &device_address(&device));
                wpp_link(s, &sh, &device_address(&device))
            }
            Kind::Hfp => slc_link(s, &device, &sh),
        }
        log::info!("wireless: {kind:?} link with {device} closed");
    };
    if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(run) {
        log::error!("wireless: no {name} thread: {e}");
    }
}

/// Makes reads on a link wait up to `TICK`. BlueZ hands the RFCOMM socket over non-blocking, and SO_RCVTIMEO does
/// nothing on a non-blocking socket: every read came straight back and each link thread spun a whole core.
fn tick_reads(s: &UnixStream) -> std::io::Result<()> {
    s.set_nonblocking(false)?;
    s.set_read_timeout(Some(TICK))
}

/// A bonded, trusted phone, or the one the user just confirmed: its first AA link can beat trust_new.
fn aa_allowed(devices: &[bluez::Device], device: &str, confirmed: Option<&str>) -> bool {
    devices.iter().any(|d| d.path == device && d.paired && (d.trusted || confirmed == Some(device)))
}

/// `/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF` is `AA:BB:CC:DD:EE:FF`.
pub(crate) fn device_address(path: &str) -> String {
    path.rsplit_once("/dev_").map_or(path, |(_, a)| a).replace('_', ":")
}

/// Bytes from the phone, `None` when the link is over (closed or broken), empty on a quiet tick.
fn read_some<'b>(s: &mut UnixStream, buf: &'b mut [u8]) -> Option<&'b [u8]> {
    match s.read(buf) {
        Ok(0) => None,
        Ok(n) => Some(&buf[..n]),
        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => Some(&[]),
        Err(e) => {
            log::info!("wireless: read: {e}");
            None
        }
    }
}

/// Counts an AA link as served while it lives.
struct Live<'a>(&'a Shared);

impl Drop for Live<'_> {
    fn drop(&mut self) {
        let mut i = self.0.lock();
        i.aa_links -= 1;
        (i.aa_device, i.listed_at) = (None, None);
    }
}

/// Which stage the user's Connect of `address` reached (the paired list shows it).
fn reached(sh: &Shared, address: &str, stage: &'static str) {
    let mut i = sh.lock();
    if let Some(a) = i.attempt.as_mut().filter(|a| a.address.eq_ignore_ascii_case(address) && a.failed.is_none()) {
        a.stage = stage;
        i.listed_at = None;
    }
}

fn wpp_link(mut s: UnixStream, sh: &Shared, address: &str) {
    stage("RFCOMM");
    set_no_aa(sh, address, false); // it has Android Auto after all
    {
        let mut i = sh.lock();
        i.aa_links += 1;
        (i.aa_device, i.listed_at) = (Some(address.to_string()), None);
    }
    let _live = Live(sh);
    reached(sh, address, "Android Auto");
    sh.status.set(WirelessState::Connecting("RFCOMM"));
    let mut wpp = Wpp::new(sh.now());
    let (mut reader, mut buf, mut have_ap) = (WppReader::default(), [0u8; 4096], false);
    let mut outs = Vec::new();
    loop {
        // The wired flag first, so no StartRequest goes out under a USB session (R123); then whether the session runs.
        outs.extend(wpp.step(WppIn::Wired(sh.held())));
        outs.extend(wpp.step(WppIn::Session(sh.session.load(Relaxed))));
        if !have_ap && let Some(ap) = sh.ap() {
            have_ap = true;
            outs.extend(wpp.step(WppIn::ApReady(ap)));
        }
        outs.extend(wpp.step(WppIn::Started));
        outs.extend(wpp.step(WppIn::Tick(sh.now())));
        for out in outs.drain(..) {
            match out {
                WppOut::Send(bytes) => {
                    match bytes.get(2..4).map(|b| u16::from_be_bytes([b[0], b[1]])) {
                        Some(WPP_START_REQUEST) => {
                            stage("start-request");
                            reached(sh, address, "Wi-Fi");
                        }
                        Some(WPP_INFO_RESPONSE) => stage("info-response"),
                        _ => {}
                    }
                    if let Err(e) = s.write_all(&bytes) {
                        log::info!("wireless: WPP write: {e}");
                        return;
                    }
                }
                WppOut::Joined => {
                    stage("joined");
                    sh.status.set(WirelessState::Projecting);
                }
                WppOut::Failed(reason) => sh.status.set(WirelessState::Failed(reason)),
                WppOut::Done => return,
            }
        }
        let Some(bytes) = read_some(&mut s, &mut buf) else { return };
        reader.push(bytes);
        loop {
            match reader.next() {
                Ok(Some((id, body))) => outs.extend(wpp.step(WppIn::Message(id, &body))),
                Ok(None) => break,
                Err(e) => {
                    log::warn!("wireless: WPP: {e}; dropping the link");
                    return;
                }
            }
        }
    }
}

/// While a hands-free link runs: its indicators, for `Wireless::phones`; gone with it.
struct HfLive<'a>(&'a Shared, String);

impl Drop for HfLive<'_> {
    fn drop(&mut self) {
        self.0.lock().hf.retain(|(a, _)| a != &self.1);
    }
}

/// The HFP link: the SLC (R131's 10 s), then calls. Publishes its call and indicators for the UI, takes the UI's
/// commands, and opens the SCO listener at the first SLC.
fn slc_link(mut s: UnixStream, device: &str, sh: &Arc<Shared>) {
    let start = sh.now();
    let (mut hf, mut lines, mut buf, mut up) = (Hf::new(sh.msbc(), start), LineReader::default(), [0u8; 512], false);
    let (commands, from_ui) = mpsc::channel();
    let link = HfpLink {
        device: device.to_string(),
        address: device_address(device),
        commands,
        codec: Arc::new(AtomicU8::new(CODEC_CVSD)),
        controls: Arc::new(Controls::default()),
        state: PhoneState::default(),
        up: start,
    };
    let _hf = HfLive(sh, link.address.clone());
    // O-6: the call under way, for the car's log; the log's mark when the phone's lists last changed (`merge`).
    let (mut watch, mut fetched) = (CallWatch::default(), 0);
    let (mut out, mut shown) = (vec![hf.hello()], PhoneState::default());
    loop {
        if out.drain(..).any(|c| s.write_all(c.as_bytes()).is_err()) {
            break;
        }
        let Some(bytes) = read_some(&mut s, &mut buf) else { break };
        let now = sh.now();
        // O-6: each call that ends, from every step of the call (a read may hold several lines).
        let mut ended = Vec::new();
        match lines.push(bytes) {
            Ok(ls) => ls.iter().for_each(|l| {
                out.extend(hf.on_line(l, now));
                ended.extend(watch.step(hf.call()));
            }),
            Err(e) => {
                log::warn!("wireless: HFP: {e}; dropping the link");
                break;
            }
        }
        from_ui.try_iter().for_each(|c| out.extend(hf.command(c, now)));
        out.extend(hf.tick(now));
        ended.extend(watch.step(hf.call()));
        let view = HfView { signal: hf.indicator("signal"), call: hf.indicator("call"), setup: hf.indicator("callsetup"), battery: hf.indicator("battchg").map(|b| b.min(5)) };
        {
            let mut i = sh.lock();
            match i.hf.iter().position(|(a, _)| *a == link.address) {
                Some(at) => i.hf[at].1 = view,
                None if i.hf.len() < 8 => i.hf.push((link.address.clone(), view)),
                None => {}
            }
        }
        if !up && hf.established() {
            up = true;
            stage("SLC");
            link_up(sh, &link);
        }
        if up {
            // The SCO side reads these at its accept and during the call; the UI's state goes last.
            link.controls.gain.store(hf.gains().0, Relaxed);
            link.codec.store(hf.codec(), Relaxed);
            let state = hf.state();
            if state != shown || !ended.is_empty() {
                // O-6: a call that ended goes into the car's log; the phone's lists, changed, are read as of now.
                // Merged here, on the link's thread: the display's `phone()` never waits on the log's file write.
                let recents = sh.with_log(|log| {
                    ended.iter().for_each(|(kind, call)| log.add(&link.address, *kind, call));
                    if !ended.is_empty() {
                        log.save(&sh.call_log_path);
                    }
                    if state.recents != shown.recents {
                        fetched = log.seq();
                    }
                    log.merge(&link.address, &state.recents, fetched)
                });
                let mut i = sh.lock();
                if let Some(l) = i.links.iter_mut().find(|l| Arc::ptr_eq(&l.controls, &link.controls)) {
                    l.state = PhoneState { recents, ..state.clone() };
                }
                shown = state;
            }
        }
        if !up && now.saturating_duration_since(start) >= SLC_TIMEOUT {
            log::warn!("wireless: no HFP service-level connection within 10 s; dropped until the next page (R131)");
            break;
        }
    }
    if up {
        link_down(sh, &link);
    }
}

fn link_up(sh: &Arc<Shared>, link: &HfpLink) {
    let up = sh.now();
    let mut i = sh.lock();
    if i.links.len() == 8 {
        i.links.remove(0); // the oldest of eight is forgotten; its thread's state goes with it
    }
    i.links.push(HfpLink { up, ..link.clone() });
    // The bond works: it connected by itself.
    i.broken.retain(|(a, _)| !a.eq_ignore_ascii_case(&link.address));
    i.suspect.retain(|(a, _)| !a.eq_ignore_ascii_case(&link.address));
    drop(i);
    sh.with_log(|_| ()); // read on this thread, not the display's at its first `phone()`
    start_sco(sh);
}

/// The link's call audio ends with it, and the Phone screen forgets its call; another device's call stays (H2).
fn link_down(sh: &Shared, link: &HfpLink) {
    link.controls.stop.store(true, Relaxed);
    sh.lock().links.retain(|l| !Arc::ptr_eq(&l.controls, &link.controls));
}

/// The kernel's SCO listener; none off Linux.
fn kernel_sco() -> std::io::Result<Box<dyn ScoSide>> {
    #[cfg(target_os = "linux")]
    return Ok(Box::new(crate::sco::KernelSco::listen()?));
    #[cfg(not(target_os = "linux"))]
    Err(ErrorKind::Unsupported.into())
}

/// RB6: one SCO listener for the process, opened at the first established SLC, and only with call audio.
fn start_sco(sh: &Arc<Shared>) {
    let Some(audio) = sh.call_audio.clone() else { return };
    if sh.sco_started.swap(true, Relaxed) {
        return;
    }
    let sh = sh.clone();
    if let Err(e) = std::thread::Builder::new().name("bt-sco".into()).spawn(move || sco(&sh, audio.as_ref())) {
        log::error!("call audio: no SCO thread: {e}");
    }
}

/// Accepts each call's SCO link from the phone whose HFP link is up, and runs its audio on this thread (tier 3).
fn sco(sh: &Shared, audio: &dyn CallAudio) {
    let mut side = match (sh.sco)() {
        Ok(s) => s,
        Err(e) => {
            log::warn!("call audio: no SCO listener ({e}); calls stay on the phone");
            return;
        }
    };
    log::info!("call audio: listening for SCO");
    let mut said = false;
    loop {
        let mut picked = None;
        let next = side.next(Duration::from_secs(1), &mut |address| {
            picked = sco_pick(sh, address).map(|(codec, ctl)| (codec, ctl, address.to_string()));
            picked.as_ref().map(|p| p.0)
        });
        let mut link = match next {
            Ok(Some(l)) => l,
            Ok(None) => continue,
            // Wideband refused at the setup (the controller's transparent eSCO, or the phone): CVSD from now on that
            // link, so the phone's next try is narrowband rather than another failure (sub-feature 6).
            Err(e) if picked.as_ref().is_some_and(|p| p.0 == CODEC_MSBC) => {
                let address = picked.map(|p| p.2).unwrap_or_default();
                log::warn!("call audio: mSBC SCO setup from {address} failed ({e}); CVSD from now on");
                if let Some(l) = sh.lock().links.iter().rev().find(|l| l.address.eq_ignore_ascii_case(&address)) {
                    let _ = l.commands.send(Command::CvsdOnly);
                }
                continue;
            }
            Err(e) => {
                if !std::mem::replace(&mut said, true) {
                    log::warn!("call audio: SCO accept: {e}; trying again each second");
                }
                sleep(Duration::from_secs(1));
                continue;
            }
        };
        let Some((codec, ctl, address)) = picked else { continue };
        let mut c: Box<dyn Codec> = match (codec == CODEC_MSBC).then(LibSbc::new).flatten() {
            Some(sbc) => Box::new(Msbc::new(sbc)),
            None => Box::new(Cvsd::default()),
        };
        log::info!("call audio: sco from {address} accepted, codec {}", if codec == CODEC_MSBC { "msbc" } else { "cvsd" });
        sh.lock().audio = Some(address);
        let (read, written) = bridge(link.as_mut(), c.as_mut(), audio, &ctl);
        ctl.muted.store(false, Relaxed);
        sh.lock().audio = None;
        log::info!("call audio: sco closed, {read} packets in, {written} out, {} bad frames", c.errors());
    }
}

/// The codec to accept `address`'s SCO link with, and its HFP link's controls; `None` refuses it (RB6): only a
/// phone whose HFP link is up, and only if BlueZ lists it as paired and trusted.
fn sco_pick(sh: &Shared, address: &str) -> Option<(u8, Arc<Controls>)> {
    let (link, confirmed) = {
        let i = sh.lock();
        (i.links.iter().rev().find(|l| l.address.eq_ignore_ascii_case(address)).cloned(), i.confirmed.clone())
    };
    let Some(link) = link else {
        log::warn!("call audio: SCO from {address}, which has no HFP link; refused");
        return None;
    };
    let trusted = sh.conn.get().and_then(bluez::scan).is_some_and(|scan| aa_allowed(&scan.devices, &link.device, confirmed.as_deref()));
    if !trusted {
        log::warn!("call audio: SCO from {address}, which isn't bonded and trusted; refused");
        return None;
    }
    Some((link.codec.load(Relaxed), link.controls.clone()))
}

/// A panicked holder leaves nothing half-done: each value is replaced whole.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_nonblocking_link_socket_waits_a_tick_per_read() {
        use std::io::Read;
        let (mut ours, _theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        ours.set_nonblocking(true).unwrap(); // as BlueZ's NewConnection hands it over
        super::tick_reads(&ours).unwrap();
        let start = std::time::Instant::now();
        let mut buf = [0u8; 8];
        let mut reads = 0;
        while start.elapsed() < super::TICK * 3 {
            let _ = ours.read(&mut buf);
            reads += 1;
        }
        assert!(reads <= 4, "{reads} reads in three ticks: the socket is still non-blocking and the thread spins");
    }

    use super::*;
    use std::pin::pin;

    /// Carry (T8 review): what root writes is in root's directories, which oneauto can't swap; what OneAuto writes
    /// (the paging order) is in its own directory on the data partition, outside root's wireless/.
    #[test]
    fn default_paths_keep_root_and_oneauto_apart() {
        let c = WirelessConfig::default();
        assert_eq!(c.ap_ready, Path::new("/run/oneauto-wireless/ap-ready"));
        assert_eq!(c.ap_conf, Path::new("/run/oneauto-wireless/ap.conf"));
        assert_eq!(c.recent, Path::new("/var/lib/oneauto/wireless-phones"));
    }

    #[test]
    fn device_address_from_path() {
        assert_eq!(device_address("/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF"), "AA:BB:CC:DD:EE:FF");
    }

    #[test]
    fn remember_puts_newest_first_atomically() {
        let dir = std::env::temp_dir().join(format!("aa-wireless-recent-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("phones");
        remember(&p, "A");
        remember(&p, "B");
        remember(&p, "a");
        assert_eq!(recent(&p), ["a", "B"]);
        assert!(!p.with_extension("tmp").exists());
    }

    /// N-1: root rewrites ap-ready when the hotspot moves; the new frequency is taken, an unchanged file isn't read again.
    #[test]
    fn ap_ready_read_again_when_root_rewrites_it() {
        let dir = std::env::temp_dir().join(format!("aa-wireless-ap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = WirelessConfig { ap_ready: dir.join("ap-ready"), ap_conf: dir.join("ap.conf"), ..WirelessConfig::default() };
        std::fs::write(&cfg.ap_conf, "ssid=OneAuto-0001\npsk=ABCDEFGHIJKLMNOPQRST\n").unwrap();
        let mut seen = None;
        assert!(fresh_ap(&cfg, &mut seen).is_none(), "no ap-ready yet");
        let put = |f: u32| {
            std::fs::write(dir.join("ap-ready.tmp"), format!("10.77.0.1 {f} 02:00:00:00:00:01\n")).unwrap();
            std::fs::rename(dir.join("ap-ready.tmp"), &cfg.ap_ready).unwrap();
        };
        put(5180);
        assert_eq!(fresh_ap(&cfg, &mut seen).unwrap().unwrap().freq_mhz, 5180);
        assert!(fresh_ap(&cfg, &mut seen).is_none(), "unchanged");
        std::thread::sleep(Duration::from_millis(20));
        put(5745);
        assert_eq!(fresh_ap(&cfg, &mut seen).unwrap().unwrap().freq_mhz, 5745);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `f` on its own thread, which must answer within 2 s: a blocked open fails the test instead of hanging it.
    fn quick<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(f()));
        rx.recv_timeout(Duration::from_secs(2)).expect("blocked")
    }

    /// R111: the data partition's root is oneauto's, so an earlier boot could have left a FIFO, a link to one, a directory or a huge
    /// file at the list or at its temp file. None blocks or is read (oneauto::the data partition): the next remember writes a regular
    /// list over each, a directory being moved aside whole first (re-review F-M2).
    #[test]
    fn planted_lists_never_block() {
        use rustix::fs::{CWD, FileType, Mode, mknodat};
        use std::os::unix::fs::FileTypeExt;
        let dir = std::env::temp_dir().join(format!("aa-wireless-planted-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (p, tmp, target) = (dir.join("phones"), dir.join("phones.tmp"), dir.join("fifo"));
        let fifo = |at: &Path| mknodat(CWD, at, FileType::Fifo, Mode::from_raw_mode(0o600), 0).unwrap();
        fifo(&target);
        let plant = |kind: &str, at: &Path| match kind {
            "fifo" => fifo(at),
            "link" => std::os::unix::fs::symlink(&target, at).unwrap(),
            "dir" => std::fs::create_dir_all(at.join("x")).unwrap(),
            _ => std::fs::File::create(at).unwrap().set_len(8 << 30).unwrap(), // huge, sparse
        };
        let clear = |at: &Path| drop(std::fs::remove_dir_all(at).or_else(|_| std::fs::remove_file(at)));
        for kind in ["fifo", "link", "dir", "huge"] {
            clear(&p);
            plant(kind, &p);
            let q = p.clone();
            assert!(quick(move || recent(&q)).is_empty(), "{kind}");
            let q = p.clone();
            quick(move || remember(&q, "A"));
            assert!(std::fs::symlink_metadata(&p).unwrap().is_file(), "{kind}: not replaced");
            assert_eq!(recent(&p), ["A"], "{kind}");
        }
        for kind in ["fifo", "link", "huge"] {
            clear(&p);
            remember(&p, "A");
            plant(kind, &tmp);
            let q = p.clone();
            quick(move || remember(&q, kind));
            assert_eq!(recent(&p), [kind, "A"], "{kind} at the temp path");
            assert!(std::fs::symlink_metadata(&tmp).is_err(), "{kind}: the temp file is left");
        }
        clear(&p);
        remember(&p, "A");
        plant("dir", &tmp);
        let q = p.clone();
        quick(move || remember(&q, "B"));
        assert_eq!(recent(&p), ["B", "A"], "a directory at the temp path is moved aside, and the write goes through");
        let aside = std::fs::read_dir(&dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().contains(".junk.")).count();
        assert_eq!(aside, 2, "the two directories, at the list and at its temp path, moved aside");
        assert!(std::fs::symlink_metadata(&target).unwrap().file_type().is_fifo(), "the link's target was touched");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn shared() -> Shared {
        let no = || Arc::new(AtomicBool::new(false));
        let clock: Clock = Arc::new(Instant::now);
        Shared {
            status: WirelessStatus::default(),
            clock,
            wired: no(),
            session: no(),
            recent: PathBuf::new(),
            conn: OnceLock::new(),
            inner: Mutex::default(),
            msbc_flag: PathBuf::new(),
            msbc: OnceLock::new(),
            call_audio: None,
            music_audio: None,
            music: crate::a2dp::Music::default(),
            sco: Arc::new(kernel_sco),
            sco_started: AtomicBool::new(false),
            no_aa_path: PathBuf::new(),
            music_path: PathBuf::new(),
            call_log_path: PathBuf::new(),
            call_log: Mutex::new(None),
        }
    }

    fn dev(path: &str, paired: bool, trusted: bool) -> bluez::Device {
        bluez::Device { path: path.into(), address: device_address(path), name: String::new(), paired, trusted, connected: false }
    }

    /// Task 6 carry: the first AA link after pairing can come before trust_new has set Trusted.
    #[test]
    fn aa_gate_accepts_trusted_or_just_confirmed() {
        let (a, b) = ("/org/bluez/hci0/dev_AA_AA_AA_AA_AA_AA", "/org/bluez/hci0/dev_BB_BB_BB_BB_BB_BB");
        let devices = [dev(a, true, false), dev(b, true, true)];
        assert!(!aa_allowed(&devices, a, None), "paired, not trusted, not confirmed");
        assert!(aa_allowed(&devices, a, Some(a)), "confirmed in this window, Trusted not set yet");
        assert!(!aa_allowed(&devices, a, Some(b)), "another phone was confirmed");
        assert!(aa_allowed(&devices, b, None), "bonded and trusted");
        assert!(!aa_allowed(&[dev(b, false, true)], b, None), "trusted but not paired");
    }

    /// Task 6 carry: the end of the maintainer stream (the bus connection gone) is logged and shown, not silent.
    #[test]
    fn owner_stream_end_marks_unavailable() {
        let sh = shared();
        sh.status.set(WirelessState::Ready);
        follow_owner([Some(":1.7".to_string()), None, Some(":1.9".to_string())].into_iter(), &sh);
        assert_eq!(sh.lock().owner, None, "no owner once nothing follows it");
        assert_eq!(sh.status.get(), WirelessState::Unavailable);
    }

    /// Bug audit L2: a "no Android Auto" mark from an earlier boot lasts a day, not a week; and one from a clock ahead
    /// of this one (the Pi has none of its own: a boot whose saved time was lost) is dropped, not kept until the clock
    /// catches up. Malformed lines are skipped.
    #[test]
    fn no_aa_marks_last_a_day_and_never_come_from_the_future() {
        let dir = std::env::temp_dir().join(format!("aa-wireless-no-aa-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("no-aa");
        let now = 2_000_000_000;
        let text = format!("AA:AA:AA:AA:AA:01 {}\nBB:BB:BB:BB:BB:02 {}\nCC:CC:CC:CC:CC:03 {}\nshort {now}\nDD:DD:DD:DD:DD:04 x\n", now - 3600, now + 3600, now - 2 * 86_400);
        std::fs::write(&p, text).unwrap();
        assert_eq!(load_no_aa(&p, now), [("AA:AA:AA:AA:AA:01".to_string(), now - 3600)]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pending_answer_is_first_only() {
        let p = Pending::default();
        p.answer(true);
        p.answer(false);
        let waker = Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        assert_eq!(pin!(p.wait()).as_mut().poll(&mut cx), Poll::Ready(true));
    }
}
