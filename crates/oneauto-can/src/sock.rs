// SPDX-License-Identifier: GPL-3.0-or-later
//! Linux SocketCAN raw sockets through libc: an interface by name, its frames and its error frames.
//!
//! The car's buses are listen-only twice over. Root brings a car interface up with `listen-only on` (the controller
//! itself never drives the bus: no acknowledge, no error frame; oneauto-canup), and this process opens it only as a
//! [`Listener`], which has no way to send: no send method, and its descriptor is never handed out. Only an interface
//! OneAuto marked as its own sensor bus opens as a [`Talker`]. The doctest below is the proof that a `Listener` can't
//! send; it fails to compile if anyone adds a way:
//!
//! ```compile_fail
//! fn car(l: &oneauto_can::sock::Listener, f: &oneauto_can::frame::Frame) {
//!     let _ = l.send(f);
//! }
//! ```
//!
//! and the same call on a `Talker` compiles (so the test above fails for the right reason):
//!
//! ```no_run
//! fn bus(t: &oneauto_can::sock::Talker, f: &oneauto_can::frame::Frame) {
//!     let _ = t.send(f);
//! }
//! ```

use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::Duration;

use crate::frame::Frame;
use crate::proto::Role;

/// Linux's `struct can_frame` (16 bytes); libc's has private padding fields, so it is spelled out here.
#[repr(C, align(8))]
#[derive(Clone, Copy, Default)]
struct RawFrame {
    id: u32,
    len: u8,
    pad: u8,
    res0: u8,
    len8_dlc: u8,
    data: [u8; 8],
}

/// One read: a frame, an error frame (its class bits and the controller's detail byte), or nothing within the timeout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Rx {
    Frame(Frame),
    Error { class: u32, ctrl: u8 },
    Idle,
}

