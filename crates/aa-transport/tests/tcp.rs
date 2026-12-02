// SPDX-License-Identifier: GPL-3.0-or-later
//! TcpLink over loopback (R122): the same read-timeout semantics as UsbLink.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use aa_transport::error::TransportError;
use aa_transport::tcp::TcpLink;
use aa_transport::usb::Link;

/// A connected TcpLink (the head unit's side) and the phone's end of the socket.
fn pair() -> (TcpLink, TcpStream, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let phone = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (stream, _) = listener.accept().unwrap();
    let preempt = Arc::new(AtomicBool::new(false));
    (TcpLink::new(stream, preempt.clone()).unwrap(), phone, preempt)
}

/// Reads until `want` bytes arrived, skipping idle ticks; two writes may arrive as one read.
fn read_n(link: &mut impl Link, want: usize) -> Vec<u8> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut got = Vec::new();
    while got.len() < want && Instant::now() < deadline {
        match link.read() {
            Ok(bytes) => got.extend(bytes),
            Err(TransportError::TimedOut) => {}
            Err(e) => panic!("read failed: {e}"),
        }
    }
    got
}

#[test]
fn read_returns_what_arrived() {
    let (mut link, mut phone, _) = pair();
    phone.write_all(b"hello").unwrap();
    phone.write_all(b" world").unwrap();
    assert_eq!(read_n(&mut link, 11), b"hello world");
}

#[test]
fn idle_read_is_timed_out_within_50ms() {
    let (mut link, _phone, _) = pair();
    let start = Instant::now();
    assert!(matches!(link.read(), Err(TransportError::TimedOut)));
    assert!(start.elapsed() < Duration::from_millis(50), "took {:?}", start.elapsed());
}

#[test]
fn peer_close_is_disconnected() {
    let (mut link, phone, _) = pair();
    drop(phone);
    assert!(matches!(link.read(), Err(TransportError::Disconnected)));
}

#[test]
fn write_reaches_peer() {
    let (mut link, mut phone, _) = pair();
    link.write(b"frame").unwrap();
    let mut buf = [0u8; 5];
    phone.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"frame");
}

#[test]
fn write_to_a_stalled_peer_times_out_in_2s() {
    let (mut link, _phone, _) = pair();
    let chunk = vec![0u8; 1 << 20];
    let give_up = Instant::now() + Duration::from_secs(30);
    loop {
        assert!(Instant::now() < give_up, "writes to a peer that never reads kept succeeding");
        let start = Instant::now();
        match link.write(&chunk) {
            Ok(()) => continue,
            Err(TransportError::TimedOut) => {
                let took = start.elapsed();
                assert!(took >= Duration::from_millis(1500) && took < Duration::from_secs(4), "took {took:?}");
                return;
            }
            Err(e) => panic!("expected TimedOut, got {e}"),
        }
    }
}

#[test]
fn preempt_flag_ends_read() {
    let (mut link, mut phone, preempt) = pair();
    phone.write_all(b"pending").unwrap();
    preempt.store(true, Ordering::Relaxed);
    assert!(matches!(link.read(), Err(TransportError::Preempted)));
    assert_eq!(TransportError::Preempted.to_string(), "a phone on the cable takes over");
}

#[test]
fn nodelay_and_keepalive_options_set() {
    use rustix::net::sockopt;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let _phone = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (stream, _) = listener.accept().unwrap();
    let probe = stream.try_clone().unwrap();
    let _link = TcpLink::new(stream, Arc::new(AtomicBool::new(false))).unwrap();
    assert!(sockopt::tcp_nodelay(&probe).unwrap());
    assert!(sockopt::socket_keepalive(&probe).unwrap());
    #[cfg(target_os = "linux")]
    {
        assert_eq!(sockopt::tcp_keepidle(&probe).unwrap(), Duration::from_secs(5));
        assert_eq!(sockopt::tcp_keepintvl(&probe).unwrap(), Duration::from_secs(1));
        assert_eq!(sockopt::tcp_keepcnt(&probe).unwrap(), 3);
    }
}

#[test]
fn boxed_link_forwards() {
    let (link, mut phone, _) = pair();
    let mut boxed: Box<dyn Link> = Box::new(link);
    boxed.write(b"ping").unwrap();
    let mut buf = [0u8; 4];
    phone.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"ping");
    phone.write_all(b"pong").unwrap();
    assert_eq!(read_n(&mut boxed, 4), b"pong");
}

/// R132: a phone that vanishes with unacked data queued (pings every 1.5 s) is dropped in 5 s,
/// not after ~15 minutes of retransmits; keepalive only covers an idle socket.
#[cfg(target_os = "linux")]
#[test]
fn user_timeout_is_5s() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let _phone = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (stream, _) = listener.accept().unwrap();
    let probe = stream.try_clone().unwrap();
    let _link = TcpLink::new(stream, Arc::new(AtomicBool::new(false))).unwrap();
    assert_eq!(rustix::net::sockopt::tcp_user_timeout(&probe).unwrap(), 5000);
}
