// SPDX-License-Identifier: GPL-3.0-or-later
//! OneAuto's side: `HelperClient` asks the helper to render a phrase (and root to start it, bounded, when it is not
//! there), `Cache` keeps rendered phrases, and `Speaker` is the queue's player: one thread, started at the first prompt
//! (nothing exists before), that renders, cuts to the mixer's 16 kHz mono and plays through `Output`, paced so the
//! mixer's 250 ms buffer never overflows. The app's `Output` is the audio sink's Speech stream, the one the phone's
//! guidance prompts use, which ducks music in the mixer: no second audio path.

use std::collections::{HashMap, VecDeque};
use std::io::ErrorKind;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::proto::{self, Pcm, Request};
use crate::queue::{Prompt, Pushed, Queue};

/// The mixer's Speech stream: mono S16LE at this rate.
pub const OUT_RATE: u32 = 16_000;

/// Renders text to PCM (the helper's client; a stand-in in the tests).
pub trait Renderer: Send {
    fn render(&mut self, lang: &str, text: &str) -> Result<Pcm, String>;
}

/// Where the audio goes: the mixer's Speech stream. `data` takes S16LE mono at `OUT_RATE`.
pub trait Output: Send + Sync {
    fn start(&self);
    fn data(&self, pcm: Vec<u8>);
    fn stop(&self);
}

/// Root is asked to start the helper at most this often in `ASK_WINDOW` (a helper that dies at once is not asked for forever).
const ASKS: usize = 3;
const ASK_WINDOW: Duration = Duration::from_secs(60);

pub struct HelperClient {
    socket: PathBuf,
    /// Asks root to start the helper (oneauto-power's `v`).
    start: Box<dyn Fn() + Send>,
    asked: VecDeque<Instant>,
}

impl HelperClient {
    pub fn new(socket: PathBuf, start: Box<dyn Fn() + Send>) -> HelperClient {
        HelperClient { socket, start, asked: VecDeque::new() }
    }

    fn once(&self, conn: &mut UnixStream, req: &Request) -> std::io::Result<Pcm> {
        conn.set_write_timeout(Some(Duration::from_secs(2)))?;
        conn.set_read_timeout(Some(Duration::from_secs(7)))?; // the helper's own watchdog is 5 s
        proto::write_request(conn, req)?;
        proto::read_reply(conn)
    }

    /// A connection: now, or after asking root (when there is room to ask) and waiting up to 3 s for the helper.
    fn connect(&mut self) -> Result<UnixStream, String> {
        if let Ok(c) = UnixStream::connect(&self.socket) {
            return Ok(c);
        }
        let now = Instant::now();
        self.asked.retain(|t| now.duration_since(*t) < ASK_WINDOW);
        if self.asked.len() >= ASKS {
            return Err("the speech helper keeps dying".into());
        }
        self.asked.push_back(now);
        (self.start)();
        let end = now + Duration::from_secs(3);
        loop {
            std::thread::sleep(Duration::from_millis(50));
            match UnixStream::connect(&self.socket) {
                Ok(c) => return Ok(c),
                Err(e) if Instant::now() >= end => return Err(format!("no speech helper ({e})")),
                Err(_) => {}
            }
        }
    }
}

impl Renderer for HelperClient {
    /// One retry when the helper was gone or died with the request (a restart); a refusal is not retried.
    fn render(&mut self, lang: &str, text: &str) -> Result<Pcm, String> {
        let req = Request { lang: lang.into(), text: text.into() };
        proto::check(&req)?;
        let mut last = String::new();
        for _ in 0..2 {
            let mut c = self.connect()?;
            match self.once(&mut c, &req) {
                Ok(p) => return Ok(p),
                // Only a helper that was gone or died with the request is tried again: a refusal or a failed engine
                // would fail the same way.
                Err(e) if matches!(e.kind(), ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset | ErrorKind::BrokenPipe | ErrorKind::ConnectionRefused | ErrorKind::NotFound | ErrorKind::TimedOut | ErrorKind::WouldBlock) => last = e.to_string(),
                Err(e) => return Err(e.to_string()),
            }
        }
        Err(format!("the speech helper died twice: {last}"))
    }
}

