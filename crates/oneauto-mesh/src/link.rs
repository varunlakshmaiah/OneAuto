// SPDX-License-Identifier: GPL-3.0-or-later
//! The byte stream to the board: the serial port, or the simulator.

use std::io;
use std::time::Duration;

pub trait Link: Send {
    fn send(&mut self, bytes: &[u8]) -> io::Result<()>;
    /// Reads what has arrived, waiting up to `timeout` for the first byte; `Ok(0)` is nothing yet, a closed port an error.
    fn recv(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize>;
}

/// A USB serial port's name as the process opens it: ttyUSB or ttyACM and a number (CP210x and CH340 boards appear as
/// ttyUSB, native-USB CDC boards such as nRF52 and ESP32-S3 ones as ttyACM).
pub fn port_ok(p: &str) -> bool {
    ["ttyUSB", "ttyACM"].iter().any(|pre| p.strip_prefix(pre).is_some_and(|d| !d.is_empty() && d.len() <= 3 && d.bytes().all(|b| b.is_ascii_digit())))
}

#[cfg(target_os = "linux")]
pub mod serial {
    use super::*;
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use rustix::fs::{Mode, OFlags};
    use rustix::io::Errno;
    use rustix::termios::{ControlModes, OptionalActions, QueueSelector, tcflush, tcgetattr, tcsetattr};
    use std::os::fd::OwnedFd;
    use std::path::Path;
    use std::time::Instant;

    /// Meshtastic boards talk 115200 8N1 on their USB serial.
    pub const BAUD: u32 = 115_200;

    pub struct Serial(OwnedFd);

    pub fn open(path: &Path) -> io::Result<Serial> {
        let fd = rustix::fs::open(path, OFlags::RDWR | OFlags::NOCTTY | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty())?;
        let mut t = tcgetattr(&fd)?;
        t.make_raw();
        t.control_modes |= ControlModes::CLOCAL | ControlModes::CREAD;
        t.set_speed(BAUD)?;
        tcsetattr(&fd, OptionalActions::Now, &t)?;
        tcflush(&fd, QueueSelector::IOFlush)?;
        Ok(Serial(fd))
    }

    fn wait(fd: &OwnedFd, flags: PollFlags, timeout: Duration) -> io::Result<bool> {
        let ts = Timespec::try_from(timeout).unwrap_or(Timespec { tv_sec: 1, tv_nsec: 0 });
        let mut fds = [PollFd::new(fd, flags)];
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

    impl Link for Serial {
        fn send(&mut self, mut bytes: &[u8]) -> io::Result<()> {
            let end = Instant::now() + Duration::from_secs(2);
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
                Ok(0) => Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => Ok(n),
                Err(Errno::AGAIN | Errno::INTR) => Ok(0),
                Err(e) => Err(e.into()),
            }
        }
    }
}
