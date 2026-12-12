//! The image store: loads on worker threads, keeps what it loaded within
//! two byte budgets, and answers the UI thread without waiting.
//!
//! Threads and locks. Workers run the application's loader (decode,
//! rasterize) and the texture upload with no lock held; they take the table
//! lock only to read what to do and to install the result. The UI thread
//! takes the table's read lock to look a key up (`get` on a ready image,
//! `resolve`) and the write lock only to start a load or to evict, both
//! short. Nothing on the UI thread decodes, copies pixels, or waits for a
//! worker.
//!
//! Budgets. `textures` bounds the bytes of images the store holds (four a
//! pixel, whether they are GPU textures or pixels of the headless
//! renderer); `decoded` bounds the CPU copies it keeps to upload an evicted
//! texture again without decoding. When either is over, the entries drawn
//! longest ago lose that part first. An entry drawn in the last two frames
//! of a renderer that advances the clock is never evicted, so what the
//! current frame draws stays even over budget. An entry with neither part
//! is `Evicted`: asking for it again runs its loader again, off-thread.
//! Images from [`ImageStore::insert_rgba`] have no loader and are never
//! evicted; [`ImageStore::remove`] drops them.
//!
//! Handles outside the store (a renderer's frames in flight) keep their
//! texture alive past an eviction, so bytes alive can exceed the budget
//! for a frame or two; [`ImageStats::live_bytes`] counts them.

use std::any::Any;
use std::collections::VecDeque;
use std::panic::AssertUnwindSafe;
#[cfg(test)]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex, RwLock};
use rustc_hash::FxHashMap;

use super::{Image, ImageKey, ImageState, Live, Pixels};

mod isolated;
mod normal;
mod scoped;
use isolated::Class;
pub use scoped::{ImageRegistration, RetiredImage};

/// Makes the GPU texture of an image; a renderer attaches one.
pub trait TextureFactory: Send + Sync {
    /// Creates a texture holding `pixels`. Called on worker threads.
    fn create(&self, pixels: &Pixels) -> Result<Box<dyn Any + Send + Sync>, String>;
}

/// What the loader of a key can tell the store while it works.
pub struct LoadCtx<'a> {
    shared: &'a Arc<Shared>,
    job: Job,
}

impl LoadCtx<'_> {
    pub fn key(&self) -> ImageKey {
        self.job.key
    }

    /// Charges retained CPU pixels that the loader owns outside the image table.
    /// Refuses stale jobs and reservations that would exceed the decoded budget.
    pub fn reserve_decoded(&self, bytes: usize) -> Option<DecodedReservation> {
        let mut table = self.shared.table.write();
        if !table
            .map
            .get(&self.job.key)
            .is_some_and(|entry| self.job.matches(entry))
        {
            return None;
        }
        let total = table.decoded_bytes.checked_add(bytes)?;
        if total > self.shared.decoded_budget.load(Ordering::Relaxed) {
            return None;
        }
        table.decoded_bytes = total;
        Some(DecodedReservation {
            shared: Arc::downgrade(self.shared),
            bytes,
        })
    }

    /// Tells the size of the final image as soon as it is known (after
    /// reading a header), so rows can reserve their space before the
    /// pixels exist. The store wakes the application.
    pub fn set_size(&self, width: u32, height: u32) {
        self.set_bounds((width, height), None);
    }

    /// Publishes output size and, if supplied, oriented source pixel bounds.
    pub fn set_bounds(&self, size: (u32, u32), source: Option<(u32, u32)>) {
        let changed = {
            let mut table = self.shared.table.write();
            let changed = table.map.get_mut(&self.job.key).is_some_and(|entry| {
                if !self.job.matches(entry) {
                    return false;
                }
                let changed = entry.size != Some(size) || entry.source_size != source;
                entry.size = Some(size);
                entry.source_size = source;
                changed
            });
            if changed {
                table.changed_watched(self.job.key);
            }
            changed
        };
        if changed {
            self.shared.notify();
        }
    }
}

/// A charge against the decoded budget, held for the lifetime of the pixels.
/// Not evictable; the owner releases it by dropping this handle.
pub struct DecodedReservation {
    shared: Weak<Shared>,
    bytes: usize,
}

impl Drop for DecodedReservation {
    fn drop(&mut self) {
        if let Some(shared) = self.shared.upgrade() {
            shared.table.write().decoded_bytes -= self.bytes;
        }
    }
}

/// Runs off the UI thread and returns premultiplied pixels, or the reason
/// the image cannot be shown. It may run again after an eviction, so it
/// should hold a blob reference rather than megabytes of bytes.
pub type Loader = Arc<dyn Fn(&LoadCtx<'_>) -> Result<Pixels, String> + Send + Sync>;

/// How many bytes of images the store holds.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Budgets {
    /// CPU copies of decoded images, including externally retained backing.
    pub decoded: usize,
    /// Textures (and the pixels of the headless renderer).
    pub textures: usize,
}

impl Default for Budgets {
    fn default() -> Self {
        Self {
            decoded: 256 << 20,
            textures: 256 << 20,
        }
    }
}

