// SPDX-License-Identifier: GPL-3.0-or-later
//! The only network code: a trait the rest of the tool uses and the tests fake, and its one real implementation, which
//! runs the `curl` program (macOS, Linux and Windows 10+ all ship it; no TLS or HTTP crate in the tool).

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

/// One range request may ask for this much at most.
pub const RANGE_MAX: u64 = 64 << 20;

pub trait Http {
    /// Bytes `start..start+len` of `url`, exactly `len` of them (a short or whole-file answer is an error).
    fn get_range(&self, url: &str, start: u64, len: u64) -> Result<Vec<u8>, String>;
    /// `url` saved as `dest` (redirects followed, a partial file resumed); the transport shows its own progress.
    fn download(&self, url: &str, dest: &Path) -> Result<(), String>;
}

pub struct Curl;

impl Http for Curl {
    fn get_range(&self, url: &str, start: u64, len: u64) -> Result<Vec<u8>, String> {
        if len == 0 || len > RANGE_MAX {
            return Err(format!("refusing a range of {len} bytes"));
        }
        let mut c = Command::new("curl")
            .args(["-sS", "-L", "--retry", "3", "--connect-timeout", "20", "--max-time", "600", "-r", &format!("{start}-{}", start + len - 1), "-w", "%{stderr}%{http_code}", "--proto", "=https", url])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("can't run curl ({e}); install curl and try again"))?;
        let mut body = Vec::new();
        // One byte more than asked: a server that ignores Range and sends the whole file is stopped at once.
        c.stdout.take().unwrap().take(len + 1).read_to_end(&mut body).map_err(|e| e.to_string())?;
        if body.len() as u64 > len {
            let _ = c.kill();
            let _ = c.wait();
            return Err(format!("{url} ignored the range request (sent more than {len} bytes)"));
        }
        let mut err = String::new();
        let _ = c.stderr.take().unwrap().read_to_string(&mut err);
        let st = c.wait().map_err(|e| e.to_string())?;
        // stderr: curl's own message (if any), then the status code from -w.
        let code = err.get(err.len().saturating_sub(3)..).unwrap_or("");
        if !st.success() || code != "206" || body.len() as u64 != len {
            return Err(format!("{url} bytes {start}+{len}: HTTP {code}, got {} bytes ({})", body.len(), err.trim()));
        }
        Ok(body)
    }

    fn download(&self, url: &str, dest: &Path) -> Result<(), String> {
        let st = Command::new("curl")
            .args(["-L", "--fail", "--retry", "3", "--connect-timeout", "20", "-C", "-", "--proto", "=https", "-o"])
            .arg(dest)
            .arg(url)
            .status()
            .map_err(|e| format!("can't run curl ({e}); install curl and try again"))?;
        if st.success() { Ok(()) } else { Err(format!("download of {url} failed ({st})")) }
    }
}

/// A fake for tests: serves ranges of a byte string, counts requests.
#[cfg(test)]
pub struct Fake {
    pub data: Vec<u8>,
    pub requests: std::cell::Cell<u32>,
}

#[cfg(test)]
impl Fake {
    pub fn new(data: Vec<u8>) -> Fake {
        Fake { data, requests: 0.into() }
    }
}

#[cfg(test)]
impl Http for Fake {
    fn get_range(&self, _: &str, start: u64, len: u64) -> Result<Vec<u8>, String> {
        self.requests.set(self.requests.get() + 1);
        self.data.get(start as usize..(start + len) as usize).map(<[u8]>::to_vec).ok_or_else(|| "range past the end".to_string())
    }
    fn download(&self, _: &str, dest: &Path) -> Result<(), String> {
        std::fs::write(dest, &self.data).map_err(|e| e.to_string())
    }
}
