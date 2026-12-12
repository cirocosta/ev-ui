use super::*;

#[test]
fn cancelling_normal_loads_reclaims_storage_before_the_worker_resumes() {
    for cycles in [1_000, 50_000] {
        let store = ImageStore::with_threads(Budgets::default(), 1);
        let (held, mut release, entered) = Pause::new();
        store.request(ImageKey(1), move |cx| {
            held.wait();
            replacement(cx)
        });
        entered.recv_timeout(WAIT).unwrap();
        let initial_bytes = store.shared().queue.lock().jobs.bytes();
        let obsolete = Arc::new(AtomicUsize::new(0));
        let mut peak_admission = Duration::ZERO;
        let mut peak_cancel = Duration::ZERO;
        for _ in 0..cycles {
            let calls = Arc::clone(&obsolete);
            let start = Instant::now();
            store.request(key(), move |cx| {
                calls.fetch_add(1, Ordering::Relaxed);
                replacement(cx)
            });
            peak_admission = peak_admission.max(start.elapsed());
            let start = Instant::now();
            store.remove(key());
            peak_cancel = peak_cancel.max(start.elapsed());
        }
        let (queued, bytes) = {
            let queue = store.shared().queue.lock();
            (queue.jobs.len(), queue.jobs.bytes())
        };
        assert_eq!(store.stats().entries, 1);
        let (began, newest) = mpsc::channel();
        store.request(key(), move |cx| {
            began.send(Instant::now()).unwrap();
            replacement(cx)
        });
        let start = Instant::now();
        release.open();
        let latency = newest.recv_timeout(WAIT).unwrap().duration_since(start);
        assert!(store.wait_idle(WAIT));
        let drain = start.elapsed();
        let retained = store.shared().queue.lock().jobs.bytes();
        println!(
            "normal churn cycles={cycles} queued={queued} bytes={bytes} retained={retained} peak_admission={peak_admission:?} peak_cancel={peak_cancel:?} newest_start={latency:?} drain={drain:?}"
        );
        assert_eq!(obsolete.load(Ordering::Relaxed), 0);
        assert_eq!(
            store.resolve(key()).unwrap().pixels().unwrap().data(),
            &[255; BYTES]
        );
        assert_eq!(queued, 0);
        assert_eq!(bytes, initial_bytes);
        assert_eq!(retained, initial_bytes);
    }
}

#[test]
fn a_pinned_replacement_cancels_its_queued_load() {
    let store = stepped();
    store.request(key(), |_| panic!("the replaced loader must not start"));
    replace(&store, Replace::Insert);
    assert!(store.wait_idle(Duration::ZERO));
    assert_unchanged(&store, Replace::Insert);
}

#[test]
fn cancelling_a_popped_incarnation_cannot_cancel_the_next_occupant_of_its_slot() {
    let store = stepped();
    let other = ImageKey(2);
    store.request(key(), |_| panic!("the removed loader must not start"));
    let old = store.shared().queue.lock().jobs.pop().unwrap();
    store.request(other, replacement);
    store.remove(key());
    store.shared().run(old);
    step(&store);
    assert!(store.resolve(other).is_some());
}

#[test]
fn cancellation_at_capacity_preserves_order_and_wakes_retryable_demand_once() {
    let store = stepped();
    let full = normal::PENDING;
    for n in 1..=full {
        store.request(ImageKey(n as u64), replacement);
    }
    let bytes = {
        let queue = store.shared().queue.lock();
        assert_eq!(queue.jobs.len(), full);
        assert_eq!(queue.jobs.capacity(), full);
        queue.jobs.bytes()
    };
    store.register(key(), None, replacement);
    let before = store.generation();
    for _ in 0..5 {
        store.demand(key());
        assert!(matches!(store.get(key()), ImageState::Pending { .. }));
    }
    assert_eq!(store.generation(), before);
    assert_eq!(store.stats().pending, full);
    let middle = full / 2;
    store.remove(ImageKey(middle as u64));
    assert_eq!(store.generation(), before + 1);
    store.demand(key());
    store.remove(ImageKey(1));
    assert_eq!(store.generation(), before + 1);
    let mut queue = store.shared().queue.lock();
    assert_eq!(queue.jobs.cancel_probes, 2);
    assert_eq!(queue.jobs.bytes(), bytes);
    assert_eq!(queue.jobs.pop().unwrap().key, key());
    for n in (2..=full).rev().filter(|n| *n != middle) {
        assert_eq!(queue.jobs.pop().unwrap().key, ImageKey(n as u64));
    }
    assert!(queue.jobs.is_empty());
    println!("normal capacity queued={full} bytes={bytes}");
}

