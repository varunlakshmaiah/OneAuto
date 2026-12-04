# Core isolation for video and audio pacing

Settings > System > **Performance** (`performance = "dedicated"` in settings.toml; default `off`) is the opt-in. It is the
`isolate_cores` switch the roadmap asked for: one setting, not two.

What it does (`crates/oneauto/src/performance.rs`, run every 2 s by the power thread, no reboot):

- **Affinity.** On four cores (a Pi 4) the `display` thread (composes, paces and presents video), the `audio` thread (mixer
  and output) and GStreamer's decoder threads (`dec:`, `parse:`, `src:`) are pinned to core 3 with `sched_setaffinity`; every
  other OneAuto thread to cores 0-2. Two or three cores: the last core. One core: nothing is done. Off: every thread may
  use every core again.
- **Real-time audio (new in 0.19.0).** The `audio` thread also moves to `SCHED_FIFO` priority 20 (with `SCHED_RESET_ON_FORK`),
  so a busy video or UI thread never delays a mixer period. This needs `CAP_SYS_NICE` (or `RLIMIT_RTPRIO`). When the kernel
  refuses (`EPERM`), the thread stays in the normal class, one line is logged, it is not asked again, and the pinning still
  applies. Off puts it back in the normal class. The mixer blocks on the device each period, so it cannot starve other
  threads; a thread that spins in a real-time class could, which is why only that one thread gets it.
- **Not done on purpose:** `isolcpus=3 nohz_full=3 rcu_nocbs=3` on the kernel command line would keep the scheduler's other
  work (kernel threads, interrupts) off core 3 too. It is NOT in `cmdline.txt`: that changes boot behaviour for everyone and
  needs a measured boot and playback test on a Pi first. Without it the pinning keeps OneAuto's own threads apart, which is
  most of the benefit; with it, add the three words to `cmdline.txt` by hand.

Tests: the mask logic runs against a fake thread layer (plans for 1-8 cores, name matching, a refusing kernel, off resets)
and the real `/proc` listing; `power::tests` checks the setting end to end with a fake. Nothing was measured on a Pi.
