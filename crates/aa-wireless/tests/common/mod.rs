// SPDX-License-Identifier: GPL-3.0-or-later
//! The fake `org.bluez` on a private dbus-daemon, and the rig the BlueZ tests drive OneAuto through.
#![allow(dead_code, unused_imports)] // each test binary uses its own part

pub use std::collections::HashMap;
pub use std::io::{BufRead, BufReader, Read, Write};
pub use std::net::SocketAddrV4;
pub use std::os::fd::OwnedFd;
pub use std::os::unix::net::UnixStream;
pub use std::path::PathBuf;
pub use std::process::{Child, Stdio};
pub use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
pub use std::sync::{Arc, Mutex, Once};
pub use std::thread::sleep;
pub use std::time::{Duration, Instant};

pub use aa_proto::ids::*;
pub use aa_proto::pb;
pub use aa_wireless::bluez::*;
pub use aa_wireless::hfp::{Command, PhoneState, Setup as CallSetup};
pub use aa_wireless::sco::{CallAudio, ScoLink, ScoSide};
pub use aa_wireless::wpp::frame;
pub use std::collections::VecDeque;
pub use std::os::fd::FromRawFd;
pub use std::sync::atomic::AtomicUsize;
pub use std::sync::mpsc::SyncSender;
pub use aa_wireless::*;
pub use prost::Message as _;
pub use zbus::blocking::Connection;
pub use zbus::zvariant::{Fd, OwnedObjectPath, OwnedValue, Value};

pub static RECORDS: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub struct Capture;
impl log::Log for Capture {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.target().starts_with("aa_wireless")
    }
    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) {
            RECORDS.lock().unwrap().push(r.args().to_string());
        }
    }
    fn flush(&self) {}
}

pub fn logs() -> Vec<String> {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        log::set_logger(&Capture).unwrap();
        log::set_max_level(log::LevelFilter::Info);
    });
    RECORDS.lock().unwrap().clone()
}

pub const PSK: &str = "QZ7XKP2MVA4TR9WBC3HD";