/// `pcm` at `rate` as mono at `OUT_RATE`, by linear interpolation.
// shortcut: no low-pass before the decimation: espeak's voices carry little above 8 kHz; add one if a sibilant aliases.
pub fn resample(pcm: &[i16], rate: u32) -> Vec<i16> {
    if rate == OUT_RATE || pcm.is_empty() {
        return pcm.to_vec();
    }
    let n = (pcm.len() as u64 * OUT_RATE as u64 / rate as u64) as usize;
    (0..n)
        .map(|i| {
            let pos = i as f64 * rate as f64 / OUT_RATE as f64;
            let (a, f) = (pos as usize, pos.fract());
            let (x, y) = (pcm[a.min(pcm.len() - 1)] as f64, pcm[(a + 1).min(pcm.len() - 1)] as f64);
            (x + (y - x) * f) as i16
        })
        .collect()
}

/// Rendered phrases at `OUT_RATE`, at most `ENTRIES` and `BYTES`, the least recently used going first.
pub struct Cache {
    map: HashMap<(String, String), Arc<Vec<i16>>>,
    order: VecDeque<(String, String)>,
    bytes: usize,
}

pub const ENTRIES: usize = 64;
pub const BYTES: usize = 4 << 20;

impl Cache {
    pub fn new() -> Cache {
        Cache { map: HashMap::new(), order: VecDeque::new(), bytes: 0 }
    }

    pub fn get(&mut self, lang: &str, text: &str) -> Option<Arc<Vec<i16>>> {
        let k = (lang.to_string(), text.to_string());
        let v = self.map.get(&k)?.clone();
        self.order.retain(|o| *o != k);
        self.order.push_back(k);
        Some(v)
    }

