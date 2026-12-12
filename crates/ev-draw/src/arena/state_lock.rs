//! on Linux, first contention in `parking_lot` can allocate its parking
//! table on the render thread. on macOS a caller can spend 10 ms yielding
//! before it parks. use native mutexes and give a waiting caller a turn
//! between groups of short holds by the draining worker.

use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError};

use super::State;

// unlock every batch, but amortize the cost of a contended handoff
// across four batches (at most 1024 releases).
const HANDOFF_BATCHES: u8 = 4;

#[cfg_attr(target_os = "linux", derive(Default))]
pub(super) struct StateLock {
    data: Mutex<State>,
    turn: Mutex<()>,
}

#[cfg(target_os = "macos")]
impl Default for StateLock {
    fn default() -> Self {
        let lock = Self {
            data: Mutex::default(),
            turn: Mutex::default(),
        };
        // macOS initializes these lazily. pay both allocations at open.
        drop(lock.data.lock());
        drop(lock.turn.lock());
        lock
    }
}

impl StateLock {
    pub(super) fn lock(&self) -> MutexGuard<'_, State> {
        match self.data.try_lock() {
            Ok(st) => st,
            Err(TryLockError::Poisoned(err)) => err.into_inner(),
            Err(TryLockError::WouldBlock) => {
                // keep the turn only until we own the allocator.
                let _turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
                self.data.lock().unwrap_or_else(PoisonError::into_inner)
            }
        }
    }

    pub(super) fn finish_batch(&self, mut st: MutexGuard<'_, State>) {
        st.batches_since_turn += 1;
        if st.batches_since_turn == HANDOFF_BATCHES {
            st.batches_since_turn = 0;
            // release first. the caller holding the turn needs data, and
            // must acquire it before this worker can start another batch.
            drop(st);
            drop(self.turn.lock());
        }
    }
}

#[test]
fn queued_caller_owns_state_before_the_worker_continues() {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let lock = StateLock::default();
    for _ in 1..HANDOFF_BATCHES {
        lock.finish_batch(lock.lock());
    }
    let st = lock.lock();
    let (release, proceed) = mpsc::sync_channel(0);
    std::thread::scope(|scope| {
        let lock = &lock;
        scope.spawn(move || {
            let _hold = lock.lock();
            proceed.recv_timeout(Duration::from_secs(5)).unwrap();
        });
        // enter the handoff only once the caller is waiting for data.
        let start = Instant::now();
        while lock.turn.try_lock().is_ok() {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::yield_now();
        }
        lock.finish_batch(st);
        let owned = matches!(lock.data.try_lock(), Err(TryLockError::WouldBlock));
        release.send(()).unwrap();
        assert!(owned);
    });
}
