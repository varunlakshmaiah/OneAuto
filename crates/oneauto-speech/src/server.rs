// SPDX-License-Identifier: GPL-3.0-or-later
//! The helper's side of one connection: one bounded request in, one reply out, whatever the request holds.

use std::io::{Read, Write};

use crate::engine::Synth;
use crate::proto::{self, FAILED, OK, REFUSED};

/// Serves one request on `conn`. A request that is not well formed gets `REFUSED` (when it can be answered at all);
/// an engine error gets `FAILED`; neither stops the helper. `Err` is a broken connection only.
pub fn serve(conn: &mut (impl Read + Write), synth: &mut dyn Synth) -> std::io::Result<()> {
    let req = match proto::read_request(conn) {
        Ok(r) => r,
        Err(e) => {
            let _ = proto::write_reply(conn, REFUSED, None);
            return Err(e);
        }
    };
    match synth.render(&req) {
        Ok(p) => proto::write_reply(conn, OK, Some(&p)),
        Err(e) => {
            let _ = proto::write_reply(conn, FAILED, None);
            Err(std::io::Error::other(e))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{Pcm, Request};
    use std::os::unix::net::UnixStream;

    struct Fake(Vec<String>);
    impl Synth for Fake {
        fn render(&mut self, r: &Request) -> Result<Pcm, String> {
            self.0.push(r.text.clone());
            if r.text == "boom" { Err("engine".into()) } else { Ok(Pcm { rate: 22_050, samples: vec![7; r.text.len()] }) }
        }
    }

    fn ask(bytes: &[u8], f: &mut Fake) -> (std::io::Result<()>, std::io::Result<Pcm>) {
        let (mut a, mut b) = UnixStream::pair().unwrap();
        a.write_all(bytes).unwrap();
        a.shutdown(std::net::Shutdown::Write).unwrap();
        let served = serve(&mut b, f);
        drop(b);
        (served, proto::read_reply(&mut a))
    }

    fn encoded(lang: &str, text: &str) -> Vec<u8> {
        let mut v = Vec::new();
        proto::write_request(&mut v, &Request { lang: lang.into(), text: text.into() }).unwrap();
        v
    }

    #[test]
    fn a_good_request_is_rendered_and_a_hostile_one_never_reaches_the_engine() {
        let mut f = Fake(Vec::new());
        let (s, r) = ask(&encoded("en", "Turn left"), &mut f);
        assert!(s.is_ok());
        assert_eq!(r.unwrap().samples.len(), 9);
        let mut hostile: Vec<Vec<u8>> = vec![vec![], vec![0xff; 64], vec![2, b'x', b'x', 1, 0, b'a'], vec![9], b"GET / HTTP/1.1\r\n\r\n".to_vec()];
        let mut long = vec![2u8, b'e', b'n'];
        long.extend_from_slice(&5000u16.to_le_bytes());
        long.extend(std::iter::repeat_n(b'a', 5000));
        hostile.push(long);
        let mut ctl = vec![2u8, b'e', b'n', 3, 0];
        ctl.extend_from_slice(b"a\x00b");
        hostile.push(ctl);
        for h in &hostile {
            let (s, r) = ask(h, &mut f);
            assert!(s.is_err() && r.is_err(), "{h:?}");
        }
        assert_eq!(f.0, ["Turn left"], "only the good request reached the engine");
    }

    #[test]
    fn an_engine_failure_is_a_failed_reply_and_the_next_request_is_served() {
        let mut f = Fake(Vec::new());
        let (s, r) = ask(&encoded("en", "boom"), &mut f);
        assert!(s.is_err() && r.is_err());
        assert!(ask(&encoded("hi", "ok"), &mut f).1.is_ok());
    }
}