/// What the store holds and did, see [`ImageStore::stats`].
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ImageStats {
    pub entries: usize,
    pub ready: usize,
    pub pending: usize,
    pub failed: usize,
    /// Bytes of images the store holds.
    pub texture_bytes: usize,
    pub decoded_bytes: usize,
    /// Textures alive anywhere: the store's and frames in flight.
    pub live_images: u64,
    pub live_bytes: u64,
    /// Loaders that returned pixels.
    pub loads: u64,
    pub load_failures: u64,
    /// Time the loaders took, all workers together.
    pub load_time: Duration,
    /// Textures made from kept pixels, without a loader run.
    pub uploads: u64,
    /// Entries that lost a texture or their pixels.
    pub evictions: u64,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum Kind {
    /// Registered; no load started.
    Idle,
    /// normal job awaiting capture by a worker
    Queued(u16),
    /// a running normal load or an admitted isolated load
    Loading,
    Ready,
    Failed,
    /// Nothing resident: the loader runs again, or the kept pixels upload.
    Evicted,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Admission {
    Request,
    Demand,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScopedWatch {
    None,
    Failure,
    Ready,
}

struct Entry {
    kind: Kind,
    class: Class,
    incarnation: u64,
    size: Option<(u32, u32)>,
    source_size: Option<(u32, u32)>,
    loader: Option<Loader>,
    image: Option<Image>,
    decoded: Option<Arc<Pixels>>,
    failed: Option<Arc<str>>,
    /// The clock when it was last drawn or asked for.
    used: AtomicU64,
    watched: bool,
    pinned: bool,
    /// Zero for persistent registrations.
    owners: usize,
    /// A scoped placement can be noted after its change has been drained.
    scoped_watch: ScopedWatch,
}

impl Entry {
    fn new(kind: Kind, loader: Option<Loader>, used: u64, incarnation: u64, class: Class) -> Self {
        Self {
            kind,
            class,
            incarnation,
            size: None,
            source_size: None,
            loader,
            image: None,
            decoded: None,
            failed: None,
            used: AtomicU64::new(used),
            watched: false,
            pinned: false,
            owners: 0,
            scoped_watch: ScopedWatch::None,
        }
    }
}

#[derive(Default)]
struct Table {
    map: FxHashMap<ImageKey, Entry>,
    next_incarnation: u64,
    texture_bytes: usize,
    decoded_bytes: usize,
    changed: Vec<ImageKey>,
    /// Set by a sweep that left a budget exceeded: what held the bytes it
    /// could not take (protected, not pinned). Until one of them is no
    /// longer protected, or something that holds bytes changes, a sweep
    /// would reclaim nothing, so none runs. Every change that could make
    /// bytes reclaimable calls `rearm`.
    stalled: Option<Vec<ImageKey>>,
}

impl Table {
    fn incarnation(&mut self) -> u64 {
        self.next_incarnation = self
            .next_incarnation
            .checked_add(1)
            .expect("image incarnation counter exhausted");
        self.next_incarnation
    }

    /// Allows the next `advance_frame` to sweep again.
    fn rearm(&mut self) {
        self.stalled = None;
    }

    /// Records `key` for the application when a row asked to be told.
    fn changed_watched(&mut self, key: ImageKey) {
        if let Some(entry) = self.map.get_mut(&key)
            && std::mem::take(&mut entry.watched)
        {
            self.changed.push(key);
        }
    }

    fn drop_image(&mut self, key: ImageKey) {
        if let Some(entry) = self.map.get_mut(&key)
            && let Some(image) = entry.image.take()
        {
            self.texture_bytes -= image.bytes();
        }
    }

    fn drop_decoded(&mut self, key: ImageKey) {
        if let Some(entry) = self.map.get_mut(&key)
            && let Some(pixels) = entry.decoded.take()
        {
            self.decoded_bytes -= pixels.bytes();
        }
    }

    fn remove(&mut self, key: ImageKey) -> Option<Entry> {
        let entry = self.map.remove(&key)?;
        if let Some(image) = &entry.image {
            self.texture_bytes -= image.bytes();
        }
        if let Some(decoded) = &entry.decoded {
            self.decoded_bytes -= decoded.bytes();
        }
        self.rearm();
        Some(entry)
    }
}

// a key may be removed and recreated while its old job is queued or running
#[derive(Clone, Copy)]
struct Job {
    key: ImageKey,
    class: Class,
    incarnation: u64,
}

impl Job {
    fn owns(self, entry: &Entry) -> bool {
        entry.incarnation == self.incarnation && entry.class == self.class
    }

    fn matches(self, entry: &Entry) -> bool {
        self.owns(entry) && entry.kind == Kind::Loading
    }
}

#[derive(Default)]
struct Queue {
    jobs: normal::Jobs,
    #[cfg(test)]
    fail_normal_spawn: Option<usize>,
    isolated: VecDeque<Job>,
    normal_retired: Option<ImageRegistration>,
    isolated_retired: Option<Entry>,
    isolated_started: bool,
    running: usize,
    shutdown: bool,
}

struct Shared {
    table: RwLock<Table>,
    queue: Mutex<Queue>,
    work: Condvar,
    isolated_work: Condvar,
    idle: Condvar,
    /// Counts frames of the renderer that draws from this store.
    clock: AtomicU64,
    generation: AtomicU64,
    scoped_ready: AtomicU64,
    decoded_budget: AtomicUsize,
    texture_budget: AtomicUsize,
    factory: RwLock<Option<Arc<dyn TextureFactory>>>,
    waker: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    live: Arc<Live>,
    threads: usize,
    loads: AtomicU64,
    load_failures: AtomicU64,
    load_nanos: AtomicU64,
    uploads: AtomicU64,
    evictions: AtomicU64,
    /// Sweeps that walked the table, for tests.
    #[cfg(test)]
    sweeps: AtomicU64,
    #[cfg(test)]
    fail_isolated_spawn: AtomicBool,
    #[cfg(test)]
    waiting_normal: AtomicUsize,
    #[cfg(test)]
    waiting_isolated: AtomicUsize,
}

impl Shared {
    /// Something a row or a frame can show changed: tell the application.
    fn notify(&self) {
        self.generation.fetch_add(1, Ordering::Release);
        let waker = self.waker.lock().clone();
        if let Some(wake) = waker {
            wake();
        }
    }

    fn now(&self) -> u64 {
        self.clock.load(Ordering::Relaxed)
    }

    /// Whether a frame near now drew or asked for the entry.
    fn protected(&self, entry: &Entry) -> bool {
        let now = self.now();
        now > 0 && entry.used.load(Ordering::Relaxed) + 1 >= now
    }

    fn make_image(
        &self,
        key: ImageKey,
        pixels: &Arc<Pixels>,
        gpu: Option<Box<dyn Any + Send + Sync>>,
    ) -> Image {
        let kept = gpu.is_none().then(|| Arc::clone(pixels));
        Image::new(
            key,
            (pixels.width(), pixels.height()),
            kept,
            gpu,
            &self.live,
        )
    }

    fn texture(&self, pixels: &Pixels) -> Result<Option<Box<dyn Any + Send + Sync>>, String> {
        let factory = self.factory.read().clone();
        factory.map(|f| f.create(pixels)).transpose()
    }

    /// Drops what the budgets do not allow, the least recently drawn
    /// first, never what a recent frame drew. Returns whether it did.
    /// Leaves `table.stalled` set when a budget is still exceeded, which
    /// can only be because of what a frame drew or what is pinned.
    fn evict(&self, table: &mut Table) -> bool {
        let textures = self.texture_budget.load(Ordering::Relaxed);
        let decoded = self.decoded_budget.load(Ordering::Relaxed);
        let mut any = false;
        table.rearm();
        #[cfg(test)]
        if table.texture_bytes > textures || table.decoded_bytes > decoded {
            self.sweeps.fetch_add(1, Ordering::Relaxed);
        }
        if table.texture_bytes > textures {
            let mut order: Vec<(u64, ImageKey)> = table
                .map
                .iter()
                .filter(|(_, e)| e.image.is_some() && !e.pinned && !self.protected(e))
                .map(|(k, e)| (e.used.load(Ordering::Relaxed), *k))
                .collect();
            order.sort_unstable();
            for (_, key) in order {
                if table.texture_bytes <= textures {
                    break;
                }
                table.drop_image(key);
                self.after_eviction(table, key);
                any = true;
            }
        }
        if table.decoded_bytes > decoded {
            let mut order: Vec<(u64, ImageKey)> = table
                .map
                .iter()
                .filter(|(_, e)| e.decoded.is_some() && !e.pinned && !self.protected(e))
                .map(|(k, e)| (e.used.load(Ordering::Relaxed), *k))
                .collect();
            order.sort_unstable();
            for (_, key) in order {
                if table.decoded_bytes <= decoded {
                    break;
                }
                table.drop_decoded(key);
                self.after_eviction(table, key);
                any = true;
            }
        }
        let (over_textures, over_decoded) = (
            table.texture_bytes > textures,
            table.decoded_bytes > decoded,
        );
        if over_textures || over_decoded {
            // every unprotected entry is gone: only a protected one still
            // holding bytes can make the next sweep useful, once it lapses
            table.stalled = Some(
                table
                    .map
                    .iter()
                    .filter(|(_, e)| {
                        !e.pinned
                            && self.protected(e)
                            && ((over_textures && e.image.is_some())
                                || (over_decoded && e.decoded.is_some()))
                    })
                    .map(|(k, _)| *k)
                    .collect(),
            );
        }
        any
    }

    /// Whether a sweep could reclaim something now: a budget is exceeded
    /// and either no sweep has found it stuck, or an entry that held it
    /// stuck has since left the protected window or been removed.
    fn worth_sweeping(&self, table: &Table) -> bool {
        let over = table.texture_bytes > self.texture_budget.load(Ordering::Relaxed)
            || table.decoded_bytes > self.decoded_budget.load(Ordering::Relaxed);
        over && table.stalled.as_ref().is_none_or(|blockers| {
            blockers
                .iter()
                .any(|key| table.map.get(key).is_none_or(|e| !self.protected(e)))
        })
    }

    fn after_eviction(&self, table: &mut Table, key: ImageKey) {
        self.evictions.fetch_add(1, Ordering::Relaxed);
        if let Some(entry) = table.map.get_mut(&key)
            && entry.image.is_none()
            && entry.kind == Kind::Ready
        {
            entry.kind = Kind::Evicted;
        }
    }

    /// Starts the load of an `Idle` or `Evicted` entry. The table lock is
    /// held by the caller.
    fn start(
        self: &Arc<Self>,
        entry: &mut Entry,
        key: ImageKey,
        admission: Admission,
    ) -> Result<(), &'static str> {
        if entry.class == Class::Isolated {
            return self.start_isolated(entry, key);
        }
        let mut queue = self.queue.lock();
        let reason = if queue.shutdown || !self.ensure_threads(&mut queue) {
            isolated::UNAVAILABLE
        } else if let Some(slot) = queue.jobs.push(Job {
            key,
            class: entry.class,
            incarnation: entry.incarnation,
        }) {
            entry.kind = Kind::Queued(slot);
            drop(queue);
            self.work.notify_one();
            return Ok(());
        } else if admission == Admission::Demand {
            // keep the registration retryable. wake once when space opens,
            // even if the worker taking that slot then blocks in a loader.
            queue.jobs.retry_demand = true;
            return Ok(());
        } else {
            isolated::BUSY
        };
        drop(queue);
        entry.kind = Kind::Failed;
        entry.failed = Some(reason.into());
        Err(reason)
    }

    // startup shares the admission lock. a partial pool can make progress,
    // but a failed first spawn must leave startup available for a later key.
    fn ensure_threads(self: &Arc<Self>, queue: &mut Queue) -> bool {
        if queue.jobs.started {
            return true;
        }
        for n in 0..self.threads {
            #[cfg(test)]
            if queue.fail_normal_spawn == Some(n) {
                break;
            }
            let shared = Arc::clone(self);
            let spawned = std::thread::Builder::new()
                .name(format!("ev-image-{n}"))
                .spawn(move || shared.work_loop(Class::Normal));
            if spawned.is_err() {
                break;
            }
            queue.jobs.started = true;
        }
        queue.jobs.started
    }

    // failed one-shot loaders can own large inputs or call back into the
    // store on drop. only the isolated lane supports explicit busy retries.
    fn reject(&self, mut table: parking_lot::RwLockWriteGuard<'_, Table>, key: ImageKey) {
        table.changed_watched(key);
        let discarded = table
            .map
            .get_mut(&key)
            .filter(|entry| entry.class == Class::Normal)
            .and_then(|entry| entry.loader.take());
        drop(table);
        drop(discarded);
        self.notify();
    }

    // the table lock serializes removal with admission. return a deferred
    // wake to the caller so it can run application code outside both locks.
    fn cancel(&self, key: ImageKey, entry: &Entry) -> bool {
        let mut queue;
        let retry = match (entry.class, entry.kind) {
            (Class::Normal, Kind::Queued(slot)) => {
                queue = self.queue.lock();
                queue.jobs.cancel(slot, entry.incarnation)
                    && std::mem::take(&mut queue.jobs.retry_demand)
            }
            (Class::Isolated, Kind::Loading) => {
                queue = self.queue.lock();
                queue.isolated.retain(|job| job.key != key);
                false
            }
            _ => return false,
        };
        if queue.running == 0 && queue.jobs.is_empty() && queue.isolated.is_empty() {
            self.idle.notify_all();
        }
        retry
    }

    fn work_loop(self: &Arc<Self>, class: Class) {
        loop {
            let job = {
                let mut queue = self.queue.lock();
                loop {
                    let (registration, entry) = match class {
                        Class::Normal => (queue.normal_retired.take(), None),
                        Class::Isolated => (None, queue.isolated_retired.take()),
                    };
                    if registration.is_some() || entry.is_some() {
                        queue.running += 1;
                        drop(queue);
                        drop(registration);
                        drop(entry);
                        // A refresh may have been refused while the slot was full.
                        self.notify();
                        queue = self.queue.lock();
                        queue.running -= 1;
                        self.idle.notify_all();
                        continue;
                    }
                    if queue.shutdown {
                        return;
                    }
                    // normal requests stay newest first; isolated work is FIFO
                    let next = match class {
                        Class::Normal => queue.jobs.pop(),
                        Class::Isolated => queue.isolated.pop_front(),
                    };
                    if let Some(job) = next {
                        queue.running += 1;
                        if class == Class::Normal && std::mem::take(&mut queue.jobs.retry_demand) {
                            drop(queue);
                            self.notify();
                        }
                        break job;
                    }
                    #[cfg(test)]
                    self.waiting(class).fetch_add(1, Ordering::Relaxed);
                    #[cfg(test)]
                    self.idle.notify_all();
                    match class {
                        Class::Normal => self.work.wait(&mut queue),
                        Class::Isolated => self.isolated_work.wait(&mut queue),
                    }
                    #[cfg(test)]
                    self.waiting(class).fetch_sub(1, Ordering::Relaxed);
                }
            };
            if job.class == class {
                self.run(job);
            }
            let mut queue = self.queue.lock();
            queue.running -= 1;
            if queue.running == 0 && queue.jobs.is_empty() && queue.isolated.is_empty() {
                self.idle.notify_all();
            }
        }
    }

    /// One load: kept pixels upload again, else the loader runs; then the
    /// result is installed.
    fn run(self: &Arc<Self>, job: Job) {
        let key = job.key;
        let (loader, kept) = {
            let mut table = self.table.write();
            let Some(entry) = table.map.get_mut(&key).filter(|entry| job.owns(entry)) else {
                return;
            };
            match (job.class, entry.kind) {
                (Class::Normal, Kind::Queued(_)) => entry.kind = Kind::Loading,
                (Class::Isolated, Kind::Loading) => {}
                _ => return,
            }
            (entry.loader.clone(), entry.decoded.clone())
        };
        let started = Instant::now();
        // keep the loader alive through upload and publication, even if its
        // registration was removed. A scoped caller can track worker retirement.
        let made = match (kept, &loader) {
            (Some(pixels), _) => Ok((pixels, true)),
            (None, Some(loader)) => {
                let ctx = LoadCtx { shared: self, job };
                match std::panic::catch_unwind(AssertUnwindSafe(|| loader(&ctx))) {
                    Ok(result) => result.map(|p| (Arc::new(p), false)),
                    Err(_) => Err("the image loader panicked".to_string()),
                }
            }
            (None, None) => Err("the image cannot be loaded again".to_string()),
        };
        // skip upload if the job went stale during decode. The table lock
        // must not span upload; install still checks for a later removal.
        if made.is_ok()
            && !self
                .table
                .read()
                .map
                .get(&key)
                .is_some_and(|e| job.matches(e))
        {
            drop(loader);
            self.notify();
            return;
        }
        let made = made.and_then(|(pixels, again)| {
            let gpu = self.texture(&pixels)?;
            Ok((pixels, gpu, again))
        });
        let ready = made.is_ok();
        {
            let mut table = self.table.write();
            match made {
                Ok((pixels, gpu, again)) => self.install(&mut table, job, &pixels, gpu, again),
                Err(reason) => {
                    if let Some(entry) = table.map.get_mut(&key)
                        && job.matches(entry)
                    {
                        entry.kind = Kind::Failed;
                        entry.failed = Some(reason.into());
                        entry.loader = None;
                        table.changed_watched(key);
                    }
                    self.load_failures.fetch_add(1, Ordering::Relaxed);
                }
            }
            self.evict(&mut table);
        }
        if ready {
            let nanos = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
            self.load_nanos.fetch_add(nanos, Ordering::Relaxed);
        }
        drop(loader);
        self.notify();
    }

    fn install(
        &self,
        table: &mut Table,
        job: Job,
        pixels: &Arc<Pixels>,
        gpu: Option<Box<dyn Any + Send + Sync>>,
        again: bool,
    ) {
        let key = job.key;
        if !table.map.get(&key).is_some_and(|e| job.matches(e)) {
            // removed or replaced while loading
            return;
        }
        let image = self.make_image(key, pixels, gpu);
        let now = self.now();
        table.rearm();
        table.texture_bytes += image.bytes();
        let keep = !again;
        if keep {
            table.decoded_bytes += pixels.bytes();
        }
        let Some(entry) = table.map.get_mut(&key) else {
            return;
        };
        entry.kind = Kind::Ready;
        // a row that placed the image with another size (or none) must be
        // prepared again; one that placed the size it got needs nothing
        let moved = entry.size != Some(image.size());
        entry.size = Some(image.size());
        entry.image = Some(image);
        if keep {
            entry.decoded = Some(Arc::clone(pixels));
        }
        entry.used.store(now, Ordering::Relaxed);
        // an existing chunk needs a frame even when its geometry stays the same
        if entry.owners != 0 {
            self.scoped_ready.fetch_add(1, Ordering::Release);
        }
        let ready = entry.scoped_watch == ScopedWatch::Ready;
        if ready {
            entry.scoped_watch = ScopedWatch::Failure;
        }
        if moved || ready {
            table.changed_watched(key);
        }
        if again {
            self.uploads.fetch_add(1, Ordering::Relaxed);
        } else {
            self.loads.fetch_add(1, Ordering::Relaxed);
        }
    }
}

struct Handle {
    shared: Arc<Shared>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.shared.queue.lock().shutdown = true;
        self.shared.work.notify_all();
        self.shared.isolated_work.notify_all();
    }
}

/// Loads, keeps, and evicts images; see the module documentation. Cloning
/// is cheap and shares the store.
#[derive(Clone)]
pub struct ImageStore {
    handle: Arc<Handle>,
}

impl Default for ImageStore {
    fn default() -> Self {
        Self::new()
    }
}

impl ImageStore {
    /// A store with the default budgets (256 MiB each) and two workers.
    pub fn new() -> Self {
        Self::with_threads(Budgets::default(), 2)
    }

    pub fn with_budgets(budgets: Budgets) -> Self {
        Self::with_threads(budgets, 2)
    }

    /// Workers start with the first load, not here.
    pub fn with_threads(budgets: Budgets, threads: usize) -> Self {
        let shared = Arc::new(Shared {
            table: RwLock::new(Table::default()),
            queue: Mutex::new(Queue::default()),
            work: Condvar::new(),
            isolated_work: Condvar::new(),
            idle: Condvar::new(),
            clock: AtomicU64::new(0),
            generation: AtomicU64::new(0),
            scoped_ready: AtomicU64::new(0),
            decoded_budget: AtomicUsize::new(budgets.decoded),
            texture_budget: AtomicUsize::new(budgets.textures),
            factory: RwLock::new(None),
            waker: Mutex::new(None),
            live: Arc::new(Live::default()),
            threads: threads.max(1),
            loads: AtomicU64::new(0),
            load_failures: AtomicU64::new(0),
            load_nanos: AtomicU64::new(0),
            uploads: AtomicU64::new(0),
            evictions: AtomicU64::new(0),
            #[cfg(test)]
            sweeps: AtomicU64::new(0),
            #[cfg(test)]
            fail_isolated_spawn: AtomicBool::new(false),
            #[cfg(test)]
            waiting_normal: AtomicUsize::new(0),
            #[cfg(test)]
            waiting_isolated: AtomicUsize::new(0),
        });
        Self {
            handle: Arc::new(Handle { shared }),
        }
    }

    fn shared(&self) -> &Arc<Shared> {
        &self.handle.shared
    }

    /// The process's store: the one `ev_ui::run` attaches to its renderer
    /// and wakes the UI thread through, and the one an application
    /// places images from. (The toolkit's `Context` does not carry a
    /// store; until it does, this is how the application and the window
    /// stack find the same one.)
    pub fn process() -> Self {
        static PROCESS: std::sync::OnceLock<ImageStore> = std::sync::OnceLock::new();
        PROCESS.get_or_init(Self::new).clone()
    }

    /// sets the host waker for image changes and deferred demand. workers
    /// call it on progress. callers can also trigger it synchronously, for
    /// example by cancelling a load that frees a needed queue slot.
    pub fn set_waker(&self, waker: Arc<dyn Fn() + Send + Sync>) {
        *self.shared().waker.lock() = Some(waker);
    }

    /// Makes textures with `factory` from now on. A renderer calls this
    /// when it takes the store; attach before the first load.
    pub fn attach_textures(&self, factory: Arc<dyn TextureFactory>) {
        *self.shared().factory.write() = Some(factory);
    }

    pub fn budgets(&self) -> Budgets {
        let s = self.shared();
        Budgets {
            decoded: s.decoded_budget.load(Ordering::Relaxed),
            textures: s.texture_budget.load(Ordering::Relaxed),
        }
    }

    /// Changes the budgets; evicts at once what no longer fits.
    pub fn set_budgets(&self, budgets: Budgets) {
        let s = self.shared();
        s.decoded_budget.store(budgets.decoded, Ordering::Relaxed);
        s.texture_budget.store(budgets.textures, Ordering::Relaxed);
        // evict rearms: a changed budget can make held bytes reclaimable
        s.evict(&mut s.table.write());
    }

    /// Adds an image the application already has, with straight alpha.
    /// It is never evicted; [`ImageStore::remove`] drops it. The texture
    /// is made on the calling thread, so keep these small.
    pub fn insert_rgba(
        &self,
        key: ImageKey,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    ) -> Result<Image, String> {
        let s = self.shared();
        let pixels = Arc::new(Pixels::from_straight(width, height, rgba)?);
        let gpu = s.texture(&pixels)?;
        let image = s.make_image(key, &pixels, gpu);
        let removed = {
            let mut table = s.table.write();
            let incarnation = table.incarnation();
            let removed = table.remove(key);
            if let Some(entry) = &removed {
                s.cancel(key, entry);
            }
            table.rearm();
            table.texture_bytes += image.bytes();
            let mut entry = Entry::new(Kind::Ready, None, s.now(), incarnation, Class::Normal);
            entry.size = Some(image.size());
            entry.image = Some(image.clone());
            entry.pinned = true;
            table.map.insert(key, entry);
            table.changed_watched(key);
            s.evict(&mut table);
            removed
        };
        drop(removed);
        s.notify();
        Ok(image)
    }

    /// declares `key` and starts a normal load, using the registered loader
    /// if the key is idle. other existing keys stay unchanged.
    ///
    /// up to 1024 normal jobs can wait per store, newest first. a full
    /// queue or unavailable worker records [`ImageState::Failed`] and wakes
    /// the application. remove the key before requesting it again. for
    /// retryable frame demand, use [`Self::register`] and [`Self::demand`].
    pub fn request(
        &self,
        key: ImageKey,
        loader: impl Fn(&LoadCtx<'_>) -> Result<Pixels, String> + Send + Sync + 'static,
    ) {
        let _ = self.begin(key, None, Arc::new(loader), true, Class::Normal);
    }

    /// Declares `key`, with its size when the application knows it, but
    /// loads it only when a frame draws it or comes near drawing it, or
    /// [`ImageStore::demand`] asks: the tiles of a big diagram.
    pub fn register(
        &self,
        key: ImageKey,
        size: Option<(u32, u32)>,
        loader: impl Fn(&LoadCtx<'_>) -> Result<Pixels, String> + Send + Sync + 'static,
    ) {
        let _ = self.begin(key, size, Arc::new(loader), false, Class::Normal);
    }

    fn begin(
        &self,
        key: ImageKey,
        size: Option<(u32, u32)>,
        loader: Loader,
        now: bool,
        class: Class,
    ) -> Result<(), &'static str> {
        let s = self.shared();
        let mut table = s.table.write();
        let used = s.now();
        let result;
        if let Some(entry) = table.map.get_mut(&key) {
            if entry.owners != 0 {
                return Err(scoped::OWNERSHIP_CONFLICT);
            }
            if entry.class != class {
                return Err(isolated::CONFLICT);
            }
            if entry.size.is_none() {
                entry.size = size;
            }
            result = if now && entry.kind == Kind::Idle {
                s.start(entry, key, Admission::Request)
            } else {
                Ok(())
            };
        } else {
            let incarnation = table.incarnation();
            let mut entry = Entry::new(Kind::Idle, Some(loader), used, incarnation, class);
            entry.size = size;
            result = if now {
                s.start(&mut entry, key, Admission::Request)
            } else {
                Ok(())
            };
            table.map.insert(key, entry);
        }
        if result.is_err() {
            s.reject(table, key);
        }
        result
    }

    /// where `key` stands. starts a registered or evicted key. when the
    /// normal queue is full it stays pending for the next `get` or
    /// [`Self::demand`]. the store wakes the application when a slot opens.
    pub fn get(&self, key: ImageKey) -> ImageState {
        let s = self.shared();
        {
            let table = s.table.read();
            if let Some(entry) = table.map.get(&key) {
                entry.used.store(s.now(), Ordering::Relaxed);
                match (&entry.kind, &entry.image) {
                    (Kind::Ready, Some(image)) => return ImageState::Ready(image.clone()),
                    (Kind::Queued(_) | Kind::Loading, _) => {
                        return ImageState::Pending { size: entry.size };
                    }
                    (Kind::Failed, _) => {
                        return ImageState::Failed(
                            entry.failed.clone().unwrap_or_else(|| "".into()),
                        );
                    }
                    _ => {}
                }
            } else {
                return ImageState::Failed("the image was not requested".into());
            }
        }
        let mut table = s.table.write();
        let Some(entry) = table.map.get_mut(&key) else {
            return ImageState::Failed("the image was not requested".into());
        };
        let rejected = matches!(entry.kind, Kind::Idle | Kind::Evicted)
            && s.start(entry, key, Admission::Demand).is_err();
        let state = match (&entry.kind, &entry.image) {
            (Kind::Ready, Some(image)) => ImageState::Ready(image.clone()),
            (Kind::Failed, _) => {
                ImageState::Failed(entry.failed.clone().unwrap_or_else(|| "".into()))
            }
            _ => ImageState::Pending { size: entry.size },
        };
        if rejected {
            s.reject(table, key);
        }
        state
    }

    /// Where `key` stands, without starting a load: a registered key stays
    /// idle until a frame draws or comes near drawing it. For tiles that
    /// load only when they near the view.
    pub fn peek(&self, key: ImageKey) -> ImageState {
        let s = self.shared();
        let table = s.table.read();
        let Some(entry) = table.map.get(&key) else {
            return ImageState::Failed("the image was not requested".into());
        };
        match (&entry.kind, &entry.image) {
            (Kind::Ready, Some(image)) => ImageState::Ready(image.clone()),
            (Kind::Failed, _) => {
                ImageState::Failed(entry.failed.clone().unwrap_or_else(|| "".into()))
            }
            _ => ImageState::Pending { size: entry.size },
        }
    }

    /// The size of `key` in pixels when known, without starting anything.
    pub fn size(&self, key: ImageKey) -> Option<(u32, u32)> {
        self.shared()
            .table
            .read()
            .map
            .get(&key)
            .and_then(|e| e.size)
    }

    /// The oriented source pixel bounds reported by a loader, if any.
    pub fn source_size(&self, key: ImageKey) -> Option<(u32, u32)> {
        self.shared().table.read().map.get(&key)?.source_size
    }

    /// The ready image of `key`, marked as drawn now; starts nothing.
    /// Renderers resolve a frame's draws through this.
    pub fn resolve(&self, key: ImageKey) -> Option<Image> {
        let s = self.shared();
        let table = s.table.read();
        let entry = table.map.get(&key)?;
        entry.used.store(s.now(), Ordering::Relaxed);
        entry.image.clone()
    }

    /// marks `key` as wanted and starts a registered or evicted key when
    /// possible. if the normal queue is full, the next draw can retry.
    /// the store wakes the application once when a slot opens.
    pub fn demand(&self, key: ImageKey) {
        let s = self.shared();
        {
            let table = s.table.read();
            match table.map.get(&key) {
                None => return,
                Some(entry) => {
                    entry.used.store(s.now(), Ordering::Relaxed);
                    if !matches!(entry.kind, Kind::Idle | Kind::Evicted) {
                        return;
                    }
                }
            }
        }
        let mut table = s.table.write();
        let rejected = table.map.get_mut(&key).is_some_and(|entry| {
            matches!(entry.kind, Kind::Idle | Kind::Evicted)
                && s.start(entry, key, Admission::Demand).is_err()
        });
        if rejected {
            s.reject(table, key);
        }
    }

    /// forgets `key` and frees any queue slot immediately. running loaders
    /// and frames in flight keep their handles. a failed key can be
    /// requested again after removal.
    pub fn remove(&self, key: ImageKey) {
        let shared = self.shared();
        let mut table = shared.table.write();
        let removed = table.remove(key);
        let retry = removed
            .as_ref()
            .is_some_and(|entry| shared.cancel(key, entry));
        drop(table);
        drop(removed);
        if retry {
            shared.notify();
        }
    }

    /// rises when any image becomes ready, fails or learns its size, and
    /// when a deferred demand can retry. an application compares it with the
    /// value it last saw in `App::wake`.
    pub fn generation(&self) -> u64 {
        self.shared().generation.load(Ordering::Acquire)
    }

    /// Asks to be told when a row that placed `key` must be prepared
    /// again: `key` then appears once in [`ImageStore::drain_changed`]. That
    /// is when the load fails, when the size becomes known or turns out
    /// different from the one the row placed, and not when the image
    /// arrives at the size the row already holds.
    /// [`place_image`](super::place_image) asks for every pending image.
    pub fn watch(&self, key: ImageKey) {
        if let Some(entry) = self.shared().table.write().map.get_mut(&key) {
            entry.watched = true;
            if entry.owners != 0 && entry.scoped_watch == ScopedWatch::None {
                entry.scoped_watch = ScopedWatch::Failure;
            }
        }
    }

    /// Moves the watched keys that changed since the last call into `out`
    /// (appending), and returns how many. The application maps keys to the
    /// rows that placed them and bumps those rows' revisions.
    pub fn drain_changed(&self, out: &mut Vec<ImageKey>) -> usize {
        let mut table = self.shared().table.write();
        let n = table.changed.len();
        out.append(&mut table.changed);
        n
    }

    /// Starts a frame of the renderer that draws from this store: images
    /// resolved from now on count as drawn in it, and the budgets are
    /// enforced. Returns the frame number, from 1.
    pub fn advance_frame(&self) -> u64 {
        let s = self.shared();
        let now = s.clock.fetch_add(1, Ordering::AcqRel) + 1;
        // a steady frame only reads: it is under budget, or the last sweep
        // found the budget held by what frames drew and none has lapsed
        let over = s.worth_sweeping(&s.table.read());
        if over {
            s.evict(&mut s.table.write());
        }
        now
    }

    /// Counts and bytes, for reports and tests.
    pub fn stats(&self) -> ImageStats {
        let s = self.shared();
        let table = s.table.read();
        let mut stats = ImageStats {
            entries: table.map.len(),
            texture_bytes: table.texture_bytes,
            decoded_bytes: table.decoded_bytes,
            live_images: s.live.images(),
            live_bytes: s.live.bytes(),
            loads: s.loads.load(Ordering::Relaxed),
            load_failures: s.load_failures.load(Ordering::Relaxed),
            load_time: Duration::from_nanos(s.load_nanos.load(Ordering::Relaxed)),
            uploads: s.uploads.load(Ordering::Relaxed),
            evictions: s.evictions.load(Ordering::Relaxed),
            ..ImageStats::default()
        };
        for entry in table.map.values() {
            match entry.kind {
                Kind::Ready => stats.ready += 1,
                Kind::Failed => stats.failed += 1,
                Kind::Queued(_) | Kind::Loading => stats.pending += 1,
                Kind::Idle | Kind::Evicted => {}
            }
        }
        stats
    }

    /// Whether the key is known to the store in any state.
    pub fn contains(&self, key: ImageKey) -> bool {
        self.shared().table.read().map.contains_key(&key)
    }

    /// Blocks until no load is queued or running, or `limit` passes;
    /// returns whether the store went idle. For tests, reports, and
    /// capture runs, never for the UI thread.
    pub fn wait_idle(&self, limit: Duration) -> bool {
        let s = self.shared();
        let deadline = Instant::now() + limit;
        let mut queue = s.queue.lock();
        let idle = |queue: &Queue| {
            queue.jobs.is_empty()
                && queue.isolated.is_empty()
                && queue.normal_retired.is_none()
                && queue.isolated_retired.is_none()
                && queue.running == 0
        };
        while !idle(&queue) {
            if s.idle.wait_until(&mut queue, deadline).timed_out() {
                return idle(&queue);
            }
        }
        true
    }
}

#[cfg(test)]
mod isolation_tests;

#[cfg(test)]
mod reuse_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// Bytes of one 16x16 image, in both budgets.
    const IMG: usize = 16 * 16 * 4;

    fn loader(_: &LoadCtx<'_>) -> Result<Pixels, String> {
        Pixels::from_straight(16, 16, vec![7; IMG])
    }

    fn key(n: u8) -> ImageKey {
        ImageKey::of(&[n])
    }

    fn sweeps(store: &ImageStore) -> u64 {
        store.shared().sweeps.load(Ordering::Relaxed)
    }

    fn budgets(bytes: usize) -> Budgets {
        Budgets {
            decoded: bytes,
            textures: bytes,
        }
    }

    /// A frame that draws `drawn`: starts it, then marks them drawn.
    fn frame(store: &ImageStore, drawn: &[ImageKey]) {
        store.advance_frame();
        for key in drawn {
            assert!(store.resolve(*key).is_some());
        }
    }

    /// Three loaded images, all drawn by the current frame, over budgets
    /// of two: the sweep after the loads found nothing it could take.
    fn stalled() -> (ImageStore, [ImageKey; 3]) {
        let store = ImageStore::with_threads(budgets(2 * IMG), 1);
        // the clock must run first, or nothing counts as drawn
        store.advance_frame();
        let keys = [key(1), key(2), key(3)];
        for k in keys {
            store.request(k, loader);
        }
        assert!(store.wait_idle(Duration::from_secs(10)));
        let stats = store.stats();
        assert_eq!((stats.ready, stats.evictions), (3, 0));
        assert!(stats.texture_bytes > 2 * IMG && stats.decoded_bytes > 2 * IMG);
        (store, keys)
    }

    #[test]
    fn a_fruitless_sweep_is_not_repeated() {
        let (store, keys) = stalled();
        let before = sweeps(&store);
        for _ in 0..5 {
            frame(&store, &keys);
        }
        assert_eq!(sweeps(&store), before, "the table was walked again");
        assert_eq!(store.stats().ready, 3, "what a frame draws stays");
    }

    #[test]
    fn a_lapsed_protection_arms_one_sweep_that_reclaims() {
        let (store, keys) = stalled();
        frame(&store, &keys);
        let before = sweeps(&store);
        // keys[2] was drawn in the frame before: still protected
        frame(&store, &keys[..2]);
        assert_eq!(sweeps(&store), before);
        // now it is not
        frame(&store, &keys[..2]);
        assert_eq!(sweeps(&store), before + 1);
        let stats = store.stats();
        assert_eq!(stats.texture_bytes, 2 * IMG);
        assert_eq!(stats.decoded_bytes, 2 * IMG);
        assert!(store.resolve(keys[0]).is_some());
        assert!(store.resolve(keys[2]).is_none());
        // under budget now: no more sweeps
        frame(&store, &keys[..2]);
        assert_eq!(sweeps(&store), before + 1);
    }

    #[test]
    fn a_budget_change_arms_one_sweep() {
        let (store, keys) = stalled();
        let before = sweeps(&store);
        // lowered: swept, nothing reclaimable, all drawn
        store.set_budgets(budgets(IMG));
        assert_eq!(sweeps(&store), before + 1);
        assert_eq!(store.stats().ready, 3);
        frame(&store, &keys);
        assert_eq!(sweeps(&store), before + 1);
        // raised but still over: swept once again, then quiet
        store.set_budgets(budgets(5 * IMG / 2));
        assert_eq!(sweeps(&store), before + 2);
        frame(&store, &keys);
        assert_eq!(sweeps(&store), before + 2);
        // raised above the bytes held: nothing to walk
        store.set_budgets(budgets(8 * IMG));
        frame(&store, &keys);
        assert_eq!(sweeps(&store), before + 2);
        // lowered again, with one image no longer drawn: it goes
        frame(&store, &keys[..2]);
        frame(&store, &keys[..2]);
        store.set_budgets(budgets(2 * IMG));
        assert_eq!(sweeps(&store), before + 3);
        assert_eq!(store.stats().texture_bytes, 2 * IMG);
        assert!(store.resolve(keys[2]).is_none());
    }

    #[test]
    fn an_image_gaining_bytes_arms_one_sweep() {
        let (store, keys) = stalled();
        // known but without bytes: the sweep walks it and takes nothing
        let late = key(9);
        store.register(late, None, loader);
        frame(&store, &keys);
        let before = sweeps(&store);
        frame(&store, &keys);
        assert_eq!(sweeps(&store), before);
        store.demand(late);
        assert!(store.wait_idle(Duration::from_secs(10)));
        assert_eq!(sweeps(&store), before + 1, "the install swept once");
        assert_eq!(store.stats().ready, 4);
        let after = sweeps(&store);
        frame(&store, &keys);
        assert!(store.resolve(late).is_some());
        frame(&store, &keys);
        assert_eq!(sweeps(&store), after);
        // the newcomer is not drawn from here on: it is what goes
        frame(&store, &keys);
        frame(&store, &keys);
        assert_eq!(sweeps(&store), after + 1);
        assert!(store.resolve(late).is_none());
        assert_eq!(store.stats().ready, 3);
    }

    #[test]
    fn a_removal_arms_one_sweep() {
        let (store, keys) = stalled();
        let idle = key(8);
        store.register(idle, None, loader);
        frame(&store, &keys);
        let before = sweeps(&store);
        frame(&store, &keys);
        assert_eq!(sweeps(&store), before);
        store.remove(idle);
        frame(&store, &keys);
        assert_eq!(sweeps(&store), before + 1);
        frame(&store, &keys);
        assert_eq!(sweeps(&store), before + 1);
        // removing one that holds bytes brings the rest under budget
        store.remove(keys[2]);
        frame(&store, &keys[..2]);
        assert_eq!(sweeps(&store), before + 1);
        assert_eq!(store.stats().ready, 2);
    }

    #[test]
    fn a_pinned_image_is_never_evicted() {
        let (store, keys) = stalled();
        store.insert_rgba(key(5), 16, 16, vec![1; IMG]).unwrap();
        let before = sweeps(&store);
        for _ in 0..4 {
            frame(&store, &keys);
        }
        assert_eq!(sweeps(&store), before);
        // nothing is drawn: loaded images go until the budget holds, the
        // pinned one stays
        frame(&store, &[]);
        frame(&store, &[]);
        assert_eq!(sweeps(&store), before + 1);
        let stats = store.stats();
        assert_eq!((stats.ready, stats.texture_bytes), (2, 2 * IMG));
        assert!(store.resolve(key(5)).is_some());
    }
}
