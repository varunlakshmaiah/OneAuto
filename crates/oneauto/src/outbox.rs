// SPDX-License-Identifier: GPL-3.0-or-later
//! The session outbox: other threads (input, mic) hand the session thread ready-made messages,
//! and it drains them on every loop pass (R20).

use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use aa_session::message::Message;

/// Messages queued at most; past that, `send` refuses.
const CAPACITY: usize = 256;

/// The sending end, shared by clones. It holds the running session's queue, or none between sessions.
#[derive(Clone, Default)]
pub struct Outbox {
    slot: Arc<Mutex<Option<SyncSender<Message>>>>,
    generation: Arc<AtomicU64>,
}

impl Outbox {
    pub fn new() -> Self {
        Self::default()
    }

    /// False when no session runs or its queue is full. Never blocks.
    pub fn send(&self, m: Message) -> bool {
        self.slot().as_ref().is_some_and(|tx| tx.try_send(m).is_ok())
    }

    /// `send`, refused too once the generation is no longer `generation`: a queue opened since it was
    /// read, so what `m` follows (a touch's Down, say) never reached the phone.
    pub fn send_in(&self, generation: u64, m: Message) -> bool {
        let slot = self.slot(); // `open` bumps the generation under this lock
        self.generation() == generation && slot.as_ref().is_some_and(|tx| tx.try_send(m).is_ok())
    }

    /// Bumped by every `open`, so a sender can tell that a new session started or the input channel opened.
    pub fn generation(&self) -> u64 {
        self.generation.load(SeqCst)
    }

    /// A new session's queue, or a renewed one when the phone opens the input channel. It replaces
    /// the previous one, whose unsent messages are dropped.
    pub fn open(&self) -> OutboxRx {
        let (tx, rx) = sync_channel(CAPACITY);
        let mut slot = self.slot();
        *slot = Some(tx);
        self.generation.fetch_add(1, SeqCst); // under the lock: a send sees the new queue and generation together
        OutboxRx(rx)
    }

    /// No session: sends are refused until the next `open`.
    pub(crate) fn close(&self) {
        *self.slot() = None;
    }

    fn slot(&self) -> MutexGuard<'_, Option<SyncSender<Message>>> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The session thread's end of the queue.
pub struct OutboxRx(Receiver<Message>);

impl OutboxRx {
    pub fn try_recv(&self) -> Option<Message> {
        self.0.try_recv().ok()
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn msg(i: u8) -> Message {
        Message::new(8, true, false, 0x8001, &[i])
    }

    #[test]
    fn send_without_session_is_refused() {
        assert!(!Outbox::new().send(msg(0)));
    }

    #[test]
    fn stale_messages_never_reach_the_next_session() {
        let outbox = Outbox::new();
        let _old = outbox.open();
        let g = outbox.generation();
        assert!((0..3).all(|i| outbox.send(msg(i))));
        let rx = outbox.open();
        assert_eq!(rx.try_recv(), None);
        assert_eq!(outbox.generation(), g + 1);
    }

    /// T9: a sender that read the generation before a new queue opened is refused, so the input gate
    /// never counts a Down the phone did not get.
    #[test]
    fn send_in_refuses_once_the_generation_moved() {
        let outbox = Outbox::new();
        let _old = outbox.open();
        let g = outbox.generation();
        assert!(outbox.send_in(g, msg(0)));
        let rx = outbox.open(); // the phone opened the input channel
        assert!(!outbox.send_in(g, msg(1)), "read before the open: refused");
        assert!(outbox.send_in(g + 1, msg(2)));
        assert_eq!((rx.try_recv(), rx.try_recv()), (Some(msg(2)), None));
    }

    #[test]
    fn full_outbox_refuses_without_blocking() {
        let outbox = Outbox::new();
        let _rx = outbox.open();
        assert!((0..256).all(|i| outbox.send(msg(i as u8))));
        let t = Instant::now();
        assert!(!outbox.send(msg(0)));
        assert!(t.elapsed() < Duration::from_millis(1), "took {:?}", t.elapsed());
    }
}
