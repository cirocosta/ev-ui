//! The queue in front of the handler, free of OS types so that its rules
//! can be tested.
//!
//! Rules: one item runs at a time; an item offered while one runs waits
//! and runs after it, in order; nothing but `Start` runs before `Start`
//! has run, and what arrived early follows it (a URL the system hands over
//! before `applicationDidFinishLaunching`).

use std::collections::VecDeque;

/// See the module contract.
pub(super) struct Inbox<T> {
    busy: bool,
    started: bool,
    queue: VecDeque<T>,
    early: Vec<T>,
}

impl<T> Inbox<T> {
    pub(super) fn new() -> Self {
        Self {
            busy: false,
            started: false,
            queue: VecDeque::new(),
            early: Vec::new(),
        }
    }

    pub(super) fn has_queued(&self) -> bool {
        !self.queue.is_empty()
    }

    /// visit pending callbacks in delivery order, including early arrivals.
    pub(super) fn retain_mut(&mut self, mut keep: impl FnMut(&mut T) -> bool) {
        self.queue.retain_mut(&mut keep);
        self.early.retain_mut(keep);
    }

    /// Offers an item. `Some` means the caller must run it now and then
    /// call [`finished`](Self::finished); `None` means the inbox kept it.
    pub(super) fn offer(&mut self, item: T, is_start: bool) -> Option<T> {
        if !self.started && !is_start {
            self.early.push(item);
            return None;
        }
        if self.busy {
            self.queue.push_back(item);
            return None;
        }
        self.busy = true;
        self.started |= is_start;
        Some(item)
    }

    /// The caller ran an item. Returns the next one to run, or `None` when
    /// the inbox is idle again.
    pub(super) fn finished(&mut self, was_start: bool) -> Option<T> {
        if was_start {
            self.queue.extend(self.early.drain(..));
        }
        let next = self.queue.pop_front();
        self.busy = next.is_some();
        next
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `item` and everything it queues, `during` being what arrives
    /// while the first item runs. Returns the order of execution.
    fn run(inbox: &mut Inbox<u32>, item: u32, start: u32, during: &[u32]) -> Vec<u32> {
        let mut order = Vec::new();
        let Some(mut current) = inbox.offer(item, item == start) else {
            return order;
        };
        let mut first = true;
        loop {
            order.push(current);
            if first {
                for &late in during {
                    assert!(inbox.offer(late, false).is_none());
                }
                first = false;
            }
            match inbox.finished(current == start) {
                Some(next) => current = next,
                None => break,
            }
        }
        order
    }

    #[test]
    fn items_offered_while_busy_run_in_order_afterwards() {
        let mut inbox = Inbox::new();
        assert_eq!(run(&mut inbox, 0, 0, &[]), [0]);
        assert_eq!(run(&mut inbox, 1, 0, &[2, 3]), [1, 2, 3]);
        assert_eq!(run(&mut inbox, 4, 0, &[]), [4]);
    }

    #[test]
    fn nothing_runs_before_start_and_early_items_follow_it() {
        let mut inbox = Inbox::new();
        // an open-urls request arrives before the app finished launching.
        assert!(inbox.offer(10, false).is_none());
        assert!(inbox.offer(11, false).is_none());
        // start runs first; what it queued comes before the early items,
        // because it was offered first.
        assert_eq!(run(&mut inbox, 0, 0, &[5]), [0, 5, 10, 11]);
        assert_eq!(run(&mut inbox, 12, 0, &[]), [12]);
    }
}
