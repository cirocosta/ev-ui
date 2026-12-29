//! CPU frame costs for the real checklist. Keep input injection and the
//! simulated display clock outside each sample. No capture or GPU readback.
use std::{ops::RangeInclusive, path::Path, sync::Arc, time::Duration};

use ev_gauge::{Case, Run, alloc::Counting};
use ev_ui::draw::{
    arena::{Arena, HeapBlocks},
    atlas::Atlas,
    render::NullRenderer,
    text::FixedShaper,
};
use ev_ui::host::{Event, PointerKind, Script, WindowId};
use ev_ui::{Driver, NullPresenter};

mod checklist;
mod playback;
use playback::TICK;

#[global_allocator]
static ALLOC: Counting = Counting;

fn main() {
    let cases = [
        Case::new("spring.replay", 0, replay).report_only(),
        Case::new("spring.single", 0, |run| burst(run, 1, 3..=13)).report_only(),
        Case::new("spring.overlap", 0, |run| burst(run, 4, 3..=13)).report_only(),
        Case::new("spring.settle", 0, |run| burst(run, 1, 38..=40)).report_only(),
    ];
    let path = std::env::var("EV_UI_SPRING_BASELINE")
        .unwrap_or_else(|_| "/tmp/ev-spring-baseline.json".into());
    let args: Vec<_> = std::env::args().skip(1).collect();
    std::process::exit(i32::from(ev_gauge::main(&cases, Path::new(&path), &args)));
}

type Demo = Script<Driver<checklist::List, NullPresenter>>;

fn demo() -> (Demo, WindowId) {
    let blocks = Arc::new(HeapBlocks::new());
    let arena = Arena::new(blocks.clone(), 1 << 20);
    let atlas = Atlas::default();
    let presenter = NullPresenter(NullRenderer::new(arena.clone(), blocks, atlas.clone()));
    let options = checklist::options();
    let size = options.size;
    let mut script = Script::new(Driver::new(
        checklist::List::default(),
        presenter,
        Arc::new(FixedShaper),
        atlas,
        arena,
        options,
        checklist::theme(&FixedShaper),
    ));
    let window = script.windows()[0];
    script.set_refresh_interval(TICK);
    script.send(window, Event::Resized { size, scale: 2. });
    assert!(script.frame_now(window));
    (script, window)
}

#[derive(Default)]
struct Frames {
    count: u32,
    peak: u32,
    paint: u64,
    render: u64,
}

impl Frames {
    fn sample(&mut self, run: &mut Run, script: &mut Demo, window: WindowId) {
        assert!(run.sample(|| script.frame_now(window)));
        let stats = script.handler().stats();
        self.count += 1;
        self.peak = self.peak.max(stats.render.instances);
        self.paint += stats.phases.paint;
        self.render += stats.phases.render;
    }

    #[allow(clippy::cast_precision_loss)] // mean frame times are far below 2^53 ns
    fn report(&self, run: &mut Run) {
        run.note("peak_submitted", f64::from(self.peak));
        run.note("ns_paint", (self.paint / u64::from(self.count)) as f64);
        run.note("ns_render", (self.render / u64::from(self.count)) as f64);
    }
}

fn replay(run: &mut Run) {
    let (mut script, window) = demo();
    let mut frames = Frames::default();
    // warm the same buffers with the complete check and undo sequence.
    for warm in [true, false] {
        for tick in 0..playback::FRAMES {
            playback::input(&mut script, window, tick).unwrap();
            if warm {
                script.frame_now(window);
            } else if script.window(window).unwrap().frame_requested() {
                frames.sample(run, &mut script, window);
            }
            script.advance(TICK);
        }
    }
    assert!(frames.peak >= 4096);
    frames.report(run);
}

// All sparks are alive at ticks 3..=13. Tick 37 removes the overlay,
// leaving just the moving rows and dial for the settling samples.
fn burst(run: &mut Run, tasks: usize, ticks: RangeInclusive<u32>) {
    let (mut script, window) = demo();
    let mut frames = Frames::default();
    for cycle in 0..32 {
        for task in 0..tasks {
            for kind in [PointerKind::Down, PointerKind::Up] {
                playback::pointer(&mut script, window, task, kind).unwrap();
            }
        }
        assert!(script.frame_now(window));
        script.advance(TICK * (ticks.start() - 1));
        assert!(script.frame_now(window));
        for _ in ticks.clone() {
            script.advance(TICK);
            if cycle < 2 {
                assert!(script.frame_now(window));
            } else {
                frames.sample(run, &mut script, window);
                let submitted = script.handler().stats().render.instances as usize;
                if *ticks.start() < 37 {
                    assert!(submitted >= 4096 * tasks);
                } else {
                    assert!((1..4096).contains(&submitted));
                }
            }
        }
        script.advance(Duration::from_secs(2));
        script.frame_now(window);
    }
    frames.report(run);
}
