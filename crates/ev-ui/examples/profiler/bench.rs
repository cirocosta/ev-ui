//! One driver and one workload. The scripted clock controls frame demand.
//! Only the wall clock around the callback contributes to the profile.

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::render::NullRenderer;
use ev_draw::text::{FixedShaper, Shaper};
use ev_host::Script;
use ev_ui::{Driver, NullPresenter, Presenter, Theme};
use std::sync::Arc;

use crate::stats::Summary;
use crate::{Profiler, Scope, Session, VISIBLE, window_options};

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

pub fn run(frames: usize, null: bool, screenshot: Option<&std::path::Path>) -> Result<(), String> {
    let capacity = frames.max(VISIBLE);
    if null {
        if screenshot.is_some() {
            return Err("--screenshot requires Metal".into());
        }
        return measure(headless(capacity), frames, "Null", |_| true, None);
    }
    #[cfg(target_os = "macos")]
    return measure(
        metal(capacity)?,
        frames,
        "Metal offscreen",
        ev_ui::MetalPresenter::wait_idle,
        screenshot,
    );
    #[cfg(not(target_os = "macos"))]
    Err("Metal requires macOS".into())
}

fn measure<P: Presenter>(
    mut script: Script<Session<P>>,
    frames: usize,
    backend: &str,
    idle: impl Fn(&P) -> bool,
    screenshot: Option<&std::path::Path>,
) -> Result<(), String> {
    let window = *script
        .windows()
        .first()
        .ok_or("script failed to open a window")?;
    for step in 1..=VISIBLE + frames {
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
        driver.app_mut().history.samples.back_mut().unwrap().gpu_ns =
            gpu.map(|d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
    }
    let samples = &script.handler().0.app().history.samples;
    let first = samples
        .len()
        .checked_sub(frames)
        .ok_or("incomplete recording")?;
    let stats = Summary::of(samples.range(first..), &mut Vec::with_capacity(frames));
    println!(
        "{backend}  |  {frames} callbacks  |  {} warm-up  |  {} skipped  |  {} over interval",
        VISIBLE, stats.skipped, stats.over
    );
    println!(
        "callback (us)  p50 {:.2}  p95 {:.2}  p99 {:.2}  max {:.2}  worst #{}",
        stats.p50 as f64 / 1000.,
        stats.p95 as f64 / 1000.,
        stats.p99 as f64 / 1000.,
        stats.peak as f64 / 1000.,
        stats.worst
    );
    println!("mean (us)      total       self");
    for scope in Scope::ALL {
        println!(
            "{:<11} {:>9.2} {:>10.2}",
            format!("{scope:?}"),
            stats.mean(stats.inclusive(scope)) / 1000.,
            stats.mean(stats.exclusive(scope)) / 1000.
        );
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
    if let Some(gpu) = samples.back().unwrap().gpu_ns {
        println!(
            "GPU            {:.2} us (latest completion)",
            gpu as f64 / 1000.
        );
    }
    println!(
        "Rust heap      {} requests, {} bytes over {frames} callbacks",
        stats.allocs, stats.bytes
    );
    if let Some(path) = screenshot {
        script.handler_mut().0.app_mut().screenshot = Some(path.to_owned());
        if !script.frame(window) {
            return Err("missing capture frame".into());
        }
        return script
            .handler_mut()
            .0
            .app_mut()
            .written
            .take()
            .ok_or("no capture returned")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ev_draw::color::Palette;
    use ev_draw::frame::Frame;
    use ev_draw::render::RenderStats;
    use ev_host::{FrameTime, Window};
    use ev_ui::Presentation;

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
        let err = measure(script, 1, "fake", |_| true, None).unwrap_err();
        assert!(err.contains("Failed"), "{err}");
    }
}