/// A private bus: dbus-daemon with its own config, killed on drop.
pub struct Bus {
    pub child: Child,
    pub addr: String,
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn tmpdir(tag: &str) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let d = std::env::temp_dir().join(format!("aa-wireless-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Relaxed)));
    std::fs::create_dir_all(&d).unwrap();
    d
}

pub fn bus(dir: &std::path::Path) -> Bus {
    let conf = dir.join("bus.conf");
    std::fs::write(
        &conf,
        format!(
            r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig><type>session</type><listen>unix:path={}/bus</listen><auth>EXTERNAL</auth>
<policy context="default"><allow user="*"/><allow own="*"/><allow send_destination="*"/><allow receive_sender="*"/></policy></busconfig>"#,
            dir.display()
        ),
    )
    .unwrap();
    let mut child = std::process::Command::new("dbus-daemon")
        .args(["--nofork", "--print-address", &format!("--config-file={}", conf.display())])
        .stdout(Stdio::piped())
        .spawn()
        .expect("dbus-daemon (tools/docker/Dockerfile.trixie installs it)");
    let mut addr = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut addr).unwrap();
    Bus { child, addr: addr.trim().to_string() }
}

#[derive(Default)]
pub struct Rec {
    pub profiles: Vec<(String, String, HashMap<String, OwnedValue>)>,
    pub agent: Option<(String, String)>,
    pub default_agent: Option<String>,
    pub oneauto: Option<String>,
    pub pages: Vec<(String, String)>,
    /// "page ADDRESS" and "disconnect ADDRESS", in the order OneAuto made them.
    pub calls: Vec<String>,
    /// RegisterProfile calls still to fail.
    pub fail: usize,
    /// Media1.RegisterEndpoint: each endpoint's path and properties (O-3).
    pub endpoints: Vec<(String, HashMap<String, OwnedValue>)>,
    /// The transports' calls, in order: "acquire PATH", "release PATH", "volume PATH N".
    pub media: Vec<String>,
}

pub type R = Arc<Mutex<Rec>>;

pub struct ProfileManager(pub R);
#[zbus::interface(name = "org.bluez.ProfileManager1")]
impl ProfileManager {
    fn register_profile(&self, #[zbus(header)] h: zbus::message::Header<'_>, path: OwnedObjectPath, uuid: String, opts: HashMap<String, OwnedValue>) -> zbus::fdo::Result<()> {
        let mut r = self.0.lock().unwrap();
        if r.fail > 0 {
            r.fail -= 1;
            return Err(zbus::fdo::Error::Failed("fake failure".into()));
        }
        r.oneauto = h.sender().map(|s| s.to_string());
        r.profiles.push((path.to_string(), uuid, opts));
        Ok(())
    }
}

/// BlueZ's `Media1` on hci0 (with its audio plugins): endpoints registered.
pub struct Media(pub R);
#[zbus::interface(name = "org.bluez.Media1")]
impl Media {
    fn register_endpoint(&self, path: OwnedObjectPath, props: HashMap<String, OwnedValue>) {
        self.0.lock().unwrap().endpoints.push((path.to_string(), props));
    }
}

/// A stream BlueZ configured on one of OneAuto's endpoints: its state as the phone moves it, and the phone's end of
/// the socket once OneAuto acquires it.
pub struct Transport {
    pub path: String,
    pub device: String,
    pub state: String,
    pub volume: u16,
    pub rec: R,
    pub phone: Arc<Mutex<Option<UnixStream>>>,
}

impl Transport {
    fn take(&mut self, name: &str) -> zbus::fdo::Result<(zbus::zvariant::OwnedFd, u16, u16)> {
        self.rec.lock().unwrap().media.push(format!("{name} {}", self.path));
        let (ours, phone) = sco_pair();
        ours.set_nonblocking(false).unwrap();
        *self.phone.lock().unwrap() = Some(phone);
        self.state = "active".into();
        Ok((zbus::zvariant::OwnedFd::from(OwnedFd::from(ours)), 895, 895))
    }
}

#[zbus::interface(name = "org.bluez.MediaTransport1")]
impl Transport {
    #[zbus(property)]
    fn state(&self) -> String {
        self.state.clone()
    }
    #[zbus(property)]
    fn device(&self) -> OwnedObjectPath {
        OwnedObjectPath::try_from(self.device.clone()).unwrap()
    }
    #[zbus(property)]
    fn volume(&self) -> u16 {
        self.volume
    }
    #[zbus(property)]
    fn set_volume(&mut self, v: u16) {
        self.rec.lock().unwrap().media.push(format!("volume {} {v}", self.path));
        self.volume = v;
    }
    fn acquire(&mut self) -> zbus::fdo::Result<(zbus::zvariant::OwnedFd, u16, u16)> {
        self.take("acquire")
    }
    fn try_acquire(&mut self) -> zbus::fdo::Result<(zbus::zvariant::OwnedFd, u16, u16)> {
        if self.state != "pending" {
            return Err(zbus::fdo::Error::Failed("NotAvailable".into()));
        }
        self.take("acquire")
    }
    fn release(&mut self) {
        self.rec.lock().unwrap().media.push(format!("release {}", self.path));
        self.state = "idle".into();
        *self.phone.lock().unwrap() = None;
    }
}

/// The phone's AVRCP player as BlueZ publishes it (`MediaPlayer1`): its status, position and track; each control
/// recorded in `media` as "player METHOD".
pub struct Player {
    pub status: String,
    pub position: u32,
    pub track: (String, String, String, u32),
    pub rec: R,
}

impl Player {
    fn did(&self, what: &str) {
        self.rec.lock().unwrap().media.push(format!("player {what}"));
    }
}

#[zbus::interface(name = "org.bluez.MediaPlayer1")]
impl Player {
    #[zbus(property)]
    fn status(&self) -> String {
        self.status.clone()
    }
    #[zbus(property)]
    fn position(&self) -> u32 {
        self.position
    }
    #[zbus(property)]
    fn name(&self) -> String {
        "Music".into()
    }
    #[zbus(property)]
    fn track(&self) -> HashMap<String, OwnedValue> {
        let (t, a, b, d) = &self.track;
        let s = |v: &str| OwnedValue::try_from(Value::from(v)).unwrap();
        HashMap::from([("Title".into(), s(t)), ("Artist".into(), s(a)), ("Album".into(), s(b)), ("Duration".into(), OwnedValue::try_from(Value::from(*d)).unwrap())])
    }
    fn play(&self) {
        self.did("Play");
    }
    fn pause(&self) {
        self.did("Pause");
    }
    fn stop(&self) {
        self.did("Stop");
    }
    fn next(&self) {
        self.did("Next");
    }
    fn previous(&self) {
        self.did("Previous");
    }
    fn fast_forward(&self) {
        self.did("FastForward");
    }
    fn rewind(&self) {
        self.did("Rewind");
    }
}

pub struct AgentManager(pub R);
#[zbus::interface(name = "org.bluez.AgentManager1")]
impl AgentManager {
    fn register_agent(&self, path: OwnedObjectPath, capability: String) {
        self.0.lock().unwrap().agent = Some((path.to_string(), capability));
    }
    fn request_default_agent(&self, path: OwnedObjectPath) {
        self.0.lock().unwrap().default_agent = Some(path.to_string());
    }
}

pub struct Adapter {
    pub powered: bool,
    pub discoverable: bool,
    pub pairable: bool,
}
#[zbus::interface(name = "org.bluez.Adapter1")]
impl Adapter {
    #[zbus(property)]
    fn address(&self) -> String {
        "DC:A6:32:00:00:01".into()
    }
    #[zbus(property)]
    fn powered(&self) -> bool {
        self.powered
    }
    #[zbus(property)]
    fn set_powered(&mut self, v: bool) {
        self.powered = v;
    }
    #[zbus(property)]
    fn discoverable(&self) -> bool {
        self.discoverable
    }
    #[zbus(property)]
    fn set_discoverable(&mut self, v: bool) {
        self.discoverable = v;
    }
    #[zbus(property)]
    fn pairable(&self) -> bool {
        self.pairable
    }
    #[zbus(property)]
    fn set_pairable(&mut self, v: bool) {
        self.pairable = v;
    }
    /// Unpairs the device: BlueZ drops its object.
    async fn remove_device(&self, #[zbus(object_server)] server: &zbus::ObjectServer, device: OwnedObjectPath) -> zbus::fdo::Result<()> {
        server.remove::<Device, _>(device.as_str()).await.map(drop).map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }
}

pub fn adapter() -> Adapter {
    Adapter { powered: true, discoverable: false, pairable: false }
}

/// BlueZ's side: org.bluez with its managers and, if `hci0`, an adapter (left discoverable and pairable when `open`).
pub fn fake_bluez(addr: &str, rec: &R, hci0: bool, open: bool) -> Connection {
    let fake = zbus::blocking::connection::Builder::address(addr)
        .unwrap()
        .name("org.bluez")
        .unwrap()
        .serve_at("/", zbus::fdo::ObjectManager)
        .unwrap()
        .serve_at("/org/bluez", ProfileManager(rec.clone()))
        .unwrap()
        .serve_at("/org/bluez", AgentManager(rec.clone()))
        .unwrap()
        .build()
        .unwrap();
    if hci0 {
        fake.object_server().at(ADAPTER, Adapter { powered: true, discoverable: open, pairable: open }).unwrap();
        fake.object_server().at(ADAPTER, Media(rec.clone())).unwrap();
    }
    fake
}

/// BlueZ's errors, as OneAuto sees them come back from a page.
#[derive(zbus::DBusError, Debug)]
#[zbus(prefix = "org.bluez.Error")]
pub enum PageError {
    #[zbus(error)]
    ZBus(zbus::Error),
    Failed(String),
    InProgress(String),
}

pub struct Device {
    pub address: String,
    /// Device1.Alias: "Phone" and the address's last byte.
    pub alias: String,
    pub paired: bool,
    pub trusted: bool,
    pub rec: R,
    /// Device1.Connected. A page that gets through sets it if the phone `answers`; Disconnect clears it.
    pub connected: bool,
    pub answers: bool,
    /// Out of range: a page fails as BlueZ's page timeout does.
    pub away: bool,
    /// BlueZ still holds an earlier connect: every page is InProgress until a Disconnect (seen live on the Pi).
    pub busy: bool,
    /// The phone no longer holds this bond's key (fb3): it answers a page with Authentication Failure, then Repeated
    /// Attempts, which BlueZ 5.79 reports alike as "br-connection-unknown" (neither EACCES nor ELOOP has a word).
    pub refuses: bool,
    /// The phone no longer has the bond at all: PIN or Key Missing, "br-connection-key-missing" (bug audit M1).
    pub key_missing: bool,
}

impl Device {
    pub fn new(address: &str, paired: bool, trusted: bool, rec: &R) -> Device {
        let alias = format!("Phone {}", &address[address.len().saturating_sub(2)..]);
        Device { address: address.into(), alias, paired, trusted, rec: rec.clone(), connected: false, answers: false, away: false, busy: false, refuses: false, key_missing: false }
    }
}

#[zbus::interface(name = "org.bluez.Device1")]
impl Device {
    #[zbus(property)]
    fn address(&self) -> String {
        self.address.clone()
    }
    #[zbus(property)]
    fn alias(&self) -> String {
        self.alias.clone()
    }
    #[zbus(property)]
    fn paired(&self) -> bool {
        self.paired
    }
    #[zbus(property)]
    fn trusted(&self) -> bool {
        self.trusted
    }
    #[zbus(property)]
    fn set_trusted(&mut self, v: bool) {
        self.trusted = v;
    }
    #[zbus(property)]
    fn connected(&self) -> bool {
        self.connected
    }
    fn connect_profile(&mut self, uuid: String) -> Result<(), PageError> {
        {
            let mut r = self.rec.lock().unwrap();
            r.pages.push((self.address.clone(), uuid));
            r.calls.push(format!("page {}", self.address));
        }
        if self.busy {
            return Err(PageError::InProgress("br-connection-busy".into()));
        }
        if self.away {
            return Err(PageError::Failed("br-connection-page-timeout".into()));
        }
        if self.refuses {
            return Err(PageError::Failed("br-connection-unknown".into()));
        }
        if self.key_missing {
            return Err(PageError::Failed("br-connection-key-missing".into()));
        }
        self.connected |= self.answers;
        Ok(())
    }
    fn disconnect_profile(&mut self, uuid: String) {
        self.rec.lock().unwrap().calls.push(format!("disconnect-profile {} {uuid}", self.address));
    }
    fn disconnect(&mut self) {
        self.rec.lock().unwrap().calls.push(format!("disconnect {}", self.address));
        (self.connected, self.busy) = (false, false);
    }
}


pub const A: &str = "AA:AA:AA:AA:AA:01";
pub const B: &str = "BB:BB:BB:BB:BB:02";

pub fn dev_path(address: &str) -> String {
    format!("{ADAPTER}/dev_{}", address.replace(':', "_"))
}

/// The fake BlueZ, OneAuto's wireless side against it, and the knobs the tests turn.
pub struct Rig {
    pub bus: Bus,
    pub fake: Connection,
    pub rec: R,
    pub w: Wireless,
    pub status: WirelessStatus,
    pub clock: Arc<AtomicU64>,
    pub dir: PathBuf,
    pub listened: Arc<Mutex<Vec<SocketAddrV4>>>,
    pub wired: Arc<AtomicBool>,
    pub session: Arc<AtomicBool>,
    /// A cable session got past its handshake (bug audit H4).
    pub cable_ran: Arc<AtomicBool>,
    /// SCO connections the fake listener will offer: (address, OneAuto's end).
    pub sco_offers: Offers,
    /// What OneAuto answered each offer: the codec, or None for refused.
    pub sco_picks: Picks,
    /// How often OneAuto opened the SCO listener.
    pub sco_opened: Arc<AtomicUsize>,
    /// The controller can't set up a transparent (mSBC) link: an mSBC accept fails, as the kernel's would.
    pub sco_no_msbc: Arc<AtomicBool>,
    pub audio: Arc<FakeAudio>,
    pub music: Arc<FakeMusic>,
}

pub struct Setup {
    pub adapter: bool,
    /// (address, paired, trusted)
    pub devices: &'static [(&'static str, bool, bool)],
    pub recent: &'static str,
    pub ap: bool,
    /// The adapter starts discoverable and pairable (as BlueZ may restore it).
    pub open: bool,
    pub fail: usize,
    /// Call audio on, with the fake SCO listener (M5b).
    pub calls: bool,
    /// The mSBC opt-in file (RB5).
    pub msbc: bool,
    /// Devices remembered from an earlier boot as having no Android Auto (tablets), marked now.
    pub no_aa: &'static [&'static str],
    /// Bluetooth music on (O-3), with the fake mixer; and an AAC decoder offered.
    pub music: bool,
    pub aac: bool,
}