    pub fn put(&mut self, lang: &str, text: &str, pcm: Arc<Vec<i16>>) {
        let k = (lang.to_string(), text.to_string());
        if pcm.len() * 2 > BYTES {
            return;
        }
        if let Some(old) = self.map.insert(k.clone(), pcm.clone()) {
            self.bytes -= old.len() * 2;
            self.order.retain(|o| *o != k);
        }
        self.bytes += pcm.len() * 2;
        self.order.push_back(k);
        while self.map.len() > ENTRIES || self.bytes > BYTES {
            let Some(old) = self.order.pop_front() else { break };
            if let Some(v) = self.map.remove(&old) {
                self.bytes -= v.len() * 2;
            }
        }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

impl Default for Cache {
    fn default() -> Self {
        Self::new()
    }
}

/// Playback pacing: `chunk` of audio at a time, never more than `lead` ahead of the clock. `None` pushes all at once
/// (tests).
#[derive(Clone, Copy)]
pub struct Pacing {
    pub chunk: Duration,
    pub lead: Duration,
}

pub const REAL_TIME: Option<Pacing> = Some(Pacing { chunk: Duration::from_millis(100), lead: Duration::from_millis(150) });

struct State {
    queue: Queue,
    enabled: bool,
    /// 0 to 100.
    volume: u32,
    /// Counts the cuts: the player stops what it plays when this is not the value it started with.
    cuts: u64,
    thread: bool,
    quit: bool,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    out: Arc<dyn Output>,
    pacing: Option<Pacing>,
}

type MakeRenderer = Box<dyn FnOnce() -> Box<dyn Renderer> + Send>;

pub struct Speaker {
    shared: Arc<Shared>,
    make: Mutex<Option<MakeRenderer>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Speaker {
    /// Nothing runs yet: the player thread and the renderer (`make`) start at the first prompt, if speech is on.
    pub fn new(make: MakeRenderer, out: Arc<dyn Output>, pacing: Option<Pacing>, enabled: bool, volume: u32) -> Speaker {
        let state = State { queue: Queue::default(), enabled, volume: volume.min(100), cuts: 0, thread: false, quit: false };
        Speaker { shared: Arc::new(Shared { state: Mutex::new(state), wake: Condvar::new(), out, pacing }), make: Mutex::new(Some(make)) }
    }

    /// The settings: voice on or off (off drops what is queued and cuts what plays) and the level.
    pub fn configure(&self, enabled: bool, volume: u32) {
        let mut s = lock(&self.shared.state);
        if s.enabled && !enabled {
            s.queue.clear();
            s.cuts += 1;
        }
        (s.enabled, s.volume) = (enabled, volume.min(100));
        self.shared.wake.notify_all();
    }

    /// A prompt to say. Dropped when speech is off; the first one starts the player.
    pub fn say(&self, p: Prompt) -> Pushed {
        let mut s = lock(&self.shared.state);
        if !s.enabled {
            return Pushed::Duplicate;
        }
        let r = s.queue.push(p, Instant::now());
        if r == Pushed::Interrupts {
            s.cuts += 1;
        }
        if !s.thread {
            s.thread = true;
            if let Some(make) = lock(&self.make).take() {
                let shared = self.shared.clone();
                if std::thread::Builder::new().name("speech".into()).spawn(move || play(shared, make())).is_err() {
                    s.thread = false;
                }
            }
        }
        self.shared.wake.notify_all();
        r
    }

    /// Stops what plays and drops what waits (the route ended).
    pub fn cancel(&self) {
        let mut s = lock(&self.shared.state);
        s.queue.clear();
        s.cuts += 1;
        self.shared.wake.notify_all();
    }

    pub fn is_idle(&self) -> bool {
        lock(&self.shared.state).queue.is_idle()
    }

    /// Whether the player thread has been started (it has not before the first prompt).
    pub fn started(&self) -> bool {
        lock(&self.shared.state).thread
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        lock(&self.shared.state).quit = true;
        self.shared.wake.notify_all();
    }
}

fn gain(pcm: &[i16], volume: u32) -> Vec<u8> {
    pcm.iter().flat_map(|&s| ((s as i32 * volume as i32 / 100) as i16).to_le_bytes()).collect()
}

fn play(sh: Arc<Shared>, mut renderer: Box<dyn Renderer>) {
    let mut cache = Cache::new();
    loop {
        let (p, cuts) = {
            let mut s = lock(&sh.state);
            loop {
                if s.quit {
                    return;
                }
                if let Some(p) = s.queue.take(Instant::now()) {
                    break (p, s.cuts);
                }
                s = sh.wake.wait(s).unwrap_or_else(|e| e.into_inner());
            }
        };
        let pcm = match cache.get(&p.lang, &p.text) {
            Some(c) => Some(c),
            None => match renderer.render(&p.lang, &p.text) {
                Ok(r) => {
                    let c = Arc::new(resample(&r.samples, r.rate));
                    cache.put(&p.lang, &p.text, c.clone());
                    Some(c)
                }
                Err(e) => {
                    eprintln!("speech: {:?} not rendered: {e}", p.text);
                    None
                }
            },
        };
        if let Some(pcm) = pcm {
            sh.out.start();
            let chunk = sh.pacing.map_or(pcm.len().max(1), |p| (p.chunk.as_millis() as usize * OUT_RATE as usize / 1000).max(1));
            let t0 = Instant::now();
            for (i, c) in pcm.chunks(chunk).enumerate() {
                let volume = {
                    let s = lock(&sh.state);
                    if s.cuts != cuts || s.quit {
                        break;
                    }
                    s.volume
                };
                sh.out.data(gain(c, volume));
                if let Some(pc) = sh.pacing {
                    // The audio pushed so far runs until t0 + (i + 1) chunks; wait until `lead` before that.
                    let ahead = t0 + pc.chunk * (i as u32 + 1);
                    if let Some(w) = ahead.checked_sub(pc.lead).and_then(|t| t.checked_duration_since(Instant::now())) {
                        std::thread::sleep(w);
                    }
                }
            }
            sh.out.stop();
        }
        lock(&sh.state).queue.done();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::Priority;

    #[derive(Default)]
    struct Rec(Mutex<Vec<String>>);
    impl Output for Rec {
        fn start(&self) {
            lock(&self.0).push("start".into());
        }
        fn data(&self, pcm: Vec<u8>) {
            let first = i16::from_le_bytes([pcm[0], pcm[1]]);
            lock(&self.0).push(format!("data {} {first}", pcm.len() / 2));
        }
        fn stop(&self) {
            lock(&self.0).push("stop".into());
        }
    }

    struct Fake {
        calls: Arc<Mutex<Vec<String>>>,
        /// A phrase that takes this long to render (an interrupt can land meanwhile).
        slow: Option<(&'static str, Duration)>,
    }
    impl Renderer for Fake {
        fn render(&mut self, _: &str, text: &str) -> Result<Pcm, String> {
            lock(&self.calls).push(text.into());
            if let Some((t, d)) = self.slow.filter(|s| s.0 == text) {
                let _ = t;
                std::thread::sleep(d);
            }
            if text == "fail" { Err("no".into()) } else { Ok(Pcm { rate: 16_000, samples: vec![1000; 320] }) }
        }
    }

    fn prompt(key: &str, priority: Priority) -> Prompt {
        Prompt { key: key.into(), lang: "en".into(), text: key.into(), priority }
    }

    fn rig(slow: Option<(&'static str, Duration)>, pacing: Option<Pacing>) -> (Speaker, Arc<Rec>, Arc<Mutex<Vec<String>>>) {
        let (rec, calls) = (Arc::new(Rec::default()), Arc::new(Mutex::new(Vec::new())));
        let c = calls.clone();
        let sp = Speaker::new(Box::new(move || Box::new(Fake { calls: c, slow })), rec.clone(), pacing, true, 50);
        (sp, rec, calls)
    }

    fn wait(sp: &Speaker) {
        for _ in 0..500 {
            if sp.is_idle() {
                std::thread::sleep(Duration::from_millis(20));
                if sp.is_idle() {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("never idle");
    }

    #[test]
    fn nothing_starts_before_the_first_prompt_and_nothing_when_off() {
        let (sp, rec, calls) = rig(None, None);
        assert!(!sp.started() && lock(&rec.0).is_empty() && lock(&calls).is_empty());
        sp.configure(false, 50);
        assert_eq!(sp.say(prompt("a", Priority::Guidance)), Pushed::Duplicate);
        assert!(!sp.started(), "off: no thread, no helper");
        sp.configure(true, 50);
        sp.say(prompt("a", Priority::Guidance));
        wait(&sp);
        assert!(sp.started());
        // 320 samples of 1000 at 50 %: one chunk of 320 samples, level 500; the stream is started and stopped around it.
        assert_eq!(*lock(&rec.0), ["start", "data 320 500", "stop"]);
    }

    #[test]
    fn a_phrase_is_rendered_once_and_played_each_time_it_is_said() {
        let (sp, rec, calls) = rig(None, None);
        sp.say(prompt("k1", Priority::Guidance));
        wait(&sp);
        let mut again = prompt("k2", Priority::Guidance);
        again.text = "k1".into(); // the same words under another key (the next turn, the same distance)
        sp.say(again);
        wait(&sp);
        assert_eq!(*lock(&calls), ["k1"], "the second came from the cache");
        assert_eq!(lock(&rec.0).iter().filter(|e| *e == "start").count(), 2);
    }

    #[test]
    fn a_failed_render_is_skipped_and_the_next_prompt_still_plays() {
        let (sp, rec, _) = rig(None, None);
        sp.say(prompt("fail", Priority::Guidance));
        wait(&sp);
        assert!(lock(&rec.0).is_empty());
        sp.say(prompt("ok", Priority::Guidance));
        wait(&sp);
        assert_eq!(lock(&rec.0).len(), 3);
    }

    #[test]
    fn an_urgent_prompt_cuts_one_that_is_still_rendering_or_playing() {
        // Rendering: the slow guidance is cut before a byte of it plays.
        let (sp, rec, _) = rig(Some(("slow", Duration::from_millis(200))), None);
        sp.say(prompt("slow", Priority::Guidance));
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(sp.say(prompt("now", Priority::Urgent)), Pushed::Interrupts);
        wait(&sp);
        let got = lock(&rec.0).clone();
        assert_eq!(got.iter().filter(|e| e.starts_with("data")).count(), 1, "only the urgent one's audio: {got:?}");
        // Playing: real-time pacing, a two-second phrase cut after its first chunks.
        struct Long;
        impl Renderer for Long {
            fn render(&mut self, _: &str, _: &str) -> Result<Pcm, String> {
                Ok(Pcm { rate: 16_000, samples: vec![1000; 32_000] })
            }
        }
        let rec = Arc::new(Rec::default());
        let sp = Speaker::new(Box::new(|| Box::new(Long)), rec.clone(), REAL_TIME, true, 100);
        sp.say(prompt("long", Priority::Guidance));
        std::thread::sleep(Duration::from_millis(300));
        sp.say(prompt("now", Priority::Urgent));
        wait(&sp);
        let got = lock(&rec.0).clone();
        let data = got.iter().filter(|e| e.starts_with("data")).count();
        assert!((22..=27).contains(&data), "the first was cut after about 3 chunks, the second played in full (20): {data} {got:?}");
        assert!(got.iter().filter(|e| *e == "stop").count() >= 2);
    }

    #[test]
    fn playback_is_paced_to_the_mixers_buffer() {
        struct Two;
        impl Renderer for Two {
            fn render(&mut self, _: &str, _: &str) -> Result<Pcm, String> {
                Ok(Pcm { rate: 16_000, samples: vec![0; 8_000] }) // half a second
            }
        }
        let rec = Arc::new(Rec::default());
        let sp = Speaker::new(Box::new(|| Box::new(Two)), rec.clone(), REAL_TIME, true, 100);
        let t = Instant::now();
        sp.say(prompt("a", Priority::Guidance));
        wait(&sp);
        // Five chunks of 100 ms: the last is pushed at 400 - 150 ms at the earliest.
        assert!(t.elapsed() >= Duration::from_millis(240), "{:?}", t.elapsed());
        assert_eq!(lock(&rec.0).len(), 7);
    }

    #[test]
    fn cancel_and_switching_off_stop_everything() {
        let (sp, rec, _) = rig(Some(("slow", Duration::from_millis(150))), None);
        sp.say(prompt("slow", Priority::Guidance));
        std::thread::sleep(Duration::from_millis(30));
        sp.cancel();
        std::thread::sleep(Duration::from_millis(250));
        assert!(!lock(&rec.0).iter().any(|e| e.starts_with("data")), "cancelled while rendering: nothing plays");
    }

    #[test]
    fn the_cache_is_bounded_and_least_recently_used_first() {
        let mut c = Cache::new();
        let pcm = Arc::new(vec![0i16; 100]);
        for i in 0..ENTRIES + 10 {
            c.put("en", &format!("t{i}"), pcm.clone());
            c.get("en", "t0"); // t0 stays in use
        }
        assert_eq!(c.len(), ENTRIES);
        assert!(c.get("en", "t0").is_some() && c.get("en", "t1").is_none());
        let mut c = Cache::new();
        let big = Arc::new(vec![0i16; BYTES / 2 / 4 + 1]); // a little over a quarter of the byte bound
        for i in 0..8 {
            c.put("en", &format!("b{i}"), big.clone());
        }
        assert!(c.bytes() <= BYTES && c.len() == 3, "{} {}", c.bytes(), c.len());
        c.put("en", "huge", Arc::new(vec![0i16; BYTES]));
        assert!(c.get("en", "huge").is_none(), "one over the bound is not kept");
    }

    #[test]
    fn resampling_keeps_the_duration() {
        let one_second: Vec<i16> = (0..22_050).map(|i| (i % 100) as i16).collect();
        let out = resample(&one_second, 22_050);
        assert_eq!(out.len(), 16_000);
        assert_eq!(resample(&[5, 6], 16_000), [5, 6]);
        assert!(resample(&[], 22_050).is_empty());
        let ramp: Vec<i16> = (0..2205).map(|i| i as i16).collect();
        let r = resample(&ramp, 22_050);
        assert!(r.windows(2).all(|w| w[1] >= w[0]), "a ramp stays a ramp");
    }

    mod client {
        use super::*;
        use std::os::unix::net::UnixListener;

        fn dir(name: &str) -> PathBuf {
            let d = std::env::temp_dir().join(format!("oneauto-speech-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            d
        }

        /// A stand-in helper: answers `n` requests with PCM, then stops; `die_after_read` closes without a reply.
        fn helper(l: UnixListener, n: usize, die_after_read: bool) -> std::thread::JoinHandle<()> {
            std::thread::spawn(move || {
                for _ in 0..n {
                    let (mut c, _) = l.accept().unwrap();
                    let r = proto::read_request(&mut c).unwrap();
                    if !die_after_read {
                        proto::write_reply(&mut c, proto::OK, Some(&Pcm { rate: 22_050, samples: vec![3; r.text.len()] })).unwrap();
                    }
                }
            })
        }

        #[test]
        fn a_missing_helper_is_asked_for_and_waited_for() {
            let d = dir("ask");
            let sock = d.join("sock");
            let (s2, asked) = (sock.clone(), Arc::new(Mutex::new(0)));
            let a2 = asked.clone();
            let mut c = HelperClient::new(
                sock.clone(),
                Box::new(move || {
                    *lock(&a2) += 1;
                    let l = UnixListener::bind(&s2).unwrap(); // root starts it
                    helper(l, 1, false);
                }),
            );
            assert_eq!(c.render("en", "Turn left").unwrap().samples.len(), 9);
            assert_eq!(*lock(&asked), 1);
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn a_helper_that_dies_with_the_request_is_replaced_and_asked_again_once() {
            let d = dir("die");
            let sock = d.join("sock");
            let l = UnixListener::bind(&sock).unwrap();
            helper(l, 1, true); // reads the request and dies without a reply: its socket stays, then refuses
            let (s2, asked) = (sock.clone(), Arc::new(Mutex::new(0)));
            let a2 = asked.clone();
            let mut c = HelperClient::new(
                sock,
                Box::new(move || {
                    *lock(&a2) += 1;
                    let _ = std::fs::remove_file(&s2);
                    helper(UnixListener::bind(&s2).unwrap(), 1, false);
                }),
            );
            let r = c.render("en", "Keep left");
            assert!(r.is_ok(), "{r:?}");
            assert_eq!(*lock(&asked), 1);
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn asking_root_is_bounded_and_a_refusal_is_not_retried() {
            let d = dir("bound");
            let (asked, a2) = (Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0)));
            let a3 = a2.clone();
            let mut c = HelperClient::new(d.join("none"), Box::new(move || *lock(&a3) += 1));
            c.asked = (0..ASKS).map(|_| Instant::now()).collect(); // already asked as often as allowed
            let e = c.render("en", "x").unwrap_err();
            assert!(e.contains("keeps dying") && *lock(&a2) == 0, "{e}");
            let _ = asked;
            // A refusal: the helper answers REFUSED once; the client does not ask again.
            let sock = d.join("sock");
            let l = UnixListener::bind(&sock).unwrap();
            let h = std::thread::spawn(move || {
                let (mut c, _) = l.accept().unwrap();
                proto::read_request(&mut c).unwrap();
                proto::write_reply(&mut c, proto::REFUSED, None).unwrap();
                l.set_nonblocking(true).unwrap();
                std::thread::sleep(Duration::from_millis(200));
                l.accept().is_err() // no second connection
            });
            let mut c = HelperClient::new(sock, Box::new(|| panic!("not asked")));
            assert!(c.render("en", "x").unwrap_err().contains("refused"));
            assert!(h.join().unwrap(), "not retried");
            // A request the helper would refuse is not sent at all.
            assert!(c.render("xx", "x").is_err() && c.render("en", &"a".repeat(proto::MAX_TEXT + 1)).is_err());
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}
