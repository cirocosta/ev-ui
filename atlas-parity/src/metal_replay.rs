#![allow(dead_code)]
include!("common.rs");
use ev_draw::{
    color::Palette,
    metal::{Present, Target},
};
#[path = "merged/crates/ev-draw/tests/support/mod.rs"]
mod support;

// Chrome trace events use microseconds, retaining three decimal places.
fn us(t: Duration) -> String {
    format!("{}.{:03}", t.as_micros(), t.subsec_nanos() % 1000)
}

fn main() {
    let mut env = support::env(256, 256).unwrap();
    let scene = Scene::new(&env.atlas, &env.arena);
    let mut target = env.target(512, 384);
    let mut reference = None;
    let mut events = vec![
        r#"{"ph":"M","pid":1,"tid":1,"name":"process_name","args":{"name":"Atlas replay"}}"#
            .to_owned(),
        r#"{"ph":"M","pid":1,"tid":1,"name":"thread_name","args":{"name":"Metal render thread"}}"#
            .to_owned(),
    ];
    println!(
        "attempt,reverse,skipped,serial,uploaded_bytes,prefix_bytes,visible_bytes,regions,batches,atlas_ns,lock_wait_ns,apply_ns,render_ns"
    );
    for attempt in 0..=8 {
        env.begin(512., 384., 1., support::BLACK);
        scene.draw(attempt, &mut env.frame);
        let start = Instant::now();
        let (stats, timing) = env.renderer.render_measured(
            &env.frame,
            &Palette::default(),
            Target::Offscreen(&mut target),
            Present::Now,
        );
        let render = start.elapsed();
        if let Some(err) = env.renderer.take_error() {
            panic!("{err}");
        }
        let pending = (1..=7).contains(&attempt);
        let bytes = if attempt == 0 { 1024 } else { 262144 };
        let serial = env.renderer.submitted_serial();
        assert_eq!(serial, if attempt == 8 { 2 } else { 1 });
        assert_eq!(stats.skipped, pending);
        assert_eq!(stats.atlas_pending, pending);
        assert_eq!(stats.atlas_bytes as usize, bytes);
        assert_eq!(timing.atlas_uploaded_bytes, bytes);
        assert_eq!(timing.command_buffer.is_some(), !pending);
        assert_eq!(timing.commit.is_some(), !pending);
        assert!(timing.drawable.is_none());
        let cost = env.renderer.last_atlas_cost();
        assert_eq!(cost.uploaded_bytes, bytes);
        assert_eq!(cost.batches, 1);
        let at = timing.atlas.unwrap();
        assert!(at.end >= at.begin);
        let origin = *reference.get_or_insert(at.begin);
        for (stage, timing) in [
            ("atlas", timing.atlas),
            ("command buffer", timing.command_buffer),
            ("encode", timing.encode),
            ("commit", timing.commit),
        ] {
            if let Some(timing) = timing {
                let ts = us(timing.begin - origin);
                let dur = us(timing.end - timing.begin);
                let reverse = attempt >= 4;
                events.push(format!(
                    r#"{{"ph":"X","pid":1,"tid":1,"name":"{stage}","cat":"Metal","ts":{ts},"dur":{dur},"args":{{"attempt":{attempt},"reversed":{reverse},"deferred":{pending},"serial":{serial},"uploaded_bytes":{bytes}}}}}"#
                ));
            }
        }
        println!(
            "{attempt},{},{pending},{serial},{bytes},{},{},{},{},{},{},{},{}",
            attempt >= 4,
            cost.prefix_bytes,
            cost.visible_bytes,
            cost.uploaded_regions,
            cost.batches,
            (at.end - at.begin).as_nanos(),
            cost.lock_wait.as_nanos(),
            cost.apply_time.as_nanos(),
            render.as_nanos()
        );
        let bgra = target.read().unwrap();
        assert_eq!(bgra.len(), 512 * 384 * 4);
        let mut rgb = Vec::new();
        for row in bgra.chunks_exact(512 * 4).skip(184).take(16) {
            for pixel in row.chunks_exact(4).skip(248).take(16) {
                assert_eq!(pixel[3], 255);
                rgb.extend([pixel[2], pixel[1], pixel[0]]);
            }
        }
        let expected: Vec<u8> = if attempt < 8 {
            [0, 0, 255].repeat(16 * 16)
        } else {
            (0..8)
                .rev()
                .flat_map(|x| [32 + x, 0, 0].repeat(2))
                .collect::<Vec<_>>()
                .repeat(16)
        };
        assert_eq!(rgb, expected);
        std::fs::write(format!("frame-{attempt:02}.rgb"), rgb).unwrap();
    }
    std::fs::write(
        "metal.trace.json",
        format!("[\n{}\n]\n", events.join(",\n")),
    )
    .unwrap();
}
