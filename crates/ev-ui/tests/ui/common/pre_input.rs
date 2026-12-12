//! A real driver with a synchronous input hook; shared with its isolated
//! allocation-counter target.

use std::sync::Arc;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::render::NullRenderer;
use ev_draw::text::{FixedShaper, Shaper};
use ev_host::{Event, Script, WindowId, WindowOptions};
use ev_ui::{App, Driver, EventCx, Id, NullPresenter, Theme, Ui};

pub type Hook = Box<dyn FnMut(&mut EventCx, Option<Id>, &Event)>;

pub struct HookApp {
    pub build: super::Build,
    pub hook: Hook,
    pub next_after_build: Option<super::StartFn>,
    pub events: Vec<Event>,
}

impl App for HookApp {
    fn build(&mut self, ui: &mut Ui) {
        (self.build)(ui);
    }

    fn pre_input(&mut self, cx: &mut EventCx, target: Option<Id>, event: &Event) {
        (self.hook)(cx, target, event);
    }

    fn after_build(&mut self, cx: &mut EventCx) {
        if let Some(mut action) = self.next_after_build.take() {
            action(cx);
        }
    }

    fn event(&mut self, _: &mut EventCx, _: Option<Id>, event: &Event) {
        self.events.push(event.clone());
    }
}

pub struct Rig {
    pub script: Script<Driver<HookApp, NullPresenter>>,
    pub window: WindowId,
}

impl Rig {
    pub fn new(build: impl FnMut(&mut Ui) + 'static, hook: Hook) -> Self {
        let heap = Arc::new(HeapBlocks::new());
        let arena = Arena::new(heap.clone(), 1 << 14);
        let atlas = Atlas::default();
        let renderer = NullRenderer::new(arena.clone(), heap, atlas.clone());
        let shaper: Arc<dyn Shaper> = Arc::new(FixedShaper);
        let theme = Theme::dark(&*shaper);
        let app = HookApp {
            build: Box::new(build),
            hook,
            next_after_build: None,
            events: Vec::new(),
        };
        let driver = Driver::new(
            app,
            NullPresenter(renderer),
            shaper,
            atlas,
            arena,
            WindowOptions {
                size: (400.0, 300.0),
                ..WindowOptions::default()
            },
            theme,
        );
        let script = Script::new(driver);
        let window = script.windows()[0];
        let mut rig = Self { script, window };
        rig.settle();
        rig
    }

    pub fn send(&mut self, event: Event) {
        self.script.send(self.window, event);
    }

    pub fn frame(&mut self) -> bool {
        self.script.frame(self.window)
    }

    pub fn settle(&mut self) {
        for _ in 0..100 {
            if !self.frame() {
                return;
            }
        }
        panic!("input fixture did not become idle");
    }

    pub fn app(&mut self) -> &mut HookApp {
        self.script.handler_mut().app_mut()
    }

    pub fn wants_frame(&self) -> bool {
        self.script
            .window(self.window)
            .expect("window")
            .frame_requested()
    }
}
