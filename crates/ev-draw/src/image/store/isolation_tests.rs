//! Isolated work must not consume either of the normal image workers.

use std::sync::mpsc::{self, Receiver, Sender};

use super::*;

const WAIT: Duration = Duration::from_secs(10);

mod lifecycle;

struct Pause {
    entered: Sender<(std::thread::ThreadId, String)>,
    resume: Mutex<Receiver<()>>,
}

struct Release(Option<Sender<()>>);

impl Release {
    fn open(&mut self) {
        if let Some(sender) = self.0.take() {
            let _ = sender.send(());
        }
    }
}

impl Drop for Release {
    fn drop(&mut self) {
        self.open();
    }
}

impl Pause {
    fn new() -> (
        Arc<Self>,
        Release,
        Receiver<(std::thread::ThreadId, String)>,
    ) {
        let (entered, observed) = mpsc::channel();
        let (resume, resumed) = mpsc::channel();
        (
            Arc::new(Self {
                entered,
                resume: Mutex::new(resumed),
            }),
            Release(Some(resume)),
            observed,
        )
    }

    fn wait(&self) {
        let thread = std::thread::current();
        self.entered
            .send((thread.id(), thread.name().unwrap_or("").to_owned()))
            .unwrap();
        self.resume.lock().recv_timeout(WAIT).unwrap();
    }
}

#[derive(Default)]
struct Events {
    generation: Mutex<u64>,
    changed: Condvar,
}

impl Events {
    fn attach(store: &ImageStore) -> Arc<Self> {
        let events = Arc::new(Self::default());
        store.set_waker({
            let events = Arc::clone(&events);
            Arc::new(move || {
                *events.generation.lock() += 1;
                events.changed.notify_all();
            })
        });
        events
    }

    fn until(&self, ready: impl Fn() -> bool) {
        let end = Instant::now() + WAIT;
        let mut generation = self.generation.lock();
        while !ready() {
            assert!(
                !self.changed.wait_until(&mut generation, end).timed_out(),
                "completion wake missing"
            );
        }
    }
}

fn key(n: u8) -> ImageKey {
    ImageKey::of(&[n])
}

fn pixels(_: &LoadCtx<'_>) -> Result<Pixels, String> {
    Pixels::from_premultiplied(2, 3, vec![255; 24])
}

fn normal_pair(store: &ImageStore, events: &Events) {
    let (first, mut release_first, entered_first) = Pause::new();
    let (second, mut release_second, entered_second) = Pause::new();
    store.request(key(200), move |cx| {
        first.wait();
        pixels(cx)
    });
    store.request(key(201), move |cx| {
        second.wait();
        pixels(cx)
    });
    let a = entered_first.recv_timeout(WAIT).unwrap();
    let b = entered_second.recv_timeout(WAIT).unwrap();
    assert_ne!(a.0, b.0);
    assert!(a.1.starts_with("ev-image-") && a.1 != "ev-image-isolated");
    assert!(b.1.starts_with("ev-image-") && b.1 != "ev-image-isolated");
    release_first.open();
    release_second.open();
    events.until(|| store.resolve(key(200)).is_some() && store.resolve(key(201)).is_some());
}

#[test]
fn blocked_isolated_work_leaves_both_normal_workers_available() {
    let store = ImageStore::new();
    let events = Events::attach(&store);
    let (slow, mut release_slow, slow_entered) = Pause::new();
    store
        .request_isolated(key(1), move |cx| {
            slow.wait();
            pixels(cx)
        })
        .unwrap();
    let isolated = slow_entered.recv_timeout(WAIT).unwrap();
    assert_eq!(
        isolated.1, "ev-image-isolated",
        "slow work used the normal pool"
    );
    store.request_isolated(key(2), pixels).unwrap();
    let (diagram, mut release_diagram, diagram_entered) = Pause::new();
    let (attachment, mut release_attachment, attachment_entered) = Pause::new();
    store.request(key(3), move |cx| {
        diagram.wait();
        pixels(cx)
    });
    store.request(key(4), move |cx| {
        attachment.wait();
        pixels(cx)
    });
    let first = diagram_entered.recv_timeout(WAIT).unwrap();
    let second = attachment_entered.recv_timeout(WAIT).unwrap();
    assert_ne!(first.0, second.0);
    assert_ne!(first.0, isolated.0);
    assert_ne!(second.0, isolated.0);
    assert!(first.1.starts_with("ev-image-") && second.1.starts_with("ev-image-"));
    release_diagram.open();
    release_attachment.open();
    events.until(|| store.resolve(key(3)).is_some() && store.resolve(key(4)).is_some());
    assert!(matches!(store.peek(key(1)), ImageState::Pending { .. }));
    assert!(matches!(store.peek(key(2)), ImageState::Pending { .. }));
    release_slow.open();
    assert!(store.wait_idle(WAIT));
}

