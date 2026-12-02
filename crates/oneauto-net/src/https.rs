// SPDX-License-Identifier: GPL-3.0-or-later
//! The one HTTPS client every feature shares (N17): the updater first (docs/design/updates-design.md §7, "Wi-Fi, later"),
//! maps later. HTTPS only; rustls (Android Auto's, already in the tree) with the system's CA bundle; the server's name
//! checked against its certificate; a connect timeout, a total deadline and a size limit on every request; at most
//! three redirects, each to HTTPS. It returns a reader, so a large file streams (the updater writes it straight into
//! its slot and checks its own signature: TLS is transport, not what the device trusts). Runs in OneAuto,
//! unprivileged, on whatever thread calls it; nothing here runs until a feature asks.
//!
//! Also `online()`, the cheap "is there internet" a feature asks first (the helper's status says joined, an address,
//! and the time check answered), and `reachable()`, one TCP connection with a timeout.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

/// The CA bundle (Buildroot's ca-certificates).
pub const CA_BUNDLE: &str = "/etc/ssl/certs/ca-certificates.crt";
const MAX_HEADERS: usize = 16 * 1024;
const MAX_REDIRECTS: usize = 3;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// For the name lookup, and again for the TCP connection.
    pub connect: Duration,
    /// From the call to the last byte of the body.
    pub total: Duration,
    /// The body's most bytes.
    pub max_bytes: u64,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits { connect: Duration::from_secs(10), total: Duration::from_secs(60), max_bytes: 1 << 20 }
    }
}

#[derive(Debug, PartialEq)]
pub enum Error {
    /// Not an `https://host[:port]/path` URL this client takes.
    Url,
    /// No address for the name.
    Name,
    Connect(String),
    Tls(String),
    /// Not an HTTP answer this client understands.
    Http(&'static str),
    /// The body is, or would be, over the limit.
    TooBig,
    Timeout,
    /// A redirect to plain HTTP, or too many.
    Redirect,
    /// The CA bundle is missing or unreadable.
    NoRoots,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for Error {}

/// An `https://` URL's host, port and path.
#[derive(Clone, Debug, PartialEq)]
pub struct Url {
    pub host: String,
    pub port: u16,
    pub path: String,
}

/// `https://host[:port][/path]`: a DNS name or IPv4 address (no user info, no IPv6), a path of printable ASCII without
/// spaces, the whole at most 2048 bytes.
pub fn parse_url(url: &str) -> Option<Url> {
    if url.len() > 2048 {
        return None;
    }
    let rest = url.strip_prefix("https://")?;
    let (auth, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match auth.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().ok().filter(|&p| p > 0)?),
        None => (auth, 443),
    };
    let label_ok = |l: &str| !l.is_empty() && l.len() <= 63 && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') && !l.starts_with('-') && !l.ends_with('-');
    if host.is_empty() || host.len() > 253 || !host.split('.').all(label_ok) {
        return None;
    }
    if !path.bytes().all(|b| (0x21..=0x7e).contains(&b)) || path.contains('#') {
        return None;
    }
    Some(Url { host: host.to_ascii_lowercase(), port, path: path.to_string() })
}

/// The status, and the headers this client reads, from a response head (up to the blank line).
#[derive(Debug, PartialEq)]
pub struct Head {
    pub status: u16,
    pub length: Option<u64>,
    pub location: Option<String>,
}

pub fn parse_head(head: &[u8]) -> Result<Head, Error> {
    let text = std::str::from_utf8(head).map_err(|_| Error::Http("not text"))?;
    let mut lines = text.split("\r\n");
    let status_line = lines.next().ok_or(Error::Http("empty"))?;
    let mut w = status_line.splitn(3, ' ');
    let (Some(v), Some(code)) = (w.next(), w.next()) else { return Err(Error::Http("no status line")) };
    if !(v == "HTTP/1.0" || v == "HTTP/1.1") || code.len() != 3 {
        return Err(Error::Http("no status line"));
    }
    let status = code.parse::<u16>().ok().filter(|c| (100..=599).contains(c)).ok_or(Error::Http("bad status"))?;
    let (mut length, mut location) = (None, None);
    for l in lines {
        let Some((k, v)) = l.split_once(':') else { continue };
        let v = v.trim();
        if k.eq_ignore_ascii_case("content-length") {
            if length.is_some() {
                return Err(Error::Http("two lengths")); // a smuggling sign
            }
            length = Some(v.parse::<u64>().map_err(|_| Error::Http("bad length"))?);
        } else if k.eq_ignore_ascii_case("location") {
            location = Some(v.to_string());
        } else if k.eq_ignore_ascii_case("transfer-encoding") && !v.eq_ignore_ascii_case("identity") {
            return Err(Error::Http("a transfer encoding")); // HTTP/1.0 asked for: none may come
        }
    }
    Ok(Head { status, length, location })
}

/// The next URL for a redirect: absolute and HTTPS only.
pub fn redirect(status: u16, location: Option<&str>) -> Option<Result<Url, Error>> {
    if !matches!(status, 301 | 302 | 303 | 307 | 308) {
        return None;
    }
    Some(location.and_then(parse_url).ok_or(Error::Redirect))
}

/// A response: its status, length if given, and its body as a bounded reader.
pub struct Response {
    pub status: u16,
    pub length: Option<u64>,
    body: Body<StreamOwned<ClientConnection, TcpStream>>,
}

impl Read for Response {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.body.read(buf)
    }
}

