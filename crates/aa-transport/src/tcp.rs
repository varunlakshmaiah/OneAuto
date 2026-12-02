// SPDX-License-Identifier: GPL-3.0-or-later
//! TCP link to a phone running wireless Android Auto (port 5277, R122). The session sees the same
//! `Link` as over USB: a 10 ms idle read is `TimedOut`, a closed socket is `Disconnected`.

use std::io::{self, ErrorKind, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rustix::net::sockopt;

use crate::error::TransportError;
use crate::usb::{Link, READ_SIZE, READ_TIMEOUT, WRITE_TIMEOUT};

/// A phone that walks out of Wi-Fi range is noticed within about 8 s (5 s idle, then 3 probes 1 s apart).
const KEEPALIVE_IDLE: Duration = Duration::from_secs(5);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(1);
const KEEPALIVE_PROBES: u32 = 3;
/// Keepalive never fires while data is unacked (the session pings every 1.5 s); this drops a
/// vanished phone 5 s after its last ACK instead of after ~15 minutes of retransmits (R132).
#[cfg(target_os = "linux")]
const USER_TIMEOUT_MS: u32 = 5000;

pub struct TcpLink {
    name: String,
    stream: TcpStream,
    /// Set when a phone appears on the cable: wired takes over (R123).
    preempt: Arc<AtomicBool>,
}

impl TcpLink {
    pub fn new(stream: TcpStream, preempt: Arc<AtomicBool>) -> io::Result<Self> {
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(READ_TIMEOUT))?;
        sockopt::set_socket_keepalive(&stream, true)?;
        sockopt::set_tcp_keepidle(&stream, KEEPALIVE_IDLE)?;
        sockopt::set_tcp_keepintvl(&stream, KEEPALIVE_INTERVAL)?;
        sockopt::set_tcp_keepcnt(&stream, KEEPALIVE_PROBES)?;
        #[cfg(target_os = "linux")]
        sockopt::set_tcp_user_timeout(&stream, USER_TIMEOUT_MS)?;
        let name = stream.peer_addr().map_or_else(|_| "tcp peer".into(), |a| a.to_string());
        Ok(Self { name, stream, preempt })
    }
}

/// A socket timeout (`SO_RCVTIMEO`/`SO_SNDTIMEO`) surfaces as `WouldBlock` on Unix and is an idle
/// tick; `TimedOut` is ETIMEDOUT, a dead peer found by `TCP_USER_TIMEOUT` or keepalive (R132).
fn tcp_error(err: &io::Error, peer: &str) -> TransportError {
    match err.kind() {
        ErrorKind::WouldBlock => TransportError::TimedOut,
        ErrorKind::TimedOut | ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::BrokenPipe | ErrorKind::NotConnected | ErrorKind::UnexpectedEof => {
            TransportError::Disconnected
        }
        _ => TransportError::Usb(format!("{peer}: {err}")),
    }
}

impl Link for TcpLink {
    fn read(&mut self) -> Result<Vec<u8>, TransportError> {
        if self.preempt.load(Ordering::Relaxed) {
            return Err(TransportError::Preempted);
        }
        let mut buf = vec![0u8; READ_SIZE];
        let n = loop {
            match self.stream.read(&mut buf) {
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                r => break r.map_err(|e| tcp_error(&e, &self.name))?,
            }
        };
        if n == 0 {
            return Err(TransportError::Disconnected);
        }
        buf.truncate(n);
        Ok(buf)
    }

    /// The 2 s bounds the whole message: `SO_SNDTIMEO` alone restarts on every partial write.
    /// A timeout mid-message ends the session, so the partial frame does no harm.
    fn write(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
        let deadline = Instant::now() + WRITE_TIMEOUT;
        let mut rest = bytes;
        while !rest.is_empty() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(TransportError::TimedOut);
            }
            self.stream.set_write_timeout(Some(left)).map_err(|e| tcp_error(&e, &self.name))?;
            match self.stream.write(rest) {
                Ok(0) => return Err(TransportError::Disconnected),
                Ok(n) => rest = &rest[n..],
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(tcp_error(&e, &self.name)),
            }
        }
        Ok(())
    }

    fn wireless(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_timeout_is_idle_but_etimedout_is_a_dead_peer() {
        // SO_RCVTIMEO/SO_SNDTIMEO surface as EAGAIN; ETIMEDOUT is TCP_USER_TIMEOUT or keepalive giving up (R132).
        assert!(matches!(tcp_error(&io::Error::from(ErrorKind::WouldBlock), "p"), TransportError::TimedOut));
        assert!(matches!(tcp_error(&io::Error::from_raw_os_error(rustix::io::Errno::TIMEDOUT.raw_os_error()), "p"), TransportError::Disconnected));
    }
}
