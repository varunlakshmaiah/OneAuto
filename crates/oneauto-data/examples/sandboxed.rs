// SPDX-License-Identifier: GPL-3.0-or-later
//! Runs a command under OneAuto's seccomp filter (S-M6), which every process it starts inherits. The test suite under
//! the filter: `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=$PWD/target/debug/examples/sandboxed cargo test --workspace`
//! (build it first with `cargo build -p oneauto-data --example sandboxed`).

#[cfg(target_os = "linux")]
fn main() {
    use std::os::unix::process::CommandExt;
    let mut args = std::env::args_os().skip(1);
    let cmd = args.next().expect("usage: sandboxed COMMAND [ARGS]");
    oneauto_data::sandbox::install().expect("the filter");
    let e = std::process::Command::new(cmd).args(args).exec();
    eprintln!("sandboxed: {e}");
    std::process::exit(127);
}

#[cfg(not(target_os = "linux"))]
fn main() {}
