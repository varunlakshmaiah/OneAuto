// SPDX-License-Identifier: GPL-3.0-or-later
//! Settings › System › Performance: "dedicated core" keeps the last core for the video decode and pacing threads and the
//! audio mixer's, and the rest of OneAuto's threads on the other cores, with `sched_setaffinity`, at run time and with no
//! reboot (no `isolcpus`, nothing in the image's command line). Threads are told apart by name; a thread started later
//! (GStreamer makes its streaming threads when a stream starts, and a thread inherits its parent's cores) is placed at the
//! next pass. Off: every thread may run on every core again. Best effort: a thread that cannot be placed is left as it is.

use std::io;

/// The `performance` setting's values.
pub const MODES: [&str; 2] = ["off", "dedicated"];

/// Whether a thread (by its name, at most 15 bytes) keeps the dedicated core: the display thread (composes, paces and presents the video), the audio thread
/// (the mixer and the output), and GStreamer's streaming threads of the video decoder's pipeline, which name each thread
/// `element:pad` (the elements are `src`, `parse`, `dec` and `sink`, ui/../video/decode.rs).
pub fn is_dedicated(name: &str) -> bool {
    matches!(name, "display" | "audio") || ["dec:", "parse:", "src:"].iter().any(|p| name.starts_with(p))
}

/// Which cores each group may use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub dedicated: Vec<usize>,
    pub rest: Vec<usize>,
}

/// On four cores: the video and audio threads on core 3, the rest on cores 0 to 2 (a Pi 4). On more, the extra cores go to
/// the rest. On two or three the last core is the dedicated one. On one there is nothing to separate: `None`.
pub fn plan(cores: usize) -> Option<Plan> {
    let last = match cores {
        0 | 1 => return None,
        2 | 3 => cores - 1,
        _ => 3,
    };
    Some(Plan { dedicated: vec![last], rest: (0..cores).filter(|&c| c != last).collect() })
}

/// What OneAuto may place: its threads, the cores, and one thread's cores.
pub trait Threads {
    fn cores(&self) -> usize;
    fn list(&self) -> Vec<(i32, String)>;
    fn set(&mut self, tid: i32, cpus: &[usize]) -> io::Result<()>;
}

/// The state between passes: what was placed last, so that a pass with nothing new does nothing.
#[derive(Debug, Default)]
pub struct Placer {
    placed: Vec<(i32, bool)>,
    active: bool,
}

impl Placer {
    /// One pass: with `on`, each thread to its group's cores (the new ones, and those that moved to another group);
    /// turned off, every thread to every core, once. Returns how many threads were set.
    pub fn pass(&mut self, t: &mut dyn Threads, on: bool) -> usize {
        let cores = t.cores();
        if !on {
            if !std::mem::take(&mut self.active) {
                return 0;
            }
            self.placed.clear();
            let all: Vec<usize> = (0..cores).collect();
            return t.list().into_iter().filter(|(tid, _)| t.set(*tid, &all).is_ok()).count();
        }
        let Some(plan) = plan(cores) else { return 0 };
        self.active = true;
        let mut n = 0;
        let mut now = Vec::new();
        for (tid, name) in t.list() {
            let ded = is_dedicated(&name);
            now.push((tid, ded));
            if self.placed.contains(&(tid, ded)) {
                continue;
            }
            if t.set(tid, if ded { &plan.dedicated } else { &plan.rest }).is_ok() {
                n += 1;
            } else {
                now.pop(); // not placed: tried again at the next pass
            }
        }
        self.placed = now;
        n
    }
}

/// This process's threads, through /proc and `sched_setaffinity`.
pub struct Proc;

