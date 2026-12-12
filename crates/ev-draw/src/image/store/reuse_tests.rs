//! Step actual queued jobs at the lookup boundary; hold running loaders
//! across replacement without sleeps or changes to the store's queue order.

use std::sync::mpsc::{self, Receiver, Sender};

use super::*;

const WAIT: Duration = Duration::from_secs(10);
const SIZE: (u32, u32) = (3, 5);
const BYTES: usize = 3 * 5 * 4;

fn key() -> ImageKey {
    ImageKey::of(b"reused-normal-key")
}

fn pixels(width: u32, height: u32, value: u8) -> Result<Pixels, String> {
    Pixels::from_premultiplied(
        width,
        height,
        vec![value; width as usize * height as usize * 4],
    )
}

fn replacement(_: &LoadCtx<'_>) -> Result<Pixels, String> {
    pixels(SIZE.0, SIZE.1, 255)
}

/// Suppress automatic threads so a test can step the production `run`
/// after a job was popped but before it looks up an entry. Queue LIFO is
/// unchanged, and every step returns only after installation was processed.
fn stepped() -> ImageStore {
    let store = ImageStore::new();
    store.shared().started.store(true, Ordering::Relaxed);
    store
}

fn step(store: &ImageStore) {
    let job = store.shared().queue.lock().jobs.pop().unwrap();
    store.shared().run(job);
}

#[test]
fn expiration_leaves_eviction_to_the_worker_and_rechecks_a_fresh_draw() {
    let store = stepped();
    store.advance_frame();
    let first = ImageKey(1);
    let second = ImageKey(2);
    for k in [first, second] {
        store.request(k, replacement);
        step(&store);
    }
    store.set_budgets(Budgets {
        textures: BYTES,
        decoded: BYTES,
    });
    store.advance_frame();
    assert!(store.wait_idle(Duration::ZERO));
    store.advance_frame();
    assert_eq!(store.stats().evictions, 0, "the frame evicted a resident");
    assert!(
        !store.wait_idle(Duration::ZERO),
        "maintenance must be pending"
    );

    // the oldest key wins the tie, but it came back into view before
    // the worker could run. no more frames arrive after this draw.
    let in_flight = store.resolve(first).unwrap();
    let shared = Arc::clone(store.shared());
    let worker = std::thread::spawn(move || shared.work_loop(Class::Normal));
    assert!(store.wait_idle(WAIT));
    let stats = store.stats();
    assert_eq!((stats.ready, stats.evictions), (1, 2));
    assert_eq!((stats.texture_bytes, stats.decoded_bytes), (BYTES, BYTES));
    assert!(store.resolve(first).is_some());
    assert!(store.resolve(second).is_none());
    assert_eq!(in_flight.size(), SIZE);
    drop(store);
    worker.join().unwrap();
}

struct Pause {
    entered: Sender<()>,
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
    fn new() -> (Arc<Self>, Release, Receiver<()>) {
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
        self.entered.send(()).unwrap();
        self.resume.lock().recv_timeout(WAIT).unwrap();
    }
}

#[test]
fn a_blocked_texture_drop_releases_both_locks_before_the_next_victim() {
    struct Factory(Mutex<Option<Arc<Pause>>>);
    struct Texture(Option<Arc<Pause>>);

    impl TextureFactory for Factory {
        fn create(&self, _: &Pixels) -> Result<Box<dyn Any + Send + Sync>, String> {
            Ok(Box::new(Texture(self.0.lock().take())))
        }
    }

    impl Drop for Texture {
        fn drop(&mut self) {
            if let Some(pause) = &self.0 {
                pause.wait();
            }
        }
    }

    let store = ImageStore::with_threads(Budgets::default(), 1);
    let (pause, mut release, entered) = Pause::new();
    store.attach_textures(Arc::new(Factory(Mutex::new(Some(pause)))));
    store.advance_frame();
    store.request(ImageKey(1), replacement);
    assert!(store.wait_idle(WAIT));
    let register = || {
        store
            .register_scoped(ImageKey(2), Some(SIZE), replacement)
            .unwrap()
    };
    let old = register();
    store.demand(old.key());
    for k in 3..=8 {
        store.request(ImageKey(k), replacement);
    }
    assert!(store.wait_idle(WAIT));
    store.set_budgets(Budgets {
        textures: 2 * BYTES,
        decoded: 2 * BYTES,
    });
    store.advance_frame();
    store.advance_frame();
    entered.recv_timeout(WAIT).unwrap();
    assert!(store.shared().table.try_write().is_some());
    assert!(store.shared().queue.try_lock().is_some());
    assert!(!store.wait_idle(Duration::ZERO));
    assert_eq!(store.stats().evictions, 2, "only one victim was detached");
    assert!(store.resolve(ImageKey(1)).is_none());

    // two other candidates change before retirement can resume
    drop(old);
    let new = register();
    store.demand(new.key());
    let drawn = store.resolve(ImageKey(3)).unwrap();
    release.open();
    assert!(store.wait_idle(WAIT));
    let stats = store.stats();
    assert_eq!((stats.ready, stats.evictions), (2, 12));
    assert_eq!(
        (stats.texture_bytes, stats.decoded_bytes),
        (2 * BYTES, 2 * BYTES)
    );
    assert!(store.resolve(new.key()).is_some());
    assert!(store.resolve(ImageKey(3)).unwrap().same(&drawn));
    drop(new);
    assert!(!store.contains(ImageKey(2)));
}

