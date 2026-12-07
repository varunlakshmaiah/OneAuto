// SPDX-License-Identifier: GPL-3.0-or-later
//! S-M6: a first system-call filter for OneAuto (and S-H2's OBD broker, which allows only its own socket families). A deny list: the calls OneAuto never makes that widen what a
//! compromised OneAuto could reach in the kernel (io_uring, bpf, perf events, userfaultfd, the key rings, ptrace and
//! cross-process memory, mounts and namespaces, module and kexec loading, swap, reboot, the kernel log), and AF_ALG
//! and AF_CAN sockets. Each returns EPERM instead of killing the process, so a use nobody foresaw fails one feature, not the head
//! unit. Tier 0, at the top of main before any thread starts (so every thread has it): one seccomp call with a
//! program of about 46 instructions, microseconds. shortcut: a deny list, not the allow list the security audit's M6 asks for
//! "later": that needs every call GStreamer, Mesa-free Slint, ALSA, BlueZ's D-Bus and nusb make, measured on the Pi.

use libc::{c_long, sock_filter, sock_fprog};

const DENIED: &[c_long] = &[
    libc::SYS_io_uring_setup,
    libc::SYS_io_uring_enter,
    libc::SYS_io_uring_register,
    libc::SYS_bpf,
    libc::SYS_perf_event_open,
    libc::SYS_userfaultfd,
    libc::SYS_keyctl,
    libc::SYS_add_key,
    libc::SYS_request_key,
    libc::SYS_ptrace,
    libc::SYS_process_vm_readv,
    libc::SYS_process_vm_writev,
    libc::SYS_mount,
    libc::SYS_umount2,
    libc::SYS_fsopen,
    libc::SYS_fsconfig,
    libc::SYS_fsmount,
    libc::SYS_fspick,
    libc::SYS_move_mount,
    libc::SYS_open_tree,
    libc::SYS_unshare,
    libc::SYS_setns,
    libc::SYS_pivot_root,
    libc::SYS_chroot,
    libc::SYS_init_module,
    libc::SYS_finit_module,
    libc::SYS_delete_module,
    libc::SYS_kexec_load,
    libc::SYS_kexec_file_load,
    libc::SYS_swapon,
    libc::SYS_swapoff,
    libc::SYS_reboot,
    libc::SYS_acct,
    libc::SYS_quotactl,
    libc::SYS_open_by_handle_at,
    libc::SYS_name_to_handle_at,
    libc::SYS_syslog,
];

#[cfg(target_arch = "aarch64")]
const ARCH: u32 = 0xC000_00B7; // AUDIT_ARCH_AARCH64
#[cfg(target_arch = "x86_64")]
const ARCH: u32 = 0xC000_003E; // AUDIT_ARCH_X86_64

const RET_ALLOW: u32 = 0x7fff_0000;
const RET_ERRNO: u32 = 0x0005_0000;
// struct seccomp_data: nr at 0, arch at 4, the first argument's low 32 bits at 16 (little-endian).
const NR: u32 = 0;
const ARCH_AT: u32 = 4;
const ARG0: u32 = 16;
/// The second argument's low 32 bits (an ioctl's request: the kernel takes it as an unsigned int).
const ARG1: u32 = 24;

fn stmt(code: u16, k: u32) -> sock_filter {
    sock_filter { code, jt: 0, jf: 0, k }
}

/// Where a test jumps: the next instruction, or one of the two returns at the end.
#[derive(Clone, Copy, PartialEq)]
enum To {
    Next,
    Eperm,
    Allow,
    /// Over this many instructions.
    Skip(u8),
}

/// The filter. Another architecture's calls (a compat one could pass the list) are all EPERM, as is each denied call.
/// Sockets: with `families`, only those (S-H2's broker: AF_UNIX and AF_BLUETOOTH, so no network); without, any
/// but AF_ALG and AF_CAN (C1: no CAN socket for OneAuto or the network helper). Everything else goes through.
pub fn program(families: Option<&[u32]>) -> Vec<sock_filter> {
    program_with(families, &[])
}