#[test]
fn visible_demand_retries_on_pop_before_the_next_loader_finishes() {
    let store = ImageStore::with_threads(Budgets::default(), 1);
    let (first, mut release_first, first_entered) = Pause::new();
    store.request(ImageKey(1), move |cx| {
        first.wait();
        replacement(cx)
    });
    first_entered.recv_timeout(WAIT).unwrap();
    let full = normal::PENDING;
    let older = Arc::new(AtomicUsize::new(0));
    for n in 2..=full {
        let older = Arc::clone(&older);
        store.request(ImageKey(n as u64), move |cx| {
            older.fetch_add(1, Ordering::Relaxed);
            replacement(cx)
        });
    }
    let (next, mut release_next, next_entered) = Pause::new();
    store.request(ImageKey(full as u64 + 1), move |cx| {
        next.wait();
        replacement(cx)
    });
    let (sent, wakes) = mpsc::sync_channel(2);
    store.set_waker(Arc::new(move || {
        let _ = sent.try_send(Instant::now());
    }));
    store.register(key(), None, {
        let older = Arc::clone(&older);
        move |cx| {
            assert_eq!(older.load(Ordering::Relaxed), 0);
            replacement(cx)
        }
    });
    store.demand(key());
    assert!(wakes.try_recv().is_err());
    assert_eq!(store.stats().pending, full + 1);
    release_first.open();
    next_entered.recv_timeout(WAIT).unwrap();
    // the first load published, then a slot opened before the next decode
    assert_eq!(wakes.try_iter().count(), 2);
    store.demand(key());
    assert_eq!(store.shared().queue.lock().jobs.len(), full);
    let start = Instant::now();
    release_next.open();
    wakes.recv_timeout(WAIT).unwrap();
    let published = wakes.recv_timeout(WAIT).unwrap().duration_since(start);
    assert!(store.resolve(key()).is_some());
    assert!(store.wait_idle(WAIT));
    assert_eq!(store.stats().ready, full + 2);
    println!("normal capacity visible_ready_after_release={published:?}");
}

#[test]
fn a_cancelled_normal_slot_wakes_the_next_visible_draw() {
    use crate::color::Rgba;
    use crate::frame::{Frame, Slot};
    use crate::geom::{Point, Rect, Scale, Size};
    use crate::image::{FrameImages, ImageDraw};

    let store = ImageStore::with_threads(Budgets::default(), 1);
    let (normal_load, mut release_normal, normal_entered) = Pause::new();
    let (isolated_load, mut release_isolated, isolated_entered) = Pause::new();
    store.request(ImageKey(1), move |cx| {
        normal_load.wait();
        replacement(cx)
    });
    store
        .request_isolated(ImageKey(2), move |cx| {
            isolated_load.wait();
            replacement(cx)
        })
        .unwrap();
    normal_entered.recv_timeout(WAIT).unwrap();
    isolated_entered.recv_timeout(WAIT).unwrap();
    let (sent, order) = mpsc::channel();
    for key in [ImageKey(3), ImageKey(4)] {
        let sent = sent.clone();
        store
            .request_isolated(key, move |cx| {
                sent.send(cx.key()).unwrap();
                replacement(cx)
            })
            .unwrap();
    }
    for n in 0..normal::PENDING {
        store.request(ImageKey(10 + n as u64), replacement);
    }
    let (once, visible, deferred) = (ImageKey(5), ImageKey(6), ImageKey(7));
    store.request(once, replacement);
    assert!(matches!(store.peek(once), ImageState::Failed(reason) if &*reason == isolated::BUSY));
    store.register(visible, Some(SIZE), replacement);
    store.watch(visible);
    store.register(deferred, None, replacement);
    let (wake, wakes) = mpsc::sync_channel(1);
    store.set_waker(Arc::new(move || {
        let _ = wake.try_send(());
    }));
    let mut frame = Frame::new();
    frame.begin(Size::new(8.0, 8.0), Scale(1.0), Rgba::TRANSPARENT);
    let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.0));
    frame.image(ImageDraw::new(Rect::new(0.0, 0.0, 3.0, 5.0), visible), slot);
    let mut images = FrameImages::new();
    let mut draw = || {
        images.resolve(Some(&store), &frame);
        images.counts()
    };
    assert_eq!(draw(), (0, 1));
    store.demand(deferred);
    assert!(wakes.try_recv().is_err());
    // two running, two isolated waiters, and a full normal queue
    assert_eq!(store.stats().pending, normal::PENDING + 4);
    let generation = store.generation();
    store.remove(ImageKey(10));
    wakes.recv_timeout(WAIT).unwrap();
    assert_eq!(store.generation(), generation + 1);
    assert_eq!(store.drain_changed(&mut Vec::new()), 0);
    assert_eq!(store.stats().pending, normal::PENDING + 3);
    store.request(once, replacement);
    assert_eq!(draw(), (0, 1));
    assert_eq!(store.stats().pending, normal::PENDING + 4);
    release_normal.open();
    release_isolated.open();
    assert!(store.wait_idle(WAIT));
    assert_eq!(draw(), (1, 0));
    assert_eq!(
        order.try_iter().collect::<Vec<_>>(),
        [ImageKey(3), ImageKey(4)]
    );
    assert!(matches!(store.get(once), ImageState::Failed(_)));
    assert!(matches!(store.peek(deferred), ImageState::Pending { .. }));
    assert_eq!(store.stats().pending, 0);
}

