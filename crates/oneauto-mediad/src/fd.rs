// SPDX-License-Identifier: GPL-3.0-or-later
//! The file's descriptor over the socket: OneAuto's `send_open` and the helper's `recv_open`, one message holding the
//! `Open` frame and the one descriptor (`SCM_RIGHTS`).

use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use rustix::fs::{FileType, Mode, OFlags, fstat};
use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer, SendAncillaryMessage, SendFlags, recvmsg, sendmsg};

use super::{Msg, bad, read_msg};

/// A regular file, opened read-only without blocking (a FIFO or device planted as a track name opens nothing) and
/// checked as one; then blocking mode again for the helper's reads.
pub fn open_regular(path: &Path) -> io::Result<OwnedFd> {
    let fd = rustix::fs::open(path, OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY, Mode::empty())?;
    if FileType::from_raw_mode(fstat(&fd)?.st_mode) != FileType::RegularFile {
        return Err(bad("not a regular file"));
    }
    rustix::fs::fcntl_setfl(&fd, OFlags::empty())?;
    Ok(fd)
}

/// OneAuto's end: `open` (an `Msg::Open`) and `file` in one message.
pub fn send_open(conn: &UnixStream, file: impl AsFd, open: &Msg) -> io::Result<()> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut anc = SendAncillaryBuffer::new(&mut space);
    let fds = [file.as_fd()];
    if !anc.push(SendAncillaryMessage::ScmRights(&fds)) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let frame = open.encode();
    let n = sendmsg(conn, &[IoSlice::new(&frame)], &mut anc, SendFlags::empty())?;
    if n == frame.len() { Ok(()) } else { Err(io::ErrorKind::WriteZero.into()) }
}

/// The helper's end: the `Open` frame (checked) and exactly one descriptor, which must be a regular file; anything
/// else is refused.
pub fn recv_open(conn: &UnixStream) -> io::Result<(Msg, OwnedFd)> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut anc = RecvAncillaryBuffer::new(&mut space);
    let mut data = [0u8; 512];
    let r = recvmsg(conn, &mut [IoSliceMut::new(&mut data)], &mut anc, RecvFlags::CMSG_CLOEXEC)?;
    let (mut fd, mut extra) = (None, false);
    for m in anc.drain() {
        if let RecvAncillaryMessage::ScmRights(fds) = m {
            for f in fds {
                if fd.is_none() { fd = Some(f) } else { extra = true }
            }
        }
    }
    let msg = read_msg(&mut &data[..r.bytes])?.ok_or_else(|| bad("no Open"))?;
    match (fd, extra, &msg) {
        (Some(fd), false, Msg::Open { .. }) if FileType::from_raw_mode(fstat(&fd)?.st_mode) == FileType::RegularFile => Ok((msg, fd)),
        _ => Err(bad("an Open frame with exactly one regular file")),
    }
}

/// Connects to the helper's socket; if none answers (not started, or died and left its socket), `start` asks root for
/// one, and the connection is tried again for a few seconds.
pub fn connect(socket: &Path, start: &dyn Fn()) -> io::Result<UnixStream> {
    if let Ok(c) = UnixStream::connect(socket) {
        return Ok(c);
    }
    start();
    let end = Instant::now() + Duration::from_secs(3);
    loop {
        std::thread::sleep(Duration::from_millis(50));
        match UnixStream::connect(socket) {
            Ok(c) => return Ok(c),
            Err(e) if Instant::now() >= end => return Err(e),
            Err(_) => {}
        }
    }
}
