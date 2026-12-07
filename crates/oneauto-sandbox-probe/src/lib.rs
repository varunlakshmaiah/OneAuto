// SPDX-License-Identifier: GPL-3.0-or-later
//! Dev-image tool: what do a running helper's seccomp filters refuse? The kernel hands a ptrace-stopped process's filters
//! to root (PTRACE_SECCOMP_GET_FILTER); this runs each (classic BPF, the few opcodes oneauto-data's sandbox uses) on a
//! `seccomp_data` for each probe call and reports allow or deny. Nothing is executed or opened on the helper's behalf, so a
//! probe never touches the network or a file: it reads the verdict a call WOULD get. Not in the car image.

use libc::sock_filter;

#[cfg(target_arch = "aarch64")]
pub const ARCH: u32 = 0xC000_00B7;
#[cfg(target_arch = "x86_64")]
pub const ARCH: u32 = 0xC000_003E;

const RET_ALLOW: u32 = 0x7fff_0000;

/// The call a probe asks about: a name for the report, the syscall number and its first argument.
pub struct Probe {
    pub name: &'static str,
    pub nr: i64,
    pub arg0: u64,
}

/// The calls a hostile parser must not make, and the socket families a helper may keep.
pub fn probes() -> Vec<Probe> {
    let sock = |name, fam: i32| Probe { name, nr: libc::SYS_socket, arg0: fam as u64 };
    vec![
        sock("inet", libc::AF_INET),
        sock("inet6", libc::AF_INET6),
        sock("unix", libc::AF_UNIX),
        sock("netlink", libc::AF_NETLINK),
        sock("can", libc::AF_CAN),
        Probe { name: "exec", nr: libc::SYS_execve, arg0: 0 },
        Probe { name: "execat", nr: libc::SYS_execveat, arg0: 0 },
        Probe { name: "mkdir", nr: libc::SYS_mkdirat, arg0: 0 },
        Probe { name: "unlink", nr: libc::SYS_unlinkat, arg0: 0 },
        Probe { name: "ptrace", nr: libc::SYS_ptrace, arg0: 0 },
    ]
}

/// A seccomp_data: nr, arch, ip, six arguments.
fn data(nr: i64, arch: u32, arg0: u64) -> [u8; 64] {
    let mut d = [0u8; 64];
    d[0..4].copy_from_slice(&(nr as u32).to_le_bytes());
    d[4..8].copy_from_slice(&arch.to_le_bytes());
    d[16..24].copy_from_slice(&arg0.to_le_bytes());
    d
}

/// Runs one classic-BPF program: its return value, or None for an opcode this does not know, a jump or load out of
/// range, or a program that runs off its end (the kernel refuses all of those at load, so a real filter never gets here).
pub fn run(prog: &[sock_filter], d: &[u8; 64]) -> Option<u32> {
    let (mut a, mut pc) = (0u32, 0usize);
    for _ in 0..=prog.len() {
        let i = prog.get(pc)?;
        pc += 1;
        let jump = |c: bool| pc + if c { i.jt } else { i.jf } as usize;
        match i.code {
            // LD W ABS
            0x20 => {
                let k = i.k as usize;
                a = u32::from_le_bytes(d.get(k..k.checked_add(4)?)?.try_into().ok()?);
            }
            0x05 => pc = pc.checked_add(i.k as usize)?, // JA
            0x15 => pc = jump(a == i.k),                // JEQ K
            0x25 => pc = jump(a > i.k),                 // JGT K
            0x35 => pc = jump(a >= i.k),                // JGE K
            0x45 => pc = jump(a & i.k != 0),            // JSET K
            0x06 => return Some(i.k),                   // RET K
            0x16 => return Some(a),                     // RET A
            _ => return None,
        }
    }
    None
}

/// "allow", "deny" (any filter returns something but allow), or "unknown" (a filter this cannot run).
pub fn verdict(filters: &[Vec<sock_filter>], p: &Probe) -> &'static str {
    let d = data(p.nr, ARCH, p.arg0);
    let mut deny = false;
    for f in filters {
        match run(f, &d) {
            Some(RET_ALLOW) => {}
            Some(_) => deny = true,
            None => return "unknown",
        }
    }
    if deny { "deny" } else { "allow" }
}

/// `filters=N`, then `name=verdict` for each probe; with no filter at all every call is allowed.
pub fn report(filters: &[Vec<sock_filter>]) -> String {
    let mut s = format!("filters={}\n", filters.len());
    for p in probes() {
        s += &format!("{}={}\n", p.name, verdict(filters, &p));
    }
    s
}