#[derive(Clone, Copy)]
enum Replace {
    Recreate,
    Insert,
}

fn replace(store: &ImageStore, how: Replace) {
    match how {
        Replace::Recreate => {
            store.remove(key());
            store.register(key(), Some(SIZE), replacement);
            store.demand(key());
        }
        Replace::Insert => {
            store
                .insert_rgba(key(), SIZE.0, SIZE.1, vec![255; BYTES])
                .unwrap();
        }
    }
    store.watch(key());
}

fn assert_unchanged(store: &ImageStore, how: Replace) {
    assert_eq!(
        store.size(key()),
        Some(SIZE),
        "old metadata changed the entry"
    );
    let stats = store.stats();
    match how {
        Replace::Recreate => {
            assert!(
                matches!(store.peek(key()), ImageState::Pending { size: Some(SIZE) }),
                "old result changed the new pending entry"
            );
            assert_eq!((stats.texture_bytes, stats.decoded_bytes), (0, 0));
            assert_eq!((stats.pending, stats.ready, stats.failed), (1, 0, 0));
        }
        Replace::Insert => {
            let image = store.resolve(key()).expect("the replacement disappeared");
            assert_eq!(image.size(), SIZE);
            assert_eq!(image.pixels().unwrap().data(), &[255; BYTES]);
            assert_eq!((stats.texture_bytes, stats.decoded_bytes), (BYTES, 0));
            assert_eq!((stats.pending, stats.ready, stats.failed), (0, 1, 0));
        }
    }
    let mut changed = Vec::new();
    store.drain_changed(&mut changed);
    assert!(
        changed.is_empty(),
        "old work reported the replacement: {changed:?}"
    );
}

#[test]
fn a_popped_old_job_cannot_capture_a_recreated_loader() {
    let store = stepped();
    store.request(key(), |_| panic!("the removed loader must not start"));
    let old_job = store.shared().queue.lock().jobs.pop().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    store.remove(key());
    store.register(key(), Some(SIZE), {
        let calls = Arc::clone(&calls);
        move |cx| {
            calls.fetch_add(1, Ordering::Relaxed);
            replacement(cx)
        }
    });
    store.demand(key());
    store.watch(key());
    store.shared().run(old_job);
    assert_eq!(
        calls.load(Ordering::Relaxed),
        0,
        "old token ran the new loader"
    );
    assert_unchanged(&store, Replace::Recreate);
    step(&store);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(store.resolve(key()).unwrap().size(), SIZE);
}

