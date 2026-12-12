//! A profiler whose workload is drawing its own measurements.
#![allow(clippy::cast_precision_loss)]

mod bench;
mod canvas;
mod capture;
mod cli;
pub mod evidence;
mod explore;
pub mod import;
#[cfg(target_os = "macos")]
mod native;
pub mod profile;
mod record;
mod stats;
mod trace;
mod view;

use ev_draw::atlas::Atlas;
use ev_draw::text::Shaper;
use ev_host::{Command, Event, Handler, Host, WindowId, WindowOptions};
use ev_ui::{App, Capture, Driver, EventCx, Id, Latency, PaintCx, Presenter, Role, Sizing, Ui};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use canvas::{Canvas, Fonts};
use cli::{Output, Task};
use explore::Explorer;
use record::{History, Scope};
use view::{View, timed};

#[global_allocator]
static ALLOC: ev_gauge::alloc::Counting = ev_gauge::alloc::Counting;

const VISIBLE: usize = 360;
#[cfg(target_os = "macos")]
const HISTORY: usize = 16_384;

struct Profiler {
    history: History,
    explorer: Option<Box<Explorer>>,
    interaction: Option<record::Interaction>,
    view: View,
    fonts: Fonts,
    viewport: [f32; 3],
    ns: [u64; Scope::ALL.len()],
    latency: Latency,
    screenshot: Option<PathBuf>,
    written: Option<Result<(), String>>,
}

impl Profiler {
    fn new(shaper: Arc<dyn Shaper>, atlas: Atlas, capacity: usize) -> Self {
        Self {
            history: History::new(capacity),
            explorer: None,
            interaction: None,
            view: View::new(capacity),
            fonts: Fonts::new(shaper, atlas),
            viewport: [0.; 3],
            ns: [0; Scope::ALL.len()],
            latency: Latency::default(),
            screenshot: None,
            written: None,
        }
    }
}

impl App for Profiler {
    fn pre_input(&mut self, cx: &mut EventCx, _target: Option<Id>, event: &Event) {
        let used = if let Some(explorer) = &mut self.explorer {
            explorer.input(cx, event)
        } else {
            self.view.input(&self.history, event)
        };
        if used {
            cx.handled();
            cx.request_frame();
        }
    }

    fn build(&mut self, ui: &mut Ui) {
        self.ns.fill(0);
        timed(&mut self.ns[Scope::Analyze as usize], || {
            if self.explorer.is_none() {
                self.view.update(&self.history);
            }
            self.latency = ui.latency();
            let input = ui.input();
            self.viewport = [input.size.w, input.size.h, input.scale.0];
        });
        ui.reserve(Id::new("profiler"), Role::None, Sizing::GROW, Sizing::GROW);
        if self.screenshot.is_some() {
            ui.capture(1);
        }
        if self.explorer.is_none() && self.view.live() {
            ui.request_frame();
        }
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        if let Some(area) = cx.visible_rect(Id::new("profiler")) {
            let mut canvas = Canvas::new(cx, &mut self.fonts, area);
            if let Some(explorer) = &mut self.explorer {
                explorer.draw(&mut canvas);
            } else {
                self.view
                    .draw(&mut canvas, &self.history, self.latency, &mut self.ns);
            }
        }
    }

    fn captured(&mut self, _: u64, pixels: &Capture) {
        if let Some(path) = self.screenshot.take() {
            self.written =
                Some(write_png(&path, pixels).map_err(|err| format!("{}: {err}", path.display())));
        }
    }
}

fn write_png(path: &Path, pixels: &Capture) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::io::BufWriter::new(std::fs::File::create_new(path)?);
    let mut image = png::Encoder::new(&mut file, pixels.width, pixels.height);
    image.set_color(png::ColorType::Rgba);
    let mut rgba = pixels.bgra.clone();
    for p in rgba.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    let mut writer = image.write_header()?;
    writer.write_image_data(&rgba)?;
    writer.finish()?;
    file.flush()
}

struct Session<P: Presenter>(Driver<Profiler, P>);

