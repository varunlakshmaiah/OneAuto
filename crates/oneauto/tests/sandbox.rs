// SPDX-License-Identifier: GPL-3.0-or-later
//! S-M6: the system-call filter, in a child process of its own (the test binary run again, for one test), since a
//! filter can't be taken off once on.
#![cfg(target_os = "linux")]

use std::process::Command;

/// Runs only as the child: the filter on, then the calls it denies fail with EPERM and the rest still work.
#[test]
fn child_with_the_filter() {
    if std::env::var_os("ONEAUTO_SANDBOX_CHILD").is_none() {
        return;
    }
    oneauto::sandbox::install().expect("the filter installs");
    let errno = || std::io::Error::last_os_error().raw_os_error();
    // SAFETY: plain system calls with valid (or null) arguments; each only reports an error here.
    unsafe {
        assert_eq!((libc::syscall(libc::SYS_unshare, 0), errno()), (-1, Some(libc::EPERM)), "unshare");
        assert_eq!((libc::chroot(c"/".as_ptr()), errno()), (-1, Some(libc::EPERM)), "chroot");
        assert_eq!((libc::syscall(libc::SYS_io_uring_setup, 1, std::ptr::null_mut::<u8>()), errno()), (-1, Some(libc::EPERM)), "io_uring_setup");
        assert_eq!((libc::syscall(libc::SYS_bpf, 0, std::ptr::null_mut::<u8>(), 0), errno()), (-1, Some(libc::EPERM)), "bpf");
        assert_eq!((libc::syscall(libc::SYS_keyctl, 0, 0), errno()), (-1, Some(libc::EPERM)), "keyctl");
        assert_eq!((libc::socket(libc::AF_ALG, libc::SOCK_SEQPACKET, 0), errno()), (-1, Some(libc::EPERM)), "AF_ALG");
        // C1 (security review 0.12.0): OneAuto (and the network helper, the same list) never opens a CAN socket.
        assert_eq!((libc::socket(libc::AF_CAN, libc::SOCK_RAW, libc::CAN_RAW), errno()), (-1, Some(libc::EPERM)), "AF_CAN");
        let s = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0);
        assert!(s >= 0, "AF_UNIX still works: {:?}", errno());
        libc::close(s);
        assert!(libc::getpid() > 0);
    }
    let t = std::thread::spawn(|| unsafe { libc::syscall(libc::SYS_unshare, 0) }).join().unwrap();
    assert_eq!(t, -1, "a thread started after it has the filter too");
    std::fs::write(std::env::temp_dir().join(format!("oneauto-sandbox-{}", std::process::id())), b"files still work").unwrap();
}

