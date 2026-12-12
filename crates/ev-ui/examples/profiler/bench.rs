//! The scripted clock controls frame demand. Driver input routing and frame
//! callbacks are measured separately, both using the real clock.

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::render::NullRenderer;
use ev_draw::text::{FixedShaper, Shaper};
use ev_host::Script;
use ev_ui::{Driver, NullPresenter, Presenter, Theme};
use std::sync::Arc;

use crate::explore::workload::Workload;
use crate::stats::Summary;
use crate::trace::{self, Backend};
use crate::{Explorer, History, Output, Profiler, Scope, Session, VISIBLE, window_options};

fn start<P: Presenter>(
    presenter: P,
    shaper: Arc<dyn Shaper>,
    atlas: Atlas,
    arena: Arena,
    capacity: usize,
) -> Script<Session<P>> {
    let app = Profiler::new(shaper.clone(), atlas.clone(), capacity);
    let theme = Theme::dark(&*shaper);
    Script::new(Session(Driver::new(
        app,
        presenter,
        shaper,
        atlas,
        arena,
        window_options(),
        theme,
    )))
}

pub fn headless(capacity: usize) -> Script<Session<NullPresenter>> {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 16);
    let atlas = Atlas::default();
    let renderer = NullRenderer::new(arena.clone(), heap, atlas.clone());
    start(
        NullPresenter(renderer),
        Arc::new(FixedShaper),
        atlas,
        arena,
        capacity,
    )
}

#[cfg(target_os = "macos")]
fn metal(capacity: usize) -> Result<Script<Session<ev_ui::MetalPresenter>>, String> {
    use ev_draw::metal::{MetalBlocks, MetalRenderer};
    use ev_draw::text::CoreTextShaper;
    use ev_ui::MetalPresenter;
    let device =
        MetalRenderer::system_device().ok_or("no Metal device, use --null for CPU only")?;
    let blocks = Arc::new(MetalBlocks::new(device.clone()));
    let arena = Arena::new(blocks.clone(), 1 << 16);
    let atlas = Atlas::default();
    let renderer = MetalRenderer::new(device.clone(), arena.clone(), blocks, atlas.clone())
        .map_err(|e| e.to_string())?;
    // Script windows report a 2x scale.
    let (w, h) = window_options().size;
    #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
    let presenter =
        MetalPresenter::offscreen(device, renderer, (w * 2.) as usize, (h * 2.) as usize)
            .map_err(|e| e.to_string())?;
    Ok(start(
        presenter,
        Arc::new(CoreTextShaper::new()),
        atlas,
        arena,
        capacity,
    ))
}

pub fn run(
    frames: usize,
    null: bool,
    output: &Output,
    explorer: Option<Box<Explorer>>,
) -> Result<(), String> {
    if explorer.is_some() && (output.compare.is_some() || output.screenshot.is_some()) {
        return Err("explorer benchmarks do not support --compare or --screenshot".into());
    }
    let capacity = frames.max(VISIBLE);
    let backend = match (null, explorer.is_some()) {
        (true, false) => Backend::Null,
        (true, true) => Backend::ExplorerNull,
        (false, false) => Backend::Metal,
        (false, true) => Backend::ExplorerMetal,
    };
    if null {
        if output.screenshot.is_some() {
            return Err("--screenshot requires Metal".into());
        }
        return measure(
            headless(capacity),
            explorer,
            frames,
            backend,
            |_| true,
            output,
        );
    }
    #[cfg(target_os = "macos")]
    return measure(
        metal(capacity)?,
        explorer,
        frames,
        backend,
        ev_ui::MetalPresenter::wait_idle,
        output,
    );
    #[cfg(not(target_os = "macos"))]
    Err("Metal requires macOS".into())
}