#[test]
fn an_old_queued_job_cannot_duplicate_a_running_replacement() {
    let store = stepped();
    store.request(key(), |_| panic!("the removed loader must not start"));
    store.remove(key());
    let calls = Arc::new(AtomicUsize::new(0));
    let (held, release, entered) = Pause::new();
    store.request(key(), {
        let calls = Arc::clone(&calls);
        move |cx| {
            if calls.fetch_add(1, Ordering::Relaxed) == 0 {
                held.wait();
            }
            replacement(cx)
        }
    });
    // Real LIFO pops the new token first, leaving the removed entry's token.
    let new_job = store.shared().queue.lock().jobs.pop().unwrap();
    let old_job = store.shared().queue.lock().jobs.pop().unwrap();
    std::thread::scope(|threads| {
        let mut release = release;
        let new = threads.spawn(|| store.shared().run(new_job));
        entered.recv_timeout(WAIT).unwrap();
        store.shared().run(old_job);
        assert_eq!(
            calls.load(Ordering::Relaxed),
            1,
            "old token duplicated the load"
        );
        release.open();
        new.join().unwrap();
    });
    assert_eq!(store.resolve(key()).unwrap().size(), SIZE);
}

#[test]
fn an_old_job_cannot_upload_a_recreated_entries_kept_pixels() {
    let store = stepped();
    store.request(key(), |_| panic!("the removed loader must not start"));
    let old_job = store.shared().queue.lock().jobs.pop().unwrap();
    replace(&store, Replace::Recreate);
    step(&store);
    let mut changed = Vec::new();
    store.drain_changed(&mut changed);
    store.set_budgets(Budgets {
        decoded: BYTES,
        textures: 0,
    });
    assert!(store.resolve(key()).is_none());
    assert_eq!(store.stats().decoded_bytes, BYTES);
    store.set_budgets(Budgets::default());
    store.demand(key());
    let before = store.stats().uploads;
    store.shared().run(old_job);
    assert_eq!(
        store.stats().uploads,
        before,
        "old token uploaded kept pixels"
    );
    assert!(matches!(store.peek(key()), ImageState::Pending { .. }));
    step(&store);
    assert_eq!(store.resolve(key()).unwrap().size(), SIZE);
}

fn late_metadata(how: Replace) {
    let store = stepped();
    let (start, release_start, entered) = Pause::new();
    let (finish, release_finish, wrote) = Pause::new();
    store.request(key(), move |cx| {
        start.wait();
        assert_eq!(cx.key(), key());
        cx.set_size(9, 11);
        finish.wait();
        pixels(9, 11, 1)
    });
    let old_job = store.shared().queue.lock().jobs.pop().unwrap();
    std::thread::scope(|threads| {
        // These guards release before scope joins, including on assertion panic.
        let mut release_start = release_start;
        let mut release_finish = release_finish;
        let old = threads.spawn(|| store.shared().run(old_job));
        entered.recv_timeout(WAIT).unwrap();
        replace(&store, how);
        release_start.open();
        wrote.recv_timeout(WAIT).unwrap();
        assert_unchanged(&store, how);
        release_finish.open();
        old.join().unwrap();
        assert_unchanged(&store, how);
    });
}

#[test]
fn late_metadata_cannot_change_a_recreated_entry() {
    late_metadata(Replace::Recreate);
}

#[test]
fn late_metadata_cannot_change_an_inserted_entry() {
    late_metadata(Replace::Insert);
}

#[derive(Clone, Copy)]
enum Outcome {
    Success,
    Error,
    Panic,
}

fn late_result(how: Replace, outcome: Outcome) {
    let store = stepped();
    let (held, release, entered) = Pause::new();
    store.request(key(), move |_| {
        held.wait();
        match outcome {
            Outcome::Success => pixels(9, 11, 1),
            Outcome::Error => Err("old loader error".into()),
            Outcome::Panic => panic!("old loader panic"),
        }
    });
    let old_job = store.shared().queue.lock().jobs.pop().unwrap();
    std::thread::scope(|threads| {
        let mut release = release;
        let old = threads.spawn(|| store.shared().run(old_job));
        entered.recv_timeout(WAIT).unwrap();
        replace(&store, how);
        release.open();
        old.join().unwrap();
        assert_unchanged(&store, how);
    });
}

#[test]
fn late_success_cannot_install_into_a_recreated_entry() {
    late_result(Replace::Recreate, Outcome::Success);
}

#[test]
fn late_error_cannot_fail_a_recreated_entry() {
    late_result(Replace::Recreate, Outcome::Error);
}

#[test]
fn caught_old_panic_cannot_fail_a_recreated_entry() {
    late_result(Replace::Recreate, Outcome::Panic);
}

#[test]
fn inserted_pixels_survive_late_success_error_and_panic() {
    for outcome in [Outcome::Success, Outcome::Error, Outcome::Panic] {
        late_result(Replace::Insert, outcome);
    }
}