#[test]
fn the_filter_denies_its_list_and_allows_the_rest() {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_with_the_filter", "--test-threads=1", "--nocapture"])
        .env("ONEAUTO_SANDBOX_CHILD", "1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && text.contains("1 passed"), "{text}");
}

#[test]
fn the_program_fits_and_ends_in_a_return() {
    for p in [oneauto::sandbox::program(None), oneauto::sandbox::program(Some(&[libc::AF_UNIX as u32, libc::AF_BLUETOOTH as u32]))] {
        assert!(p.len() < 64, "{} instructions", p.len());
        assert_eq!(p.last().unwrap().code as u32, libc::BPF_RET | libc::BPF_K);
        // Every jump lands inside the program.
        for (i, f) in p.iter().enumerate() {
            if f.code as u32 & 0x07 == libc::BPF_JMP {
                assert!(i + 1 + (f.jt.max(f.jf) as usize) < p.len(), "instruction {i} jumps out");
            }
        }
    }
}

/// S-H2: the OBD broker's filter: its own socket families only (no network), the rest as OneAuto's.
#[test]
fn child_with_the_brokers_filter() {
    if std::env::var_os("ONEAUTO_SANDBOX_BROKER").is_none() {
        return;
    }
    oneauto::sandbox::install_sockets(&[libc::AF_UNIX as u32, libc::AF_BLUETOOTH as u32]).expect("the filter installs");
    let errno = || std::io::Error::last_os_error().raw_os_error();
    // SAFETY: plain system calls; each only reports an error here.
    unsafe {
        for f in [libc::AF_INET, libc::AF_INET6, libc::AF_NETLINK, libc::AF_PACKET, libc::AF_ALG] {
            assert_eq!((libc::socket(f, libc::SOCK_DGRAM, 0), errno()), (-1, Some(libc::EPERM)), "family {f}");
        }
        let s = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0);
        assert!(s >= 0, "AF_UNIX: {:?}", errno());
        libc::close(s);
        assert_eq!((libc::syscall(libc::SYS_unshare, 0), errno()), (-1, Some(libc::EPERM)));
    }
    // The map reader's and the Bluetooth decoder's second filter, stacked: no file made or changed, no exec, no
    // connect; reading, threads and an open socket's traffic still work.
    oneauto::sandbox::install_denied(oneauto::sandbox::NO_EXEC_NO_FILES).expect("the second filter installs");
    let dir = std::env::temp_dir().join(format!("oneauto-deny-{}", std::process::id()));
    assert_eq!(std::fs::create_dir(&dir).unwrap_err().raw_os_error(), Some(libc::EPERM), "mkdir");
    assert_eq!(Command::new("/bin/true").status().unwrap_err().raw_os_error(), Some(libc::EPERM), "exec");
    assert_eq!(std::os::unix::net::UnixStream::connect("/nonexistent").unwrap_err().raw_os_error(), Some(libc::EPERM), "connect");
    let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
    std::thread::spawn(move || std::io::Write::write_all(&mut &a, b"ok")).join().unwrap().unwrap();
    let mut got = [0u8; 2];
    std::io::Read::read_exact(&mut &b, &mut got).unwrap();
    assert!(std::fs::read("/proc/self/status").is_ok());
}

#[test]
fn the_brokers_filter_keeps_it_off_the_network() {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_with_the_brokers_filter", "--test-threads=1", "--nocapture"])
        .env("ONEAUTO_SANDBOX_BROKER", "1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && text.contains("1 passed"), "{text}");
}

/// M4 (security review 0.12.0): the sensor process's filter: I2C_SLAVE_FORCE and I2C_RDWR refused (whatever the
/// request's high bits: the kernel takes 32), I2C_SLAVE still the kernel's to answer.
#[test]
fn child_with_the_sensors_filter() {
    if std::env::var_os("ONEAUTO_SANDBOX_SENSORS").is_none() {
        return;
    }
    oneauto::sandbox::install_sockets_no_ioctls(&[libc::AF_UNIX as u32, libc::AF_NETLINK as u32], &[0x0706, 0x0707]).expect("the filter installs");
    let errno = || std::io::Error::last_os_error().raw_os_error();
    // SAFETY: ioctl on an invalid descriptor only reports an error.
    unsafe {
        assert_eq!((libc::ioctl(-1, 0x0706, 0x68), errno()), (-1, Some(libc::EPERM)), "I2C_SLAVE_FORCE");
        assert_eq!((libc::ioctl(-1, 0x0707, 0), errno()), (-1, Some(libc::EPERM)), "I2C_RDWR");
        assert_eq!((libc::syscall(libc::SYS_ioctl, -1, 0x1_0000_0706u64, 0x68), errno()), (-1, Some(libc::EPERM)), "high bits");
        assert_eq!((libc::ioctl(-1, 0x0703, 0x68), errno()), (-1, Some(libc::EBADF)), "I2C_SLAVE: the kernel's answer");
        let s = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0);
        assert!(s >= 0, "AF_UNIX: {:?}", errno());
        libc::close(s);
    }
}

#[test]
fn the_sensors_filter_refuses_forced_i2c() {
    let p = oneauto::sandbox::program_with(Some(&[libc::AF_UNIX as u32, libc::AF_NETLINK as u32]), &[0x0706, 0x0707]);
    assert!(p.len() < 64, "{} instructions", p.len());
    for (i, f) in p.iter().enumerate() {
        if f.code as u32 & 0x07 == libc::BPF_JMP {
            assert!(i + 1 + (f.jt.max(f.jf) as usize) < p.len(), "instruction {i} jumps out");
        }
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_with_the_sensors_filter", "--test-threads=1", "--nocapture"])
        .env("ONEAUTO_SANDBOX_SENSORS", "1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && text.contains("1 passed"), "{text}");
}