#[test]
fn report_layout_and_lazy_queue_capacity() {
    println!(
        "isolation layout: Entry={} Table={} Queue={} Job={} LoadCtx={} Shared={}",
        std::mem::size_of::<Entry>(),
        std::mem::size_of::<Table>(),
        std::mem::size_of::<Queue>(),
        std::mem::size_of::<Job>(),
        std::mem::size_of::<LoadCtx<'_>>(),
        std::mem::size_of::<Shared>()
    );
    let store = ImageStore::new();
    assert_eq!(store.shared().queue.lock().isolated.capacity(), 0);
    assert!(!store.shared().queue.lock().isolated_started);
    store.shared().queue.lock().isolated_started = true;
    for n in 1..=32 {
        store.request_isolated(key(n), pixels).unwrap();
    }
    let queue = store.shared().queue.lock();
    println!(
        "isolated queue: len={} capacity={} retained_bytes={} (Shared includes cfg(test) probes)",
        queue.isolated.len(),
        queue.isolated.capacity(),
        queue.isolated.capacity() * std::mem::size_of::<Job>()
    );
}

#[test]
fn normal_only_store_starts_no_isolated_worker_or_queue_capacity() {
    let store = ImageStore::new();
    store.request(key(1), pixels);
    assert!(store.wait_idle(WAIT));
    let queue = store.shared().queue.lock();
    assert!(!queue.isolated_started);
    assert_eq!(queue.isolated.capacity(), 0);
}

#[test]
fn fifo_successors_do_not_pass_older_isolated_work() {
    let store = ImageStore::new();
    let order = Arc::new(Mutex::new(Vec::new()));
    let (slow, mut release, entered) = Pause::new();
    let weak = Arc::downgrade(&store.handle);
    store
        .request_isolated(key(1), {
            let order = Arc::clone(&order);
            move |cx| {
                order.lock().push((1, std::thread::current().id()));
                slow.wait();
                if let Some(handle) = weak.upgrade() {
                    let order = Arc::clone(&order);
                    ImageStore { handle }
                        .request_isolated(key(3), move |cx| {
                            order.lock().push((3, std::thread::current().id()));
                            pixels(cx)
                        })
                        .unwrap();
                }
                pixels(cx)
            }
        })
        .unwrap();
    let first = entered.recv_timeout(WAIT).unwrap();
    store
        .request_isolated(key(2), {
            let order = Arc::clone(&order);
            move |cx| {
                order.lock().push((2, std::thread::current().id()));
                pixels(cx)
            }
        })
        .unwrap();
    release.open();
    assert!(store.wait_idle(WAIT));
    let order = order.lock();
    assert_eq!(order.iter().map(|v| v.0).collect::<Vec<_>>(), [1, 2, 3]);
    assert!(
        order.iter().all(|v| v.1 == first.0),
        "more than one isolated worker ran"
    );
}

fn fill(store: &ImageStore) {
    for n in 2..=33 {
        store.request_isolated(key(n), pixels).unwrap();
    }
    assert_eq!(store.shared().queue.lock().isolated.len(), 32);
}

#[test]
fn discarding_waiting_isolated_jobs_cannot_fill_the_queue() {
    let store = ImageStore::new();
    let (slow, mut release, entered) = Pause::new();
    store
        .request_isolated(key(1), move |cx| {
            slow.wait();
            pixels(cx)
        })
        .unwrap();
    entered.recv_timeout(WAIT).unwrap();
    for n in 2..=33 {
        let discarded = key(n);
        store
            .request_isolated(discarded, |_| panic!("discarded loader ran"))
            .unwrap();
        store.remove(discarded);
    }
    let fresh = key(34);
    store.request_isolated(fresh, pixels).unwrap();
    release.open();
    assert!(store.wait_idle(WAIT));
    assert!(matches!(store.peek(fresh), ImageState::Ready(_)));
}

