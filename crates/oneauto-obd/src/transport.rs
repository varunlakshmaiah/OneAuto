// SPDX-License-Identifier: GPL-3.0-or-later
//! The broker's adapters (S-H2): a USB serial ELM327 (FTDI, CH340 and CP210x chips appear as /dev/ttyUSB*, CDC-ACM ones
//! as /dev/ttyACM*), which mdev gives to the obd group alone (etc/mdev.conf), and a Bluetooth one over RFCOMM, which
//! the broker connects itself so it alone holds the link. Their drivers are late modules, loaded after ui-up
//! (etc/oneauto/modules).

use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;
use std::time::{Duration, Instant};

use crate::Link;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{Mode, OFlags};
use rustix::io::Errno;
use rustix::termios::{ControlModes, OptionalActions, QueueSelector, tcflush, tcgetattr, tcsetattr};

/// A command is a few bytes: a write that cannot go out in this long means the adapter is stuck.
const WRITE_TIMEOUT: Duration = Duration::from_secs(1);

/// Opens `path` raw at `baud` 8N1, ignoring the modem lines (a CH340 has no carrier detect).
pub fn open(path: &Path, baud: u32) -> io::Result<FdLink> {
    let fd = rustix::fs::open(path, OFlags::RDWR | OFlags::NOCTTY | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty())?;
    let mut t = tcgetattr(&fd)?;
    t.make_raw();
    t.control_modes |= ControlModes::CLOCAL | ControlModes::CREAD;
    t.set_speed(baud)?;
    tcsetattr(&fd, OptionalActions::Now, &t)?;
    tcflush(&fd, QueueSelector::IOFlush)?; // what the adapter said before we opened it is not an answer
    Ok(FdLink(fd))
}

/// A non-blocking stream fd as an ELM327 link.
pub struct FdLink(OwnedFd);

impl FdLink {
    /// A connected socket, such as BlueZ's RFCOMM one, made non-blocking.
    pub fn new(fd: OwnedFd) -> io::Result<Self> {
        let flags = rustix::fs::fcntl_getfl(&fd)?;
        rustix::fs::fcntl_setfl(&fd, flags | OFlags::NONBLOCK)?;
        Ok(FdLink(fd))
    }
}

/// Waits up to `timeout` for `flags`; false if the time ran out. Hang-up or an error with nothing to read is an error.
fn wait(fd: impl AsFd, flags: PollFlags, timeout: Duration) -> io::Result<bool> {
    let ts = Timespec::try_from(timeout).unwrap_or(Timespec { tv_sec: 1, tv_nsec: 0 });
    let mut fds = [PollFd::new(&fd, flags)];
    match poll(&mut fds, Some(&ts)) {
        Ok(0) | Err(Errno::INTR) => return Ok(false),
        Ok(_) => {}
        Err(e) => return Err(e.into()),
    }
    let got = fds[0].revents();
    if !got.intersects(flags) && got.intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL) {
        return Err(io::ErrorKind::BrokenPipe.into());
    }
    Ok(true)
}

impl Link for FdLink {
    fn send(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        let end = Instant::now() + WRITE_TIMEOUT;
        while !bytes.is_empty() {
            match rustix::io::write(&self.0, bytes) {
                Ok(n) => bytes = &bytes[n..],
                Err(Errno::AGAIN | Errno::INTR) => {
                    if !wait(&self.0, PollFlags::OUT, end.saturating_duration_since(Instant::now()))? {
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    fn recv(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        if !wait(&self.0, PollFlags::IN, timeout)? {
            return Ok(0);
        }
        match rustix::io::read(&self.0, buf) {
            Ok(0) => Err(io::ErrorKind::UnexpectedEof.into()), // unplugged, or the link closed
            Ok(n) => Ok(n),
            Err(Errno::AGAIN | Errno::INTR) => Ok(0),
            Err(e) => Err(e.into()),
        }
    }
}

/// struct sockaddr_rc (bluetooth/rfcomm.h): family, the address in little-endian byte order, the channel.
#[repr(C)]
struct SockaddrRc {
    family: libc::sa_family_t,
    bdaddr: [u8; 6],
    channel: u8,
}

/// The Bluetooth adapter at `address` (AA:BB:CC:DD:EE:FF), over RFCOMM: channel 1, then 2 and 3 (an ELM327's Serial
/// Port is channel 1 on every clone seen; the others in case), each within `timeout`. Bonded: the kernel's link key.
pub fn rfcomm(address: &str, timeout: Duration) -> io::Result<FdLink> {
    let mut bdaddr = [0u8; 6];
    let parts: Vec<&str> = address.split(':').collect();
    if parts.len() != 6 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    for (i, p) in parts.iter().enumerate() {
        bdaddr[5 - i] = u8::from_str_radix(p, 16).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    }
    let mut last = io::Error::from(io::ErrorKind::NotFound);
    for channel in 1..=3u8 {
        // SAFETY: a plain socket; the fd is owned at once.
        let raw = unsafe { libc::socket(libc::AF_BLUETOOTH, libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK, 3) }; // BTPROTO_RFCOMM
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a new fd nobody else owns.
        let fd = unsafe { <OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(raw) };
        let sa = SockaddrRc { family: libc::AF_BLUETOOTH as libc::sa_family_t, bdaddr, channel };
        // SAFETY: `sa` is a valid sockaddr_rc for the call's length.
        let r = unsafe { libc::connect(raw, (&sa as *const SockaddrRc).cast(), std::mem::size_of::<SockaddrRc>() as libc::socklen_t) };
        if r == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EINPROGRESS) {
            if wait(&fd, PollFlags::OUT, timeout)? {
                match rustix::net::sockopt::socket_error(&fd) {
                    Ok(Ok(())) => return Ok(FdLink(fd)),
                    Ok(Err(e)) => last = e.into(),
                    Err(e) => last = e.into(),
                }
                continue;
            }
            last = io::ErrorKind::TimedOut.into();
            continue;
        }
        last = io::Error::last_os_error();
    }
    Err(last)
}
