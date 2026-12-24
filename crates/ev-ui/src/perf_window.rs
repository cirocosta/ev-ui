//! Perf cases for a whole window (macOS), listed in [`CASES`]: a gallery
//! window (tab bar, sidebar surface, feed surface, status bar) driven
//! through the scripted host, `Driver` and `MetalPresenter`, rendering with
//! Metal and CoreText into an offscreen 3024x1964 target.
//!
//! A sample is one full frame as the UI thread pays for it: the scripted
//! host delivers the frame, the driver builds, lays out, paints and
//! encodes it unless the last submission still applies. Waiting for the GPU
//! after each submission keeps the buffer ring at its steady size and
//! the wait outside the timing. notes carry the average of each phase,
//! the final sample's draw calls and instances, and the median and p95
//! GPU times of submitted frames.
//! Prepared rows come from an inline pool that runs between samples, so
//! a sample never waits for a worker.
//!
//! Without a Metal device a case records nothing and says so.

// the gallery's modules are written as an example: demo arithmetic, and
// items a perf case does not call
#![allow(
    dead_code,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::unreadable_literal,
    clippy::too_many_lines
)]

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::chunk::ChunkBuilder;
use ev_draw::geom::Scale;
use ev_draw::metal::{MetalBlocks, MetalRenderer};
use ev_draw::text::{CoreTextShaper, DEFAULT_CACHE_BYTES, ShapeCache, Shaper};
use ev_gauge::{Case, Run};
use ev_host::{Appearance, Event, Script, Waker, WindowId, WindowOptions};

use crate::surface::{Anchor, Pool, Prepare, PrepareCx, RowList};
use crate::{Context, Driver, MetalPresenter};

#[path = "../examples/gallery/app.rs"]
mod app;
#[path = "../examples/gallery/content.rs"]
mod content;
#[path = "../examples/gallery/rows.rs"]
mod rows;

use app::{Gallery, make_theme};

/// The cases of this module, with p95 budgets in microseconds.
pub const CASES: &[Case] = &[
    Case::new("ui.window.steady", 60, steady).zero_alloc(),
    Case::new("ui.window.scroll", 120, scroll).zero_alloc(),
    Case::new("ui.window.stream", 200, stream),
    Case::new("ui.window.tab_switch", 3000, tab_switch),
    Case::new("ui.window.resize", 4000, resize),
    Case::new("ui.window.hover", 80, hover).zero_alloc(),
    Case::new("ui.window.caret_blink", 80, caret_blink).zero_alloc(),
    Case::new("ui.window.surface_move", 30, surface_move).zero_alloc(),
    Case::new("ui.row.prepare_cold", 800, prepare_cold),
    Case::new("ui.row.prepare_warm", 400, prepare_warm),
];

const WIDTH: f32 = 1512.0;
const HEIGHT: f32 = 982.0;
const SAMPLES: usize = 300;
const SCROLL_STEP: f32 = 40.0;

type Bench = Script<Driver<Gallery, MetalPresenter>>;

struct World {
    script: Bench,
    window: WindowId,
    pool: Arc<Pool>,
}

thread_local! {
    // Metal objects stay on their thread, so the world lives per thread
    static WORLD: RefCell<Option<World>> = RefCell::new(build());
}

fn build() -> Option<World> {
    let device = MetalRenderer::system_device()?;
    let blocks = Arc::new(MetalBlocks::new(device.clone()));
    let arena = Arena::new(blocks.clone(), 1 << 19);
    let atlas = Atlas::default();
    let shaper: Arc<dyn Shaper> = Arc::new(CoreTextShaper::new());
    let pool = Arc::new(Pool::inline(
        Arc::clone(&shaper),
        atlas.clone(),
        arena.clone(),
    ));
    let waker = Waker::new(Arc::new(AtomicBool::new(false)), Arc::new(|| {}));
    let context = Context {
        shaper: Arc::clone(&shaper),
        shapes: Arc::new(ShapeCache::new(DEFAULT_CACHE_BYTES)),
        atlas: atlas.clone(),
        arena: arena.clone(),
        pool: Arc::clone(&pool),
        scale: 2.0,
        waker,
        appearance: Appearance::Dark,
    };
    let renderer = MetalRenderer::new(device.clone(), arena.clone(), blocks, atlas.clone()).ok()?;
    // the scripted host's windows have scale 2: 3024 x 1964 device pixels
    let presenter = MetalPresenter::offscreen(device, renderer, 3024, 1964).ok()?;
    let mut gallery = Gallery::new(&context);
    gallery.freeze_status(true);
    let theme = make_theme(&context, true);
    let options = WindowOptions {
        size: (WIDTH, HEIGHT),
        ..WindowOptions::default()
    };
    let driver = Driver::new(gallery, presenter, shaper, atlas, arena, options, theme);
    let script = Script::new(driver);
    let window = *script.windows().first()?;
    let mut world = World {
        script,
        window,
        pool,
    };
    world.settle();
    Some(world)
}

