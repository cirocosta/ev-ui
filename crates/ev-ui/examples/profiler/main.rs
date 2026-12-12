//! A profiler whose workload is drawing its own measurements.
#![allow(clippy::cast_precision_loss)]

mod record;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::color::{Paint, Rgba};
use ev_draw::frame::Slot;
use ev_draw::geom::{Point, Rect};
use ev_draw::instance::Instance;
use ev_draw::render::NullRenderer;
use ev_draw::text::FixedShaper;
use ev_host::{Command, Event, Handler, Host, Script, WindowId, WindowOptions};
use ev_ui::{App, Driver, Id, NullPresenter, PaintCx, Presenter, Role, Sizing, Theme, Ui};
use std::sync::Arc;

use record::{History, Scope};

#[global_allocator]
static ALLOC: ev_gauge::alloc::Counting = ev_gauge::alloc::Counting;

struct Profiler {
    history: History,
}

const VISIBLE: usize = 360;

impl App for Profiler {
    fn build(&mut self, ui: &mut Ui) {
        ui.reserve(Id::new("timeline"), Role::None, Sizing::GROW, Sizing::GROW);
        ui.request_frame();
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        let Some(area) = cx.visible_rect(Id::new("timeline")) else {
            return;
        };
        let frame = cx.frame();
        let slot = frame.slot(Slot::new(Point::default(), area, 1.));
        let samples = self.history.samples.iter().rev().take(VISIBLE);
        let peak = samples
            .clone()
            .map(|s| s.elapsed())
            .max()
            .unwrap_or(1)
            .max(1);
        let width = area.w / VISIBLE as f32;
        for (i, sample) in samples.enumerate() {
            let x = area.x + area.w - (i + 1) as f32 * width;
            let height = area.h * sample.elapsed() as f32 / peak as f32;
            let bar = Rect::new(x, area.y + area.h - height, width - 0.5, height);
            frame.mid(
                Instance::quad(bar, Paint::Literal(Rgba::hex(0x61d5_baff))),
                slot,
            );
        }
    }
}

struct Session<P: Presenter>(Driver<Profiler, P>);

impl<P: Presenter> Handler for Session<P> {
    fn start(&mut self, host: &mut dyn Host) {
        self.0.start(host);
    }
    fn event(&mut self, host: &mut dyn Host, window: WindowId, event: Event) {
        if let Some(sample) = record::record(&mut self.0, host, window, event) {
            self.0.app_mut().history.push(sample);
        }
    }
    fn command(&mut self, host: &mut dyn Host, command: Command) {
        self.0.command(host, command);
    }
    fn wake(&mut self, host: &mut dyn Host) {
        self.0.wake(host);
    }
}

fn headless(capacity: usize) -> Script<Session<NullPresenter>> {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 16);
    let atlas = Atlas::default();
    let renderer = NullRenderer::new(arena.clone(), heap, atlas.clone());
    let app = Profiler {
        history: History::new(capacity),
    };
    let options = WindowOptions {
        size: (1280., 800.),
        ..WindowOptions::default()
    };
    let driver = Driver::new(
        app,
        NullPresenter(renderer),
        Arc::new(FixedShaper),
        atlas,
        arena,
        options,
        Theme::dark(&FixedShaper),
    );
    Script::new(Session(driver))
}

fn main() -> Result<(), String> {
    let frames = 1000;
    let mut script = headless(frames);
    let window = script.windows()[0];
    for _ in 0..VISIBLE + frames {
        if !script.frame(window) {
            return Err("profiler stopped requesting frames".into());
        }
    }
    let samples = &script.handler().0.app().history.samples;
    println!(
        "Null renderer, frames {}..{}, {} skipped",
        samples[0].number,
        samples[frames - 1].number,
        samples.iter().filter(|s| s.skipped).count()
    );
    for scope in Scope::ALL {
        let sum = samples.iter().map(|s| s.ns[scope as usize]).sum::<u64>();
        println!("{scope:?}  {} ns/frame", sum / frames as u64);
    }
    println!(
        "Rust allocations: {} ({} bytes)",
        samples.iter().map(|s| s.allocs).sum::<u64>(),
        samples.iter().map(|s| s.bytes).sum::<u64>()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_one_completed_frame_per_tick() {
        let mut script = headless(16);
        let window = script.windows()[0];
        for expected in 1..=24 {
            assert!(script.frame(window));
            let driver = &script.handler().0;
            let sample = driver.app().history.samples.back().unwrap();
            assert_eq!(sample.number, expected);
            assert_eq!(
                sample.ns[Scope::Paint as usize],
                driver.stats().phases.paint
            );
            assert!(sample.elapsed() >= sample.ns[1..].iter().sum::<u64>());
        }
        assert_eq!(script.handler().0.app().history.samples.len(), 16);
    }
}
