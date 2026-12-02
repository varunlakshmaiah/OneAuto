// SPDX-License-Identifier: GPL-3.0-or-later
//! `oneauto-net`, the network helper (N-1, docs/design/network-design.md §3). Root's `oneauto-power` starts it when OneAuto
//! asks (its FIFO's `w`, after ui-up: tier 3), in root's `/run/oneauto-net` (`net:oneauto 0750`) with the saved
//! networks bound at `state/`. It drops at once to uid and gid `net` with only `CAP_NET_ADMIN`, `CAP_NET_RAW`,
//! `CAP_NET_BIND_SERVICE` (ambient, for wpa_supplicant and udhcpc) and `CAP_SYS_TIME` (its own, for the clock), no
//! new privileges and the system-call filter; then it runs the state machine (oneauto_net::machine) against
//! wpa_supplicant's control socket, udhcpc, nft and iw, serves OneAuto's commands on its socket and writes the status
//! file. Its lines go to stderr, which root points at the kernel log: never a network's name, never a passphrase.
//!
//! udhcpc runs it again as its script: `oneauto-net <deconfig|bound|renew|leasefail|nak>` with the lease in its
//! environment (dhcp.rs checks every value). M1 (security review 0.10.0): udhcpc and its script hold no
//! CAP_NET_ADMIN: the script only writes the checked lease, and the helper applies the address, the route and the DNS
//! servers itself. The time check runs in a child of its own, `oneauto-net sntp FLOOR`, that keeps CAP_SYS_TIME alone.
//!
//! Usage: oneauto-net            the helper
//!        oneauto-net EVENT      udhcpc's script (with ONEAUTO_NET_IFACE set by the helper)
//!        oneauto-net sntp FLOOR the time check (the helper's child, with CAP_SYS_TIME only)
//!        oneauto-net --check-drop   drop privileges as the helper does and print the result (tests)

use std::process::ExitCode;