/// The filters of process `pid`, most recently added first (PTRACE_SECCOMP_GET_FILTER needs root and a stopped tracee:
/// seize, interrupt, read, detach). shortcut: the main thread's filters only, which is where the helpers install them
/// (before any thread); revisit if one ever installs on a worker.
#[cfg(target_os = "linux")]
pub fn filters_of(pid: i32) -> std::io::Result<Vec<Vec<sock_filter>>> {
    use std::io::Error;
    const SEIZE: i64 = 0x4206;
    const INTERRUPT: i64 = 0x4207;
    const GET_FILTER: i64 = 0x420c;
    let pt = |req: i64, addr: i64, data: *mut libc::c_void| -> i64 {
        // SAFETY: the raw ptrace call with a request and a pointer this function owns for the call's duration.
        unsafe { libc::syscall(libc::SYS_ptrace, req, pid as i64, addr, data) }
    };
    if pt(SEIZE, 0, std::ptr::null_mut()) < 0 {
        return Err(Error::last_os_error());
    }
    pt(INTERRUPT, 0, std::ptr::null_mut());
    let mut st = 0;
    // SAFETY: waitpid on the process just seized, with a status the call fills.
    let w = unsafe { libc::waitpid(pid, &mut st, libc::__WALL) };
    let mut out = Ok(Vec::new());
    if w < 0 {
        out = Err(Error::last_os_error());
    } else if let Ok(v) = &mut out {
        for idx in 0.. {
            let n = pt(GET_FILTER, idx, std::ptr::null_mut());
            if n < 0 {
                let e = Error::last_os_error();
                if e.raw_os_error() != Some(libc::ENOENT) {
                    out = Err(e);
                }
                break;
            }
            let mut buf = vec![sock_filter { code: 0, jt: 0, jf: 0, k: 0 }; n as usize];
            if pt(GET_FILTER, idx, buf.as_mut_ptr().cast()) < 0 {
                out = Err(Error::last_os_error());
                break;
            }
            v.push(buf);
        }
    }
    pt(libc::PTRACE_DETACH as i64, 0, std::ptr::null_mut());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use oneauto_data::sandbox::{NO_EXEC_NO_FILES, deny_program, program, program_with};

    fn v(f: &[Vec<sock_filter>]) -> Vec<(&'static str, &'static str)> {
        probes().iter().map(|p| (p.name, verdict(f, p))).collect()
    }
    fn get(r: &[(&str, &str)], k: &str) -> String {
        r.iter().find(|(n, _)| *n == k).unwrap().1.to_string()
    }

    #[test]
    fn unix_only_helper_with_no_exec() {
        let r = v(&[program(Some(&[libc::AF_UNIX as u32])), deny_program(NO_EXEC_NO_FILES)]);
        assert_eq!(get(&r, "unix"), "allow");
        for k in ["inet", "inet6", "netlink", "can", "exec", "execat", "mkdir", "unlink"] {
            assert_eq!(get(&r, k), "deny", "{k}");
        }
    }

    #[test]
    fn no_socket_at_all_helper() {
        let r = v(&[program(Some(&[]))]);
        assert_eq!(get(&r, "unix"), "deny");
        assert_eq!(get(&r, "exec"), "allow");
    }

    #[test]
    fn general_filter_allows_network_but_not_can_or_ptrace() {
        let r = v(&[program(None)]);
        assert_eq!(get(&r, "inet"), "allow");
        assert_eq!(get(&r, "can"), "deny");
        assert_eq!(get(&r, "ptrace"), "deny");
        assert_eq!(get(&r, "exec"), "allow");
    }

    #[test]
    fn netlink_and_can_families_and_ioctl_filter() {
        let r = v(&[program_with(Some(&[libc::AF_UNIX as u32, libc::AF_NETLINK as u32]), &[0x0706])]);
        assert_eq!((get(&r, "netlink").as_str(), get(&r, "inet").as_str()), ("allow", "deny"));
        let r = v(&[program(Some(&[libc::AF_CAN as u32]))]);
        assert_eq!(get(&r, "can"), "allow");
    }

    #[test]
    fn no_filter_allows_everything_and_a_bad_program_is_unknown() {
        assert!(v(&[]).iter().all(|(_, a)| *a == "allow"));
        assert!(report(&[]).starts_with("filters=0\n"));
        let junk = vec![sock_filter { code: 0x7777, jt: 0, jf: 0, k: 0 }];
        assert_eq!(get(&v(&[junk]), "inet"), "unknown");
        // Hostile or damaged: empty, a jump past the end, a load past the data, a loop of jumps.
        let d = data(1, ARCH, 0);
        assert_eq!(run(&[], &d), None);
        assert_eq!(run(&[sock_filter { code: 0x05, jt: 0, jf: 0, k: u32::MAX }], &d), None);
        assert_eq!(run(&[sock_filter { code: 0x20, jt: 0, jf: 0, k: 62 }], &d), None);
        assert_eq!(run(&[sock_filter { code: 0x20, jt: 0, jf: 0, k: u32::MAX }], &d), None);
        assert_eq!(run(&[sock_filter { code: 0x05, jt: 0, jf: 0, k: 0 }; 4], &d), None);
    }

    #[test]
    fn another_architecture_is_denied() {
        let f = program(Some(&[libc::AF_UNIX as u32]));
        assert_eq!(run(&f, &data(libc::SYS_socket, 0x4000_0028, libc::AF_UNIX as u64)), Some(0x0005_0001));
    }

    /// The real thing: a child installs a filter, this reads it back through ptrace and sees inet denied.
    #[test]
    fn reads_a_live_childs_filter() {
        // SAFETY: fork in a test; the child only calls prctl and pause, then is killed.
        unsafe {
            let pid = libc::fork();
            if pid == 0 {
                let f = program(Some(&[libc::AF_UNIX as u32]));
                let prog = libc::sock_fprog { len: f.len() as u16, filter: f.as_ptr().cast_mut() };
                libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);
                libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &prog as *const _);
                loop {
                    libc::pause();
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(300));
            let got = filters_of(pid);
            libc::kill(pid, libc::SIGKILL);
            libc::waitpid(pid, std::ptr::null_mut(), 0);
            match got {
                // A container without ptrace says so; the interpreter tests above carry the logic.
                Err(e) => eprintln!("skipped: ptrace refused: {e}"),
                Ok(f) => {
                    assert_eq!(f.len(), 1);
                    let r = v(&f);
                    assert_eq!((get(&r, "unix").as_str(), get(&r, "inet").as_str()), ("allow", "deny"));
                }
            }
        }
    }
}
