//! Open event streams (security assessment 2026-11-10 WF-79).
//!
//! Every server-sent event stream holds a task, a Redis subscriber connection
//! and a periodic database poll. A slot is taken per stream, bounded per owner
//! and in total, and released when the stream ends; a stream also ends after
//! [`MAX_STREAM_LIFETIME`], so the client reconnects and its session is
//! checked again.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// Streams one owner (an account, a guest, or one channel set) may hold.
pub const MAX_STREAMS_PER_OWNER: usize = 8;
/// Streams the process holds at once (each holds one Redis connection).
pub const MAX_STREAMS_TOTAL: usize = 2_000;
/// How long one stream lives before the client must reconnect.
pub const MAX_STREAM_LIFETIME: Duration = Duration::from_secs(30 * 60);

#[derive(Default)]
struct Slots {
    total: usize,
    per_owner: HashMap<String, usize>,
}

fn slots() -> &'static Mutex<Slots> {
    static SLOTS: OnceLock<Mutex<Slots>> = OnceLock::new();
    SLOTS.get_or_init(|| Mutex::new(Slots::default()))
}

/// One open stream; dropping it frees the slot.
#[derive(Debug)]
pub struct StreamSlot {
    owner: String,
}

impl Drop for StreamSlot {
    fn drop(&mut self) {
        let mut slots = slots().lock().unwrap_or_else(|e| e.into_inner());
        slots.total = slots.total.saturating_sub(1);
        if let Some(count) = slots.per_owner.get_mut(&self.owner) {
            *count -= 1;
            if *count == 0 {
                slots.per_owner.remove(&self.owner);
            }
        }
    }
}

/// A slot for `owner`, or `None` when the owner or the process is at its
/// limit.
pub fn acquire(owner: &str) -> Option<StreamSlot> {
    acquire_within(owner, MAX_STREAMS_PER_OWNER, MAX_STREAMS_TOTAL)
}

fn acquire_within(owner: &str, per_owner: usize, total: usize) -> Option<StreamSlot> {
    let mut slots = slots().lock().unwrap_or_else(|e| e.into_inner());
    let held = slots.per_owner.get(owner).copied().unwrap_or(0);
    if held >= per_owner || slots.total >= total {
        return None;
    }
    slots.total += 1;
    slots.per_owner.insert(owner.to_owned(), held + 1);
    Some(StreamSlot { owner: owner.to_owned() })
}

/// Streams open right now (tests and diagnostics).
pub fn open_streams() -> usize {
    slots().lock().unwrap_or_else(|e| e.into_inner()).total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_are_bounded_per_owner_and_released_on_drop() {
        let owner = format!("test-owner-{}", std::process::id());
        let held: Vec<StreamSlot> = (0..MAX_STREAMS_PER_OWNER).map(|_| acquire(&owner).unwrap()).collect();
        assert!(acquire(&owner).is_none(), "the owner is at its limit");
        assert!(acquire(&format!("{owner}-other")).is_some(), "another owner is not");
        drop(held);
        assert!(acquire(&owner).is_some());
        assert!(acquire_within("x", 10, 0).is_none(), "the process total applies");
    }
}
