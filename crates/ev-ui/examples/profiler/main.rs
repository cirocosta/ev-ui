//! A profiler whose workload is drawing its own measurements.
#![allow(clippy::cast_precision_loss)]

mod bench;
mod record;
mod stats;

use ev_draw::color::{Paint, Rgba};
use ev_draw::frame::Slot;
use ev_draw::geom::{Point, Rect};
use ev_draw::instance::Instance;
use ev_host::{Command, Event, Handler, Host, WindowId, WindowOptions};
use ev_ui::{App, Driver, Id, PaintCx, Presenter, Role, Sizing, Ui};
use std::time::Instant;

use record::{History, Scope};

#[global_allocator]
static ALLOC: ev_gauge::alloc::Counting = ev_gauge::alloc::Counting;

struct Profiler {
    history: History,
    timeline_ns: u64,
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
        let start = Instant::now();
        let frame = cx.frame();
        let slot = frame.slot(Slot::new(Point::default(), area, 1.));
        let samples = self.history.samples.iter().rev().take(VISIBLE);
        let peak = samples
            .clone()
            .map(record::Sample::elapsed)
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
        self.timeline_ns = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
    }
}

struct Session<P: Presenter>(Driver<Profiler, P>);

impl<P: Presenter> Handler for Session<P> {
    fn start(&mut self, host: &mut dyn Host) {
        self.0.start(host);
    }
    fn event(&mut self, host: &mut dyn Host, window: WindowId, event: Event) {
        if let Some(mut sample) = record::record(&mut self.0, host, window, event) {
            let app = self.0.app_mut();
            sample.ns[Scope::Timeline as usize] = std::mem::take(&mut app.timeline_ns);
            app.history.push(sample);
        }
    }
    fn command(&mut self, host: &mut dyn Host, command: Command) {
        self.0.command(host, command);
    }
    fn wake(&mut self, host: &mut dyn Host) {
        self.0.wake(host);
    }
}

fn window_options() -> WindowOptions {
    WindowOptions {
        title: "Profiler".into(),
        size: (1320., 820.),
        min_size: (960., 680.),
        ..WindowOptions::default()
    }
}

fn main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let mut frames = 1000;
    let mut null = !cfg!(target_os = "macos");
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--benchmark" => (),
            "--null" => null = true,
            "--frames" => {
                frames = args
                    .next()
                    .and_then(|s| s.parse().ok())
                    .filter(|n| (1..=65536).contains(n))
                    .ok_or("--frames needs a count between 1 and 65536")?;
            }
            "--help" | "-h" => {
                println!("profiler --benchmark [--frames N] [--null]");
                return Ok(());
            }
            _ => return Err(format!("unknown argument {arg}")),
        }
    }
    bench::run(frames, null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_one_completed_frame_per_tick() {
        let mut script = bench::headless(16);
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
            assert!(
                sample.elapsed()
                    >= Scope::Frame
                        .children()
                        .iter()
                        .map(|&s| sample.ns[s as usize])
                        .sum::<u64>()
            );
        }
        assert_eq!(script.handler().0.app().history.samples.len(), 16);
    }
}
