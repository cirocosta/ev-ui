//! A headless rig: a scripted host, a driver with the null renderer and
//! the fixed-metrics shaper, and an application made of a closure.

// each test file uses a different part of this shared module
#![allow(dead_code)]

pub mod events;
pub mod field;
pub mod pre_input;

use std::sync::Arc;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::geom::Rect;
use ev_draw::render::NullRenderer;
use ev_draw::text::{FixedShaper, Shaper};
use ev_host::{Command, Event, Host, Script, WindowId, WindowOptions};
use ev_ui::{App, Driver, EventCx, FrameStats, Geometry, Id, NullPresenter, PaintCx, Theme, Ui};

pub type Build = Box<dyn FnMut(&mut Ui)>;
pub type PaintFn = Box<dyn FnMut(&mut PaintCx)>;
pub type PaintFloatFn = Box<dyn FnMut(&mut PaintCx, Id)>;
pub type StartFn = Box<dyn FnMut(&mut EventCx)>;
pub type CommandFn = Box<dyn FnMut(&mut EventCx, &Command)>;
pub type WakeFn = Box<dyn FnMut(&mut dyn Host)>;

/// An application that builds with a closure and records what the driver
/// hands it.
pub struct TestApp {
    pub build: Build,
    pub paint: Option<PaintFn>,
    pub paint_float: Option<PaintFloatFn>,
    pub events: Vec<(Option<Id>, Event)>,
    pub commands: Vec<Command>,
    pub wakes: u32,
    pub wake_result: bool,
    pub drain_before_wake: bool,
    pub on_wake: Option<WakeFn>,
    pub builds: u32,
    pub on_start: Option<StartFn>,
    pub after_build: Option<StartFn>,
    pub on_command: Option<CommandFn>,
    /// `builds` as `App::start` saw it, per call.
    pub starts: Vec<u32>,
}

impl App for TestApp {
    fn after_build(&mut self, cx: &mut EventCx) {
        if let Some(hook) = &mut self.after_build {
            hook(cx);
        }
    }

    fn build(&mut self, ui: &mut Ui) {
        self.builds += 1;
        (self.build)(ui);
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        if let Some(paint) = &mut self.paint {
            paint(cx);
        }
    }

    fn paint_float(&mut self, cx: &mut PaintCx, float: Id) {
        if let Some(paint) = &mut self.paint_float {
            paint(cx, float);
        }
    }

    fn event(&mut self, _cx: &mut EventCx, target: Option<Id>, event: &Event) {
        self.events.push((target, event.clone()));
    }

    fn drain_input_before_wake(&self) -> bool {
        self.drain_before_wake
    }

    fn host_wake(&mut self, host: &mut dyn Host) -> bool {
        if let Some(check) = &mut self.on_wake {
            check(host);
        }
        self.wake()
    }

    fn wake(&mut self) -> bool {
        self.wakes += 1;
        self.wake_result
    }

    fn start(&mut self, cx: &mut EventCx) {
        self.starts.push(self.builds);
        if let Some(start) = &mut self.on_start {
            start(cx);
        }
    }

    fn command(&mut self, cx: &mut EventCx, command: Command) {
        if let Some(hook) = &mut self.on_command {
            hook(cx, &command);
        }
        self.commands.push(command);
    }
}

pub type TestDriver = Driver<TestApp, NullPresenter>;

pub struct Rig {
    pub script: Script<TestDriver>,
    pub window: WindowId,
}

pub fn driver(build: Build, width: f32, height: f32) -> TestDriver {
    driver_with(build, width, height, Atlas::default())
}

/// A driver whose atlas is the given one: a test that holds a clone can
/// fill it to force an epoch change.
pub fn driver_with(build: Build, width: f32, height: f32, atlas: Atlas) -> TestDriver {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 14);
    driver_in(build, width, height, (atlas, arena, heap))
}

/// A driver that draws from the given atlas and arena (and the heap the
/// arena lives on), which a test shares with a prepare pool.
pub fn driver_in(
    build: Build,
    width: f32,
    height: f32,
    parts: (Atlas, Arena, Arc<HeapBlocks>),
) -> TestDriver {
    driver_shaped(build, width, height, parts, Arc::new(FixedShaper))
}

/// Like [`driver_in`], with the given shaper, so that a test can count
/// the calls the toolkit makes to it.
pub fn driver_shaped(
    build: Build,
    width: f32,
    height: f32,
    (atlas, arena, heap): (Atlas, Arena, Arc<HeapBlocks>),
    shaper: Arc<dyn Shaper>,
) -> TestDriver {
    let renderer = NullRenderer::new(arena.clone(), heap, atlas.clone());
    let theme = Theme::dark(&*shaper);
    let options = WindowOptions {
        size: (width, height),
        ..WindowOptions::default()
    };
    let app = TestApp {
        build,
        paint: None,
        paint_float: None,
        events: Vec::new(),
        commands: Vec::new(),
        wakes: 0,
        wake_result: false,
        drain_before_wake: false,
        on_wake: None,
        builds: 0,
        on_start: None,
        after_build: None,
        on_command: None,
        starts: Vec::new(),
    };
    Driver::new(
        app,
        NullPresenter(renderer),
        shaper,
        atlas,
        arena,
        options,
        theme,
    )
}