#[test]
fn a_retired_scoped_loader_can_finish_without_touching_a_replacement() {
    for fail in [false, true] {
        let store = stepped();
        let (paused, release, entered) = Pause::new();
        let source: Arc<[u8]> = vec![1; 64 << 10].into();
        let old_source = Arc::downgrade(&source);
        let first = store
            .register_scoped(key(), Some((9, 11)), move |cx| {
                paused.wait();
                cx.set_size(19, 23);
                if fail {
                    Err("old SVG failed".into())
                } else {
                    pixels(19, 23, source[0])
                }
            })
            .unwrap();
        let second = store
            .register_scoped(key(), None, |_| panic!("a shared key already has a loader"))
            .unwrap();
        store.watch(key());
        store.demand(key());
        let old_job = store.shared().queue.lock().jobs.pop().unwrap();
        std::thread::scope(|threads| {
            let mut release = release;
            let old = threads.spawn(|| store.shared().run(old_job));
            entered.recv_timeout(WAIT).unwrap();
            drop(first);
            assert!(store.contains(key()));
            drop(second);
            assert!(!store.contains(key()));
            let mut changed = Vec::new();
            store.drain_changed(&mut changed);
            assert_eq!(changed, [key()]);
            assert_eq!(
                old_source.strong_count(),
                1,
                "the worker still owns the source"
            );

            let new = store
                .register_scoped(key(), Some(SIZE), replacement)
                .unwrap();
            store.demand(key());
            store.watch(key());
            release.open();
            old.join().unwrap();
            assert_eq!(
                old_source.strong_count(),
                0,
                "the source outlived the worker"
            );
            assert_unchanged(&store, Replace::Recreate);
            assert_eq!(store.scoped_ready_generation(), 0);
            step(&store);
            assert_eq!(store.scoped_ready_generation(), 1);
            assert_eq!(store.resolve(key()).unwrap().size(), SIZE);
            drop(new);
            assert!(!store.contains(key()));
        });
    }
}

#[test]
fn close_unlinks_queued_reupload_without_freeing_kept_pixels() {
    let store = stepped();
    let mut owner = store
        .register_scoped(key(), Some(SIZE), replacement)
        .unwrap();
    store.demand(key());
    step(&store);
    store.set_budgets(Budgets {
        decoded: BYTES,
        textures: 0,
    });
    assert!(store.resolve(key()).is_none());
    let kept = Arc::downgrade(
        store.shared().table.read().map[&key()]
            .decoded
            .as_ref()
            .unwrap(),
    );
    assert_eq!(store.stats().decoded_bytes, BYTES);
    store.set_budgets(Budgets::default());
    store.demand(key());
    assert_eq!(store.shared().queue.lock().jobs.len(), 1);
    let mut retired = Vec::new();
    let uploads = store.stats().uploads;
    assert!(!owner.retain_ready(&mut retired));
    assert!(!store.contains(key()));
    assert!(store.shared().queue.lock().jobs.is_empty());
    assert_eq!(store.stats().decoded_bytes, 0);
    assert_eq!(store.stats().uploads, uploads);
    assert!(
        kept.upgrade().is_some(),
        "close must hand kept pixels to retirement"
    );
    drop(owner);
    std::thread::spawn(move || drop(retired)).join().unwrap();
    assert!(kept.upgrade().is_none());
}

#[test]
fn closing_one_pending_owner_keeps_the_other_owners_job() {
    let store = stepped();
    let mut closing = store
        .register_scoped(key(), Some(SIZE), replacement)
        .unwrap();
    let live = store
        .register_scoped(key(), Some(SIZE), replacement)
        .unwrap();
    store.demand(key());
    let mut retired = Vec::new();
    assert!(!closing.retain_ready(&mut retired));
    assert!(retired.is_empty());
    drop(closing);
    step(&store);
    assert!(matches!(store.peek(key()), ImageState::Ready(_)));
    drop(live);
    assert!(!store.contains(key()));
}