fn setopt<T>(fd: &OwnedFd, level: libc::c_int, name: libc::c_int, v: &T) -> io::Result<()> {
    // SAFETY: `v` is a live value of the size passed; the fd is ours.
    let r = unsafe { libc::setsockopt(fd.as_raw_fd(), level, name, (v as *const T).cast(), std::mem::size_of::<T>() as libc::socklen_t) };
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn open_raw(name: &str, timeout: Duration) -> io::Result<OwnedFd> {
    if !crate::frame::iface_ok(name) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not an interface name"));
    }
    let c = CString::new(name)?;
    // SAFETY: a NUL-terminated name.
    let index = unsafe { libc::if_nametoindex(c.as_ptr()) };
    if index == 0 {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no such interface"));
    }
    // SAFETY: plain socket(2); the result is checked before it is owned.
    let fd = unsafe { libc::socket(libc::AF_CAN, libc::SOCK_RAW | libc::SOCK_CLOEXEC, libc::CAN_RAW) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a fresh descriptor, owned from here on.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // Every error class, for the counters and the bus-off state.
    setopt(&fd, libc::SOL_CAN_RAW, libc::CAN_RAW_ERR_FILTER, &libc::CAN_ERR_MASK)?;
    let tv = libc::timeval { tv_sec: timeout.as_secs() as libc::time_t, tv_usec: timeout.subsec_micros() as libc::suseconds_t };
    setopt(&fd, libc::SOL_SOCKET, libc::SO_RCVTIMEO, &tv)?;
    // SAFETY: zeroed is a valid sockaddr_can; family and index are set below.
    let mut addr: libc::sockaddr_can = unsafe { std::mem::zeroed() };
    addr.can_family = libc::AF_CAN as libc::sa_family_t;
    addr.can_ifindex = index as libc::c_int;
    // SAFETY: a sockaddr_can of its own size.
    let r = unsafe { libc::bind(fd.as_raw_fd(), (&addr as *const libc::sockaddr_can).cast(), std::mem::size_of::<libc::sockaddr_can>() as libc::socklen_t) };
    if r < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

fn recv(fd: &OwnedFd) -> io::Result<Rx> {
    let mut f = RawFrame::default();
    let size = std::mem::size_of::<RawFrame>();
    // SAFETY: reads at most `size` bytes into a RawFrame of that size.
    let n = unsafe { libc::read(fd.as_raw_fd(), (&mut f as *mut RawFrame).cast(), size) };
    if n < 0 {
        let e = io::Error::last_os_error();
        return match e.kind() {
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted => Ok(Rx::Idle),
            _ => Err(e),
        };
    }
    // A CAN FD frame (72 bytes) can't arrive on a socket that never asked for them; anything short is skipped.
    if n as usize != size {
        return Ok(Rx::Idle);
    }
    if f.id & libc::CAN_ERR_FLAG != 0 {
        return Ok(Rx::Error { class: f.id & libc::CAN_ERR_MASK, ctrl: f.data[1] });
    }
    let ext = f.id & libc::CAN_EFF_FLAG != 0;
    let id = if ext { f.id & libc::CAN_EFF_MASK } else { f.id & libc::CAN_SFF_MASK };
    let len = usize::from(f.len.min(8));
    let Some(mut fr) = Frame::new(id, ext, &f.data[..len]) else { return Ok(Rx::Idle) };
    fr.rtr = f.id & libc::CAN_RTR_FLAG != 0;
    Ok(Rx::Frame(fr))
}

/// A car interface: read only. It has no send, and its descriptor stays private.
pub struct Listener {
    fd: OwnedFd,
}

impl Listener {
    pub fn recv(&self) -> io::Result<Rx> {
        recv(&self.fd)
    }
}

/// OneAuto's own sensor bus: read and write.
pub struct Talker {
    fd: OwnedFd,
}

impl Talker {
    pub fn recv(&self) -> io::Result<Rx> {
        recv(&self.fd)
    }

    pub fn send(&self, f: &Frame) -> io::Result<()> {
        let mut raw = RawFrame { id: f.id | if f.ext { libc::CAN_EFF_FLAG } else { 0 }, len: f.len.min(8), ..Default::default() };
        raw.data = f.data;
        let size = std::mem::size_of::<RawFrame>();
        // SAFETY: writes one RawFrame of its own size.
        let n = unsafe { libc::write(self.fd.as_raw_fd(), (&raw as *const RawFrame).cast(), size) };
        if n < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }
}

/// An interface opened for its role: the car's as a `Listener`, the sensor bus's as a `Talker`.
pub enum Port {
    Car(Listener),
    Bus(Talker),
}

impl Port {
    pub fn recv(&self) -> io::Result<Rx> {
        match self {
            Port::Car(l) => l.recv(),
            Port::Bus(t) => t.recv(),
        }
    }
}

/// Opens `name` for `role`; each read waits at most `timeout`.
pub fn open(name: &str, role: Role, timeout: Duration) -> io::Result<Port> {
    let fd = open_raw(name, timeout)?;
    Ok(match role {
        Role::Car => Port::Car(Listener { fd }),
        Role::Bus => Port::Bus(Talker { fd }),
    })
}

/// The kernel's counters for an interface (`/sys/class/net/<name>`): up (IFF_UP), received frames, receive and send
/// errors. `None`: no such interface.
pub fn sysfs(name: &str) -> Option<(bool, u64, u64, u64)> {
    let base = format!("/sys/class/net/{name}");
    let read = |f: &str| std::fs::read_to_string(format!("{base}/{f}")).ok().map(|s| s.trim().to_string());
    let flags = read("flags")?;
    let up = u32::from_str_radix(flags.trim_start_matches("0x"), 16).is_ok_and(|f| f & 1 != 0);
    let n = |f: &str| read(&format!("statistics/{f}")).and_then(|s| s.parse().ok()).unwrap_or(0);
    Some((up, n("rx_packets"), n("rx_errors"), n("tx_errors")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_car_interface_opens_as_a_listener_and_a_missing_one_says_so() {
        // On a machine with a vcan0 (`ip link add vcan0 type vcan && ip link set vcan0 up`), the round trip; without
        // one, only the refusal.
        match open("can97", Role::Car, Duration::from_millis(10)) {
            Err(e) => assert_eq!(e.kind(), io::ErrorKind::NotFound),
            Ok(_) => panic!("opened an interface that isn't there"),
        }
        assert!(open("../etc", Role::Car, Duration::from_millis(10)).is_err());
        let (Ok(Port::Car(car)), Ok(Port::Bus(bus))) = (open("vcan0", Role::Car, Duration::from_millis(200)), open("vcan0", Role::Bus, Duration::from_millis(200))) else {
            eprintln!("no vcan0 here: the SocketCAN round trip is skipped");
            return;
        };
        let f = Frame::std(0x123, &[1, 2, 3]);
        bus.send(&f).unwrap();
        let got = (0..10).find_map(|_| match car.recv() {
            Ok(Rx::Frame(g)) => Some(g),
            _ => None,
        });
        assert_eq!(got, Some(f));
    }
}
