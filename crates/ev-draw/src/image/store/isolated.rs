//! One bounded slow-loader lane, sharing the normal image table and budgets.

use std::sync::Arc;

#[cfg(test)]
use super::{AtomicUsize, Ordering};
use super::{Entry, ImageKey, ImageStore, Job, Kind, LoadCtx, Pixels, Shared};

const PENDING: usize = 32;
pub(super) const BUSY: &str = "Image loader is busy";
pub(super) const UNAVAILABLE: &str = "Image loader is unavailable";
pub(super) const CONFLICT: &str = "Image key uses a different loader class";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Class {
    Normal,
    Isolated,
}

impl Shared {
    /// The caller holds the table lock; startup and queue admission are
    /// serialized so no other isolated job can precede a failed spawn.
    pub(super) fn start_isolated(
        self: &Arc<Self>,
        entry: &mut Entry,
        key: ImageKey,
    ) -> Result<(), &'static str> {
        let mut queue = self.queue.lock();
        let reason = if queue.shutdown {
            Some(UNAVAILABLE)
        } else if queue.isolated.len() >= PENDING {
            Some(BUSY)
        } else if !queue.isolated_started && self.spawn_isolated().is_err() {
            Some(UNAVAILABLE)
        } else {
            None
        };
        if let Some(reason) = reason {
            entry.kind = Kind::Failed;
            entry.failed = Some(reason.into());
            if reason != BUSY {
                entry.loader = None;
            }
            return Err(reason);
        }
        queue.isolated_started = true;
        entry.kind = Kind::Loading;
        queue.isolated.push_back(Job {
            key,
            class: entry.class,
            incarnation: entry.incarnation,
        });
        drop(queue);
        self.isolated_work.notify_one();
        Ok(())
    }

    fn spawn_isolated(self: &Arc<Self>) -> std::io::Result<()> {
        #[cfg(test)]
        if self.fail_isolated_spawn.load(Ordering::Relaxed) {
            return Err(std::io::Error::other("test spawn failure"));
        }
        let shared = Arc::clone(self);
        std::thread::Builder::new()
            .name("ev-image-isolated".into())
            .spawn(move || shared.work_loop(Class::Isolated))
            .map(|_| ())
    }

    #[cfg(test)]
    pub(super) fn waiting(&self, class: Class) -> &AtomicUsize {
        match class {
            Class::Normal => &self.waiting_normal,
            Class::Isolated => &self.waiting_isolated,
        }
    }
}

impl ImageStore {
    /// Starts a loader on a separate lazy worker. It cannot occupy a normal
    /// image worker. Initial loads and eviction reloads use the same FIFO,
    /// bounded to 32 waiting keys and one running job per store.
    ///
    /// Rejection records a terminal failed state and wakes the application;
    /// it does not retry or move work to the normal pool. A key already in
    /// the normal class is left unchanged and returns an error. An existing
    /// isolated key is unchanged, including an earlier terminal failure.
    pub fn request_isolated(
        &self,
        key: ImageKey,
        loader: impl Fn(&LoadCtx<'_>) -> Result<Pixels, String> + Send + Sync + 'static,
    ) -> Result<(), &'static str> {
        self.begin(key, None, Arc::new(loader), true, Class::Isolated)
    }

    /// Whether queue admission refused this isolated loader before it ran.
    pub fn isolated_can_retry(&self, key: ImageKey) -> bool {
        self.shared()
            .table
            .read()
            .map
            .get(&key)
            .is_some_and(|entry| {
                entry.class == Class::Isolated
                    && entry.kind == Kind::Failed
                    && entry.loader.is_some()
            })
    }

    /// Explicitly retries an isolated loader refused before it ran.
    pub fn retry_isolated(&self, key: ImageKey) -> bool {
        let shared = self.shared();
        let mut table = shared.table.write();
        let Some(entry) = table.map.get_mut(&key) else {
            return false;
        };
        if entry.class != Class::Isolated || entry.kind != Kind::Failed || entry.loader.is_none() {
            return false;
        }
        if shared.start_isolated(entry, key).is_err() {
            return false;
        }
        entry.failed = None;
        table.changed_watched(key);
        drop(table);
        shared.notify();
        true
    }

    /// Installs a reusable isolated loader without starting it. The owner
    /// must remove the private key before dropping the loader's inputs.
    pub fn register_isolated(
        &self,
        key: ImageKey,
        loader: impl Fn(&LoadCtx<'_>) -> Result<Pixels, String> + Send + Sync + 'static,
    ) -> Result<(), &'static str> {
        self.begin(key, None, Arc::new(loader), false, Class::Isolated)?;
        // reserve at registration, not during paint or for normal-only stores
        let mut queue = self.shared().queue.lock();
        let spare = PENDING - queue.isolated.len();
        queue.isolated.reserve(spare);
        Ok(())
    }

    /// Replaces a private isolated image with a new load, without allocating
    /// a job or loader. Refuses if the lane has not started, is full, or this
    /// key is loading or failed. The caller must serialize changes to its
    /// loader inputs with this call and must not draw the old image afterward.
    pub fn refresh_isolated(&self, key: ImageKey) -> bool {
        let shared = self.shared();
        let mut table = shared.table.write();
        let Some(entry) = table.map.get(&key) else {
            return false;
        };
        if entry.class != Class::Isolated || entry.loader.is_none() || entry.kind == Kind::Loading {
            return false;
        }
        let mut queue = shared.queue.lock();
        if !queue.isolated_started
            || queue.shutdown
            || queue.isolated_retired.is_some()
            || queue.isolated.len() >= PENDING
            || queue.isolated.len() == queue.isolated.capacity()
        {
            return false;
        }
        let incarnation = table.incarnation();
        table.rearm();
        let entry = table.map.get_mut(&key).unwrap();
        let next = Entry::new(
            Kind::Loading,
            entry.loader.take(),
            shared.now(),
            incarnation,
            Class::Isolated,
        );
        let retired = std::mem::replace(entry, next);
        table.texture_bytes -= retired.image.as_ref().map_or(0, super::Image::bytes);
        table.decoded_bytes -= retired.decoded.as_ref().map_or(0, |pixels| pixels.bytes());
        queue.isolated.push_back(Job {
            key,
            class: Class::Isolated,
            incarnation,
        });
        // keep the old payload off the paint thread, even if this job
        // is removed from the queue before the worker sees it.
        queue.isolated_retired = Some(retired);
        drop(queue);
        drop(table);
        shared.isolated_work.notify_one();
        true
    }
}
