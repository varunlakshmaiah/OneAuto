// SPDX-License-Identifier: GPL-3.0-or-later
//! Thread panics: one log line each, which the checklist's journal greps find (raw stderr they
//! miss), and in-process restarts for the threads that may panic on what a phone or a device sends.

use std::any::Any;
use std::panic::{AssertUnwindSafe, Location, catch_unwind};
use std::time::Duration;

/// How long a thread that panicked waits before it runs again, so a panic a message is no busy loop.
const BACKOFF: Duration = Duration::from_secs(1);

/// Logs every panic as an error, then does what the default hook does (stderr, the backtrace note).
pub fn log_panics() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!("{}", panic_line(std::thread::current().name(), info.payload(), info.location()));
        default(info);
    }));
}

/// "<thread name> thread panicked: <payload> at <location>".
pub fn panic_line(thread: Option<&str>, payload: &dyn Any, location: Option<&Location>) -> String {
    let text = payload.downcast_ref::<&str>().copied().or_else(|| payload.downcast_ref::<String>().map(String::as_str));
    let at = location.map_or("an unknown place".into(), Location::to_string);
    format!("{} thread panicked: {} at {at}", thread.unwrap_or("unnamed"), text.unwrap_or("(no message)"))
}

/// Runs `body` until it returns. After a panic it runs it again, 1 s later. Not `exit`: a panic the
/// phone's data sets off would take the video down with it, again and again.
pub fn restarting(name: &str, mut body: impl FnMut()) {
    while catch_unwind(AssertUnwindSafe(&mut body)).is_err() {
        std::thread::sleep(BACKOFF);
        log::error!("{name} thread restarted after a panic");
    }
}