#[test]
fn close_and_publication_order_decides_who_retires_the_registration() {
    struct DropThread(
        mpsc::Sender<(std::thread::ThreadId, bool)>,
        std::sync::Weak<Shared>,
    );
    impl Drop for DropThread {
        fn drop(&mut self) {
            let shared = self.1.upgrade().unwrap();
            let unlocked = shared.table.try_read().is_some();
            let _ = self.0.send((std::thread::current().id(), unlocked));
        }
    }

    struct Factory(
        mpsc::Sender<(std::thread::ThreadId, bool)>,
        std::sync::Weak<Shared>,
    );
    impl TextureFactory for Factory {
        fn create(&self, _: &Pixels) -> Result<Box<dyn Any + Send + Sync>, String> {
            Ok(Box::new(DropThread(self.0.clone(), self.1.clone())))
        }
    }

    for publish_first in [false, true] {
        let store = stepped();
        let (paused, mut release, entered) = Pause::new();
        let (send, dropped) = mpsc::channel();
        if publish_first {
            store.attach_textures(Arc::new(Factory(
                send.clone(),
                Arc::downgrade(&store.handle.shared),
            )));
        }
        let mut owner = store
            .register_scoped(key(), Some(SIZE), move |cx| {
                paused.wait();
                replacement(cx)
            })
            .unwrap();
        store.demand(key());
        let job = store.shared().queue.lock().jobs.pop().unwrap();
        let worker = std::thread::spawn({
            let store = store.clone();
            move || store.shared().run(job)
        });
        entered.recv_timeout(WAIT).unwrap();
        let mut retired = Vec::new();
        if publish_first {
            release.open();
            worker.join().unwrap();
            assert!(owner.retain_ready(&mut retired));
            assert!(retired.is_empty());
            assert!(matches!(store.peek(key()), ImageState::Ready(_)));
            assert!(dropped.try_recv().is_err());
            let retire = std::thread::spawn(move || drop(owner));
            let retire_id = retire.thread().id();
            retire.join().unwrap();
            assert_eq!(dropped.recv_timeout(WAIT).unwrap(), (retire_id, true));
            assert_eq!(store.scoped_ready_generation(), 1);
        } else {
            assert!(!owner.retain_ready(&mut retired));
            assert!(retired.is_empty());
            assert!(!store.contains(key()), "close cancels before retirement");
            drop(owner);
            release.open();
            worker.join().unwrap();
            assert!(dropped.try_recv().is_err());
            assert_eq!(store.scoped_ready_generation(), 0);
        }
        assert!(!store.contains(key()));
    }
}

#[test]
fn an_outdated_owner_cannot_retire_a_recreated_registration() {
    let store = stepped();
    let stale = store
        .register_scoped(key(), Some(SIZE), replacement)
        .unwrap();
    store.remove(key());
    let fresh = store
        .register_scoped(key(), Some(SIZE), replacement)
        .unwrap();
    drop(stale);
    assert!(store.contains(fresh.key()));
    drop(fresh);
    assert!(!store.contains(key()));
}

#[test]
fn retiring_ready_scoped_owners_skips_an_unrelated_backlog() {
    let store = stepped();
    let owners: Vec<_> = (0..4)
        .map(|n| {
            let key = ImageKey(n);
            let owner = store.register_scoped(key, Some(SIZE), replacement).unwrap();
            store.demand(key);
            step(&store);
            assert!(matches!(store.peek(key), ImageState::Ready(_)));
            owner
        })
        .collect();
    for n in 100..164 {
        store.register(ImageKey(n), Some(SIZE), replacement);
        store.demand(ImageKey(n));
    }
    let retired: Vec<_> = owners
        .into_iter()
        .map(|owner| owner.detach().unwrap())
        .collect();
    assert_eq!(
        retired.iter().map(RetiredImage::bytes).sum::<usize>(),
        4 * 2 * BYTES
    );
    assert_eq!(store.stats().decoded_bytes, 0);
    assert_eq!(store.stats().texture_bytes, 0);
    let queue = store.shared().queue.lock();
    assert_eq!(queue.jobs.len(), 64);
    assert_eq!(queue.scoped_retire_visits, 0);
}

#[test]
fn retiring_scoped_owners_removes_queued_admissions() {
    let store = stepped();
    for n in 0..1000u64 {
        let key = ImageKey(n);
        let owner = store.register_scoped(key, Some(SIZE), replacement).unwrap();
        store.demand(key);
        assert_eq!(store.shared().queue.lock().jobs.len(), 1);
        assert!(owner.detach().is_none());
        let queue = store.shared().queue.lock();
        assert!(queue.jobs.is_empty());
        drop(queue);
        assert!(!store.contains(key));
    }
    assert_eq!(store.shared().queue.lock().scoped_retire_visits, 1000);
}