#[test]
fn overflow_is_terminal_and_duplicates_do_not_consume_slots() {
    let store = ImageStore::new();
    let (slow, mut release, entered) = Pause::new();
    store
        .request_isolated(key(1), move |cx| {
            slow.wait();
            pixels(cx)
        })
        .unwrap();
    entered.recv_timeout(WAIT).unwrap();
    fill(&store);
    store
        .request_isolated(key(2), |_| panic!("duplicate loader"))
        .unwrap();
    store.demand(key(2));
    let _ = store.get(key(2));
    assert_eq!(store.shared().queue.lock().isolated.len(), 32);
    let before = store.generation();
    assert_eq!(store.request_isolated(key(34), pixels), Err(isolated::BUSY));
    assert!(
        matches!(store.peek(key(34)), ImageState::Failed(reason) if &*reason == isolated::BUSY)
    );
    assert_eq!(store.generation(), before + 1);
    store.demand(key(34));
    let _ = store.get(key(34));
    store
        .request_isolated(key(34), |_| panic!("failed key retried"))
        .unwrap();
    assert_eq!(store.generation(), before + 1);
    assert!(store.isolated_can_retry(key(34)));
    assert!(!store.retry_isolated(key(34)), "still full");
    store.remove(key(2));
    assert!(store.retry_isolated(key(34)));
    assert!(!store.isolated_can_retry(key(34)));
    assert_eq!(store.shared().queue.lock().isolated.len(), 32);
    release.open();
    assert!(store.wait_idle(WAIT));
    assert!(!store.contains(key(2)));
    assert!(matches!(store.peek(key(34)), ImageState::Ready(_)));
    assert_eq!(store.stats().ready, 33);
}

#[derive(Default)]
struct Uploads {
    workers: Mutex<Vec<(std::thread::ThreadId, String)>>,
    hold: Mutex<Option<Arc<Pause>>>,
}

impl TextureFactory for Uploads {
    fn create(&self, _: &Pixels) -> Result<Box<dyn Any + Send + Sync>, String> {
        let thread = std::thread::current();
        self.workers
            .lock()
            .push((thread.id(), thread.name().unwrap_or("").to_owned()));
        let hold = self.hold.lock().take();
        if let Some(hold) = hold {
            hold.wait();
        }
        Ok(Box::new(()))
    }
}

struct DropFactory(Sender<String>);
struct DropTexture(Sender<String>);
impl Drop for DropTexture {
    fn drop(&mut self) {
        let _ = self
            .0
            .send(std::thread::current().name().unwrap_or("").into());
    }
}
impl TextureFactory for DropFactory {
    fn create(&self, _: &Pixels) -> Result<Box<dyn Any + Send + Sync>, String> {
        Ok(Box::new(DropTexture(self.0.clone())))
    }
}

#[test]
fn scoped_crop_retires_on_normal_worker() {
    let store = ImageStore::new();
    let (tx, rx) = mpsc::channel();
    store.attach_textures(Arc::new(DropFactory(tx)));
    let crop = store.register_scoped(key(1), None, pixels).unwrap();
    store.demand(crop.key());
    assert!(store.wait_idle(WAIT));
    assert!(matches!(store.peek(crop.key()), ImageState::Ready(_)));
    assert!(crop.try_retire().is_ok());
    let thread = rx.recv_timeout(WAIT).unwrap();
    assert!(thread.starts_with("ev-image-") && thread != "ev-image-isolated");
    assert!(store.wait_idle(WAIT));
    assert!(!store.contains(key(1)));
}

