// SPDX-License-Identifier: GPL-3.0-or-later
//! A scripted ELM327 for the transcript tests: each command line gets the reply a closure gives.
#![allow(dead_code)]

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use oneauto_obd::Link;

pub type Replies = Box<dyn FnMut(&str) -> Option<String> + Send>;

/// Answers each line sent (up to its CR) with `reply(line)` and a prompt; `None` is silence (a timeout).
pub struct Script {
    reply: Replies,
    pub sent: Arc<Mutex<Vec<String>>>,
    line: Vec<u8>,
    out: VecDeque<u8>,
    /// Bytes handed out per recv, to show replies split across reads.
    pub chunk: usize,
}

impl Script {
    pub fn new(reply: impl FnMut(&str) -> Option<String> + Send + 'static) -> Self {
        Script { reply: Box::new(reply), sent: Arc::default(), line: Vec::new(), out: VecDeque::new(), chunk: 7 }
    }

    /// A transcript: (command, reply) pairs looked up by command; AT commands not listed answer OK.
    pub fn table(pairs: &[(&str, &str)]) -> Self {
        let pairs: Vec<(String, String)> = pairs.iter().map(|(c, r)| (c.to_string(), r.to_string())).collect();
        Script::new(move |cmd| match pairs.iter().find(|(c, _)| c == cmd) {
            Some((_, r)) => Some(r.clone()),
            None if cmd.starts_with("AT") => Some("OK".into()),
            None => Some("NO DATA".into()),
        })
    }

    pub fn sent(&self) -> Arc<Mutex<Vec<String>>> {
        self.sent.clone()
    }
}

impl Link for Script {
    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        for &b in bytes {
            if b != b'\r' {
                self.line.push(b);
                continue;
            }
            let cmd = String::from_utf8_lossy(&std::mem::take(&mut self.line)).to_string();
            self.sent.lock().unwrap().push(cmd.clone());
            if let Some(r) = (self.reply)(&cmd) {
                self.out.extend(r.replace('\n', "\r").bytes());
                self.out.extend(b"\r\r>");
            }
        }
        Ok(())
    }

    fn recv(&mut self, buf: &mut [u8], _timeout: Duration) -> io::Result<usize> {
        let n = self.out.len().min(buf.len()).min(self.chunk);
        for (i, b) in self.out.drain(..n).enumerate() {
            buf[i] = b;
        }
        Ok(n)
    }
}

/// xorshift64*: the random-bytes tests' generator, seeded so a failure repeats.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
}

/// A link that answers every line with `n` random bytes, often with a prompt in them.
pub struct Noise(pub Rng, pub VecDeque<u8>, pub usize);

impl Link for Noise {
    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes.starts_with(b"ATZ") {
            self.1.extend(b"ELM327 v1.5\r\r>"); // so the rest of the dialogue meets the noise too
        } else if bytes.contains(&b'\r') {
            let n = (self.0.next() as usize) % self.2;
            let mut b = self.0.bytes(n);
            // Mostly hex-ish text, so the parsers past the reader see something like replies too.
            for x in b.iter_mut() {
                if !self.0.next().is_multiple_of(4) {
                    *x = b"0123456789ABCDEF :\r\n>4"[(*x as usize) % 22];
                }
            }
            self.1.extend(b);
        }
        Ok(())
    }

    fn recv(&mut self, buf: &mut [u8], _timeout: Duration) -> io::Result<usize> {
        let n = self.1.len().min(buf.len());
        for (i, b) in self.1.drain(..n).enumerate() {
            buf[i] = b;
        }
        Ok(n)
    }
}

/// A standard CAN 11-bit ELM327 with headers on: the engine at 7E8 supports `pids` (mode 01).
pub fn can_car(values: &'static [(&'static str, &'static str)]) -> Script {
    Script::new(move |cmd| {
        Some(match cmd {
            "ATZ" | "ATI" => "ELM327 v1.5".into(),
            "ATDPN" => "A6".into(),
            "ATRV" => "12.4V".into(),
            c if c.starts_with("AT") => "OK".into(),
            c => values.iter().find(|(k, _)| *k == c).map_or("NO DATA".into(), |(_, v)| v.to_string()),
        })
    })
}