pub const PLAIN: Setup = Setup { adapter: true, devices: &[], recent: "", ap: false, open: false, fail: 0, calls: false, msbc: false, no_aa: &[], music: false, aac: false };

/// SCO connections the fake listener will offer, and what OneAuto answered each.
pub type Offers = Arc<Mutex<VecDeque<(String, UnixStream)>>>;
pub type Picks = Arc<Mutex<Vec<(String, Option<u8>)>>>;

/// The mixer and mic as the bridge sees them.
#[derive(Default)]
pub struct FakeAudio {
    pub log: Mutex<Vec<String>>,
    pub played: Mutex<Vec<i16>>,
    pub tap: Mutex<Option<SyncSender<Vec<i16>>>>,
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
        *self.tap.lock().unwrap() = tap;
    }
}

/// The mixer as Bluetooth music sees it: the feeds it was given, and its starts and stops.
#[derive(Default)]
pub struct FakeMusic {
    pub log: Mutex<Vec<String>>,
    pub feed: Mutex<Option<oneauto_btmusic::Feed>>,
    pub aac: AtomicBool,
}

impl MusicAudio for FakeMusic {
    fn start(&self, feed: oneauto_btmusic::Feed) {
        self.log.lock().unwrap().push(format!("start {}", feed.rate()));
        *self.feed.lock().unwrap() = Some(feed);
    }
    fn stop(&self) {
        self.log.lock().unwrap().push("stop".into());
    }
    fn aac_offered(&self) -> bool {
        self.aac.load(Relaxed)
    }
    fn aac(&self, _rate: u32, _channels: u8) -> Option<Box<dyn oneauto_btmusic::Codec>> {
        self.aac.load(Relaxed).then(|| Box::new(oneauto_btmusic::sbc::SbcPayload::default()) as Box<dyn oneauto_btmusic::Codec>)
    }
}