/// A stream whose reads can be held to a deadline (a socket's read timeout).
pub trait ReadDeadline: Read {
    fn timeout(&mut self, t: Duration);
}

impl ReadDeadline for StreamOwned<ClientConnection, TcpStream> {
    fn timeout(&mut self, t: Duration) {
        let _ = self.sock.set_read_timeout(Some(t.max(Duration::from_millis(1))));
    }
}

/// The body: what came with the head first, then the stream; never past `length` or `max`, never past `deadline`.
/// Without a length it ends only at a clean close (TLS's close_notify), so a cut connection is an error, not a short
/// file.
pub struct Body<R: ReadDeadline> {
    pub inner: R,
    pub early: Vec<u8>,
    pub length: Option<u64>,
    pub max: u64,
    pub got: u64,
    pub deadline: Instant,
}

impl<R: ReadDeadline> Read for Body<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.length.map_or(u64::MAX, |l| l.saturating_sub(self.got));
        if left == 0 || buf.is_empty() {
            return Ok(0);
        }
        let now = Instant::now();
        if now >= self.deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "the request's deadline passed"));
        }
        let want = buf.len().min(left.min(usize::MAX as u64) as usize);
        let n = if !self.early.is_empty() {
            let n = want.min(self.early.len());
            buf[..n].copy_from_slice(&self.early[..n]);
            self.early.drain(..n);
            n
        } else {
            self.inner.timeout(self.deadline - now);
            match self.inner.read(&mut buf[..want]) {
                Ok(0) if self.length.is_some() => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the body was cut short")),
                r => r?,
            }
        };
        self.got += n as u64;
        if self.got > self.max {
            return Err(io::Error::new(io::ErrorKind::FileTooLarge, "over the size limit"));
        }
        Ok(n)
    }
}

static CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();