#[test]
fn a_queued_scoped_job_cannot_complete_a_recreated_same_size_raster() {
    let store = stepped();
    let old = store
        .register_scoped(key(), Some(SIZE), |_| panic!("the old loader must not run"))
        .unwrap();
    store.demand(key());
    let old_job = store.shared().queue.lock().jobs.pop().unwrap();
    drop(old);
    let new = store
        .register_scoped(key(), Some(SIZE), replacement)
        .unwrap();
    store.demand(key());
    store.watch(key());

    let generation = store.generation();
    store.shared().run(old_job);
    assert_unchanged(&store, Replace::Recreate);
    assert_eq!(store.generation(), generation);
    assert_eq!(store.scoped_ready_generation(), 0);

    step(&store);
    assert_eq!(store.generation(), generation + 1);
    assert_eq!(store.scoped_ready_generation(), 1);
    let image = store.resolve(new.key()).expect("the replacement is ready");
    assert_eq!(image.pixels().unwrap().data(), &[255; BYTES]);
    let mut changed = Vec::new();
    assert_eq!(
        store.drain_changed(&mut changed),
        0,
        "same size needs no row reprepare"
    );
}

#[test]
fn same_entry_metadata_and_success_still_publish() {
    let store = stepped();
    store.request(key(), |cx| {
        assert_eq!(cx.key(), key());
        cx.set_size(SIZE.0, SIZE.1);
        replacement(cx)
    });
    store.watch(key());
    step(&store);
    assert_eq!(
        store.resolve(key()).unwrap().pixels().unwrap().data(),
        &[255; BYTES]
    );
    assert_eq!(store.size(key()), Some(SIZE));
    let stats = store.stats();
    assert_eq!((stats.texture_bytes, stats.decoded_bytes), (BYTES, BYTES));
    let mut changed = Vec::new();
    store.drain_changed(&mut changed);
    assert_eq!(changed, [key()]);
}

#[test]
fn normal_jobs_keep_newest_first_order() {
    let store = stepped();
    let seen = Arc::new(Mutex::new(Vec::new()));
    for n in 0..3 {
        let seen = Arc::clone(&seen);
        store.request(ImageKey::of(&[n]), move |_| {
            seen.lock().push(n);
            pixels(1, 1, n)
        });
    }
    for _ in 0..3 {
        step(&store);
    }
    assert_eq!(&*seen.lock(), &[2, 1, 0]);
}

#[test]
fn both_default_workers_can_enter_before_either_finishes() {
    let store = ImageStore::new();
    let (first, mut release_first, entered_first) = Pause::new();
    let (second, mut release_second, entered_second) = Pause::new();
    store.request(ImageKey::of(b"first"), move |cx| {
        first.wait();
        replacement(cx)
    });
    store.request(ImageKey::of(b"second"), move |cx| {
        second.wait();
        replacement(cx)
    });
    entered_first.recv_timeout(WAIT).unwrap();
    entered_second.recv_timeout(WAIT).unwrap();
    release_first.open();
    release_second.open();
    assert!(store.wait_idle(WAIT));
    assert_eq!(store.stats().ready, 2);
}

#[test]
fn report_layout_and_retained_queue_storage() {
    let store = stepped();
    for n in 0..64 {
        store.request(ImageKey::of(&[n]), replacement);
    }
    let queue = store.shared().queue.lock();
    let item = std::mem::size_of_val(&queue.jobs[0]);
    println!(
        "image store layout: arch={} debug={} Entry={} Table={} Queue={} LoadCtx={} item={} len={} capacity={} retained_bytes={}",
        std::env::consts::ARCH,
        cfg!(debug_assertions),
        std::mem::size_of::<Entry>(),
        std::mem::size_of::<Table>(),
        std::mem::size_of::<Queue>(),
        std::mem::size_of::<LoadCtx<'_>>(),
        item,
        queue.jobs.len(),
        queue.jobs.capacity(),
        item * queue.jobs.capacity(),
    );
}