impl<P: Presenter> Handler for Session<P> {
    fn start(&mut self, host: &mut dyn Host) {
        self.0.start(host);
    }
    fn event(&mut self, host: &mut dyn Host, window: WindowId, event: Event) {
        let recording = |app: &Profiler| {
            app.view.live()
                && app.screenshot.is_none()
                && (app.explorer.is_none() || app.interaction.is_some())
        };
        if !recording(self.0.app()) {
            self.0.event(host, window, event);
        } else if let Some(mut sample) = record::record(&mut self.0, host, window, event) {
            let app = self.0.app_mut();
            if recording(app) {
                sample.interaction = app.interaction.take();
                if sample.interaction.is_none() {
                    let first = Scope::Analyze as usize;
                    sample.ns[first..].copy_from_slice(&app.ns[first..]);
                    if app.history.full() {
                        app.view.evict_first();
                    }
                }
                sample.viewport = app.viewport;
                app.history.push(sample);
            }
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
    match cli::parse(std::env::args_os().skip(1))? {
        Task::Help => {
            println!("{}", cli::HELP);
            Ok(())
        }
        Task::Benchmark {
            frames,
            null,
            output,
        } => bench::run(frames, null || !cfg!(target_os = "macos"), &output, None),
        Task::Live(save) => live(save),
        Task::Open {
            input,
            track,
            range,
            baseline,
            screenshot,
            display,
        } => {
            let path = match input {
                cli::Input::File(path) => path,
                cli::Input::Record {
                    command,
                    output,
                    seconds,
                } => capture::record(&command, output.as_deref(), seconds)?,
            };
            let summary = display == cli::Display::Summary;
            let time = display == cli::Display::Timeline;
            let trace = match import::Recording::open(&path)? {
                import::Recording::Frames(_) if time || track.is_some() || range.is_some() => {
                    return Err("--timeline, --track and --range-ms need a stack profile".into());
                }
                import::Recording::Frames(trace) => trace,
                import::Recording::Stacks(profile) => {
                    if baseline.is_some() {
                        return Err("--compare needs two ev-ui frame recordings".into());
                    }
                    let current = track.unwrap_or_else(|| profile.primary(time || range.is_some()));
                    if current >= profile.tracks.len() {
                        return Err(format!("--track must be in 1..={}", profile.tracks.len()));
                    }
                    let range = profile.window(&profile.tracks[current], range)?;
                    if time && !cfg!(target_os = "macos") {
                        return Err("--timeline requires the macOS viewer".into());
                    }
                    if summary || !cfg!(target_os = "macos") {
                        print!("{}", profile.summary(current, &range));
                        return Ok(());
                    }
                    let file = path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                    let mut explorer = Box::new(Explorer::new(profile, file, current, range));
                    if time {
                        explorer.show_time()?;
                    }
                    #[cfg(target_os = "macos")]
                    if let Some(out) = screenshot {
                        return bench::stack_screenshot(explorer, out);
                    }
                    #[cfg(target_os = "macos")]
                    return native::run(native::Launch::Explore(explorer));
                    #[cfg(not(target_os = "macos"))]
                    drop(explorer);
                    #[cfg(not(target_os = "macos"))]
                    return Ok(());
                }
            };
            let prior = bench::report(trace.backend, &trace.history, baseline.as_deref())?;
            if summary {
                return Ok(());
            }
            inspect(trace.history, prior, screenshot.as_deref())
        }
    }
}

#[cfg(target_os = "macos")]
fn live(path: Option<PathBuf>) -> Result<(), String> {
    let save = path.map(trace::Destination::create).transpose()?;
    native::run(native::Launch::Live(save))
}

#[cfg(not(target_os = "macos"))]
fn live(_: Option<PathBuf>) -> Result<(), String> {
    Err("the live profiler requires macOS".into())
}

#[cfg(target_os = "macos")]
fn inspect(
    history: History,
    baseline: Option<stats::Summary>,
    screenshot: Option<&Path>,
) -> Result<(), String> {
    if let Some(path) = screenshot {
        return bench::screenshot(history, baseline, path.to_owned());
    }
    native::run(native::Launch::Replay { history, baseline })
}

#[cfg(not(target_os = "macos"))]
fn inspect(_: History, _: Option<stats::Summary>, screenshot: Option<&Path>) -> Result<(), String> {
    if screenshot.is_some() {
        return Err("--screenshot requires Metal".into());
    }
    Ok(())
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

    #[test]
    fn inspecting_a_recording_never_appends_local_samples() {
        use ev_host::{Key, KeyEvent, KeyState};
        let mut script = bench::headless(8);
        let window = script.windows()[0];
        for _ in 0..12 {
            assert!(script.frame(window));
        }
        let app = script.handler_mut().0.app_mut();
        let original = app.history.samples.clone();
        app.view = View::replay(&app.history, None);
        assert!(script.frame(window));
        for key in [Key::Space, Key::Left, Key::Escape, Key::Space, Key::Right] {
            script.send(window, Event::Key(KeyEvent::new(KeyState::Down, key)));
            assert!(script.frame(window), "{key:?}");
            assert_eq!(script.handler().0.app().history.samples, original);
            assert!(!script.frame(window), "{key:?}");
        }
    }

    #[test]
    fn pause_stops_recording_and_frame_demand_until_input() {
        use ev_host::{Key, KeyEvent, KeyState};
        let mut script = bench::headless(32);
        let window = script.windows()[0];
        for _ in 0..8 {
            assert!(script.frame(window));
        }
        let toggle = || Event::Key(KeyEvent::new(KeyState::Down, Key::Space));
        script.send(window, toggle());
        assert!(script.frame(window));
        assert!(!script.frame(window));
        assert_eq!(script.handler().0.app().history.samples.len(), 8);
        script.send(window, Event::Key(KeyEvent::new(KeyState::Down, Key::Left)));
        assert!(script.frame(window));
        assert!(!script.frame(window));
        assert_eq!(script.handler().0.app().history.samples.len(), 8);
        script.send(window, toggle());
        assert!(script.frame(window));
        assert!(script.frame(window));
        assert!(script.handler().0.app().history.samples.len() > 8);
    }
}