/// The TLS settings, from the CA bundle at `ca`; kept once made (a missing bundle is tried again next time).
fn config(ca: &Path) -> Result<Arc<ClientConfig>, Error> {
    if let Some(c) = CONFIG.get() {
        return Ok(c.clone());
    }
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(ca).map_err(|_| Error::NoRoots)?.filter_map(Result::ok).collect();
    let mut roots = RootCertStore::empty();
    if roots.add_parsable_certificates(certs).0 == 0 {
        return Err(Error::NoRoots);
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().map_err(|e| Error::Tls(e.to_string()))?.with_root_certificates(roots).with_no_client_auth();
    Ok(CONFIG.get_or_init(|| Arc::new(cfg)).clone())
}

/// The host's IPv4 addresses (IPv6 is off, N14), looked up on a thread of its own so `timeout` holds even when the
/// resolver doesn't.
pub fn resolve(host: &str, port: u16, timeout: Duration) -> Result<Vec<SocketAddr>, Error> {
    let (tx, rx) = std::sync::mpsc::channel();
    let name = format!("{host}:{port}");
    std::thread::Builder::new()
        .name("net-resolve".into())
        .spawn(move || {
            let _ = tx.send(name.to_socket_addrs().map(|a| a.filter(SocketAddr::is_ipv4).take(4).collect::<Vec<_>>()));
        })
        .map_err(|_| Error::Name)?;
    match rx.recv_timeout(timeout) {
        Ok(Ok(a)) if !a.is_empty() => Ok(a),
        Ok(_) => Err(Error::Name),
        Err(_) => Err(Error::Timeout),
    }
}

fn connect(host: &str, port: u16, timeout: Duration) -> Result<TcpStream, Error> {
    let mut last = Error::Name;
    for a in resolve(host, port, timeout)? {
        match TcpStream::connect_timeout(&a, timeout) {
            Ok(s) => return Ok(s),
            Err(e) => last = Error::Connect(e.kind().to_string()),
        }
    }
    Err(last)
}

/// Whether `host:port` takes a TCP connection within `timeout`.
pub fn reachable(host: &str, port: u16, timeout: Duration) -> bool {
    connect(host, port, timeout).is_ok()
}

/// The helper's status says the client link is up and the internet answered (the time check).
pub fn online() -> bool {
    status_online(Path::new(crate::STATUS))
}

pub fn status_online(path: &Path) -> bool {
    oneauto_data::read_text(path, crate::proto::STATUS_MAX as u64)
        .ok()
        .and_then(|t| crate::proto::Status::parse(&t))
        .is_some_and(|s| s.phase == crate::proto::Phase::Online)
}

/// GET `url`, following up to three HTTPS redirects. Any status is returned; the caller decides what a 404 means.
pub fn get(url: &str, l: &Limits) -> Result<Response, Error> {
    get_with(url, l, Path::new(CA_BUNDLE))
}

pub fn get_with(url: &str, l: &Limits, ca: &Path) -> Result<Response, Error> {
    get_from_with(url, 0, l, ca)
}

/// GET `url` from byte `from` on (a `Range` request when above 0, kept across redirects): the updater's resumed
/// download (N-2). A 206 is the rest; a 200 to a range request is the whole file, which the caller must refuse.
pub fn get_from(url: &str, from: u64, l: &Limits) -> Result<Response, Error> {
    get_from_with(url, from, l, Path::new(CA_BUNDLE))
}

/// The request for `u`, from byte `from`.
fn request(u: &Url, from: u64) -> String {
    let range = if from > 0 { format!("Range: bytes={from}-\r\n") } else { String::new() };
    format!("GET {} HTTP/1.0\r\nHost: {}\r\nUser-Agent: OneAuto\r\nAccept-Encoding: identity\r\n{range}Connection: close\r\n\r\n", u.path, u.host)
}

pub fn get_from_with(url: &str, from: u64, l: &Limits, ca: &Path) -> Result<Response, Error> {
    let deadline = Instant::now() + l.total;
    let cfg = config(ca)?;
    let mut u = parse_url(url).ok_or(Error::Url)?;
    for _ in 0..=MAX_REDIRECTS {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Error::Timeout);
        }
        let tcp = connect(&u.host, u.port, l.connect.min(left))?;
        let _ = tcp.set_write_timeout(Some(left));
        let _ = tcp.set_read_timeout(Some(left));
        let name = ServerName::try_from(u.host.clone()).map_err(|_| Error::Url)?;
        let conn = ClientConnection::new(cfg.clone(), name).map_err(|e| Error::Tls(e.to_string()))?;
        let mut s = StreamOwned::new(conn, tcp);
        // shortcut: HTTP/1.0 (no chunked bodies to decode, the connection closes after); upgrade if a server refuses it.
        s.write_all(request(&u, from).as_bytes()).map_err(io_error)?;
        let (head, early) = read_head(&mut s)?;
        let h = parse_head(&head)?;
        if let Some(next) = redirect(h.status, h.location.as_deref()) {
            u = next?;
            continue;
        }
        if h.length.is_some_and(|n| n > l.max_bytes) {
            return Err(Error::TooBig);
        }
        let body = Body { inner: s, early, length: h.length, max: l.max_bytes, got: 0, deadline };
        return Ok(Response { status: h.status, length: h.length, body });
    }
    Err(Error::Redirect)
}