#[test]
fn refreshed_texture_retires_on_the_isolated_worker_even_after_removal() {
    let store = ImageStore::new();
    let (drop_tx, drop_rx) = mpsc::channel();
    store.attach_textures(Arc::new(DropFactory(drop_tx)));
    store.register_isolated(key(1), pixels).unwrap();
    store.demand(key(1));
    assert!(store.wait_idle(WAIT));
    assert!(matches!(store.peek(key(1)), ImageState::Ready(_)));
    let (hold, mut release, entered) = Pause::new();
    store
        .request_isolated(key(2), move |cx| {
            hold.wait();
            pixels(cx)
        })
        .unwrap();
    entered.recv_timeout(WAIT).unwrap();
    assert!(store.refresh_isolated(key(1)));
    store.remove(key(1));
    assert!(matches!(drop_rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
    release.open();
    assert_eq!(drop_rx.recv_timeout(WAIT).unwrap(), "ev-image-isolated");
    assert!(store.wait_idle(WAIT));
}

fn eviction_rerun(keep_decoded: bool, use_get: bool) {
    let store = ImageStore::new();
    let events = Events::attach(&store);
    let uploads = Arc::new(Uploads::default());
    store.attach_textures(uploads.clone());
    let calls = Arc::new(AtomicUsize::new(0));
    store
        .request_isolated(key(1), {
            let calls = Arc::clone(&calls);
            move |cx| {
                calls.fetch_add(1, Ordering::Relaxed);
                pixels(cx)
            }
        })
        .unwrap();
    assert!(store.wait_idle(WAIT));
    store.set_budgets(Budgets {
        textures: 0,
        decoded: if keep_decoded { 24 } else { 0 },
    });
    assert!(store.resolve(key(1)).is_none());
    assert_eq!(
        store.stats().decoded_bytes,
        if keep_decoded { 24 } else { 0 }
    );
    store.set_budgets(Budgets::default());
    let (held, mut release, entered) = Pause::new();
    *uploads.hold.lock() = Some(held);
    if use_get {
        let _ = store.get(key(1));
    } else {
        store.demand(key(1));
    }
    let worker = entered.recv_timeout(WAIT).unwrap();
    assert_eq!(worker.1, "ev-image-isolated");
    normal_pair(&store, &events);
    assert!(matches!(store.peek(key(1)), ImageState::Pending { .. }));
    release.open();
    assert!(store.wait_idle(WAIT));
    assert_eq!(
        calls.load(Ordering::Relaxed),
        if keep_decoded { 1 } else { 2 }
    );
    let workers = uploads.workers.lock();
    assert_eq!(workers[0].1, "ev-image-isolated");
    assert_eq!(workers[1].1, "ev-image-isolated");
    assert_eq!(workers[0].0, workers[1].0);
}

#[test]
fn get_decoded_eviction_reruns_in_isolation() {
    eviction_rerun(false, true);
}
#[test]
fn demand_decoded_eviction_reruns_in_isolation() {
    eviction_rerun(false, false);
}
#[test]
fn get_texture_eviction_reuploads_in_isolation() {
    eviction_rerun(true, true);
}
#[test]
fn demand_texture_eviction_reuploads_in_isolation() {
    eviction_rerun(true, false);
}

fn rejected_rerun(keep_decoded: bool, use_get: bool) {
    let store = ImageStore::new();
    let calls = Arc::new(AtomicUsize::new(0));
    store
        .request_isolated(key(40), {
            let calls = Arc::clone(&calls);
            move |cx| {
                calls.fetch_add(1, Ordering::Relaxed);
                pixels(cx)
            }
        })
        .unwrap();
    assert!(store.wait_idle(WAIT));
    store.set_budgets(Budgets {
        textures: 0,
        decoded: if keep_decoded { 24 } else { 0 },
    });
    store.set_budgets(Budgets::default());
    let (slow, mut release, entered) = Pause::new();
    store
        .request_isolated(key(1), move |cx| {
            slow.wait();
            pixels(cx)
        })
        .unwrap();
    entered.recv_timeout(WAIT).unwrap();
    fill(&store);
    store.watch(key(40));
    let before = store.generation();
    if use_get {
        let _ = store.get(key(40));
    } else {
        store.demand(key(40));
    }
    assert!(
        matches!(store.peek(key(40)), ImageState::Failed(reason) if &*reason == isolated::BUSY)
    );
    assert_eq!(store.generation(), before + 1);
    let mut changed = Vec::new();
    store.drain_changed(&mut changed);
    assert_eq!(changed, [key(40)]);
    store.demand(key(40));
    let _ = store.get(key(40));
    assert_eq!(store.generation(), before + 1);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    release.open();
    assert!(store.wait_idle(WAIT));
}

#[test]
fn decoded_reload_overflow_via_get_notifies_once() {
    rejected_rerun(false, true);
}
#[test]
fn decoded_reload_overflow_via_demand_notifies_once() {
    rejected_rerun(false, false);
}
#[test]
fn kept_pixel_reload_overflow_via_get_notifies_once() {
    rejected_rerun(true, true);
}
#[test]
fn kept_pixel_reload_overflow_via_demand_notifies_once() {
    rejected_rerun(true, false);
}

#[test]
fn spawn_failure_is_terminal_and_does_not_affect_normal_workers() {
    let store = ImageStore::new();
    let events = Events::attach(&store);
    // Stage a known entry to verify watched failure as well as the startup path.
    store
        .begin(key(1), None, Arc::new(pixels), false, Class::Isolated)
        .unwrap();
    store.watch(key(1));
    store
        .shared()
        .fail_isolated_spawn
        .store(true, Ordering::Relaxed);
    let before = store.generation();
    assert_eq!(
        store.request_isolated(key(1), pixels),
        Err(isolated::UNAVAILABLE)
    );
    assert!(
        matches!(store.peek(key(1)), ImageState::Failed(reason) if &*reason == isolated::UNAVAILABLE)
    );
    assert_eq!(store.generation(), before + 1);
    let mut changed = Vec::new();
    store.drain_changed(&mut changed);
    assert_eq!(changed, [key(1)]);
    assert!(!store.shared().queue.lock().isolated_started);
    normal_pair(&store, &events);
    store
        .shared()
        .fail_isolated_spawn
        .store(false, Ordering::Relaxed);
    store
        .request_isolated(key(1), |_| panic!("failed key retried"))
        .unwrap();
    store.request_isolated(key(2), pixels).unwrap();
    assert!(store.wait_idle(WAIT));
    assert!(matches!(store.peek(key(1)), ImageState::Failed(_)));
    assert!(store.resolve(key(2)).is_some());
}

#[test]
fn class_conflict_leaves_the_normal_entry_unchanged() {
    let store = ImageStore::new();
    store.register(key(1), Some((2, 3)), pixels);
    let incarnation = store.shared().table.read().map[&key(1)].incarnation;
    let before = store.generation();
    assert_eq!(
        store.request_isolated(key(1), |_| panic!("conflicting loader")),
        Err(isolated::CONFLICT)
    );
    assert_eq!(
        store.shared().table.read().map[&key(1)].incarnation,
        incarnation
    );
    assert_eq!(store.size(key(1)), Some((2, 3)));
    assert_eq!(store.generation(), before);
    assert!(!store.shared().queue.lock().isolated_started);
    store.demand(key(1));
    assert!(store.wait_idle(WAIT));
    assert!(store.resolve(key(1)).is_some());
}

#[test]
fn removed_and_failed_jobs_release_the_lane_for_following_work() {
    let store = ImageStore::new();
    let (slow, mut release, entered) = Pause::new();
    store
        .request_isolated(key(1), move |cx| {
            slow.wait();
            pixels(cx)
        })
        .unwrap();
    entered.recv_timeout(WAIT).unwrap();
    store
        .request_isolated(key(2), |_| panic!("removed callback"))
        .unwrap();
    store.remove(key(2));
    store
        .request_isolated(key(3), |_| Err("decoder error".into()))
        .unwrap();
    store
        .request_isolated(key(4), |_| panic!("decoder panic"))
        .unwrap();
    store.request_isolated(key(5), pixels).unwrap();
    store.watch(key(3));
    store.watch(key(4));
    release.open();
    assert!(store.wait_idle(WAIT));
    assert!(!store.contains(key(2)));
    assert!(
        matches!(store.peek(key(3)), ImageState::Failed(reason) if &*reason == "decoder error")
    );
    assert!(matches!(store.peek(key(4)), ImageState::Failed(_)));
    assert!(store.resolve(key(5)).is_some());
    let mut changed = Vec::new();
    store.drain_changed(&mut changed);
    assert_eq!(changed, [key(3), key(4)]);
}