/// The kernel's SCO listener, played by the test: it offers what is queued.
pub struct FakeSco {
    offers: Offers,
    picks: Picks,
    no_msbc: Arc<AtomicBool>,
}

impl ScoSide for FakeSco {
    fn next(&mut self, wait: Duration, pick: &mut dyn FnMut(&str) -> Option<u8>) -> std::io::Result<Option<Box<dyn ScoLink>>> {
        let Some((address, link)) = self.offers.lock().unwrap().pop_front() else {
            sleep(wait.min(Duration::from_millis(20)));
            return Ok(None);
        };
        let codec = pick(&address);
        self.picks.lock().unwrap().push((address, codec));
        if codec == Some(2) && self.no_msbc.load(Relaxed) {
            return Err(std::io::Error::other("transparent SCO not supported"));
        }
        Ok(codec.map(|_| Box::new(link) as Box<dyn ScoLink>))
    }
}

/// A packet socketpair, as an SCO link is: OneAuto's end, non-blocking as a socket fresh from the kernel may be, and
/// the phone's.
pub fn sco_pair() -> (UnixStream, UnixStream) {
    let mut fds = [0; 2];
    // SAFETY: fds has room for the two fds socketpair writes.
    assert_eq!(unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0, fds.as_mut_ptr()) }, 0);
    // SAFETY: two fresh fds, each owned once.
    let (ours, phone) = unsafe { (UnixStream::from_raw_fd(fds[0]), UnixStream::from_raw_fd(fds[1])) };
    ours.set_nonblocking(true).unwrap();
    phone.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    (ours, phone)
}