impl Threads for Proc {
    fn cores(&self) -> usize {
        // SAFETY: sysconf takes a name and returns a number.
        usize::try_from(unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) }).unwrap_or(1)
    }

    fn list(&self) -> Vec<(i32, String)> {
        let Ok(rd) = std::fs::read_dir("/proc/self/task") else { return Vec::new() };
        rd.flatten()
            .filter_map(|e| {
                let tid = e.file_name().to_str()?.parse().ok()?;
                let name = std::fs::read_to_string(e.path().join("comm")).ok()?.trim_end().to_string();
                Some((tid, name))
            })
            .collect()
    }

    fn set(&mut self, tid: i32, cpus: &[usize]) -> io::Result<()> {
        // SAFETY: a zeroed cpu_set_t is the empty set; CPU_SET writes within it for cores below its size; the call reads it.
        unsafe {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            for &c in cpus.iter().filter(|&&c| c < libc::CPU_SETSIZE as usize) {
                libc::CPU_SET(c, &mut set);
            }
            if libc::sched_setaffinity(tid, std::mem::size_of::<libc::cpu_set_t>(), &set) == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_for_four_cores_and_for_fewer() {
        assert_eq!(plan(4), Some(Plan { dedicated: vec![3], rest: vec![0, 1, 2] }), "a Pi 4: core 3 and cores 0 to 2");
        assert_eq!(plan(8), Some(Plan { dedicated: vec![3], rest: vec![0, 1, 2, 4, 5, 6, 7] }));
        assert_eq!(plan(3), Some(Plan { dedicated: vec![2], rest: vec![0, 1] }));
        assert_eq!(plan(2), Some(Plan { dedicated: vec![1], rest: vec![0] }));
        assert_eq!(plan(1), None, "one core: nothing to separate");
        assert_eq!(plan(0), None);
    }

    #[test]
    fn the_video_and_audio_threads_are_told_by_name() {
        for n in ["display", "audio", "dec:src", "parse:sink", "src:src"] {
            assert!(is_dedicated(n), "{n}");
        }
        for n in ["power", "media", "media-list", "input-scan", "settings-save", "audio-x1", "displays", "queue0:src", "ui-up", "oneauto"] {
            assert!(!is_dedicated(n), "{n}");
        }
    }

    struct Fake {
        cores: usize,
        threads: Vec<(i32, String)>,
        set: Vec<(i32, Vec<usize>)>,
        refuse: Option<i32>,
    }

    impl Threads for Fake {
        fn cores(&self) -> usize {
            self.cores
        }
        fn list(&self) -> Vec<(i32, String)> {
            self.threads.clone()
        }
        fn set(&mut self, tid: i32, cpus: &[usize]) -> io::Result<()> {
            if self.refuse == Some(tid) {
                return Err(io::Error::other("no"));
            }
            self.set.push((tid, cpus.to_vec()));
            Ok(())
        }
    }

    fn fake(cores: usize) -> Fake {
        let t = |tid, n: &str| (tid, n.to_string());
        Fake { cores, threads: vec![t(1, "display"), t(2, "audio"), t(3, "power"), t(4, "dec:src")], set: Vec::new(), refuse: None }
    }

    #[test]
    fn masks_for_four_cores_and_back_with_no_reboot() {
        let (mut f, mut p) = (fake(4), Placer::default());
        assert_eq!(p.pass(&mut f, true), 4);
        assert_eq!(f.set, [(1, vec![3]), (2, vec![3]), (3, vec![0, 1, 2]), (4, vec![3])]);
        f.set.clear();
        assert_eq!(p.pass(&mut f, true), 0, "nothing new: nothing set");
        f.threads.push((5, "media-list".into()));
        assert_eq!(p.pass(&mut f, true), 1);
        assert_eq!(f.set, [(5, vec![0, 1, 2])], "a new thread is placed at the next pass");
        f.set.clear();
        assert_eq!(p.pass(&mut f, false), 5);
        assert!(f.set.iter().all(|s| s.1 == [0, 1, 2, 3]), "off: every core again");
        f.set.clear();
        assert_eq!(p.pass(&mut f, false), 0, "and only once");
    }

    #[test]
    fn fewer_cores_fall_back_and_one_core_does_nothing() {
        let (mut f, mut p) = (fake(2), Placer::default());
        p.pass(&mut f, true);
        assert_eq!(f.set[0], (1, vec![1]));
        assert_eq!(f.set[2], (3, vec![0]));
        let (mut f, mut p) = (fake(1), Placer::default());
        assert_eq!(p.pass(&mut f, true), 0);
        assert!(f.set.is_empty());
        let (mut f, mut p) = (fake(4), Placer::default());
        f.refuse = Some(3);
        assert_eq!(p.pass(&mut f, true), 3, "a thread that cannot be placed is left, and tried again");
        f.refuse = None;
        f.set.clear();
        assert_eq!(p.pass(&mut f, true), 1);
    }

    #[test]
    fn the_real_threads_can_be_listed_and_placed_where_they_already_are() {
        let mut p = Proc;
        let list = p.list();
        assert!(!list.is_empty(), "this thread, at least");
        assert!(p.cores() >= 1);
        // Setting a thread to every core it may use is allowed anywhere; a thread name is never empty.
        let all: Vec<usize> = (0..p.cores()).collect();
        let me = list.iter().find(|(_, n)| !n.is_empty()).unwrap();
        let _ = p.set(me.0, &all);
    }
}
