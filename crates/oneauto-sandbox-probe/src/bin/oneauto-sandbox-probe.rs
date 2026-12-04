// SPDX-License-Identifier: GPL-3.0-or-later
//! `oneauto-sandbox-probe filters PID` prints `filters=N` and `call=allow|deny|unknown` per probe call (as root);
//! `oneauto-sandbox-probe connect PATH` exits 0 if a connection to that Unix socket is accepted (as the caller's uid).
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let code = match (a.get(1).map(String::as_str), a.get(2)) {
        (Some("filters"), Some(p)) => match p.parse() {
            Ok(pid) => match oneauto_sandbox_probe::filters_of(pid) {
                Ok(f) => {
                    print!("{}", oneauto_sandbox_probe::report(&f));
                    0
                }
                Err(e) => {
                    eprintln!("oneauto-sandbox-probe: {e}");
                    1
                }
            },
            Err(_) => 2,
        },
        (Some("connect"), Some(p)) => match std::os::unix::net::UnixStream::connect(p) {
            Ok(_) => 0,
            Err(e) => {
                eprintln!("oneauto-sandbox-probe: connect {p}: {e}");
                1
            }
        },
        _ => {
            eprintln!("usage: oneauto-sandbox-probe filters PID | connect PATH");
            2
        }
    };
    std::process::exit(code);
}