/// The CPU time, in ms, this process's live threads named `name` have used (Linux's /proc): a link thread that spins
/// on a non-blocking socket uses a whole core.
pub fn thread_cpu_ms(name: &str) -> u64 {
    // SAFETY: sysconf has no preconditions.
    let tick = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).unwrap_or(100).max(1);
    let mut ticks = 0;
    for t in std::fs::read_dir("/proc/self/task").unwrap().flatten() {
        if std::fs::read_to_string(t.path().join("comm")).unwrap_or_default().trim() != name {
            continue;
        }
        let stat = std::fs::read_to_string(t.path().join("stat")).unwrap_or_default();
        // After the name's ")": state is field 3, utime 14 and stime 15.
        let f: Vec<u64> = stat.rsplit_once(')').map_or("", |(_, r)| r).split_whitespace().map(|v| v.parse().unwrap_or(0)).collect();
        ticks += f.get(11).unwrap_or(&0) + f.get(12).unwrap_or(&0);
    }
    ticks * 1000 / tick
}

/// The CPU `name`'s threads use over one second of wall time.
pub fn cpu_over_a_second(name: &str) -> u64 {
    let before = thread_cpu_ms(name);
    sleep(Duration::from_secs(1));
    thread_cpu_ms(name) - before
}

pub fn rig(s: Setup) -> Rig {
    logs();
    let dir = tmpdir("rig");
    let bus = bus(&dir);
    let rec = R::default();
    rec.lock().unwrap().fail = s.fail;
    let fake = fake_bluez(&bus.addr, &rec, s.adapter, s.open);
    for &(address, paired, trusted) in s.devices {
        fake.object_server().at(dev_path(address), Device::new(address, paired, trusted, &rec)).unwrap();
    }
    std::fs::write(dir.join("phones"), s.recent).unwrap();
    if s.ap {
        std::fs::write(dir.join("ap.conf"), format!("ssid=OneAuto-1a2b\npsk={PSK}\n")).unwrap();
        std::fs::write(dir.join("ap-ready"), "127.0.0.1 5180 DC:A6:32:01:1A:2B\n").unwrap();
    }
    let clock = Arc::new(AtomicU64::new(0));
    let (base, c) = (Instant::now(), clock.clone());
    if s.msbc {
        std::fs::write(dir.join("hfp-msbc"), "").unwrap();
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    std::fs::write(dir.join("no-aa"), s.no_aa.iter().map(|a| format!("{a} {now}\n")).collect::<String>()).unwrap();
    let (sco_offers, sco_picks): (Offers, Picks) = Default::default();
    let (sco_opened, audio) = (Arc::new(AtomicUsize::new(0)), Arc::new(FakeAudio::default()));
    let music = Arc::new(FakeMusic { aac: AtomicBool::new(s.aac), ..FakeMusic::default() });
    let (o, p, n) = (Arc::clone(&sco_offers), Arc::clone(&sco_picks), sco_opened.clone());
    let sco_no_msbc = Arc::new(AtomicBool::new(false));
    let nm = sco_no_msbc.clone();
    let cfg = WirelessConfig {
        bus: Some(bus.addr.clone()),
        ap_ready: dir.join("ap-ready"),
        ap_conf: dir.join("ap.conf"),
        recent: dir.join("phones"),
        msbc_flag: dir.join("hfp-msbc"),
        no_aa: dir.join("no-aa"),
        call_log: dir.join("call-log"),
        music: {
            // M5: music is off for every device until the maintainer turns it on: the rig's two phones have it on.
            std::fs::write(dir.join("music"), format!("{A}\n{B}\n")).unwrap();
            dir.join("music")
        },
        call_audio: s.calls.then(|| audio.clone() as Arc<dyn CallAudio>),
        music_audio: s.music.then(|| music.clone() as Arc<dyn MusicAudio>),
        sco: Arc::new(move || {
            n.fetch_add(1, Relaxed);
            Ok(Box::new(FakeSco { offers: o.clone(), picks: p.clone(), no_msbc: nm.clone() }) as Box<dyn ScoSide>)
        }),
        clock: Arc::new(move || base + Duration::from_millis(c.load(Relaxed))),
    };
    let listened = Arc::new(Mutex::new(Vec::new()));
    let l = listened.clone();
    let (wired, session, cable_ran) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let phones = PhoneSide {
        listen: Box::new(move |a| {
            l.lock().unwrap().push(a);
            Ok(())
        }),
        wired: wired.clone(),
        session: session.clone(),
        cable_ran: cable_ran.clone(),
    };
    let status = WirelessStatus::default();
    let w = Wireless::spawn(cfg, phones, status.clone());
    let r = Rig { bus, fake, rec, w, status, clock, dir, listened, wired, session, cable_ran, sco_offers, sco_picks, sco_opened, sco_no_msbc, audio, music };
    if s.adapter && s.fail == 0 {
        r.wait("registered", |r| r.rec.lock().unwrap().default_agent.is_some());
    }
    r
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Rig {
    pub fn wait(&self, what: &str, ok: impl Fn(&Rig) -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !ok(self) {
            assert!(Instant::now() < end, "timed out waiting for {what}; status {:?}", self.status.get());
            sleep(Duration::from_millis(20));
        }
    }

    pub fn at(&self, secs: f64) {
        self.clock.store((secs * 1000.0) as u64, Relaxed);
    }

    pub fn adapter(&self) -> (bool, bool, bool) {
        let a = self.fake.object_server().interface::<_, Adapter>(ADAPTER).unwrap();
        let a = a.get();
        (a.powered, a.discoverable, a.pairable)
    }

    pub fn device(&self, address: &str) -> zbus::blocking::object_server::InterfaceRef<Device> {
        self.fake.object_server().interface::<_, Device>(dev_path(address)).unwrap()
    }

    pub fn oneauto(&self) -> String {
        self.rec.lock().unwrap().oneauto.clone().unwrap()
    }

    /// A method call on OneAuto's objects, as BlueZ makes it.
    pub fn call<B: zbus::export::serde::Serialize + zbus::zvariant::DynamicType>(&self, path: &str, iface: &str, method: &str, body: &B) -> zbus::Result<()> {
        self.fake.call_method(Some(self.oneauto().as_str()), path, Some(iface), method, body).map(drop)
    }

    pub fn confirm_request(&self, code: u32) -> std::thread::JoinHandle<zbus::Result<()>> {
        self.confirm_request_from(A, code)
    }

    pub fn confirm_request_from(&self, address: &str, code: u32) -> std::thread::JoinHandle<zbus::Result<()>> {
        let (fake, to, address) = (self.fake.clone(), self.oneauto(), address.to_string());
        std::thread::spawn(move || {
            let dev = OwnedObjectPath::try_from(dev_path(&address)).unwrap();
            fake.call_method(Some(to.as_str()), AGENT_PATH, Some("org.bluez.Agent1"), "RequestConfirmation", &(dev, code)).map(drop)
        })
    }

    /// Hands OneAuto one end of a socketpair as BlueZ's NewConnection fd; returns the phone's end.
    pub fn connect(&self, path: &str) -> UnixStream {
        self.connect_via(&self.fake, path)
    }

    /// NewConnection made by `from`, which may be a stranger rather than BlueZ.
    pub fn connect_via(&self, from: &Connection, path: &str) -> UnixStream {
        self.connect_as(from, path, A)
    }

    /// The same from the phone at `address`. Non-blocking, as the real BlueZ hands the RFCOMM socket over.
    pub fn connect_as(&self, from: &Connection, path: &str, address: &str) -> UnixStream {
        let (ours, phone) = UnixStream::pair().unwrap();
        ours.set_nonblocking(true).unwrap();
        let dev = OwnedObjectPath::try_from(dev_path(address)).unwrap();
        let props: HashMap<&str, Value> = HashMap::new();
        let body = (dev, Fd::from(OwnedFd::from(ours)), props);
        from.call_method(Some(self.oneauto().as_str()), path, Some("org.bluez.Profile1"), "NewConnection", &body).unwrap();
        phone.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        phone
    }

    /// bluetoothd restarting: the name goes away, then a new BlueZ (no registrations, adapter left open) takes it.
    pub fn restart_bluez(&mut self) {
        *self.rec.lock().unwrap() = Rec::default();
        self.fake.release_name("org.bluez").unwrap();
        self.wait("BlueZ gone", |r| r.status.get() == WirelessState::Unavailable);
        self.fake = fake_bluez(&self.bus.addr, &self.rec, true, true);
    }

    pub fn pages(&self) -> Vec<(String, String)> {
        self.rec.lock().unwrap().pages.clone()
    }

    pub fn calls(&self) -> Vec<String> {
        self.rec.lock().unwrap().calls.clone()
    }

    /// How many of the calls so far are `what` ("page A…", "disconnect A…").
    pub fn count(&self, what: &str) -> usize {
        self.calls().iter().filter(|c| c.starts_with(what)).count()
    }

    /// The launcher's ap-ready and ap.conf, now.
    pub fn ap_up(&self) {
        std::fs::write(self.dir.join("ap.conf"), format!("ssid=OneAuto-1a2b\npsk={PSK}\n")).unwrap();
        std::fs::write(self.dir.join("ap-ready"), "127.0.0.1 5180 DC:A6:32:01:1A:2B\n").unwrap();
    }

    /// A phone in range that answers pages: each page connects it.
    pub fn answering(&self, address: &str) {
        self.device(address).get_mut().answers = true;
    }
}

impl Rig {
    /// BlueZ configures a stream from `address` on OneAuto's endpoint at `endpoint` with `config`, and serves its
    /// transport (idle). Returns the transport's path and the method's result.
    pub fn configure(&self, endpoint: &str, address: &str, config: &[u8]) -> (String, zbus::Result<()>) {
        static N: AtomicUsize = AtomicUsize::new(0);
        let path = format!("{}/fd{}", dev_path(address), N.fetch_add(1, Relaxed));
        let t = Transport { path: path.clone(), device: dev_path(address), state: "idle".into(), volume: 64, rec: self.rec.clone(), phone: Default::default() };
        self.fake.object_server().at(path.as_str(), t).unwrap();
        let props: HashMap<&str, Value> = HashMap::from([
            ("Device", Value::from(OwnedObjectPath::try_from(dev_path(address)).unwrap())),
            ("Configuration", Value::from(config.to_vec())),
        ]);
        let obj = OwnedObjectPath::try_from(path.as_str()).unwrap();
        let r = self.call(endpoint, "org.bluez.MediaEndpoint1", "SetConfiguration", &(obj, props));
        (path, r)
    }

    pub fn transport(&self, path: &str) -> zbus::blocking::object_server::InterfaceRef<Transport> {
        self.fake.object_server().interface::<_, Transport>(path).unwrap()
    }

    /// The phone starts or stops its music: the transport's state as BlueZ sets it.
    pub fn stream(&self, path: &str, state: &str) {
        self.transport(path).get_mut().state = state.into();
    }

    /// The phone's end of the acquired socket.
    pub fn phone_socket(&self, path: &str) -> UnixStream {
        let t = self.transport(path);
        let s = t.get().phone.lock().unwrap().as_ref().map(|s| s.try_clone().unwrap());
        s.expect("acquired")
    }

    pub fn media(&self) -> Vec<String> {
        self.rec.lock().unwrap().media.clone()
    }
}

pub fn rejected(r: zbus::Result<()>) -> bool {
    matches!(r, Err(zbus::Error::MethodError(name, _, _)) if name.as_str() == "org.bluez.Error.Rejected")
}

pub fn opt<T: TryFrom<OwnedValue>>(opts: &HashMap<String, OwnedValue>, k: &str) -> T
where
    T::Error: std::fmt::Debug,
{
    T::try_from(opts[k].try_clone().unwrap()).unwrap()
}

pub fn profile(r: &Rig, uuid: &str) -> (String, HashMap<String, OwnedValue>) {
    let rec = r.rec.lock().unwrap();
    let (path, _, opts) = rec.profiles.iter().find(|p| p.1 == uuid).expect("profile registered");
    (path.clone(), opts.iter().map(|(k, v)| (k.clone(), v.try_clone().unwrap())).collect())
}

pub fn read_frame(s: &mut UnixStream) -> (u16, Vec<u8>) {
    let mut h = [0u8; 4];
    s.read_exact(&mut h).unwrap();
    let mut body = vec![0; usize::from(u16::from_be_bytes([h[0], h[1]]))];
    s.read_exact(&mut body).unwrap();
    (u16::from_be_bytes([h[2], h[3]]), body)
}

/// The phone's side of WPP up to the join.
pub fn play_phone(r: &Rig, phone: &mut UnixStream) {
    assert_eq!(read_frame(phone).0, WPP_VERSION_REQUEST);
    phone.write_all(&frame(WPP_VERSION_RESPONSE, &pb::WifiVersionResponse::default().encode_to_vec())).unwrap();
    let (id, body) = read_frame(phone);
    assert_eq!(id, WPP_START_REQUEST);
    let start = pb::WifiStartRequest::decode(&body[..]).unwrap();
    assert_eq!((start.ip_address.as_deref(), start.port), (Some("127.0.0.1"), Some(5277)));
    phone.write_all(&frame(WPP_INFO_REQUEST, &[])).unwrap();
    let (id, body) = read_frame(phone);
    assert_eq!(id, WPP_INFO_RESPONSE);
    let info = pb::WifiInfoResponse::decode(&body[..]).unwrap();
    assert_eq!((info.ssid.as_deref(), info.password.as_deref()), (Some("OneAuto-1a2b"), Some(PSK)));
    assert_eq!(info.bssid.as_deref(), Some("dc:a6:32:01:1a:2b"));
    phone.write_all(&frame(WPP_CONNECT_STATUS, &pb::WifiConnectStatus { status: Some(0), ..Default::default() }.encode_to_vec())).unwrap();
    r.wait("projecting", |r| r.status.get() == WirelessState::Projecting);
}

/// The phone's HFP side through the SLC and the commands after it: Android's indicators, the AG features `brsf`.
/// Returns a line reader on the link for what OneAuto sends next.
pub fn play_ag(phone: &mut UnixStream, brsf: u32) -> BufReader<UnixStream> {
    let mut lines = BufReader::new(phone.try_clone().unwrap());
    loop {
        let cmd = next_command(&mut lines);
        let reply = match cmd.as_str() {
            c if c.starts_with("AT+BRSF=") => format!("\r\n+BRSF: {brsf}\r\n"),
            "AT+CIND=?" => "\r\n+CIND: (\"call\",(0,1)),(\"callsetup\",(0-3)),(\"service\",(0,1))\r\n".into(),
            "AT+CIND?" => "\r\n+CIND: 0,0,1\r\n".into(),
            _ => String::new(),
        };
        phone.write_all(format!("{reply}\r\nOK\r\n").as_bytes()).unwrap();
        if cmd.starts_with("AT+VGM=") {
            return lines; // the last of the commands after the SLC, with no enhanced call status
        }
    }
}

/// The next AT command OneAuto sends, without its `\r`.
pub fn next_command(lines: &mut BufReader<UnixStream>) -> String {
    let mut cmd = Vec::new();
    lines.read_until(b'\r', &mut cmd).unwrap();
    String::from_utf8(cmd).unwrap().trim().to_string()
}

/// Answers each AT command the way an AG that accepts everything does.
pub fn answer_ok(phone: &mut UnixStream, commands: usize) {
    let mut lines = BufReader::new(phone.try_clone().unwrap());
    for _ in 0..commands {
        let mut cmd = Vec::new();
        lines.read_until(b'\r', &mut cmd).unwrap();
        assert!(cmd.starts_with(b"AT+"), "{cmd:?}");
        phone.write_all(b"\r\nOK\r\n").unwrap();
    }
}
