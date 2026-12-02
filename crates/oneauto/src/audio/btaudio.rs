// SPDX-License-Identifier: GPL-3.0-or-later
//! M5 (security review 0.12.0): Bluetooth music's packets are decoded in the restricted `oneauto-btaudio` process, not
//! here. Per stream, OneAuto asks root to start it the first time (oneauto-power's `u`), connects to its socket and
//! sends the A2DP transport's socket with a header (oneauto_btaudio::stream::send); a thread here copies the PCM it
//! sends back into the stream's feed as whole samples (oneauto_btaudio::frames), the only thing OneAuto reads of it.
//! The process dying ends the connection: the feed ends, the stream is over, and nothing else stops.

use std::io::Read;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use aa_wireless::Decoding;
use oneauto_btaudio::Kind;
use oneauto_btmusic::Feed;
use oneauto_btmusic::caps::{AAC, Config};

/// The helper's binary: no helper, no AAC offered (SBC streams are refused too, then: they say why).
pub const BINARY: &str = "/usr/sbin/oneauto-btaudio";

/// One stream's connection to the helper, and the thread copying its PCM.
pub struct Remote {
    conn: UnixStream,
    thread: Option<JoinHandle<()>>,
}

impl Decoding for Remote {
    fn stop(mut self: Box<Self>) {
        let _ = self.conn.shutdown(std::net::Shutdown::Both);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The stream at `socket` (root asked through `request` if it isn't there yet), `transport` handed over.
pub fn decode(socket: &Path, request: &Path, transport: OwnedFd, config: Config, feed: Feed) -> Result<Box<dyn Decoding>, String> {
    // None yet, or one that died (its socket stays behind, refusing): root starts one (none while one runs), which
    // replaces the socket.
    let conn = match UnixStream::connect(socket) {
        Ok(c) => c,
        Err(_) => {
            let _ = crate::power::request(request, crate::power::Request::StartBtAudio);
            let end = Instant::now() + Duration::from_secs(3);
            loop {
                std::thread::sleep(Duration::from_millis(50));
                match UnixStream::connect(socket) {
                    Ok(c) => break c,
                    Err(e) if Instant::now() >= end => return Err(format!("no Bluetooth decoder process ({e})")),
                    Err(_) => {}
                }
            }
        }
    };
    let kind = if config.codec == AAC { Kind::Aac } else { Kind::Sbc };
    oneauto_btaudio::stream::send(&conn, &transport, kind, config.rate).map_err(|e| format!("the Bluetooth decoder process took no stream: {e}"))?;
    drop(transport); // the helper's now
    let mut r = conn.try_clone().map_err(|e| e.to_string())?;
    let copy = move || {
        let (mut buf, mut carry, mut bytes) = ([0u8; 8192], Vec::new(), 0u64);
        loop {
            match r.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    bytes += n as u64;
                    oneauto_btaudio::frames(&mut carry, &buf[..n], &mut |s| feed.push(s));
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        feed.end();
        log::info!("music: the decoder's stream ended ({} kB of PCM)", bytes / 1024);
    };
    let thread = std::thread::Builder::new().name("bt-pcm".into()).spawn(copy).map_err(|e| format!("no PCM thread: {e}"))?;
    Ok(Box::new(Remote { conn, thread: Some(thread) }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use oneauto_btmusic::caps::SBC;
    use std::os::unix::net::UnixListener;

    fn config() -> Config {
        Config { codec: SBC, rate: 44_100, channels: 2 }
    }

    /// A stand-in helper takes the stream, sends a little PCM and dies: the feed gets it, then ends; the caller goes on.
    #[test]
    fn a_dead_helper_ends_the_stream_and_nothing_else() {
        let dir = std::env::temp_dir().join(format!("oneauto-btaudio-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("sock");
        let l = UnixListener::bind(&sock).unwrap();
        let helper = std::thread::spawn(move || {
            let (c, _) = l.accept().unwrap();
            let (kind, rate, _transport) = oneauto_btaudio::stream::receive(&c).unwrap();
            assert_eq!((kind, rate), (Kind::Sbc, 44_100));
            let pcm: Vec<u8> = (0..4410i16).flat_map(|s| [s, s]).flat_map(i16::to_le_bytes).collect();
            std::io::Write::write_all(&mut &c, &pcm[..pcm.len() - 3]).unwrap(); // and a torn last frame
            // dies here: the connection drops
        });
        let (transport, _phone) = UnixStream::pair().unwrap();
        let feed = Feed::new(44_100);
        let d = decode(&sock, &dir.join("no-request"), transport.into(), config(), feed.clone()).unwrap();
        helper.join().unwrap();
        let ended = (0..200).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            feed.stats().fill_ms >= 90
        });
        assert!(ended, "the PCM before the death reached the feed: {:?}", feed.stats());
        d.stop(); // returns at once: the thread saw the end
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_helper_no_stream() {
        let dir = std::env::temp_dir().join(format!("oneauto-btaudio-none-{}", std::process::id()));
        let (transport, _phone) = UnixStream::pair().unwrap();
        let e = decode(&dir.join("sock"), &dir.join("request"), transport.into(), config(), Feed::new(44_100)).err().unwrap();
        assert!(e.contains("no Bluetooth decoder process"), "{e}");
    }

    /// A helper that died left its socket: root is asked again (`u`), and the new one's socket is used.
    #[test]
    fn a_dead_helpers_socket_asks_root_again() {
        let dir = std::env::temp_dir().join(format!("oneauto-btaudio-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (sock, fifo) = (dir.join("sock"), dir.join("request"));
        drop(UnixListener::bind(&sock).unwrap()); // dead: the file stays, connecting is refused
        rustix::fs::mkfifoat(rustix::fs::CWD, &fifo, rustix::fs::Mode::from_raw_mode(0o600)).unwrap();
        let (s2, f2) = (sock.clone(), fifo.clone());
        let root = std::thread::spawn(move || {
            let mut b = [0u8; 1];
            std::io::Read::read_exact(&mut std::fs::File::open(&f2).unwrap(), &mut b).unwrap();
            let _ = std::fs::remove_file(&s2);
            let l = UnixListener::bind(&s2).unwrap();
            let (c, _) = l.accept().unwrap();
            oneauto_btaudio::stream::receive(&c).unwrap();
            b[0]
        });
        // Root's FIFO has its reader once the thread waits in its open (a non-blocking writer needs one).
        std::thread::sleep(Duration::from_millis(100));
        let (transport, _phone) = UnixStream::pair().unwrap();
        let d = decode(&sock, &fifo, transport.into(), config(), Feed::new(44_100)).unwrap();
        assert_eq!(root.join().unwrap(), b'u');
        d.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