impl World {
    fn run_workers(&mut self) {
        self.pool.run_pending(usize::MAX);
        self.script.wake_pending();
    }

    /// direct app changes do not request a frame. draw one, then service
    /// frame requests and worker wakes until the window is idle.
    fn settle(&mut self) {
        self.nudge();
        for _ in 0..2000 {
            self.run_workers();
            if !self.script.frame(self.window) {
                return;
            }
            assert!(self.script.handler().presenter().wait_idle());
        }
        panic!("gallery did not settle");
    }

    fn app(&mut self) -> &mut Gallery {
        self.script.handler_mut().app_mut()
    }

    /// Any frame that changes nothing by itself: the window becomes
    /// visible again.
    fn nudge(&mut self) {
        self.script.send(self.window, Event::Visibility(true));
    }

    fn start_scroll(&mut self) {
        self.app().feed().surface_mut().scroll_to(Anchor::Row {
            id: content::BIG_GROUP,
            offset: 0.0,
        });
        self.settle();
        self.check_scroll(0);
    }

    fn check_scroll(&mut self, step: usize) {
        let feed = self.app().feed();
        let layout = feed.layout().expect("painted feed");
        // preparing rows above the group can move its document position.
        let top = feed.surface().row_content_top(content::BIG_GROUP).unwrap();
        let expected = top + step as f64 * f64::from(SCROLL_STEP);
        // the layout stores this document offset as an f32.
        assert!(
            (f64::from(layout.scroll) - expected).abs() < 1.0,
            "scroll step {step} reached {}, expected {expected}",
            layout.scroll
        );
        assert!(layout.visible_rows > 0);
        assert_eq!(layout.placeholders, 0, "scroll step {step}");
        assert!(!layout.needs_frame, "scroll step {step} still pending");
    }

    /// One sample: `change` runs outside the timing, then the frame.
    fn frame(&mut self, run: &mut Run, sums: &mut Sums, change: impl FnOnce(&mut World)) {
        change(self);
        self.nudge();
        let window = self.window;
        assert!(run.sample(|| self.script.frame(window)));
        sums.completed(self);
    }

    fn sample_gpu_time(&self) -> Option<Duration> {
        // FrameStats captures the latest completion before the GPU wait.
        // an elided sample has no submission of its own.
        let driver = self.script.handler();
        let presentation = driver.last_presentation()?;
        assert_eq!(presentation, crate::Presentation::Submitted);
        let renderer = driver.presenter().renderer();
        assert_eq!(renderer.completed_serial(), renderer.submitted_serial());
        let time = renderer.last_gpu_time().expect("completed frame");
        assert!(!time.is_zero(), "Metal sample has zero GPU time");
        Some(time)
    }

    fn finish(&self, run: &mut Run, sums: Sums) {
        sums.note(run);
        let stats = self.script.handler().stats();
        run.note("draw_calls", f64::from(stats.render.draw_calls));
        run.note("instances", f64::from(stats.render.instances));
    }
}

/// The phases of the sampled frames, summed.
#[derive(Default)]
struct Sums {
    frames: f64,
    phases: [f64; 6],
    gpu: Vec<Duration>,
}

impl Sums {
    fn completed(&mut self, world: &World) {
        let driver = world.script.handler();
        self.add(driver.stats());
        assert!(driver.presenter().wait_idle());
        if let Some(gpu) = world.sample_gpu_time() {
            self.gpu.push(gpu);
        }
    }

    fn add(&mut self, stats: &crate::FrameStats) {
        let p = &stats.phases;
        let all = [p.input, p.build, p.layout, p.hash, p.paint, p.render];
        for (sum, v) in self.phases.iter_mut().zip(all) {
            *sum += v as f64;
        }
        self.frames += 1.0;
    }

