// SPDX-License-Identifier: GPL-3.0-or-later
//! Writing the inactive slot, arming its trial, and the commit (docs/design/ota-design.md §4). Two rules make every power cut safe:
//! only the inactive slot is ever written, and config.txt and tryboot.txt each name a whole slot at every moment.
//! The boot path sees one kind of write only: a whole 512-byte sector, rewritten in place.

use std::io::{self, Read};

use crate::Error;
use crate::format::{Entry, Header, Kind, Manifest, Release, copy_verified, sha256};
use crate::slots::{Facts, SECTOR, Slot, boot_sector, cmdline, sector_slot, slot_config};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sector {
    /// p1's config.txt: the default slot.
    Config,
    /// p1's tryboot.txt: the slot the next `reboot "0 tryboot"` boots once.
    Tryboot,
}

/// The card as install and commit see it. The root helper's (bin/oneauto-update.rs) rewrites the two sectors in place
/// through the raw partition, writes the slot's files under a/ or b/ in one read-write mount of p1 and its root
/// through /dev/mmcblk0p6 or p3 (or /dev/sda6 and sda3 on a USB SSD: disk.rs), syncs each, and reads back past the page cache (BLKFLSBUF).
pub trait Card {
    fn read_sector(&mut self, s: Sector) -> io::Result<[u8; SECTOR]>;
    fn write_sector(&mut self, s: Sector, data: &[u8; SECTOR]) -> io::Result<()>;
    /// Removes every file in the slot's directory.
    fn clear_slot(&mut self, slot: Slot) -> io::Result<()>;
    /// Writes into `file` of the slot's directory (empty `data` at 0 creates it), or into the slot's root partition
    /// when `file` is None.
    fn write(&mut self, slot: Slot, file: Option<&str>, offset: u64, data: &[u8]) -> io::Result<()>;
    /// Fills `buf` from what is on the card.
    fn read(&mut self, slot: Slot, file: Option<&str>, offset: u64, buf: &mut [u8]) -> io::Result<()>;
}

/// What the root helper knows of the system it runs, from its own read-only root and p1, never from OneAuto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Running {
    /// `/etc/oneauto/release`.
    pub release: Release,
    /// SHA-256 of p1's start4.elf and fixup4.dat.
    pub firmware: [[u8; 32]; 2],
}

/// Whether `m` may go over `run` (docs/design/ota-design.md D2, D6): the same image kind and firmware, a running version at
/// least `from`, and newer, unless the dev image's owner confirmed an older one on screen (`allow_older`). Root's own
/// check (security audit L9): OneAuto's scan is only a filter.
pub fn admit(m: &Manifest, run: &Running, allow_older: bool) -> Result<(), Error> {
    let (new, now) = (&m.release, &run.release);
    let no = |why: String| Err(Error::Refused(why));
    if new.kind != now.kind {
        return no(format!("this update is for the {} image, and this is the {} image", new.kind.as_str(), now.kind.as_str()));
    }
    if m.firmware != run.firmware {
        return no("this update changes the Pi's firmware: flash it once with Raspberry Pi Imager".into());
    }
    if now.version < new.from {
        return no(format!("{} installs over {} or later; install that first", new.version, new.from));
    }
    if new.version <= now.version && !(allow_older && now.kind == Kind::Dev) {
        return no(format!("{} is not newer than the running {}", new.version, now.version));
    }
    Ok(())
}

/// Writes the update into the inactive slot, reads all of it back, then points tryboot.txt at it. `payload` is
/// the file just past `header`; `progress(done, total)` counts payload bytes. The caller then restarts with
/// `reboot "0 tryboot"` once the user says so. Returns the slot written.
pub fn install(
    card: &mut impl Card,
    facts: &Facts,
    header: &Header,
    payload: &mut impl Read,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Slot, Error> {
    let slot = facts.writable().ok_or(Error::Busy)?;
    let m = &header.manifest;
    let (total, mut done) = (m.payload_len(), 0);
    // A stray tryboot restart must boot a whole slot while this one is rewritten: point it at the default.
    let default = card.read_sector(Sector::Config)?;
    if sector_slot(&default) != Some(facts.committed) {
        return Err(Error::Busy);
    }
    card.write_sector(Sector::Tryboot, &default)?;
    card.clear_slot(slot)?;
    // config.txt and cmdline.txt come first (format.rs), so a bad one stops the install before the big writes.
    let config = small(payload, &m.boot[0])?;
    let c = slot_config(&config)?;
    let named = [c.kernel.clone(), c.device_tree.clone()].into_iter().chain(c.overlays.iter().map(|o| format!("overlays/{o}.dtbo")));
    if !named.into_iter().all(|n| m.boot.iter().any(|e| e.name == n)) {
        return Err(Error::Config("config.txt names a kernel, device tree or overlay the update lacks"));
    }
    let sector = boot_sector(slot, &c)?;
    let line = cmdline(slot, &small(payload, &m.boot[1])?)?;
    // What must be on the card afterwards: the slot's own cmdline.txt, not the build's.
    let mut expect = vec![(Some("config.txt"), m.boot[0].len, m.boot[0].sha256)];
    expect.push((Some("cmdline.txt"), line.len() as u64, sha256(line.as_bytes())));
    card.write(slot, Some("config.txt"), 0, config.as_bytes())?;
    card.write(slot, Some("cmdline.txt"), 0, line.as_bytes())?;
    done += m.boot[0].len + m.boot[1].len;
    progress(done, total);
    for (file, e) in m.boot[2..].iter().map(|e| (Some(e.name.as_str()), e)).chain([(None, &m.root)]) {
        if e.len == 0 {
            card.write(slot, file, 0, &[])?;
        }
        copy_verified(payload, e, |off, d| {
            card.write(slot, file, off, d)?;
            done += d.len() as u64;
            progress(done, total);
            Ok(())
        })?;
        expect.push((file, e.len, e.sha256));
    }
    // Read everything back from the card: what is armed is what is there, not what was sent.
    let mut buf = vec![0u8; 64 * 1024];
    for (file, len, want) in expect {
        let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
        let mut off = 0;
        while off < len {
            let n = buf.len().min((len - off) as usize);
            card.read(slot, file, off, &mut buf[..n])?;
            ctx.update(&buf[..n]);
            off += n as u64;
        }
        if ctx.finish().as_ref() != want {
            return Err(Error::Hash(file.unwrap_or("root").into()));
        }
    }
    card.write_sector(Sector::Tryboot, &sector)?;
    Ok(slot)
}

/// config.txt or cmdline.txt, checked against its hash, as text.
fn small(payload: &mut impl Read, e: &Entry) -> Result<String, Error> {
    let mut v = Vec::new();
    copy_verified(payload, e, |_, d| {
        v.extend_from_slice(d);
        Ok(())
    })?;
    String::from_utf8(v).map_err(|_| Error::Config("config.txt or cmdline.txt is not text"))
}

/// In a trial, once the health rule says Confirm: config.txt becomes the very sector that booted this trial.
pub fn commit(card: &mut impl Card, facts: &Facts) -> Result<(), Error> {
    let slot = facts.trial().ok_or(Error::Busy)?;
    let s = card.read_sector(Sector::Tryboot)?;
    if sector_slot(&s) != Some(slot) {
        return Err(Error::Busy);
    }
    Ok(card.write_sector(Sector::Config, &s)?)
}