/// GET `url` whole: a 200's body, at most `l.max_bytes`.
pub fn get_bytes(url: &str, l: &Limits) -> Result<Vec<u8>, Error> {
    let mut r = get(url, l)?;
    if r.status != 200 {
        return Err(Error::Http("not 200"));
    }
    let mut v = Vec::new();
    r.read_to_end(&mut v).map_err(io_error)?;
    Ok(v)
}

fn io_error(e: io::Error) -> Error {
    match e.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Error::Timeout,
        io::ErrorKind::FileTooLarge => Error::TooBig,
        _ => match e.get_ref().and_then(|i| i.downcast_ref::<rustls::Error>()) {
            Some(t) => Error::Tls(t.to_string()),
            None => Error::Connect(e.kind().to_string()),
        },
    }
}

/// The head (to the blank line, at most 16 KiB) and whatever body came with it.
pub fn read_head(s: &mut impl Read) -> Result<(Vec<u8>, Vec<u8>), Error> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let body = buf.split_off(i + 4);
            buf.truncate(i);
            return Ok((buf, body));
        }
        if buf.len() > MAX_HEADERS {
            return Err(Error::Http("headers too long"));
        }
        let n = s.read(&mut chunk).map_err(io_error)?;
        if n == 0 {
            return Err(Error::Http("closed before the headers ended"));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(parse_url("https://updates.example.org/oneauto/index.sig"), Some(Url { host: "updates.example.org".into(), port: 443, path: "/oneauto/index.sig".into() }));
        assert_eq!(parse_url("https://Example.ORG:8443"), Some(Url { host: "example.org".into(), port: 8443, path: "/".into() }));
        for bad in [
            "http://example.org/",
            "https://",
            "https://user@example.org/",
            "https://[::1]/",
            "https://example.org:0/",
            "https://example.org:99999/",
            "https://exa mple.org/",
            "https://example.org/a b",
            "https://-bad.example.org/",
            "https://example..org/",
            "https://example.org/\n",
            "https://example.org/#frag",
        ] {
            assert_eq!(parse_url(bad), None, "{bad}");
        }
    }

    #[test]
    fn heads() {
        assert_eq!(parse_head(b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\nX: y"), Ok(Head { status: 200, length: Some(12), location: None }));
        assert_eq!(parse_head(b"HTTP/1.0 302 Found\r\nlocation: https://a.example/x"), Ok(Head { status: 302, length: None, location: Some("https://a.example/x".into()) }));
        assert!(parse_head(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 2").is_err());
        assert!(parse_head(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked").is_err());
        assert!(parse_head(b"HTTP/2 200").is_err());
        assert!(parse_head(b"HTTP/1.1 2000 OK").is_err());
        assert!(parse_head(b"\xff\xfe").is_err());
        assert_eq!(redirect(200, None), None);
        assert_eq!(redirect(301, Some("http://plain.example/")), Some(Err(Error::Redirect)), "never down to HTTP");
        assert_eq!(redirect(307, None), Some(Err(Error::Redirect)));
        assert!(matches!(redirect(308, Some("https://cdn.example/f")), Some(Ok(_))));
    }

    #[test]
    fn head_split_and_limits() {
        let mut s = io::Cursor::new(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello".to_vec());
        let (h, early) = read_head(&mut s).unwrap();
        assert_eq!((parse_head(&h).unwrap().length, early.as_slice()), (Some(5), &b"hello"[..]));
        let mut long = io::Cursor::new(vec![b'a'; 40_000]);
        assert_eq!(read_head(&mut long), Err(Error::Http("headers too long")));
        assert_eq!(read_head(&mut io::Cursor::new(b"HTTP/1.1 200".to_vec())), Err(Error::Http("closed before the headers ended")));
    }

    struct Fake(io::Cursor<Vec<u8>>);
    impl Read for Fake {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            self.0.read(b)
        }
    }
    impl ReadDeadline for Fake {
        fn timeout(&mut self, _: Duration) {}
    }

    fn body(early: &[u8], rest: &[u8], length: Option<u64>, max: u64) -> Body<Fake> {
        Body { inner: Fake(io::Cursor::new(rest.to_vec())), early: early.to_vec(), length, max, got: 0, deadline: Instant::now() + Duration::from_secs(5) }
    }

    #[test]
    fn bodies_are_bounded() {
        let mut v = Vec::new();
        body(b"he", b"llo world", Some(5), 100).read_to_end(&mut v).unwrap();
        assert_eq!(v, b"hello", "stops at the length");
        let mut v = Vec::new();
        assert!(body(b"", b"hel", Some(5), 100).read_to_end(&mut v).is_err(), "cut short");
        let mut v = Vec::new();
        assert_eq!(body(b"", &[7; 300], None, 100).read_to_end(&mut v).unwrap_err().kind(), io::ErrorKind::FileTooLarge);
        let mut b = body(b"", b"x", None, 100);
        b.deadline = Instant::now() - Duration::from_millis(1);
        assert_eq!(b.read(&mut [0; 4]).unwrap_err().kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn reachable_and_online() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        assert!(reachable("127.0.0.1", port, Duration::from_secs(2)));
        drop(l);
        assert!(!reachable("127.0.0.1", port, Duration::from_secs(2)));
        let d = std::env::temp_dir().join(format!("oneauto-net-online-{}", std::process::id()));
        std::fs::write(&d, "v1\nphase online\n").unwrap();
        assert!(status_online(&d));
        std::fs::write(&d, "v1\nphase address\n").unwrap();
        assert!(!status_online(&d));
        let _ = std::fs::remove_file(&d);
        assert!(!status_online(Path::new("/nonexistent/status")));
    }

    /// N-2: a resumed download asks for the rest; a fresh one asks for nothing more.
    #[test]
    fn requests_ask_for_a_range_only_to_resume() {
        let u = parse_url("https://github.com/o/r/releases/latest/download/x.idx").unwrap();
        assert_eq!(request(&u, 0), "GET /o/r/releases/latest/download/x.idx HTTP/1.0\r\nHost: github.com\r\nUser-Agent: OneAuto\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n");
        assert!(request(&u, 70_000).contains("\r\nRange: bytes=70000-\r\n"));
    }

    /// N-2, live (ignored: it needs the internet): a GitHub "latest release" asset through both of its redirects, from
    /// byte 100, checked against the CA bundle at ONEAUTO_CA_BUNDLE (the image's, copied out of a build).
    #[test]
    #[ignore = "live: needs the internet and ONEAUTO_CA_BUNDLE"]
    fn github_latest_asset_resumes_through_its_redirects() {
        let ca = std::env::var("ONEAUTO_CA_BUNDLE").expect("ONEAUTO_CA_BUNDLE");
        let l = Limits { max_bytes: 1 << 20, ..Limits::default() };
        let url = "https://github.com/mikefarah/yq/releases/latest/download/checksums";
        let mut r = get_from_with(url, 100, &l, Path::new(&ca)).expect("the request");
        assert_eq!(r.status, 206, "a range answered with the rest");
        let mut v = Vec::new();
        r.read_to_end(&mut v).unwrap();
        assert_eq!(Some(v.len() as u64), r.length);
        let mut whole = get_from_with(url, 0, &l, Path::new(&ca)).unwrap();
        assert_eq!(whole.status, 200);
        let mut w = Vec::new();
        whole.read_to_end(&mut w).unwrap();
        assert_eq!(&w[100..], v.as_slice(), "the rest is the file from byte 100");
    }

    #[test]
    fn no_roots_no_request() {
        assert_eq!(get_with("https://example.org/", &Limits::default(), Path::new("/nonexistent/ca.crt")).err(), Some(Error::NoRoots));
    }
}