/// `program`, also refusing the ioctl requests in `ioctls` (M4, security review 0.12.0: the sensor process's
/// I2C_SLAVE_FORCE and I2C_RDWR, so it can't reach an address a kernel driver holds, the clock module's).
pub fn program_with(families: Option<&[u32]>, ioctls: &[u32]) -> Vec<sock_filter> {
    let ld = (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16;
    let ret = (libc::BPF_RET | libc::BPF_K) as u16;
    let mut tests: Vec<(sock_filter, To, To)> = Vec::new();
    let jeq = |k: u32| sock_filter { code: (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16, jt: 0, jf: 0, k };
    tests.push((stmt(ld, ARCH_AT), To::Next, To::Next));
    tests.push((jeq(ARCH), To::Next, To::Eperm));
    tests.push((stmt(ld, NR), To::Next, To::Next));
    for &nr in DENIED {
        tests.push((jeq(nr as u32), To::Eperm, To::Next));
    }
    if !ioctls.is_empty() {
        tests.push((jeq(libc::SYS_ioctl as u32), To::Next, To::Skip(1 + ioctls.len() as u8)));
        tests.push((stmt(ld, ARG1), To::Next, To::Next));
        for (k, &r) in ioctls.iter().enumerate() {
            tests.push((jeq(r), To::Eperm, if k + 1 == ioctls.len() { To::Allow } else { To::Next }));
        }
    }
    tests.push((jeq(libc::SYS_socket as u32), To::Next, To::Allow));
    tests.push((stmt(ld, ARG0), To::Next, To::Next));
    match families {
        // C1 (security review 0.12.0): AF_CAN too: only the CAN process (its own allow-list) ever opens a CAN socket.
        None => {
            tests.push((jeq(libc::AF_ALG as u32), To::Eperm, To::Next));
            tests.push((jeq(libc::AF_CAN as u32), To::Eperm, To::Allow));
        }
        // The last family's miss falls through to the EPERM right after the tests.
        Some(f) => tests.extend(f.iter().map(|&f| (jeq(f), To::Allow, To::Next))),
    }
    let (eperm, allow) = (tests.len(), tests.len() + 1);
    let mut p: Vec<sock_filter> = tests
        .iter()
        .enumerate()
        .map(|(i, &(mut f, t, e))| {
            let to = |x: To| match x {
                To::Next => 0,
                To::Skip(k) => k,
                To::Eperm => (eperm - i - 1) as u8,
                To::Allow => (allow - i - 1) as u8,
            };
            if f.code & 0x07 == libc::BPF_JMP as u16 {
                (f.jt, f.jf) = (to(t), to(e));
            }
            f
        })
        .collect();
    p.push(stmt(ret, RET_ERRNO | libc::EPERM as u32));
    p.push(stmt(ret, RET_ALLOW));
    p
}

fn load(p: &[sock_filter]) -> std::io::Result<()> {
    let prog = sock_fprog { len: p.len() as u16, filter: p.as_ptr().cast_mut() };
    // SAFETY: prctl with these arguments only reads `prog`, which outlives the call; NO_NEW_PRIVS (the launchers'
    // setpriv --nnp has set it already) is what lets an unprivileged process install a filter.
    unsafe {
        if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
            || libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &prog as *const sock_fprog) != 0
        {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

/// OneAuto's filter on this thread, and the threads it starts from now on.
pub fn install() -> std::io::Result<()> {
    load(&program(None))
}

/// The filter with only `families`' sockets (S-H2's broker).
pub fn install_sockets(families: &[u32]) -> std::io::Result<()> {
    load(&program(Some(families)))
}

/// `install_sockets`, also refusing the ioctl requests in `ioctls`.
pub fn install_sockets_no_ioctls(families: &[u32], ioctls: &[u32]) -> std::io::Result<()> {
    load(&program_with(Some(families), ioctls))
}

/// A second filter, stacked on one of the above (the kernel runs both): each of `calls` EPERM, another architecture's
/// calls too, the rest allowed. For a helper that parses untrusted files or streams (the map reader, the Bluetooth
/// decoder).
pub fn deny_program(calls: &[c_long]) -> Vec<sock_filter> {
    let ld = |k| stmt((libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16, k);
    let ret = |k| stmt((libc::BPF_RET | libc::BPF_K) as u16, k);
    let jeq = |k: u32, jt: u8, jf: u8| sock_filter { code: (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16, jt, jf, k };
    let n = calls.len() as u8;
    // Each denied call jumps to the EPERM after the list; the last miss falls through to the allow.
    let mut p = vec![ld(ARCH_AT), jeq(ARCH, 0, n + 2), ld(NR)];
    p.extend(calls.iter().enumerate().map(|(i, &c)| jeq(c as u32, n - i as u8, 0)));
    p.push(ret(RET_ALLOW));
    p.push(ret(RET_ERRNO | libc::EPERM as u32));
    p
}

/// `deny_program(calls)` on this thread and the threads it starts from now on.
pub fn install_denied(calls: &[c_long]) -> std::io::Result<()> {
    load(&deny_program(calls))
}

/// What a parsing or decoding helper never does once its socket is bound: no exec, no file made, removed, renamed or
/// changed, no socket bound, listening or connected. aarch64 has only the `*at` forms (and renameat2).
pub const NO_EXEC_NO_FILES: &[c_long] = &[
    libc::SYS_execve,
    libc::SYS_execveat,
    libc::SYS_unlinkat,
    libc::SYS_renameat2,
    libc::SYS_mkdirat,
    libc::SYS_mknodat,
    libc::SYS_symlinkat,
    libc::SYS_linkat,
    libc::SYS_fchmod,
    libc::SYS_fchmodat,
    libc::SYS_fchown,
    libc::SYS_fchownat,
    libc::SYS_truncate,
    libc::SYS_ftruncate,
    libc::SYS_bind,
    libc::SYS_listen,
    libc::SYS_connect,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_unlink,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_rename,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_renameat,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_mkdir,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_rmdir,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_mknod,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_symlink,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_link,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_chmod,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_chown,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_lchown,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_creat,
];

#[cfg(test)]
mod zbus_tests {
    use super::*;

    /// The OBD broker's filter (AF_UNIX and AF_BLUETOOTH sockets, DENIED otherwise) against what zbus's blocking client makes
    /// to reach the system bus: socket(AF_UNIX), connect, getsockopt, sendmsg and recvmsg with descriptors, eventfd and epoll
    /// for its executor, clone for its thread, futex. None is denied; the filter's socket test names only its two families,
    /// so the broker needs no change for D-Bus.
    #[test]
    fn the_brokers_filter_lets_zbus_reach_the_system_bus() {
        for c in [libc::SYS_socket, libc::SYS_connect, libc::SYS_getsockopt, libc::SYS_setsockopt, libc::SYS_sendmsg, libc::SYS_recvmsg, libc::SYS_eventfd2, libc::SYS_epoll_create1, libc::SYS_epoll_ctl, libc::SYS_clone, libc::SYS_futex, libc::SYS_getuid, libc::SYS_fcntl, libc::SYS_read, libc::SYS_write] {
            assert!(!DENIED.contains(&c), "{c} is denied");
        }
        let p = program(Some(&[libc::AF_UNIX as u32, libc::AF_BLUETOOTH as u32]));
        assert!(p.iter().any(|i| i.k == libc::AF_UNIX as u32) && p.iter().any(|i| i.k == libc::AF_BLUETOOTH as u32));
        assert!(!p.iter().any(|i| i.k == libc::AF_INET as u32 || i.k == libc::AF_INET6 as u32));
    }
}
