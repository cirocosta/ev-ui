//! Reuse, lifecycle and class guards through the same store and workers.

use super::*;

fn request(
    store: &ImageStore,
    class: Class,
    loader: impl Fn(&LoadCtx<'_>) -> Result<Pixels, String> + Send + Sync + 'static,
) {
    match class {
        Class::Normal => store.request(key(1), loader),
        Class::Isolated => store.request_isolated(key(1), loader).unwrap(),
    }
}

fn assert_worker(class: Class, name: &str) {
    match class {
        Class::Normal => assert!(name == "ev-image-0" || name == "ev-image-1"),
        Class::Isolated => assert_eq!(name, "ev-image-isolated"),
    }
}

fn pop(store: &ImageStore, class: Class) -> Job {
    let mut queue = store.shared().queue.lock();
    match class {
        Class::Normal => queue.jobs.pop().unwrap(),
        Class::Isolated => queue.isolated.pop_front().unwrap(),
    }
}

fn queued_reuse(old_class: Class, new_class: Class) {
    let store = ImageStore::new();
    // Hold the old token at pop -> lookup, while the replacement uses its
    // actual worker. No test queue reorder and no shared per-job owner.
    match old_class {
        Class::Normal => store.shared().queue.lock().jobs.started = true,
        Class::Isolated => store.shared().queue.lock().isolated_started = true,
    }
    request(&store, old_class, |_| panic!("removed loader ran"));
    let old_job = pop(&store, old_class);
    store.remove(key(1));
    let calls = Arc::new(AtomicUsize::new(0));
    let (held, mut release, entered) = Pause::new();
    request(&store, new_class, {
        let calls = Arc::clone(&calls);
        move |cx| {
            if calls.fetch_add(1, Ordering::Relaxed) == 0 {
                held.wait();
            }
            pixels(cx)
        }
    });
    let worker = entered.recv_timeout(WAIT).unwrap();
    assert_worker(new_class, &worker.1);
    store.shared().run(old_job);
    assert_eq!(
        calls.load(Ordering::Relaxed),
        1,
        "old token entered the new class"
    );
    release.open();
    assert!(store.wait_idle(WAIT));
    assert!(store.resolve(key(1)).is_some());
}

#[test]
fn queued_normal_cannot_capture_recreated_isolated_loader() {
    queued_reuse(Class::Normal, Class::Isolated);
}

#[test]
fn queued_isolated_cannot_capture_recreated_normal_loader() {
    queued_reuse(Class::Isolated, Class::Normal);
}

#[test]
fn removed_decoder_skips_texture_creation() {
    let store = ImageStore::with_threads(Budgets::default(), 1);
    let uploads = Arc::new(Uploads::default());
    store.attach_textures(uploads.clone());
    let (decoding, mut release, entered) = Pause::new();
    let a = store
        .register_scoped(key(1), None, move |cx| {
            decoding.wait();
            pixels(cx)
        })
        .unwrap();
    store.demand(a.key());
    entered.recv_timeout(WAIT).unwrap();
    drop(a);
    assert!(!store.contains(key(1)));
    release.open();
    assert!(store.wait_idle(WAIT));
    assert_eq!(
        uploads.workers.lock().len(),
        0,
        "removed A reached the factory"
    );
    assert!(!store.contains(key(1)));

    let b = store.register_scoped(key(2), None, pixels).unwrap();
    store.demand(b.key());
    assert!(store.wait_idle(WAIT));
    assert!(matches!(store.peek(b.key()), ImageState::Ready(_)));
    assert_eq!(uploads.workers.lock().len(), 1);
}

#[derive(Clone, Copy)]
enum Outcome {
    Success,
    Error,
    Panic,
}

fn assert_pending(store: &ImageStore) {
    assert_eq!(store.size(key(1)), Some((2, 3)));
    assert!(matches!(
        store.peek(key(1)),
        ImageState::Pending { size: Some((2, 3)) }
    ));
    assert_eq!(
        (store.stats().texture_bytes, store.stats().decoded_bytes),
        (0, 0)
    );
    let mut changed = Vec::new();
    store.drain_changed(&mut changed);
    assert!(changed.is_empty(), "stale work changed replacement rows");
}

fn running_reuse(old_class: Class, new_class: Class, outcome: Outcome) {
    let store = ImageStore::new();
    let events = Events::attach(&store);
    let (start, mut release_start, entered_start) = Pause::new();
    let (finish, mut release_finish, entered_finish) = Pause::new();
    request(&store, old_class, move |cx| {
        start.wait();
        cx.set_size(9, 11);
        finish.wait();
        match outcome {
            Outcome::Success => Pixels::from_premultiplied(9, 11, vec![1; 396]),
            Outcome::Error => Err("old class error".into()),
            Outcome::Panic => panic!("old class panic"),
        }
    });
    let worker = entered_start.recv_timeout(WAIT).unwrap();
    assert_worker(old_class, &worker.1);
    store.remove(key(1));
    let (new, mut release_new, entered_new) = Pause::new();
    request(&store, new_class, move |cx| {
        cx.set_size(2, 3);
        new.wait();
        pixels(cx)
    });
    let new_worker = entered_new.recv_timeout(WAIT).unwrap();
    assert_worker(new_class, &new_worker.1);
    assert_ne!(worker.0, new_worker.0);
    store.watch(key(1));
    release_start.open();
    entered_finish.recv_timeout(WAIT).unwrap();
    assert_pending(&store);
    // All other producers are held. Metadata already returned before this
    // gate: the next ordinary wake is after the old result was processed.
    let before = store.generation();
    release_finish.open();
    events.until(|| store.generation() > before);
    assert_pending(&store);
    release_new.open();
    assert!(store.wait_idle(WAIT));
    let image = store.resolve(key(1)).unwrap();
    assert_eq!(image.size(), (2, 3));
    assert_eq!(image.pixels().unwrap().data(), &[255; 24]);
}

#[test]
fn running_normal_results_cannot_change_recreated_isolated_entry() {
    for outcome in [Outcome::Success, Outcome::Error, Outcome::Panic] {
        running_reuse(Class::Normal, Class::Isolated, outcome);
    }
}

#[test]
fn running_isolated_results_cannot_change_recreated_normal_entry() {
    for outcome in [Outcome::Success, Outcome::Error, Outcome::Panic] {
        running_reuse(Class::Isolated, Class::Normal, outcome);
    }
}

fn stepped_isolated() -> ImageStore {
    let store = ImageStore::new();
    store.shared().queue.lock().isolated_started = true;
    store
}

#[test]
fn class_mismatch_blocks_capture_metadata_and_success_install() {
    let store = stepped_isolated();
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
    let mut wrong = pop(&store, Class::Isolated);
    let correct = wrong;
    wrong.class = Class::Normal;
    store.watch(key(1));
    store.shared().run(wrong);
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    LoadCtx {
        shared: store.shared(),
        job: wrong,
    }
    .set_size(9, 11);
    assert_eq!(store.size(key(1)), None);
    let made = Arc::new(
        pixels(&LoadCtx {
            shared: store.shared(),
            job: correct,
        })
        .unwrap(),
    );
    store.shared().install(wrong, &made, None, false);
    assert!(matches!(store.peek(key(1)), ImageState::Pending { .. }));
    assert_eq!(
        (store.stats().texture_bytes, store.stats().decoded_bytes),
        (0, 0)
    );
    let mut changed = Vec::new();
    store.drain_changed(&mut changed);
    assert_eq!(changed.as_slice(), &[]);
    store.shared().run(correct);
    assert!(store.resolve(key(1)).is_some());
}

fn waiting(store: &ImageStore, normal: usize, isolated: usize) {
    let shared = store.shared();
    let mut queue = shared.queue.lock();
    let end = Instant::now() + WAIT;
    while shared.waiting_normal.load(Ordering::Relaxed) != normal
        || shared.waiting_isolated.load(Ordering::Relaxed) != isolated
    {
        assert!(
            !shared.idle.wait_until(&mut queue, end).timed_out(),
            "workers did not park"
        );
    }
}

#[test]
fn a_parked_worker_reclaims_expired_bytes_before_the_next_reservation() {
    let store = ImageStore::with_threads(
        Budgets {
            decoded: 36,
            ..Budgets::default()
        },
        1,
    );
    store.advance_frame();
    let (hold, mut release, entered) = Pause::new();
    store.request(key(1), move |cx| {
        hold.wait();
        pixels(cx)
    });
    entered.recv_timeout(WAIT).unwrap();

    // hold back one real admission until the same wake as the expiry
    let (tx, rx) = mpsc::channel();
    store.request(key(3), move |cx| {
        let reserved = cx.reserve_decoded(12);
        tx.send((reserved, cx.reserve_decoded(1).is_none()))
            .unwrap();
        pixels(cx)
    });
    let shared = store.shared();
    // park only the token. taking the whole queue would reset worker startup.
    let pending = pop(&store, Class::Normal);
    store.request(key(2), pixels);
    release.open();
    assert!(store.wait_idle(WAIT));
    assert_eq!(store.stats().decoded_bytes, 48);

    // the first maintenance pass only refreshes the two timestamps
    store.advance_frame();
    for k in [key(1), key(2)] {
        assert!(store.resolve(k).is_some());
    }
    store.advance_frame();
    assert!(store.wait_idle(WAIT));
    waiting(&store, 1, 0);
    assert_eq!(shared.maintenance_at.load(Ordering::Relaxed), 4);
    let slot = shared.queue.lock().jobs.push(pending).unwrap();
    assert_eq!(
        shared.table.read().map[&pending.key].kind,
        Kind::Queued(slot)
    );
    store.advance_frame();

    let (reserved, refused_more) = rx.recv_timeout(WAIT).unwrap();
    let charge = reserved.expect("expired pixels blocked the reservation");
    assert!(refused_more, "the reservation crossed the decoded budget");
    assert!(store.wait_idle(WAIT));
    // the new image stays protected, and the reservation remains charged
    assert_eq!(store.stats().decoded_bytes, 36);
    drop(charge);
    assert_eq!(store.stats().decoded_bytes, 24);
}

#[test]
fn a_normal_worker_rejects_an_isolated_job_token() {
    let store = stepped_isolated();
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
    let job = pop(&store, Class::Isolated);
    // Corrupt only queue routing, retaining the real isolated job identity.
    // The independent worker-class guard must reject it before capture.
    let mut queue = store.shared().queue.lock();
    queue.jobs.push(job).unwrap();
    assert!(store.shared().ensure_threads(&mut queue));
    drop(queue);
    store.shared().work.notify_one();
    waiting(&store, 2, 0);
    assert_eq!(
        calls.load(Ordering::Relaxed),
        0,
        "normal worker ran isolated loader"
    );
    store.shared().run(job);
}

struct Dropped(Sender<()>);
impl TextureFactory for Dropped {
    fn create(&self, _: &Pixels) -> Result<Box<dyn Any + Send + Sync>, String> {
        Ok(Box::new(()))
    }
}
impl Drop for Dropped {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

// A broken shutdown notification must still let the fixture release its
// parked threads while unwinding, after the actual assertion has failed.
struct WakeOnDrop(std::sync::Weak<Shared>);
impl Drop for WakeOnDrop {
    fn drop(&mut self) {
        if let Some(shared) = self.0.upgrade() {
            shared.work.notify_all();
            shared.isolated_work.notify_all();
        }
    }
}

#[test]
fn shutdown_wakes_both_parked_worker_classes() {
    let store = ImageStore::new();
    store.request(key(2), pixels);
    store.request_isolated(key(1), pixels).unwrap();
    assert!(store.wait_idle(WAIT));
    waiting(&store, 2, 1);
    let (done, observed) = mpsc::channel();
    store.attach_textures(Arc::new(Dropped(done)));
    let weak = Arc::downgrade(store.shared());
    let _cleanup = WakeOnDrop(weak.clone());
    drop(store);
    observed.recv_timeout(WAIT).unwrap();
    assert!(
        weak.upgrade().is_none(),
        "worker retained the store after shutdown"
    );
}

struct Finished(Sender<()>);
impl Drop for Finished {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

#[test]
fn shutdown_does_not_join_running_work_or_start_queued_work() {
    let store = ImageStore::new();
    let (held, mut release, entered) = Pause::new();
    let (finished, observed_finished) = mpsc::channel();
    store
        .request_isolated(key(1), move |cx| {
            let _finished = Finished(finished.clone());
            held.wait();
            pixels(cx)
        })
        .unwrap();
    entered.recv_timeout(WAIT).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    store
        .request_isolated(key(2), {
            let calls = Arc::clone(&calls);
            move |cx| {
                calls.fetch_add(1, Ordering::Relaxed);
                pixels(cx)
            }
        })
        .unwrap();
    let (done, observed) = mpsc::channel();
    store.attach_textures(Arc::new(Dropped(done)));
    drop(store);
    assert!(matches!(
        observed_finished.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    release.open();
    observed.recv_timeout(WAIT).unwrap();
    assert_eq!(
        calls.load(Ordering::Relaxed),
        0,
        "queued loader ran after shutdown"
    );
}

#[test]
fn wait_idle_includes_isolated_pending_and_running_work() {
    let store = stepped_isolated();
    store.request_isolated(key(1), pixels).unwrap();
    // A zero-deadline query tests state only, not elapsed-time performance.
    assert!(!store.wait_idle(Duration::ZERO));
    let job = pop(&store, Class::Isolated);
    store.shared().run(job);
    assert!(store.wait_idle(WAIT));
    let store = ImageStore::new();
    let (held, mut release, entered) = Pause::new();
    store
        .request_isolated(key(1), move |cx| {
            held.wait();
            pixels(cx)
        })
        .unwrap();
    entered.recv_timeout(WAIT).unwrap();
    assert!(!store.wait_idle(Duration::ZERO));
    release.open();
    assert!(store.wait_idle(WAIT));
}
