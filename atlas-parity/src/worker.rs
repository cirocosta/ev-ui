include!("common.rs");
use ev_draw::{
    color::Palette,
    geom::Scale,
    image::ImageStore,
    linux_egl::{DiscardCause, GraphicsConfig, GraphicsWorker, RetainedBlocks},
};
use std::sync::{Arc, mpsc};

fn us(t: Duration) -> String {
    format!("{}.{:03}", t.as_micros(), t.subsec_nanos() % 1000)
}

fn main() {
    let blocks = Arc::new(RetainedBlocks::default());
    let arena = Arena::new(blocks.clone(), 256);
    let atlas = Atlas::new(256);
    let scene = Scene::new(&atlas, &arena);
    let (tx, rx) = mpsc::channel();
    let mut worker = unsafe {
        GraphicsWorker::start_x11_with_title(
            GraphicsConfig {
                arena,
                atlas: atlas.clone(),
                blocks,
                pixel_size: (512, 384),
                images: ImageStore::new(),
            },
            c"Atlas replay",
            move || {
                tx.send(()).unwrap();
            },
        )
    }
    .unwrap();
    let mut frame = Frame::new();
    let mut attempt = 0;
    let mut events = vec![
        r#"{"ph":"M","pid":1,"tid":1,"name":"process_name","args":{"name":"X11 OpenGL replay"}}"#
            .to_owned(),
        r#"{"ph":"M","pid":1,"tid":1,"name":"thread_name","args":{"name":"Submit to report"}}"#
            .to_owned(),
    ];
    let origin = Instant::now();
    loop {
        frame.begin(Size::new(512., 384.), Scale(1.), Rgba::hex(0x0000_00ff));
        scene.draw(attempt, &mut frame);
        let start = Instant::now();
        let serial = worker
            .try_submit(&frame, &Palette::default())
            .unwrap()
            .unwrap();
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let report = worker.try_reap().unwrap().unwrap();
        let elapsed = start.elapsed();
        assert_eq!(report.serial, serial);
        assert_eq!(serial, u64::from(attempt) + 1);
        let deferred = (1..=7).contains(&attempt);
        assert_eq!(report.discarded, deferred.then_some(DiscardCause::Atlas));
        assert_eq!(report.atlas_upload_pending, deferred);
        assert!(!report.image_upload_pending);
        let stage = if deferred {
            "atlas deferred"
        } else {
            "submitted"
        };
        let ts = us(start - origin);
        let dur = us(elapsed);
        events.push(format!(
            r#"{{"ph":"X","pid":1,"tid":1,"name":"{stage}","cat":"worker roundtrip","ts":{ts},"dur":{dur},"args":{{"attempt":{attempt},"packet":{serial}}}}}"#
        ));
        println!(
            "packet={serial} discard={:?} atlas_pending={} worker_roundtrip_ns={}",
            report.discarded,
            report.atlas_upload_pending,
            elapsed.as_nanos()
        );
        capture(&atlas, attempt);
        if attempt > 0 && !report.atlas_upload_pending {
            break;
        }
        attempt += 1;
    }
    assert_eq!(attempt, 8);
    assert!(worker.try_reap().unwrap().is_none());
    std::fs::write(
        "worker.trace.json",
        format!("[\n{}\n]\n", events.join(",\n")),
    )
    .unwrap();
}