    fn note(self, run: &mut Run) {
        if !self.gpu.is_empty() {
            let mut gpu = self.gpu;
            gpu.sort_unstable();
            run.note("gpu_us", gpu[(gpu.len() - 1) / 2].as_secs_f64() * 1e6);
            run.note(
                "gpu_p95_us",
                gpu[(gpu.len() * 95).div_ceil(100) - 1].as_secs_f64() * 1e6,
            );
            run.note("gpu_frames", gpu.len() as f64);
        }
        let names = [
            "input_us",
            "build_us",
            "layout_us",
            "hash_us",
            "paint_us",
            "render_us",
        ];
        for (name, sum) in names.into_iter().zip(self.phases) {
            run.note(name, sum / self.frames.max(1.0) / 1000.0);
        }
    }
}

fn with_world(run: &mut Run, case: impl FnOnce(&mut World, &mut Run)) {
    WORLD.with(|cell| match cell.borrow_mut().as_mut() {
        Some(world) => case(world, run),
        None => eprintln!("no Metal device: this case recorded nothing"),
    });
}

fn steady(run: &mut Run) {
    with_world(run, |w, run| {
        let mut sums = Sums::default();
        for _ in 0..SAMPLES * 2 {
            w.frame(run, &mut sums, |w| w.script.handler_mut().force_present());
            assert_eq!(
                w.script.handler().last_presentation(),
                Some(crate::Presentation::Submitted)
            );
        }
        w.finish(run, sums);
    });
}

fn scroll(run: &mut Run) {
    with_world(run, |w, run| {
        let mut sums = Sums::default();
        // walk the path once so that every row on it is prepared
        w.start_scroll();
        for step in 1..=SAMPLES + 40 {
            w.app().feed().surface_mut().scroll_by(SCROLL_STEP);
            w.settle();
            w.check_scroll(step);
        }
        w.start_scroll();
        let inline = w.app().feed().surface().stats().prepares_inline;
        for step in 1..=SAMPLES {
            // the workers' side of the previous frame's jobs runs here,
            // outside the timing, as the real pool's threads would
            w.frame(run, &mut sums, |w| {
                w.run_workers();
                w.app().feed().surface_mut().scroll_by(SCROLL_STEP);
            });
            w.check_scroll(step);
            assert_eq!(
                w.script.handler().last_presentation(),
                Some(crate::Presentation::Submitted)
            );
        }
        assert_eq!(w.app().feed().surface().stats().prepares_inline, inline);
        w.finish(run, sums);
    });
}

fn stream(run: &mut Run) {
    with_world(run, |w, run| {
        let mut sums = Sums::default();
        w.app().feed().surface_mut().scroll_to(Anchor::Tail);
        w.settle();
        for _ in 0..SAMPLES {
            // one row appended and the tail row's revision bumped
            w.frame(run, &mut sums, |w| {
                w.app().stream_tick();
                w.run_workers();
            });
        }
        w.finish(run, sums);
    });
}

fn tab_switch(run: &mut Run) {
    with_world(run, |w, run| {
        let mut sums = Sums::default();
        // both tabs prepared at their tails
        for tab in [1, 0] {
            w.app().switch_tab(tab);
            w.settle();
        }
        let mut tab = 0;
        for _ in 0..SAMPLES {
            tab = 1 - tab;
            w.frame(run, &mut sums, |w| w.app().switch_tab(tab));
        }
        w.finish(run, sums);
    });
}

fn resize(run: &mut Run) {
    with_world(run, |w, run| {
        let mut sums = Sums::default();
        w.app().switch_tab(0);
        w.settle();
        let window = w.window;
        for n in 0..SAMPLES {
            let width = 1400.0 + 4.0 * (n % 50) as f32;
            w.run_workers();
            assert!(run.sample(|| w.script.resize(window, (width, HEIGHT), 2.0)));
            sums.completed(w);
        }
        w.finish(run, sums);
        // back to the size the other cases expect
        w.script.resize(window, (WIDTH, HEIGHT), 2.0);
        w.settle();
    });
}

