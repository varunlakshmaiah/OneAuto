# Where an update is staged: why not the media partition

**Decision: an online update is still downloaded to the data partition (`/var/lib/oneauto/download`, the 128 MB p3), and
the media partition (p4) stays read-only for everyone.** When the room is short, the update page now says so and names the
two routes that need no download folder: the bundle copied to the card's music partition from a computer, or to a USB
stick (`oneauto_update::source`, which scans every volume under `/run/media`, `internal` included). This note records the
options that were looked at and why none of the ones that would use p4 for a download is safe enough.

## What is true today

- p4 is exFAT, mounted **read-only** by `oneauto-storage` (root): `MS_RDONLY | MS_NODEV | MS_NOSUID | MS_NOEXEC |
  MS_NOATIME | MS_NOSYMFOLLOW`, with `uid=1012` (the map reader), `gid=1001` (oneauto), `fmask=0137`, `dmask=0027`
  (`policy.rs`, `sys.rs`). oneauto reads as the group: it can read and cannot write.
- The download is made by OneAuto (uid `oneauto`, the one with a network client) into the data partition. The root helper
  `oneauto-update` re-checks the bundle's Ed25519 signature and the SHA-256 itself before it writes a slot
  (`install::admit`), so **the integrity of an update does not depend on where its bytes sat**.
- The data partition also holds settings, the log, tracks and the library's index: a download that fills it breaks them,
  which is why `RESERVE` (16 MB) is kept free and an earlier bundle is deleted first.

## Options looked at

| Option | What it takes | Why not (or why later) |
|---|---|---|
| **A. Remount p4 read-write for the download** (root, briefly), OneAuto writes into one directory | `mount -o remount,rw`, a staging directory, then remount read-only | exFAT has **no per-directory permissions**: the mount's `uid`, `gid` and masks apply to the whole filesystem. To let uid `oneauto` write one directory the whole volume would have to be mounted writable by it (`gid` write bits), so a compromised OneAuto could rewrite or delete every song and map for the length of the download. That is exactly what the read-only mount prevents. Rejected |
| **B. Root downloads into p4** | A root process with a network client, or root receives the bytes from OneAuto over a socket and writes them, with remount,rw around it | Keeps OneAuto from writing, but adds a privileged data path for hundreds of megabytes (a parser and a stream handler running as root, the thing the helper split exists to avoid), and still needs the rw window below |
| **C. Any rw window on p4** | Any of the above | exFAT is not journalled. A power cut while it is writable (a car's ignition off, a battery cut-off, the grace period running out mid-download) leaves the dirty flag set and can corrupt the volume that holds the user's music and maps. The read-only mount is also the reason p4 survives every sudden power-off. A download takes minutes and is the worst time: the car is being driven. Rejected, not worth the risk for a convenience |
| **D. Staging in RAM (tmpfs under /run)** | A size-limited tmpfs for the part file | A Pi 4 with 2 GB has the room (a bundle is well under 200 MB), but the download is lost at every reboot, so a flaky connection in the car would never finish, and it competes with the video and map caches. Possible later as an *extra* fallback when the data partition is short and the download is small |
| **E. A larger data partition** | A new image layout (`genimage.cfg`), p3 bigger than 128 MB | The right long-term fix: it needs a re-flash, and p4's start (4300 MiB) and the partition plan are fixed by the card layout (`oneauto-storage` P4_START). Worth doing at the next layout change |
| **F. Resume and clean up better** | Already there: resumable part file, the old bundle deleted when the room is short | Does not help when the bundle itself plus the 16 MB reserve is more than the free space |

## What was changed

- `DlError::NoRoom` says what is needed and what is free, and names the two routes that work: the card's music partition
  and a USB stick (`download.rs`). The update page's hint says the same (`ui.rs`).
- The update scan already offers a bundle found on p4 or any USB drive; nothing about it changed.

## If it is ever revisited

The real gain is option E, a larger data partition at the next re-flash. The other candidate is to stream the bundle straight
into the inactive root slot while verifying the signature and SHA-256 as it arrives, which needs no download folder at all:
`install::admit` would have to be taught to verify a stream, a bigger change for the update helper's owner to decide.
Neither needs p4 to be writable, and neither should.