impl Rig {
    /// A window of the given logical size and scale, settled: every frame
    /// the open asked for has been drawn.
    pub fn new(width: f32, height: f32, scale: f32, build: impl FnMut(&mut Ui) + 'static) -> Rig {
        Self::with_atlas(width, height, scale, Atlas::default(), build)
    }

    /// Like [`Rig::new`], drawing into `atlas`.
    pub fn with_atlas(
        width: f32,
        height: f32,
        scale: f32,
        atlas: Atlas,
        build: impl FnMut(&mut Ui) + 'static,
    ) -> Rig {
        Self::from_driver(
            width,
            height,
            scale,
            driver_with(Box::new(build), width, height, atlas),
        )
    }

    /// Like [`Rig::new`], drawing from the given atlas, arena and heap.
    pub fn with_parts(
        width: f32,
        height: f32,
        scale: f32,
        parts: (Atlas, Arena, Arc<HeapBlocks>),
        build: impl FnMut(&mut Ui) + 'static,
    ) -> Rig {
        Self::from_driver(
            width,
            height,
            scale,
            driver_in(Box::new(build), width, height, parts),
        )
    }

    /// Like [`Rig::new`], with the given shaper.
    pub fn with_shaper(
        width: f32,
        height: f32,
        scale: f32,
        shaper: Arc<dyn Shaper>,
        build: impl FnMut(&mut Ui) + 'static,
    ) -> Rig {
        let heap = Arc::new(HeapBlocks::new());
        let arena = Arena::new(heap.clone(), 1 << 14);
        let parts = (Atlas::default(), arena, heap);
        Self::from_driver(
            width,
            height,
            scale,
            driver_shaped(Box::new(build), width, height, parts, shaper),
        )
    }

    pub fn from_driver(width: f32, height: f32, scale: f32, driver: TestDriver) -> Rig {
        let script = Script::new(driver);
        let window = script.windows()[0];
        let mut rig = Rig { script, window };
        rig.send(events::resized(width, height, scale));
        rig.settle();
        rig
    }

    pub fn send(&mut self, event: Event) {
        self.script.send(self.window, event);
    }

    /// Draws one frame if the driver asked for one.
    pub fn frame(&mut self) -> bool {
        self.script.frame(self.window)
    }

    /// Draws frames until the driver stops asking; returns how many.
    pub fn settle(&mut self) -> u64 {
        let mut drawn = 0;
        while self.frame() {
            drawn += 1;
            assert!(drawn < 1000, "the driver never goes idle");
        }
        drawn
    }

    /// Whether the driver has a frame pending.
    pub fn wants_frame(&self) -> bool {
        self.script
            .window(self.window)
            .is_some_and(ev_host::ScriptWindow::frame_requested)
    }

    /// Total frames the host delivered.
    pub fn frames(&self) -> u64 {
        self.script.frames_delivered(self.window)
    }

    pub fn driver(&self) -> &TestDriver {
        self.script.handler()
    }

    pub fn driver_mut(&mut self) -> &mut TestDriver {
        self.script.handler_mut()
    }

    pub fn app(&mut self) -> &mut TestApp {
        self.driver_mut().app_mut()
    }

    pub fn stats(&self) -> FrameStats {
        *self.driver().stats()
    }

    /// The rectangle of the node declared with `key`; see [`resolve`].
    pub fn rect(&self, key: Id) -> Option<Rect> {
        let geo = self.driver().geometry();
        geo.rect(resolve(geo, key)?)
    }
}

/// The full id of the node declared with `key`: `key` itself at the top
/// level, else the first node whose id is `key` inside its parent's id,
/// which is how containers scope their children.
pub fn resolve(geo: Geometry, key: Id) -> Option<Id> {
    if geo.get(key).is_some() {
        return Some(key);
    }
    geo.iter().find_map(|n| {
        let parent = geo.node(n.parent().filter(|&p| p != 0)?)?;
        (Id::within(parent.id(), key) == n.id()).then(|| n.id())
    })
}

/// The id of the node reached through `path`, outermost container first.
pub fn path(path: &[Id]) -> Id {
    path.iter()
        .copied()
        .reduce(Id::within)
        .unwrap_or(Id::new(""))
}

/// The rectangle as `[x, y, w, h]`, for exact comparisons.
pub fn xywh(r: Rect) -> [f32; 4] {
    [r.x, r.y, r.w, r.h]
}

/// Asserts a node's rectangle.
#[track_caller]
pub fn assert_rect(rig: &Rig, id: Id, expected: [f32; 4]) {
    let got = rig
        .rect(id)
        .unwrap_or_else(|| panic!("node {id:?} is not in the geometry table"));
    let got = xywh(got);
    let close = got.iter().zip(&expected).all(|(a, b)| (a - b).abs() < 1e-3);
    assert!(close, "rect of {id:?}: got {got:?}, want {expected:?}");
}