fn hover(run: &mut Run) {
    with_world(run, |w, run| {
        let mut sums = Sums::default();
        w.settle();
        let window = w.window;
        let sidebar = w.app().sidebar().surface().shown_viewport();
        for n in 0..SAMPLES * 2 {
            // the sidebar header does not request frames on pointer motion.
            let (x, y) = if n % 2 == 0 {
                (140.0, sidebar.y + 1.0 + (n * 7 % 800) as f32)
            } else {
                (40.0 + (n * 13 % 700) as f32, 22.0)
            };
            let event = Event::Pointer(ev_host::Pointer::new(ev_host::PointerKind::Moved, (x, y)));
            w.script.send(window, event);
            assert!(run.sample(|| w.script.frame(window)), "hover sample {n}");
            sums.completed(w);
        }
        w.finish(run, sums);
    });
}

fn caret_blink(run: &mut Run) {
    struct Composer(crate::TextFieldState);
    impl app::Script for Composer {
        fn frame(&mut self, _: &mut Gallery, ui: &mut crate::Ui, _: Option<&app::FrameSample>) {
            let style = crate::TextFieldStyle::from_theme(ui.theme()).single_line();
            ui.text_field(crate::Id::new("search"), &mut self.0, "Search", &style);
        }
    }
    let Some(mut w) = build() else {
        eprintln!("no Metal device: this case recorded nothing");
        return;
    };
    w.app()
        .set_script(Box::new(Composer(crate::TextFieldState::new())));
    w.settle();
    for kind in [ev_host::PointerKind::Down, ev_host::PointerKind::Up] {
        let mut click = ev_host::Pointer::new(kind, (20.0, 12.0));
        click.button = Some(ev_host::Button::Left);
        click.clicks = 1;
        w.script.send(w.window, Event::Pointer(click));
    }
    w.settle();
    let mut sums = Sums::default();
    for n in 0..SAMPLES + 4 {
        w.script.advance(crate::text_field::BLINK);
        if n < 4 {
            assert!(w.script.frame_now(w.window));
            assert!(w.script.handler().presenter().wait_idle());
        } else {
            assert!(run.sample(|| w.script.frame_now(w.window)));
            sums.completed(&w);
        }
    }
    assert_eq!(sums.gpu.len(), SAMPLES);
    w.finish(run, sums);
}

fn surface_move(run: &mut Run) {
    with_world(run, |w, run| {
        let window = w.window;
        let moved = |x| {
            Event::Pointer(ev_host::Pointer::new(
                ev_host::PointerKind::Moved,
                (x, 200.0),
            ))
        };
        w.script.send(window, moved(400.0));
        w.settle();
        assert!(w.script.handler().presenter().wait_idle());
        let before = w.script.handler().presenter().renderer().submitted_serial();
        let elided = w.script.handler().elided_frames();
        let mut sums = Sums::default();
        let mut render = [0; SAMPLES];
        for (n, cost) in render.iter_mut().enumerate() {
            w.script.send(window, moved(401.0 + n as f32));
            assert!(run.sample(|| w.script.frame(window)));
            sums.add(w.script.handler().stats());
            *cost = w.script.handler().stats().phases.render;
        }
        let submitted = w.script.handler().presenter().renderer().submitted_serial() - before;
        assert_eq!(submitted, 0);
        assert_eq!(w.script.handler().elided_frames() - elided, SAMPLES as u64);
        // use the median so a preempted thread cannot fail a round.
        let median = *render.select_nth_unstable(SAMPLES / 2).1;
        if !cfg!(debug_assertions) {
            assert!(median < 5_000, "unchanged render took {median} ns at p50");
        }
        sums.note(run);
        run.note("render_p50_us", median as f64 / 1000.0);
        run.note("gpu_frames", submitted as f64);
    });
}

/// What preparing gallery rows needs, without a window: the real CoreText
/// shaper and a shape cache of the application's, a warm glyph atlas.
struct RowEnv {
    shaper: Arc<dyn Shaper>,
    shapes: Arc<ShapeCache>,
    atlas: Atlas,
    arena: Arena,
    builder: ChunkBuilder,
    prepare: rows::FeedPrepare,
    rows: Vec<content::FeedRow>,
}

