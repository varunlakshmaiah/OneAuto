// SPDX-License-Identifier: GPL-3.0-or-later
//! The second screen's thread (docs/design/storage.md): its own KMS output (`SecondOutput`) and its own Slint window
//! (`ui::second::SecondUi`), fed by the display thread through one mutex: the settings, the look, the text the views show
//! and, for the mirror, the main screen's last frame. Nothing here runs unless the mode is not Off and a second display
//! is connected; a failure ends only this thread (the display thread starts it again a few seconds later). Untested on
//! hardware; the pictures are tested headless (tests/second.rs) and the connector choice with a fake sysfs (oneauto-screen).

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use oneauto_screen::second::{Second, SecondMode};

use super::{SecondCtx, SecondOutput};
use crate::ui::second::{SecondData, SecondUi, dim_percent, finish, mirror};

/// How often the picture is looked at: 10 a second (the second screen is a display, not a video).
pub const TICK: Duration = Duration::from_millis(100);

/// What the display thread gives the second one.
#[derive(Clone, Debug, Default)]
pub struct Shared {
    pub settings: Second,
    pub night: bool,
    pub core: String,
    pub scheme: String,
    pub data: SecondData,
    /// The main screen's last frame and its size, taken (not copied) by the second thread: the mirror's.
    pub frame: Option<(Vec<u8>, (u32, u32))>,
    pub stop: bool,
}

pub struct Handle {
    shared: Arc<Mutex<Shared>>,
    thread: Option<JoinHandle<()>>,
    running: Arc<AtomicBool>,
}

impl Handle {
    pub fn spawn(ctx: SecondCtx, first: Shared) -> std::io::Result<Self> {
        let shared = Arc::new(Mutex::new(first));
        let running = Arc::new(AtomicBool::new(true));
        let (s, r) = (shared.clone(), running.clone());
        let thread = std::thread::Builder::new().name("oneauto-second".into()).spawn(move || {
            let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(ctx, &s)));
            match done {
                Ok(Err(e)) => log::warn!("second screen: {e}"),
                Err(_) => log::error!("second screen: the thread panicked; it is started again"),
                Ok(Ok(())) => {}
            }
            r.store(false, Relaxed);
        })?;
        Ok(Handle { shared, thread: Some(thread), running })
    }

    /// Still running (the thread ends on an error or a stop).
    pub fn running(&self) -> bool {
        self.running.load(Relaxed)
    }

    pub fn update(&self, f: impl FnOnce(&mut Shared)) {
        f(&mut self.shared.lock().unwrap_or_else(PoisonError::into_inner));
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.update(|s| s.stop = true);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(ctx: SecondCtx, shared: &Mutex<Shared>) -> Result<(), String> {
    let mut out = SecondOutput::open(ctx)?;
    let panel = out.size();
    let mut ui: Option<SecondUi> = None;
    let mut up: Vec<u8> = Vec::new();
    let mut last: Option<(Second, bool, String, String, SecondData)> = None;
    let result = loop {
        let (settings, night, core, scheme, data, frame, stop) = {
            let mut s = shared.lock().unwrap_or_else(PoisonError::into_inner);
            (s.settings.clone(), s.night, s.core.clone(), s.scheme.clone(), s.data.clone(), s.frame.take(), s.stop)
        };
        if stop || settings.mode == SecondMode::Off {
            break Ok(());
        }
        let draw = settings.draw_size(panel.0, panel.1);
        let now = (settings.clone(), night, core.clone(), scheme.clone(), data.clone());
        let mirrored = settings.mode == SecondMode::Mirror;
        // A mirror redraws on a new frame; the others when what they show changed.
        let changed = if mirrored { frame.is_some() || last.as_ref().is_none_or(|l| l.0 != settings || l.1 != night) } else { last.as_ref() != Some(&now) };
        if changed {
            up.resize(draw.0 as usize * draw.1 as usize * 4, 0);
            match (mirrored, &frame) {
                (true, Some((src, size))) => mirror(src, *size, &mut up, draw),
                (true, None) => {} // the mode changed before a frame came: the last picture stays
                (false, _) => {
                    if ui.as_ref().is_none_or(|u| u.size() != draw) {
                        ui = Some(SecondUi::new(draw.0, draw.1, &core, &scheme));
                    }
                    if let Some(u) = ui.as_mut() {
                        u.set_look(&core, &scheme);
                        u.show(settings.mode, &data);
                        u.render_into(&mut up);
                    }
                }
            }
            finish(&up, draw, settings.rotation, dim_percent(&settings, night), out.buffer());
            if let Err(e) = out.present() {
                break Err(e);
            }
            last = Some(now);
        }
        std::thread::sleep(TICK);
    };
    out.close();
    result
}