#[test]
fn a_full_queue_rejects_a_one_shot_request_and_releases_its_inputs() {
    let store = stepped();
    for n in 1..=normal::PENDING {
        store.request(ImageKey(n as u64), replacement);
    }
    let input = Arc::new(());
    let held = Arc::downgrade(&input);
    store.register(key(), None, move |_| {
        let _ = &input;
        panic!("rejected loader ran")
    });
    store.watch(key());
    store.request(key(), replacement);
    assert!(matches!(store.peek(key()), ImageState::Failed(reason) if &*reason == isolated::BUSY));
    assert!(held.upgrade().is_none());
    let mut changed = Vec::new();
    store.drain_changed(&mut changed);
    assert_eq!(changed, [key()]);
    assert_eq!(store.stats().pending, normal::PENDING);
    assert_eq!(store.stats().failed, 1);
    store.remove(key());
    store.remove(ImageKey(1));
    store.request(key(), replacement);
    step(&store);
    assert!(store.resolve(key()).is_some());
}

#[test]
fn worker_start_failure_does_not_strand_loads_or_scoped_retirement() {
    let store = ImageStore::new();
    store.shared().queue.lock().fail_normal_spawn = Some(0);
    store.register(key(), None, replacement);
    store.watch(key());
    store.request(key(), replacement);
    assert!(
        matches!(store.get(key()), ImageState::Failed(reason) if &*reason == isolated::UNAVAILABLE)
    );
    assert_eq!(store.stats().pending, 0);
    assert_eq!(store.generation(), 1);
    let mut changed = Vec::new();
    store.drain_changed(&mut changed);
    assert_eq!(changed, [key()]);
    let owner = store
        .register_scoped(ImageKey(1), None, replacement)
        .unwrap();
    let owner = owner.try_retire().unwrap_err();
    assert!(store.wait_idle(Duration::ZERO));
    assert!(!store.shared().queue.lock().jobs.started);
    // a partial pool can still process loads and deferred retirement
    store.shared().queue.lock().fail_normal_spawn = Some(1);
    store.request(ImageKey(2), replacement);
    assert!(owner.try_retire().is_ok());
    assert!(store.wait_idle(WAIT));
    assert!(!store.contains(ImageKey(1)));
    assert!(store.resolve(ImageKey(2)).is_some());
}

#[test]
fn metadata_demand_reports_only_keys_that_need_another_attempt() {
    let store = stepped();
    let waiting = ImageKey(1);
    let other = ImageKey(2);
    assert_eq!(store.try_demand(waiting), Demand::Unavailable);
    store.register(waiting, None, replacement);
    for n in 0..normal::PENDING {
        store.request(ImageKey(10 + n as u64), replacement);
    }
    store.request(other, replacement);
    assert_eq!(store.try_demand(other), Demand::Unavailable);
    let generation = store.generation();
    assert_eq!(store.try_demand(waiting), Demand::Deferred);
    assert_eq!(store.try_demand(ImageKey(10)), Demand::Active);
    assert_eq!(store.generation(), generation);
    store.remove(ImageKey(10));
    assert_eq!(store.generation(), generation + 1);
    assert_eq!(store.try_demand(waiting), Demand::Active);
    assert_eq!(store.try_demand(waiting), Demand::Active);
    step(&store);
    assert_eq!(store.size(waiting), Some(SIZE));
    assert_eq!(store.try_demand(waiting), Demand::Active);
    store.remove(waiting);
    assert_eq!(store.try_demand(waiting), Demand::Unavailable);
}

#[test]
fn a_failed_worker_start_needs_no_capacity_retry() {
    let store = ImageStore::new();
    store.shared().queue.lock().fail_normal_spawn = Some(0);
    store.register(key(), None, replacement);
    assert_eq!(store.try_demand(key()), Demand::Unavailable);
    assert!(matches!(store.peek(key()), ImageState::Failed(_)));
}