impl RowEnv {
    fn new() -> Self {
        let shaper: Arc<dyn Shaper> = Arc::new(CoreTextShaper::new());
        let cache = Arc::new(ShapeCache::new(DEFAULT_CACHE_BYTES));
        let styles = rows::Styles::new(&*shaper);
        let feed = content::Feed::new(0xFEED);
        // a run of generated rows of every kind, away from the big group
        let sample = (100_000..100_160).filter_map(|i| feed.get(i)).collect();
        let mut env = Self {
            prepare: rows::FeedPrepare {
                styles,
                shapes: Arc::clone(&cache),
            },
            shaper,
            shapes: cache,
            atlas: Atlas::default(),
            arena: Arena::new(Arc::new(HeapBlocks::new()), 1 << 16),
            builder: ChunkBuilder::new(),
            rows: sample,
        };
        // every glyph the rows use is in the atlas: only shaping and
        // wrapping are in question
        for i in 0..env.rows.len() {
            env.prepare_row(i, 900.0);
        }
        env
    }

    fn prepare_row(&mut self, i: usize, width: f32) -> f32 {
        let mut cx = PrepareCx {
            builder: &mut self.builder,
            shaper: &*self.shaper,
            atlas: &self.atlas,
            arena: &self.arena,
            scale: Scale(2.0),
            width,
        };
        self.prepare.prepare(&self.rows[i], &mut cx).height
    }
}

/// A row whose text is not in the shape cache: shaping, wrapping, glyph
/// instances.
fn prepare_cold(run: &mut Run) {
    let mut env = RowEnv::new();
    for n in 0..SAMPLES {
        env.shapes.clear();
        let i = n % env.rows.len();
        run.sample(|| env.prepare_row(i, 900.0));
    }
}

/// A row whose text is cached, at a width it was not prepared for: only
/// the line breaking and the instances are redone.
fn prepare_warm(run: &mut Run) {
    let mut env = RowEnv::new();
    let misses = env.shapes.stats().misses;
    for n in 0..SAMPLES {
        let i = n % env.rows.len();
        // a width of its own each time, so lines are broken again
        let width = 700.0 + (n % 37) as f32 * 11.0;
        run.sample(|| env.prepare_row(i, width));
    }
    run.note("shape_misses", (env.shapes.stats().misses - misses) as f64);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settle_paints_a_cold_jump_and_delivers_the_worker_wake() {
        if MetalRenderer::system_device().is_none() {
            return;
        }
        let mut world = build().expect("offscreen gallery");
        world
            .app()
            .feed()
            .set_budget(Duration::ZERO, Duration::ZERO);
        let before = world.script.handler().stats().frames;
        world.start_scroll();
        assert!(world.script.handler().stats().frames >= before + 2);
        assert_eq!(
            world.app().feed().layout().unwrap().rows_in_view.start,
            149_999
        );
        assert!(!world.script.wake_pending());
        assert!(!world.script.frame(world.window));

        world.app().feed().surface_mut().scroll_by(SCROLL_STEP);
        world.settle();
        world.check_scroll(1);
        world.start_scroll();
    }

    #[test]
    fn an_elided_sample_does_not_report_the_previous_gpu_interval() {
        if MetalRenderer::system_device().is_none() {
            return;
        }
        let mut world = build().expect("offscreen gallery");
        world.script.handler_mut().force_present();
        world.settle();
        let renderer = world.script.handler().presenter().renderer();
        let submitted = renderer.submitted_serial();
        let time = renderer.last_gpu_time().unwrap();
        assert!(!time.is_zero());
        assert_eq!(world.sample_gpu_time(), Some(time));
        let mut sums = Sums::default();
        sums.completed(&world);
        assert_eq!(sums.gpu, [time]);

        world.settle();
        let driver = world.script.handler();
        assert_eq!(driver.last_presentation(), None);
        assert_eq!(driver.presenter().renderer().submitted_serial(), submitted);
        assert_eq!(world.sample_gpu_time(), None);
        sums.completed(&world);
        assert_eq!(sums.gpu, [time], "count only completed submissions");
    }

    #[test]
    fn a_new_width_breaks_lines_again_and_does_not_shape_again() {
        let mut env = RowEnv::new();
        let before = env.shapes.stats();
        for i in 0..env.rows.len() {
            env.prepare_row(i, 640.0);
        }
        let after = env.shapes.stats();
        assert_eq!(after.misses, before.misses, "re-shaped at a new width");
        assert!(after.hits > before.hits);
    }
}