fn main() -> ExitCode {
    #[cfg(target_os = "linux")]
    return linux::main();
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("oneauto-net runs on Linux only");
        ExitCode::FAILURE
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::VecDeque;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::os::unix::net::{UnixDatagram, UnixListener};
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, ExitCode, Stdio};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use oneauto_net::machine::{Action, Input, Machine};
    use oneauto_net::policy::{self, Hotspot};
    use oneauto_net::proto::{Cmd, Fail};
    use oneauto_net::{dhcp, firewall, sntp, store, wpa};

    const PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";
    const WPA_CONF: &str = "/etc/oneauto/wpa-net.conf";
    const WPA_DIR: &str = "/run/oneauto-net/wpa";
    const LEASE: &str = "/run/oneauto-net/lease";
    const REFUSED: &str = "/run/oneauto-net/lease-refused";
    const RADIO: &str = "/run/oneauto-late/radio";
    const AP_READY: &str = "/run/oneauto-wireless/ap-ready";
    const WIRELESS_OFF: &str = "/run/oneauto-wireless/wireless-off";
    const MOVE: &str = "/run/oneauto-wireless/move";
    /// A hotspot still not up or given up this long after the helper started is taken as gone (oneauto-wireless
    /// always says one or the other within its 10 s waits and 80/40/20 ladder).
    const HOTSPOT_WAIT: Duration = Duration::from_secs(90);
    const EVENTS: [&str; 5] = ["deconfig", "bound", "renew", "leasefail", "nak"];

    // Capabilities (linux/capability.h).
    const CAP_NET_BIND_SERVICE: u32 = 10;
    const CAP_NET_ADMIN: u32 = 12;
    const CAP_NET_RAW: u32 = 13;
    const CAP_SYS_TIME: u32 = 25;
    const AMBIENT: [u32; 3] = [CAP_NET_BIND_SERVICE, CAP_NET_ADMIN, CAP_NET_RAW];

    macro_rules! log {
        ($($t:tt)*) => { oneauto_net::log_to(&mut std::io::stderr(), format_args!($($t)*)) };
    }

    pub fn main() -> ExitCode {
        let arg = std::env::args().nth(1).unwrap_or_default();
        if EVENTS.contains(&arg.as_str()) && std::env::var_os("ONEAUTO_NET_IFACE").is_some() {
            return dhcp_script(&arg);
        }
        if let Err(e) = drop_privileges() {
            log!("can't drop to uid net with the network capabilities only: {e}; stopping");
            return ExitCode::FAILURE;
        }
        if arg == "--check-drop" {
            print!("{}", std::fs::read_to_string("/proc/self/status").unwrap_or_default());
            return ExitCode::SUCCESS;
        }
        if let Err(e) = oneauto_data::sandbox::install() {
            log!("no system-call filter: {e}");
        }
        if arg == "sntp" {
            let floor = std::env::args().nth(2).and_then(|f| f.parse().ok()).unwrap_or(0);
            return if time_check(floor) { ExitCode::SUCCESS } else { ExitCode::FAILURE };
        }
        serve()
    }

    /// M1: the time check in a child that keeps CAP_SYS_TIME alone: the DNS lookup and the UDP exchange with whatever
    /// the network says the pool is never run with the network capabilities. True if it set the clock.
    fn sntp_child(floor: u64) -> bool {
        use std::os::unix::process::CommandExt;
        let mut c = cmd("/usr/sbin/oneauto-net");
        c.args(["sntp", &floor.to_string()]).stderr(Stdio::inherit());
        // SAFETY: only prctl between fork and exec (async-signal-safe), on the child's own capabilities.
        unsafe {
            c.pre_exec(|| {
                for cap in AMBIENT {
                    check(libc::prctl(libc::PR_CAP_AMBIENT, libc::PR_CAP_AMBIENT_LOWER as libc::c_ulong, cap as libc::c_ulong, 0, 0), "PR_CAP_AMBIENT_LOWER")?;
                }
                if libc::geteuid() == oneauto_net::NET_UID {
                    check(libc::prctl(libc::PR_CAP_AMBIENT, libc::PR_CAP_AMBIENT_RAISE as libc::c_ulong, CAP_SYS_TIME as libc::c_ulong, 0, 0), "PR_CAP_AMBIENT_RAISE")?;
                }
                Ok(())
            });
        }
        c.status().is_ok_and(|s| s.success())
    }

    #[repr(C)]
    struct CapHeader {
        version: u32,
        pid: i32,
    }
    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct CapData {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }

    fn check(r: libc::c_int, what: &str) -> std::io::Result<()> {
        if r < 0 { Err(std::io::Error::new(std::io::Error::last_os_error().kind(), format!("{what}: {}", std::io::Error::last_os_error()))) } else { Ok(()) }
    }

    /// Root to uid/gid `net` with no other group, keeping only the four capabilities (the bounding set loses every
    /// other one first), three of them ambient; then no new privileges. Not root (a test, or started by hand as net):
    /// nothing to drop.
    fn drop_privileges() -> std::io::Result<()> {
        // SAFETY: plain system calls on this process's own credentials, with valid pointers to locals.
        unsafe {
            if libc::geteuid() != 0 {
                return Ok(());
            }
            let keep = |c: u32| [CAP_NET_BIND_SERVICE, CAP_NET_ADMIN, CAP_NET_RAW, CAP_SYS_TIME].contains(&c);
            let last = std::fs::read_to_string("/proc/sys/kernel/cap_last_cap").ok().and_then(|s| s.trim().parse::<u32>().ok()).unwrap_or(40);
            for c in (0..=last).filter(|&c| !keep(c)) {
                check(libc::prctl(libc::PR_CAPBSET_DROP, c as libc::c_ulong, 0, 0, 0), "PR_CAPBSET_DROP")?;
            }
            check(libc::prctl(libc::PR_SET_KEEPCAPS, 1, 0, 0, 0), "PR_SET_KEEPCAPS")?;
            check(libc::setgroups(0, std::ptr::null()), "setgroups")?;
            let id = oneauto_net::NET_UID;
            check(libc::setresgid(id, id, id), "setresgid")?;
            check(libc::setresuid(id, id, id), "setresuid")?;
            let mut hdr = CapHeader { version: 0x2008_0522, pid: 0 }; // _LINUX_CAPABILITY_VERSION_3
            let mask = |cs: &[u32]| cs.iter().fold(0u32, |m, &c| m | (1 << c));
            let all = mask(&[CAP_NET_BIND_SERVICE, CAP_NET_ADMIN, CAP_NET_RAW, CAP_SYS_TIME]);
            // SYS_TIME inheritable too, so the time check's child alone can hold it (sntp_child); never ambient here.
            let data = [CapData { effective: all, permitted: all, inheritable: mask(&[CAP_NET_BIND_SERVICE, CAP_NET_ADMIN, CAP_NET_RAW, CAP_SYS_TIME]) }, CapData::default()];
            check(libc::syscall(libc::SYS_capset, &mut hdr as *mut CapHeader, data.as_ptr()) as libc::c_int, "capset")?;
            for c in AMBIENT {
                check(libc::prctl(libc::PR_CAP_AMBIENT, libc::PR_CAP_AMBIENT_RAISE as libc::c_ulong, c as libc::c_ulong, 0, 0), "PR_CAP_AMBIENT_RAISE")?;
            }
            check(libc::prctl(libc::PR_SET_KEEPCAPS, 0, 0, 0, 0), "PR_SET_KEEPCAPS")?;
            check(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0), "PR_SET_NO_NEW_PRIVS")?;
            if libc::getuid() != id || libc::getgid() != id {
                return Err(std::io::Error::other("still not uid net"));
            }
        }
        Ok(())
    }

    /// A program by name from the image's own directories, nothing of the caller's environment.
    fn cmd(name: &str) -> Command {
        let mut c = Command::new(name);
        c.env_clear().env("PATH", PATH).stdin(Stdio::null()).stdout(Stdio::null());
        c
    }

    /// Runs a short program; true if it exited 0 within its own time (each one here returns at once).
    fn run(name: &str, args: &[&str]) -> bool {
        match cmd(name).args(args).stderr(Stdio::null()).status() {
            Ok(s) => s.success(),
            Err(e) => {
                log!("{name}: {e}");
                false
            }
        }
    }

    /// A file written whole: a new temporary file (whatever was at its name removed first), renamed over.
    fn put(path: &str, body: &str, mode: u32) -> std::io::Result<()> {
        let tmp = format!("{path}.tmp");
        let _ = std::fs::remove_file(&tmp);
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(&tmp)?;
        f.write_all(body.as_bytes())?;
        drop(f);
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
        std::fs::rename(&tmp, path)
    }

    /// pre2: the helper's DNS lines in resolv.conf (root's file, written in place), everyone else's kept.
    fn resolv(ours: &str) {
        let old = oneauto_data::read_text(Path::new(oneauto_net::RESOLV), 4096).unwrap_or_default();
        let _ = oneauto_net::write_in_place(oneauto_net::RESOLV, &oneauto_net::resolv_merge(&old, ours));
    }

    /// udhcpc's script (M1: no CAP_NET_ADMIN): the server's answer checked and written as the lease file, or the
    /// lease file removed; the helper applies it (`Helper::lease_changed`).
    fn dhcp_script(event: &str) -> ExitCode {
        let iface = std::env::var("ONEAUTO_NET_IFACE").unwrap_or_default();
        if !oneauto_net::iface_ok(&iface) {
            return ExitCode::FAILURE;
        }
        match event {
            "bound" | "renew" => match dhcp::lease(|k| std::env::var(k).ok(), &iface) {
                Ok(l) => {
                    let _ = std::fs::remove_file(REFUSED);
                    let _ = put(LEASE, &dhcp::line(&l), 0o644);
                    log!("{event}: an address on {iface}, prefix {}, {} DNS server(s), lease {} s", l.prefix, l.dns.len(), l.lease_s);
                }
                Err(why) => {
                    log!("{event}: the network's answer refused: {why}");
                    let _ = std::fs::remove_file(LEASE);
                    let _ = put(REFUSED, why, 0o644);
                }
            },
            _ => {
                let _ = std::fs::remove_file(LEASE);
            }
        }
        ExitCode::SUCCESS
    }

    /// M1, L3: the lease file changed: the helper applies it itself (the address, the default route at its metric, the
    /// DNS servers), refusing one whose subnet another interface already has (the dev image's Ethernet); or clears
    /// it. Err: refused or not applied.
    fn apply_lease(iface: Option<&str>, l: Option<&dhcp::Lease>) -> Result<(), &'static str> {
        let Some(iface) = iface.filter(|i| oneauto_net::iface_ok(i)) else { return Err("no client interface") };
        let ip = |a: &[String]| run("ip", &a.iter().map(String::as_str).collect::<Vec<_>>());
        let Some(l) = l else {
            ip(&dhcp::clear(iface));
            resolv("");
            return Ok(());
        };
        let text = cmd("ip").args(["-o", "-4", "addr", "show"]).stderr(Stdio::null()).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
        if dhcp::overlaps(l, &dhcp::addrs(&text, iface)) {
            ip(&dhcp::clear(iface));
            return Err("its subnet is another interface's (the Ethernet's?)");
        }
        if !dhcp::apply(l, iface).iter().all(|a| ip(a)) {
            ip(&dhcp::clear(iface));
            return Err("the address or the route didn't take");
        }
        resolv(&dhcp::resolv(l));
        Ok(())
    }

    /// wpa_supplicant's control socket, as a client: one request, one reply.
    struct Ctrl {
        sock: UnixDatagram,
        local: PathBuf,
    }

    impl Ctrl {
        fn open(iface: &str, tag: &str) -> std::io::Result<Ctrl> {
            let local = PathBuf::from(format!("{}/ctl-{}-{tag}", oneauto_net::DIR, std::process::id()));
            let _ = std::fs::remove_file(&local);
            let sock = UnixDatagram::bind(&local)?;
            sock.connect(Path::new(WPA_DIR).join(iface))?;
            sock.set_read_timeout(Some(Duration::from_secs(3)))?;
            sock.set_write_timeout(Some(Duration::from_secs(3)))?;
            Ok(Ctrl { sock, local })
        }

        fn ask(&self, req: &str) -> std::io::Result<String> {
            self.sock.send(req.as_bytes())?;
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let n = self.sock.recv(&mut buf)?;
                let r = String::from_utf8_lossy(&buf[..n]).into_owned();
                if !r.starts_with('<') {
                    return Ok(r); // an event on this socket is skipped; the reply follows
                }
            }
        }

        fn ok(&self, req: &str) -> bool {
            match self.ask(req) {
                Ok(r) if r.trim_end() == "OK" || r.trim_end().parse::<u32>().is_ok() => true,
                Ok(_) | Err(_) => {
                    log!("wpa_supplicant refused {}", wpa::loggable(req).split(' ').take(3).collect::<Vec<_>>().join(" "));
                    false
                }
            }
        }
    }

    impl Drop for Ctrl {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.local);
        }
    }

    struct Sup {
        child: Child,
        ctrl: Ctrl,
        events: Ctrl,
    }

    struct Helper {
        m: Machine,
        sup: Option<Sup>,
        /// udhcpc, and the interface it runs on (its address is flushed when it stops).
        dhcp: Option<(Child, String)>,
        dev: bool,
        floor: u64,
        started: Instant,
        last_status: String,
        lease_seen: Option<String>,
        refused_seen: bool,
        allowed_for: Option<u32>,
        time_rx: Option<mpsc::Receiver<bool>>,
        pending: VecDeque<Input>,
        exit: bool,
        /// The key each network's own MAC address comes from (lib.rs net_mac).
        mac_key: [u8; 32],
    }

    fn serve() -> ExitCode {
        let state = Path::new(oneauto_net::STATE);
        let saved = if store::dir_ok(state) {
            store::load(state).unwrap_or_else(|e| {
                log!("the saved networks can't be read ({e}); starting with none");
                Vec::new()
            })
        } else {
            log!("no state directory of its own: networks can't be saved this boot");
            Vec::new()
        };
        let _ = std::fs::remove_file(oneauto_net::SOCKET);
        let listener = match UnixListener::bind(oneauto_net::SOCKET) {
            Ok(l) => l,
            Err(e) => {
                log!("{}: {e}", oneauto_net::SOCKET);
                return ExitCode::FAILURE;
            }
        };
        // Its directory (root's net:oneauto 0750) is what keeps others out.
        let _ = std::fs::set_permissions(oneauto_net::SOCKET, std::fs::Permissions::from_mode(0o666));
        let _ = listener.set_nonblocking(true);
        let floor = std::fs::metadata("/etc/os-release").and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
        let mut h = Helper {
            m: Machine::new(saved),
            sup: None,
            dhcp: None,
            dev: Path::new("/etc/oneauto-dev").exists(),
            floor,
            started: Instant::now(),
            last_status: String::new(),
            lease_seen: None,
            refused_seen: false,
            allowed_for: None,
            time_rx: None,
            pending: VecDeque::new(),
            exit: false,
            mac_key: mac_key(state),
        };
        resolv("");
        log!("ready");
        while !h.exit {
            h.wait(&listener);
            h.look(Instant::now());
            let now = Instant::now();
            let acts = h.m.tick(now);
            h.act(acts);
            h.drain();
            h.publish();
        }
        let _ = std::fs::remove_file(oneauto_net::STATUS);
        let _ = std::fs::remove_file(oneauto_net::SOCKET);
        run("nft", &["delete", "table", "inet", "oneauto_net"]);
        log!("stopped (Wi-Fi internet off)");
        ExitCode::SUCCESS
    }

    impl Helper {
        /// Up to a second for a command or a wpa_supplicant event.
        fn wait(&mut self, listener: &UnixListener) {
            use rustix::event::{PollFd, PollFlags, poll};
            let timeout = rustix::event::Timespec { tv_sec: 1, tv_nsec: 0 };
            let ready = {
                let mut fds = vec![PollFd::new(listener, PollFlags::IN)];
                if let Some(s) = &self.sup {
                    fds.push(PollFd::new(&s.events.sock, PollFlags::IN));
                }
                let _ = poll(&mut fds, Some(&timeout));
                fds.iter().map(|f| f.revents().contains(PollFlags::IN)).collect::<Vec<_>>()
            };
            if ready.first() == Some(&true) {
                while let Ok((s, _)) = listener.accept() {
                    self.command(s);
                }
            }
            if ready.get(1) == Some(&true) {
                self.events();
            }
        }

        /// One command from OneAuto: a line, answered.
        fn command(&mut self, s: std::os::unix::net::UnixStream) {
            let _ = s.set_nonblocking(false);
            let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
            let _ = s.set_write_timeout(Some(Duration::from_secs(1)));
            let mut line = String::new();
            let mut r = BufReader::new((&s).take(oneauto_net::proto::LINE as u64 + 2));
            if r.read_line(&mut line).is_err() {
                return;
            }
            let reply = match Cmd::parse(line.trim_end()) {
                Some(c) => {
                    let acts = self.m.on(Input::Cmd(c), Instant::now());
                    self.act(acts);
                    self.drain();
                    "ok\n"
                }
                None => "no bad\n",
            };
            let _ = (&s).write_all(reply.as_bytes());
            self.publish();
        }

        fn events(&mut self) {
            let mut buf = [0u8; 4096];
            let mut got = Vec::new();
            if let Some(s) = &self.sup {
                let _ = s.events.sock.set_nonblocking(true);
                while let Ok(n) = s.events.sock.recv(&mut buf) {
                    got.extend(wpa::event(&String::from_utf8_lossy(&buf[..n])));
                    if got.len() > 64 {
                        break;
                    }
                }
            }
            for e in got {
                if e == wpa::Event::ScanResults {
                    let bss = self.sup.as_ref().and_then(|s| s.ctrl.ask("SCAN_RESULTS").ok()).map(|t| wpa::scan_results(&t)).unwrap_or_default();
                    self.pending.push_back(Input::Scan(bss));
                } else {
                    self.pending.push_back(Input::Wpa(e));
                }
            }
            self.drain();
        }

        /// What the machine can't be told by an event: the interfaces, the hotspot, the lease, wpa_supplicant and
        /// udhcpc still running, the time check's answer.
        fn look(&mut self, now: Instant) {
            let radio = read_small(RADIO);
            let dev = radio.trim() == "client" || (self.dev && dev_wifi_active());
            let (builtin, usb) = radios();
            // pre2: the client's interface vanished under wpa_supplicant: the radio's firmware restarted (brcmfmac
            // removes and adds the SDIO card). Stop for this boot: the hotspot matters more.
            if let Some(i) = self.m.iface().filter(|_| self.sup.is_some())
                && !Path::new("/sys/class/net").join(i).exists()
            {
                log!("the client interface {i} vanished (the radio's firmware restarted?): Wi-Fi internet stops until the next start");
                self.sup = None;
                self.pending.push_back(Input::RadioLost);
            }
            // ap-ready new for 3 s: the hotspot settles before anything is added beside it.
            let settled = std::fs::metadata(AP_READY).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e >= Duration::from_secs(3)));
            let hotspot = if radio.trim() != "ap" {
                Hotspot::None
            } else if let Some(f) = read_small(AP_READY).split_whitespace().nth(1).and_then(|f| f.parse().ok()).filter(|_| settled) {
                Hotspot::Up(f)
            } else if Path::new(WIRELESS_OFF).exists() || now.duration_since(self.started) > HOTSPOT_WAIT {
                Hotspot::None
            } else {
                Hotspot::Starting
            };
            if let Hotspot::Up(f) = hotspot
                && self.allowed_for != Some(f)
            {
                self.allowed_for = Some(f);
                let phy = read_small("/sys/class/net/wlan0/phy80211/name");
                let phy = if oneauto_net::iface_ok(phy.trim()) { phy.trim().to_string() } else { "phy0".into() };
                let info = cmd("iw").args(["phy", &phy, "info"]).stderr(Stdio::null()).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
                self.pending.push_back(Input::Allowed(policy::allowed_from_iw(&info)));
            }
            self.pending.push_back(Input::CanMove(is_fifo(MOVE)));
            // The hotspot first, then the radios: the client's interface is decided knowing where the hotspot is.
            self.pending.push_back(Input::Hotspot(hotspot));
            self.pending.push_back(Input::Radios { builtin, usb, dev });
            if let Some(s) = self.sup.as_mut()
                && !matches!(s.child.try_wait(), Ok(None))
            {
                log!("wpa_supplicant stopped");
                self.sup = None;
                self.pending.push_back(Input::SupplicantGone);
            }
            if let Some((c, _)) = self.dhcp.as_mut()
                && !matches!(c.try_wait(), Ok(None))
            {
                self.dhcp = None;
            }
            let lease = std::fs::read_to_string(LEASE).ok();
            if lease != self.lease_seen {
                let l = lease.as_deref().and_then(dhcp::parse_line);
                match apply_lease(self.dhcp.as_ref().map(|d| d.1.as_str()), l.as_ref()) {
                    Err(why) if l.is_some() => {
                        log!("the lease refused: {why}");
                        self.pending.push_back(Input::LeaseRefused);
                    }
                    _ => self.pending.push_back(Input::Lease(l)),
                }
                self.lease_seen = lease;
            }
            let refused = Path::new(REFUSED).exists();
            if refused && !self.refused_seen {
                self.pending.push_back(Input::LeaseRefused);
            }
            self.refused_seen = refused;
            if let Some(ok) = self.time_rx.as_ref().and_then(|r| r.try_recv().ok()) {
                self.time_rx = None;
                self.pending.push_back(Input::Time(ok));
            }
            self.drain();
        }

        fn drain(&mut self) {
            let mut n = 0;
            while let Some(i) = self.pending.pop_front() {
                let acts = self.m.on(i, Instant::now());
                self.act(acts);
                n += 1;
                if n > 256 {
                    break; // a loop of inputs and actions can't spin here
                }
            }
        }

        fn act(&mut self, acts: Vec<Action>) {
            let mut failed = false;
            for a in acts {
                match a {
                    // A start that failed skips the rest of its sequence.
                    Action::MakeIface(_) | Action::Firewall(_) | Action::StartSupplicant(_) if failed => {}
                    Action::MakeIface(i) => {
                        if !run("iw", &["dev", policy::BUILTIN, "interface", "add", &i, "type", "managed"]) {
                            log!("can't add a client interface beside the hotspot");
                            failed = true;
                            self.pending.push_back(Input::Started(Err(Fail::Iface)));
                        }
                    }
                    Action::DropIface(i) => {
                        run("iw", &["dev", &i, "del"]);
                    }
                    Action::Firewall(i) => {
                        if !firewall_load(&i) {
                            log!("the firewall didn't load: nothing joins without it");
                            failed = true;
                            self.pending.push_back(Input::Started(Err(Fail::Firewall)));
                        }
                    }
                    Action::StartSupplicant(i) => match start_supplicant(&i) {
                        Ok(s) => {
                            log!("wpa_supplicant up on {i}");
                            self.sup = Some(s);
                            self.pending.push_back(Input::Started(Ok(())));
                        }
                        Err(f) => {
                            failed = true;
                            self.pending.push_back(Input::Started(Err(f)));
                        }
                    },
                    Action::StopSupplicant => {
                        if let Some(mut s) = self.sup.take() {
                            let _ = s.ctrl.ask("TERMINATE");
                            let t = Instant::now();
                            while matches!(s.child.try_wait(), Ok(None)) && t.elapsed() < Duration::from_secs(2) {
                                std::thread::sleep(Duration::from_millis(50));
                            }
                            let _ = s.child.kill();
                            let _ = s.child.wait();
                        }
                    }
                    Action::Country(c) => {
                        self.ctrl(&format!("SET country {c}"));
                    }
                    Action::Scan => {
                        let _ = self.sup.as_ref().map(|s| s.ctrl.ask(&format!("SCAN {}", oneauto_net::SCAN_5GHZ)));
                    }
                    Action::Join(n) => {
                        // Its own stable address, never the Pi's (the maintainer's decision; hardware check H4).
                        let n = wpa::Network { mac: Some(oneauto_net::net_mac(&self.mac_key, &n.ssid)), ..n };
                        let ok = self.sup.as_ref().is_some_and(|s| {
                            s.ctrl.ok("REMOVE_NETWORK all")
                                && s.ctrl.ask("ADD_NETWORK").ok().and_then(|id| id.trim().parse::<u32>().ok()).and_then(|id| wpa::join_commands(id, &n)).is_some_and(|c| c.iter().all(|l| s.ctrl.ok(l)))
                        });
                        if ok {
                            log!("joining the chosen network");
                        } else {
                            self.pending.push_back(Input::Wpa(wpa::Event::AssocReject { status: 0 }));
                        }
                    }
                    Action::Disconnect => {
                        self.ctrl("DISCONNECT");
                    }
                    Action::Dhcp(on) => {
                        if let Some((mut c, i)) = self.dhcp.take() {
                            let _ = c.kill();
                            let _ = c.wait();
                            let a = dhcp::clear(&i);
                            run("ip", &a.iter().map(String::as_str).collect::<Vec<_>>());
                        }
                        let _ = std::fs::remove_file(LEASE);
                        let _ = std::fs::remove_file(REFUSED);
                        resolv("");
                        if let Some(i) = on {
                            // -o -O: only what dhcp.rs reads; -V "": no vendor string; no hostname (N13).
                            let mut c = cmd("udhcpc");
                            c.args(["-f", "-i", &i, "-s", "/usr/sbin/oneauto-net", "-t", "4", "-T", "3", "-A", "10", "-V", "", "-o", "-O", "subnet", "-O", "router", "-O", "dns", "-O", "lease"])
                                .env("ONEAUTO_NET_IFACE", &i)
                                .stderr(Stdio::inherit());
                            // M1: udhcpc and its script keep CAP_NET_RAW and CAP_NET_BIND_SERVICE (its raw socket and
                            // port 68), never CAP_NET_ADMIN: the helper applies the lease itself.
                            use std::os::unix::process::CommandExt;
                            // SAFETY: only prctl between fork and exec (async-signal-safe), on the child's own set.
                            unsafe {
                                c.pre_exec(|| check(libc::prctl(libc::PR_CAP_AMBIENT, libc::PR_CAP_AMBIENT_LOWER as libc::c_ulong, CAP_NET_ADMIN as libc::c_ulong, 0, 0), "PR_CAP_AMBIENT_LOWER"));
                            }
                            let c = c.spawn();
                            match c {
                                Ok(c) => self.dhcp = Some((c, i)),
                                Err(e) => log!("udhcpc: {e}"),
                            }
                        }
                    }
                    Action::PowerSaveOff(i) => {
                        run("iw", &["dev", &i, "set", "power_save", "off"]);
                    }
                    Action::MoveHotspot(f) => {
                        if ask_move(&f.to_string()) {
                            log!("asked the hotspot to move to {f} MHz");
                        } else {
                            self.pending.push_back(Input::MoveFailed);
                        }
                    }
                    // f-install: client-only mode for a network on a channel the hotspot can't use, and its end.
                    Action::StopHotspot => {
                        if ask_move("stop") {
                            log!("asked the hotspot to stop: the joined network's channel can't host it (client-only)");
                        } else {
                            self.pending.push_back(Input::MoveFailed);
                        }
                    }
                    Action::StartHotspot => {
                        if !ask_move("back") {
                            log!("couldn't ask the hotspot back: it returns at the next start");
                        }
                    }
                    Action::Hint(f) => {
                        // pre2: root starts the hotspot here at the next start-up (oneauto-wireless checks it).
                        let _ = put(&format!("{}/channel", oneauto_net::STATE), &format!("{f}\n"), 0o644);
                    }
                    Action::Sntp => {
                        if self.time_rx.is_none() {
                            let (tx, rx) = mpsc::channel();
                            let floor = self.floor;
                            let _ = std::thread::Builder::new().name("sntp".into()).spawn(move || {
                                let _ = tx.send(sntp_child(floor));
                            });
                            self.time_rx = Some(rx);
                        }
                    }
                    Action::Poll => {
                        if let Some(r) = self.sup.as_ref().and_then(|s| s.ctrl.ask("SIGNAL_POLL").ok()) {
                            let (s, f) = wpa::signal_poll(&r);
                            self.pending.push_back(Input::Signal(s, f));
                        }
                    }
                    Action::Save(nets) => {
                        let state = Path::new(oneauto_net::STATE);
                        if !store::dir_ok(state) || store::save(state, &nets).is_err() {
                            log!("the saved networks couldn't be written");
                        }
                    }
                    Action::Exit => self.exit = true,
                }
            }
        }

        fn ctrl(&self, req: &str) {
            if let Some(s) = &self.sup {
                s.ctrl.ok(req);
            }
        }

        fn publish(&mut self) {
            let s = self.m.status().render();
            if s != self.last_status && put(oneauto_net::STATUS, &s, 0o644).is_ok() {
                self.last_status = s;
            }
        }
    }

    fn read_small(path: &str) -> String {
        oneauto_data::read_text(Path::new(path), 256).unwrap_or_default()
    }

    /// The dev image's wifi.txt client (oneauto-wifi) has wlan0: its status says it is doing something with it. With
    /// wireless AA off the loader doesn't look at p1, so this is the only way to know.
    fn dev_wifi_active() -> bool {
        let s = read_small("/run/oneauto-wifi-status");
        !(s.is_empty() || ["no wifi.txt", "no boot partition", "wifi.txt unreadable", "off", "no Wi-Fi chip"].iter().any(|w| s.starts_with(w)))
    }

    fn is_fifo(path: &str) -> bool {
        use std::os::unix::fs::FileTypeExt;
        std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_fifo())
    }

    /// The Wi-Fi interfaces: whether the built-in chip's `wlan0` is there (on the SDIO bus), and a USB adapter's
    /// interface, if any. Its own `wlcli0` doesn't count.
    fn radios() -> (bool, Option<String>) {
        let mut builtin = false;
        let mut usb = None;
        let Ok(rd) = std::fs::read_dir("/sys/class/net") else { return (false, None) };
        for e in rd.flatten().take(64) {
            let name = e.file_name().to_string_lossy().into_owned();
            if !oneauto_net::iface_ok(&name) || name == policy::BESIDE_AP || !e.path().join("phy80211").exists() {
                continue;
            }
            let dev = std::fs::read_link(e.path().join("device")).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
            let dev = std::fs::canonicalize(e.path().join("device")).map(|p| p.to_string_lossy().into_owned()).unwrap_or(dev);
            if dev.contains("/usb") {
                if usb.as_deref().is_none_or(|u: &str| name.as_str() < u) {
                    usb = Some(name);
                }
            } else if name == policy::BUILTIN {
                builtin = true;
            }
        }
        (builtin, usb)
    }

    fn firewall_load(iface: &str) -> bool {
        let Some(rules) = firewall::ruleset(iface) else { return false };
        let child = cmd("nft").args(["-f", "-"]).stdin(Stdio::piped()).stderr(Stdio::null()).spawn();
        let Ok(mut c) = child else { return false };
        let wrote = c.stdin.take().is_some_and(|mut i| i.write_all(rules.as_bytes()).is_ok());
        c.wait().is_ok_and(|s| s.success()) && wrote
    }

    fn start_supplicant(iface: &str) -> Result<Sup, Fail> {
        // Scans go out from a new random address each start, not the Pi's own; each join then sets the network's own
        // (mac_addr 3). The interface is down for it, and wpa_supplicant brings it up.
        let mut m = random::<6>();
        m[0] = (m[0] & 0xfc) | 0x02;
        // L2: never the chip's own address, silently: no random one, no scan and no join (the maintainer is told).
        if !(run("ip", &["link", "set", "dev", iface, "down"]) && run("ip", &["link", "set", "dev", iface, "address", &oneauto_net::mac_text(&m)])) {
            log!("couldn't set a random address on {iface}: not scanning or joining with the chip's own");
            return Err(Fail::Mac);
        }
        let _ = std::fs::remove_file(Path::new(WPA_DIR).join(iface));
        let child = cmd("wpa_supplicant").args(["-i", iface, "-D", "nl80211", "-c", WPA_CONF]).stderr(Stdio::null()).spawn();
        let mut child = match child {
            Ok(c) => c,
            Err(e) => {
                log!("wpa_supplicant: {e}");
                return Err(Fail::Supplicant);
            }
        };
        // Up to 5 s for its control socket.
        let t = Instant::now();
        while !Path::new(WPA_DIR).join(iface).exists() {
            if t.elapsed() > Duration::from_secs(5) || !matches!(child.try_wait(), Ok(None)) {
                log!("wpa_supplicant didn't start on {iface}");
                let _ = child.kill();
                let _ = child.wait();
                return Err(Fail::Supplicant);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let (Ok(ctrl), Ok(events)) = (Ctrl::open(iface, "c"), Ctrl::open(iface, "e")) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Fail::Supplicant);
        };
        if !events.ok("ATTACH") {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Fail::Supplicant);
        }
        let _ = events.sock.set_read_timeout(None);
        Ok(Sup { child, ctrl, events })
    }

    /// `N` bytes from the kernel's random source (zeros if it can't be read: then the HMAC key below is per-run only).
    fn random<const N: usize>() -> [u8; N] {
        let mut b = [0u8; N];
        let _ = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b));
        b
    }

    /// The unit's key for each network's MAC address: `mac-key` beside the saved networks (net 0600), made once. Without
    /// the state directory, a key for this run only: the addresses still aren't the Pi's, only not stable.
    fn mac_key(state: &Path) -> [u8; 32] {
        let path = state.join("mac-key");
        if store::dir_ok(state) {
            if let Ok(b) = oneauto_data::read(&path, 64)
                && let Ok(k) = <[u8; 32]>::try_from(b.as_slice())
            {
                return k;
            }
            let k = random::<32>();
            if k != [0; 32] {
                let _ = std::fs::remove_file(path.with_extension("tmp"));
                let ok = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path.with_extension("tmp")).and_then(|mut f| {
                    f.write_all(&k)?;
                    f.sync_all()
                });
                if ok.is_ok() && std::fs::rename(path.with_extension("tmp"), &path).is_ok() {
                    return k;
                }
                let _ = std::fs::remove_file(path.with_extension("tmp"));
            }
            log!("the MAC address key couldn't be kept: each network's address changes at the next start");
            return k;
        }
        random::<32>()
    }

    /// Root's hotspot launcher moves the hotspot to `f` MHz (if no phone is on it): one line into its FIFO, opened
    /// without waiting, so with nobody listening this fails at once.
    fn ask_move(word: &str) -> bool {
        let fd = std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(MOVE);
        fd.and_then(|mut fd| fd.write_all(format!("{word}\n").as_bytes())).is_ok()
    }

    /// M4 residual (security review 0.12.0): CAP_SYS_TIME in the effective set only for the clock_settime itself, so the
    /// DNS lookup and the parsing of the replies never run with it. Off the helper's uid (a test): nothing to change.
    fn sys_time(on: bool) {
        // SAFETY: getuid has no arguments; capset reads only the two locals.
        unsafe {
            if libc::geteuid() != oneauto_net::NET_UID {
                return;
            }
            let bit = 1u32 << CAP_SYS_TIME;
            let mut hdr = CapHeader { version: 0x2008_0522, pid: 0 };
            let data = [CapData { effective: if on { bit } else { 0 }, permitted: bit, inheritable: 0 }, CapData::default()];
            if libc::syscall(libc::SYS_capset, &mut hdr as *mut CapHeader, data.as_ptr()) != 0 {
                log!("time check: capset: {}", std::io::Error::last_os_error());
            }
        }
    }

    /// SNTP from the pool (N16): up to three of its addresses, 3 s each; the first good answer sets the clock. M4: not
    /// over the RTC's, GNSS's or root's ntpd's time, and bounded against root's base (the last trusted time), never the
    /// kernel's clock, which a guess (RDS) may have moved: an honest network can always put it back.
    fn time_check(floor: u64) -> bool {
        sys_time(false);
        let word = oneauto_data::read(std::path::Path::new(oneauto_net::CLOCK_WORD), 32).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        if !oneauto_net::may_set_clock(&word) {
            log!("time check: the clock is {}'s already; the network's isn't needed", word.trim());
            return true;
        }
        let base = oneauto_data::read(std::path::Path::new(oneauto_net::CLOCK_BASE), 32).ok().and_then(|b| String::from_utf8_lossy(&b).trim().parse::<u64>().ok());
        let Ok(addrs) = oneauto_net::https::resolve("pool.ntp.org", 123, Duration::from_secs(10)) else {
            log!("time check: no address for the time server");
            return false;
        };
        for a in addrs.into_iter().take(3) {
            let mut nonce = [0u8; 8];
            if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut nonce)).is_err() {
                return false;
            }
            let Ok(s) = std::net::UdpSocket::bind("0.0.0.0:0") else { return false };
            let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
            if s.connect(a).is_err() || s.send(&sntp::request(nonce)).is_err() {
                continue;
            }
            let mut buf = [0u8; 128];
            let Ok(n) = s.recv(&mut buf) else { continue };
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            match sntp::parse(&buf[..n], nonce, floor).and_then(|t| sntp::sane(t, floor, base.unwrap_or(now)).map(|()| t)) {
                Ok(t) => {
                    let ts = libc::timespec { tv_sec: t as libc::time_t, tv_nsec: 0 };
                    sys_time(true);
                    // SAFETY: a valid timespec; CAP_SYS_TIME is this process's own.
                    let set = unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &ts) } == 0;
                    sys_time(false);
                    if !set {
                        log!("time check: the clock couldn't be set: {}", std::io::Error::last_os_error());
                    }
                    let _ = put(oneauto_net::CLOCK, &format!("network {t}\n"), 0o644);
                    log!("time check: the clock set from the network");
                    return true;
                }
                Err(why) => log!("time check: a reply refused: {why}"),
            }
        }
        false
    }
}
