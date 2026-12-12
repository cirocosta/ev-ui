//! The pending timers by token. Each setting of a token gets a new
//! generation, and a fire carries the generation it was armed with, so a
//! fire that was queued before the token moved (or was cancelled) is
//! recognized as stale and ignored. Without that, the stale fire would
//! remove the new timer from the table.

use std::collections::HashMap;

/// Timers keyed by token, each with the generation that armed it.
pub(super) struct Timers<T> {
    map: HashMap<u64, (u64, T)>,
    next: u64,
}

impl<T> Timers<T> {
    pub(super) fn new() -> Self {
        Self {
            map: HashMap::new(),
            next: 0,
        }
    }

    /// A generation that no earlier setting used.
    pub(super) fn next_generation(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    /// Stores the timer for `token`, returning the one it displaces.
    pub(super) fn insert(&mut self, token: u64, generation: u64, timer: T) -> Option<T> {
        self.map.insert(token, (generation, timer)).map(|(_, t)| t)
    }

    /// Drops the timer for `token`, returning it.
    pub(super) fn cancel(&mut self, token: u64) -> Option<T> {
        self.map.remove(&token).map(|(_, t)| t)
    }

    /// A fire for `token` armed at `generation`. True, and the timer is
    /// gone, when it is the current one; false for a stale fire.
    pub(super) fn fire(&mut self, token: u64, generation: u64) -> bool {
        match self.map.get(&token) {
            Some((current, _)) if *current == generation => {
                self.map.remove(&token);
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stale_fire_leaves_the_moved_timer_alone() {
        let mut timers = Timers::new();
        let old = timers.next_generation();
        timers.insert(7, old, "first");
        // the handler moves the token while the first fire is queued.
        let new = timers.next_generation();
        assert_eq!(timers.insert(7, new, "second"), Some("first"));
        assert!(!timers.fire(7, old));
        assert!(timers.fire(7, new));
        assert!(!timers.fire(7, new));
    }

    #[test]
    fn a_cancelled_timer_ignores_its_queued_fire() {
        let mut timers = Timers::new();
        let g = timers.next_generation();
        timers.insert(1, g, ());
        assert_eq!(timers.cancel(1), Some(()));
        assert!(!timers.fire(1, g));
        assert_eq!(timers.cancel(1), None);
    }
}