fn measure<P: Presenter>(
    mut script: Script<Session<P>>,
    explorer: Option<Box<Explorer>>,
    frames: usize,
    backend: Backend,
    idle: impl Fn(&P) -> bool,
    output: &Output,
) -> Result<(), String> {
    let window = *script
        .windows()
        .first()
        .ok_or("script failed to open a window")?;
    let workload = explorer.as_deref().map(Workload::new);
    script.handler_mut().0.app_mut().explorer = explorer;
    for step in 1..=VISIBLE + frames {
        if let Some(workload) = &workload {
            let view = script.handler().0.app().explorer.as_deref().unwrap();
            let (interaction, event) = workload.event(view, step - 1);
            script.send(window, event);
            script.handler_mut().0.app_mut().interaction = Some(interaction);
        }
        if !script.frame(window) {
            return Err("profiler stopped requesting frames".into());
        }
        let sample = script
            .handler()
            .0
            .app()
            .history
            .samples
            .back()
            .filter(|s| s.number == step as u64)
            .ok_or("missing driver frame")?;
        if !sample.submitted() {
            return Err(format!(
                "frame {step} was not submitted ({:?})",
                sample.presentation
            ));
        }
        // Finish each submission outside the measured callback. This is
        // serialized offscreen work, so it cannot predict display FPS.
        if !idle(script.handler().0.presenter()) {
            return Err("GPU failed to finish the frame".into());
        }
        // With one frame in flight the latest completion is this frame.
        // Native callbacks only have the latest *prior* result available.
        let driver = &mut script.handler_mut().0;
        let gpu = driver.presenter().gpu_time();
        if backend == Backend::ExplorerMetal {
            if gpu.is_none_or(|d| d.is_zero()) {
                return Err(format!("missing GPU time for frame {step}"));
            }
            if driver.presenter().serial() != step as u64 {
                return Err(format!("stale GPU submission for frame {step}"));
            }
        }
        driver.app_mut().history.samples.back_mut().unwrap().gpu_ns =
            gpu.map(|d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
    }
    let app = script.handler_mut().0.app_mut();
    let first = app
        .history
        .samples
        .len()
        .checked_sub(frames)
        .ok_or("incomplete recording")?;
    app.history.samples.drain(..first);
    let prior = output
        .compare
        .as_deref()
        .map(trace::Trace::open)
        .transpose()?;
    let baseline = report(backend, &app.history, prior.as_ref())?;
    if let Some(path) = &output.save {
        trace::Destination::create(path.clone())?.write(backend, &app.history)?;
    }
    if let Some(path) = &output.screenshot {
        return capture(&mut script, window, baseline, path.clone());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub fn screenshot(
    history: History,
    baseline: Option<Summary>,
    path: std::path::PathBuf,
) -> Result<(), String> {
    let mut script = metal(1)?;
    let window = *script.windows().first().ok_or("no inspector window")?;
    script.handler_mut().0.app_mut().history = history;
    capture(&mut script, window, baseline, path)
}

fn capture<P: Presenter>(
    script: &mut Script<Session<P>>,
    window: ev_host::WindowId,
    baseline: Option<Summary>,
    path: std::path::PathBuf,
) -> Result<(), String> {
    let app = script.handler_mut().0.app_mut();
    app.view = crate::View::replay(&app.history, baseline);
    capture_frame(script, window, path)
}

#[cfg(target_os = "macos")]
pub fn stack_screenshot(
    explorer: Box<crate::Explorer>,
    path: std::path::PathBuf,
) -> Result<(), String> {
    let mut script = metal(1)?;
    let window = *script.windows().first().ok_or("no inspector window")?;
    script.handler_mut().0.app_mut().explorer = Some(explorer);
    capture_frame(&mut script, window, path)
}

fn capture_frame<P: Presenter>(
    script: &mut Script<Session<P>>,
    window: ev_host::WindowId,
    path: std::path::PathBuf,
) -> Result<(), String> {
    script.handler_mut().0.app_mut().screenshot = Some(path);
    if !script.frame(window) {
        return Err("missing capture frame".into());
    }
    script
        .handler_mut()
        .0
        .app_mut()
        .written
        .take()
        .ok_or("no capture returned")?
}

pub fn report(
    backend: Backend,
    history: &History,
    compare: Option<&trace::Trace>,
) -> Result<Option<Summary>, String> {
    let samples = &history.samples;
    let frames = samples.len();
    let mut scratch = Vec::with_capacity(frames);
    let stats = Summary::of(samples.iter(), &mut scratch);
    let baseline = if let Some(prior) = compare {
        prior.baseline(backend, history)?;
        Some(Summary::of(prior.history.samples.iter(), &mut scratch))
    } else {
        None
    };
    let warmup = if backend == Backend::AppKit {
        0
    } else {
        VISIBLE
    };
    let scopes = &Scope::ALL[..history.scope_count()];
    println!(
        "{backend:?}  |  {frames} {}  |  {} scopes  |  {warmup} warm-up  |  {} skipped  |  {} failed  |  {} over interval",
        if frames == 1 { "callback" } else { "callbacks" },
        frames * scopes.len(),
        stats.skipped,
        stats.failed,
        stats.over
    );
    println!(
        "callback (us)  p50 {:.2}  p95 {:.2}  p99 {:.2}  max {:.2}  worst #{}",
        stats.p50 as f64 / 1000.,
        stats.p95 as f64 / 1000.,
        stats.p99 as f64 / 1000.,
        stats.peak as f64 / 1000.,
        stats.worst
    );
    if let Some(old) = baseline {
        println!(
            "vs {} {}   delta us  p50 {:+.2}  p95 {:+.2}  p99 {:+.2}",
            old.count,
            if old.count == 1 { "frame" } else { "frames" },
            delta(stats.p50, old.p50),
            delta(stats.p95, old.p95),
            delta(stats.p99, old.p99)
        );
        println!("mean (us)      total       self    delta self");
    } else {
        println!("mean (us)      total       self");
    }
    for &scope in scopes {
        print!(
            "{:<11} {:>9.2} {:>10.2}",
            format!("{scope:?}"),
            stats.mean(stats.inclusive(scope)) / 1000.,
            stats.mean(stats.exclusive(scope)) / 1000.
        );
        if let Some(old) = baseline {
            print!(
                "  {:+12.2}",
                (stats.mean(stats.exclusive(scope)) - old.mean(old.exclusive(scope))) / 1000.
            );
        }
        println!();
    }
    println!(
        "per callback   {:.1} draws   {:.1} instances   {:.2} us input routing (outside callback)",
        stats.mean(stats.draws),
        stats.mean(stats.instances),
        stats.mean(stats.input_ns) / 1000.
    );
    if stats.instructions > 0 {
        println!(
            "instructions   {:.0} per callback",
            stats.mean(stats.instructions)
        );
    }
    if backend.explorer() {
        interactions(history);
    }
    gpu_times(backend, history, &mut scratch);
    println!(
        "Rust heap      {} requests, {} bytes across all callbacks",
        stats.allocs, stats.bytes
    );
    Ok(baseline)
}

fn rank_us(sorted: &[u64], pct: usize) -> f64 {
    sorted[(sorted.len() * pct).div_ceil(100) - 1] as f64 / 1000.
}

fn gpu_times(backend: Backend, history: &History, scratch: &mut Vec<u64>) {
    let samples = &history.samples;
    if matches!(backend, Backend::Metal | Backend::ExplorerMetal) {
        scratch.clear();
        scratch.extend(samples.iter().filter_map(|s| s.gpu_ns));
        if !scratch.is_empty() {
            scratch.sort_unstable();
            println!(
                "GPU (us)       p50 {:.2}  p95 {:.2}  p99 {:.2}  ({}/{} completed samples)",
                rank_us(scratch, 50),
                rank_us(scratch, 95),
                rank_us(scratch, 99),
                scratch.len(),
                samples.len()
            );
        }
    } else if let Some(gpu) = samples.back().unwrap().gpu_ns {
        println!(
            "GPU            {:.2} us (last known completion)",
            gpu as f64 / 1000.
        );
    }
}

fn interactions(history: &History) {
    use std::collections::BTreeMap;
    let mut groups = BTreeMap::<_, (Vec<u64>, Vec<u64>)>::new();
    for sample in &history.samples {
        let (input, frame) = groups.entry(sample.interaction.unwrap()).or_default();
        input.push(sample.input_ns);
        frame.push(sample.elapsed());
    }
    println!("input includes selection and track rebuilds outside the frame callback");
    println!("action (us)   count   input p50   input p95   frame p50   frame p95");
    for (action, (mut input, mut frame)) in groups {
        let n = input.len();
        input.sort_unstable();
        frame.sort_unstable();
        println!(
            "{:<11} {n:>7} {:>11.2} {:>11.2} {:>11.2} {:>11.2}",
            format!("{action:?}"),
            rank_us(&input, 50),
            rank_us(&input, 95),
            rank_us(&frame, 50),
            rank_us(&frame, 95)
        );
    }
}

fn delta(new: u64, old: u64) -> f64 {
    (new as f64 - old as f64) / 1000.
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::Interaction;
    use ev_draw::color::Palette;
    use ev_draw::frame::Frame;
    use ev_draw::render::RenderStats;
    use ev_host::{FrameTime, Window};
    use ev_ui::Presentation;

    fn folded() -> Box<Explorer> {
        let profile = crate::import::stacks::folded("main;paint 60\nmain;input 40\n").unwrap();
        Box::new(Explorer::new(profile, "sample".into(), 0, 0..100))
    }

    #[test]
    fn explorer_log_replays_only_the_measured_frames_and_applicable_inputs() {
        let path =
            std::env::temp_dir().join(format!("ev-ui-explorer-{}.jsonl", std::process::id()));
        let output = Output {
            save: Some(path.clone()),
            ..Output::default()
        };
        run(21, true, &output, Some(folded())).unwrap();
        let log = trace::Trace::open(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(log.backend, Backend::ExplorerNull);
        assert!(log.baseline(Backend::Null, &log.history).is_err());
        assert!(log.baseline(log.backend, &log.history).is_err());
        let samples = &log.history.samples;
        assert_eq!(log.history.scope_count(), 6);
        assert_eq!(samples.len(), 21);
        for (i, frame) in samples.iter().enumerate() {
            assert_eq!(frame.number, (VISIBLE + i + 1) as u64);
            assert!(frame.submitted());
            assert_eq!(frame.gpu_ns, None);
            assert_eq!(
                frame.interaction,
                Some(match i {
                    4 | 11 => Interaction::Zoom,
                    5 | 12 => Interaction::Pan,
                    8 | 15 => Interaction::Fit,
                    _ => Interaction::Hover,
                })
            );
        }
        report(log.backend, &log.history, None).unwrap();
        let mut script = headless(1);
        let window = script.windows()[0];
        let app = script.handler_mut().0.app_mut();
        app.view = crate::View::replay(&log.history, None);
        app.history = log.history;
        assert!(script.frame(window));
        assert_eq!(script.handler().0.app().history.samples.len(), 21);
    }

    #[test]
    fn missing_gpu_completion_or_duration_is_an_error() {
        for (idle, reason) in [(false, "failed to finish"), (true, "missing GPU time")] {
            let err = measure(
                headless(1),
                Some(folded()),
                1,
                Backend::ExplorerMetal,
                |_| idle,
                &Output::default(),
            )
            .unwrap_err();
            assert!(err.contains(reason), "{err}");
        }
    }

    struct Failed {
        finished: bool,
    }

    impl Presenter for Failed {
        fn present(
            &mut self,
            _: &Frame,
            _: &Palette,
            _: &mut dyn Window,
            _: &FrameTime,
        ) -> RenderStats {
            self.finished = false;
            RenderStats::default()
        }

        fn disposition(&self, _: &RenderStats) -> Presentation {
            assert!(!self.finished, "disposition queried after finish_frame");
            Presentation::Failed
        }

        fn finish_frame(&mut self, _: &mut Frame) {
            self.finished = true;
        }
    }

    #[test]
    fn a_failed_submission_cannot_be_a_fast_sample() {
        let arena = Arena::new(Arc::new(HeapBlocks::new()), 1 << 16);
        let script = start(
            Failed { finished: false },
            Arc::new(FixedShaper),
            Atlas::default(),
            arena,
            VISIBLE,
        );
        let err =
            measure(script, None, 1, Backend::Null, |_| true, &Output::default()).unwrap_err();
        assert!(err.contains("Failed"), "{err}");
    }
}
