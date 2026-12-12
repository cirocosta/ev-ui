//! Image registrations owned by the prepared chunks that can draw them.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};

use super::{
    Class, Entry, Handle, Image, ImageKey, ImageStore, Kind, LoadCtx, Pixels, ScopedWatch,
};

pub(super) const OWNERSHIP_CONFLICT: &str = "Image key uses a different registration lifetime";

/// Keeps one shared image registration reloadable. The last owner removes
/// the registration, while a worker or GPU frame can finish with its own
/// loader or pixel handle.
#[must_use]
pub struct ImageRegistration {
    handle: Weak<Handle>,
    key: ImageKey,
    incarnation: u64,
}

/// Resident data detached from a cancelled registration for deferred destruction.
pub struct RetiredImage {
    image: Option<Image>,
    decoded: Option<Arc<Pixels>>,
}

impl RetiredImage {
    fn from_entry(entry: Entry) -> Option<Self> {
        (entry.image.is_some() || entry.decoded.is_some()).then_some(Self {
            image: entry.image,
            decoded: entry.decoded,
        })
    }

    /// Conservative resident charge; the two handles may share CPU pixels.
    pub fn bytes(&self) -> usize {
        self.image.as_ref().map_or(0, Image::bytes)
            + self.decoded.as_ref().map_or(0, |pixels| pixels.bytes())
    }
}

impl ImageRegistration {
    pub fn key(&self) -> ImageKey {
        self.key
    }

    /// Arms a row's watch after the application recorded it, and reports an
    /// earlier failure if the worker finished before that record was ready.
    pub fn watch_failure(&self) {
        self.watch_result(false);
    }

    /// Also reports readiness, for a row with a control that requires pixels.
    pub fn watch_ready(&self) {
        self.watch_result(true);
    }

    fn watch_result(&self, ready: bool) {
        let Some(handle) = self.handle.upgrade() else {
            return;
        };
        let finished = {
            let mut table = handle.shared.table.write();
            let Some(entry) = table.map.get_mut(&self.key) else {
                return;
            };
            if entry.incarnation != self.incarnation {
                return;
            }
            entry.watched = true;
            let finished = entry.kind == Kind::Failed || (ready && entry.kind == Kind::Ready);
            if ready && !finished {
                entry.scoped_watch = ScopedWatch::Ready;
            } else if entry.scoped_watch == ScopedWatch::None {
                entry.scoped_watch = ScopedWatch::Failure;
            }
            if finished {
                table.changed_watched(self.key);
            }
            finished
        };
        if finished {
            handle.shared.notify();
        }
    }

    /// Hands this owner to the normal image worker without freeing pixels
    /// on the caller. If the single retirement slot is busy, keep the owner
    /// and retry after the worker wakes the view.
    pub fn try_retire(self) -> Result<(), Self> {
        let Some(handle) = self.handle.upgrade() else {
            return Ok(());
        };
        let shared = &handle.shared;
        let mut queue = shared.queue.lock();
        if queue.shutdown || queue.normal_retired.is_some() {
            return Err(self);
        }
        queue.normal_retired = Some(self);
        drop(queue);
        shared.ensure_threads();
        shared.work.notify_one();
        Ok(())
    }

    /// Retains a ready registration for deferred retirement, or releases it
    /// immediately. Classification and release share the publication lock.
    /// Detached pixels go into `retired`; cancelled loaders drop immediately.
    pub fn retain_ready(&mut self, retired: &mut Vec<RetiredImage>) -> bool {
        let (kept, removed) = self.release(true);
        if !kept {
            self.handle = Weak::new();
        }
        retired.extend(removed.and_then(RetiredImage::from_entry));
        kept
    }

    /// Releases this owner now but hands any last-owner resident data back
    /// for deferred destruction. Reload ownership is not part of the payload.
    pub fn detach(mut self) -> Option<RetiredImage> {
        let (_, removed) = self.release(false);
        self.handle = Weak::new();
        removed.and_then(RetiredImage::from_entry)
    }

    // Return the intact entry so resident data is never dropped under this lock.
    fn release(&self, keep_ready: bool) -> (bool, Option<Entry>) {
        let Some(handle) = self.handle.upgrade() else {
            return (false, None);
        };
        let (removed, notify) = {
            let mut table = handle.shared.table.write();
            let Some(entry) = table.map.get_mut(&self.key) else {
                return (false, None);
            };
            if entry.incarnation != self.incarnation {
                return (false, None);
            }
            if keep_ready && entry.kind == Kind::Ready {
                return (true, None);
            }
            entry.owners -= 1;
            if entry.owners != 0 {
                return (false, None);
            }
            let notify = entry.scoped_watch != ScopedWatch::None;
            let loading = entry.kind == Kind::Loading;
            if notify {
                // A watcher can discard its notes even if a load never
                // completed with this registration still present.
                table.changed.push(self.key);
            }
            // retire queued work with its final owner, not just its pixels. running
            // loaders retain their own handles and incarnation validation.
            if loading {
                let mut queue = handle.shared.queue.lock();
                #[cfg(test)]
                {
                    queue.scoped_retire_visits += queue.jobs.len();
                }
                queue
                    .jobs
                    .retain(|job| job.key != self.key || job.incarnation != self.incarnation);
            }
            (table.remove(self.key), notify)
        };
        if notify {
            handle.shared.notify();
        }
        (false, removed)
    }
}

impl Drop for ImageRegistration {
    fn drop(&mut self) {
        drop(self.release(false));
    }
}

impl ImageStore {
    /// Advances whenever a scoped image becomes ready, including after
    /// eviction. An application can request a frame without preparing rows.
    pub fn scoped_ready_generation(&self) -> u64 {
        self.shared().scoped_ready.load(Ordering::Acquire)
    }

    /// Registers a reloadable image until the last returned owner drops.
    /// Other owners of the same key share its loader, pixels, and workers.
    /// As with `register`, a draw or explicit demand starts the load.
    ///
    /// A key with a persistent registration cannot share a scoped owner.
    pub fn register_scoped(
        &self,
        key: ImageKey,
        size: Option<(u32, u32)>,
        loader: impl Fn(&LoadCtx<'_>) -> Result<Pixels, String> + Send + Sync + 'static,
    ) -> Result<ImageRegistration, &'static str> {
        let shared = self.shared();
        let mut table = shared.table.write();
        let incarnation = if let Some(entry) = table.map.get_mut(&key) {
            if entry.owners == 0 {
                return Err(OWNERSHIP_CONFLICT);
            }
            entry.owners = entry.owners.checked_add(1).expect("image owners exhausted");
            if entry.size.is_none() {
                entry.size = size;
            }
            entry.incarnation
        } else {
            let incarnation = table.incarnation();
            let mut entry = Entry::new(
                Kind::Idle,
                Some(Arc::new(loader)),
                shared.now(),
                incarnation,
                Class::Normal,
            );
            entry.size = size;
            entry.owners = 1;
            table.map.insert(key, entry);
            incarnation
        };
        Ok(ImageRegistration {
            handle: Arc::downgrade(&self.handle),
            key,
            incarnation,
        })
    }
}
