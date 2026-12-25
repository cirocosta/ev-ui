//! A stalled presenter must preserve window damage until a packet returns.
use super::{Desktop, Graphics, Input, OpenGl, dispatch, drive_frame, reap};
use crate::{App, Context, Driver, WindowConfig};
use ev_draw::linux_egl::{SdlEvent, SdlStamped};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

struct Empty;
impl App for Empty {
    fn build(&mut self, _: &mut crate::Ui) {}
}

impl WindowConfig {
    /// Runs the private X11 exposure test on the initial thread.
    ///
    /// # Safety
    /// Same startup and ownership requirements as [`Self::run`].
    #[doc(hidden)]
    #[allow(unsafe_code)]
    pub unsafe fn probe_expose(self) -> Result<(), String> {
        assert_eq!(std::env::var("EV_UI_TEST_XVFB").as_deref(), Ok("1"));
        // SAFETY: the caller owns video startup, as for run.
        unsafe { self.run_with(|_| Empty, Context::system_theme, None, expose) }
    }
}

fn expose(
    driver: &mut Driver<Empty, OpenGl>,
    host: &mut Desktop,
    graphics: &Graphics,
    _: &AtomicBool,
) -> Result<(), String> {
    // hold both packets by delaying reap, even if GL finishes early.
    drive_frame(driver, host, graphics, None)?;
    let first = driver.presenter().serial;
    assert!(first > 0);
    // a free packet does not override an earlier drawable stall.
    driver.presenter_mut().stalled = true;
    damage(driver, host, graphics)?;
    assert!(driver.presenter().stalled, "exposure cleared the stall");
    drive_frame(driver, host, graphics, None)?;
    assert!(host.window.frames.pending());
    assert_eq!(driver.presenter().serial, first);
    driver.presenter_mut().stalled = false;
    drive_frame(driver, host, graphics, None)?;
    let serial = driver.presenter().serial;
    assert_eq!(serial, first + 1);
    let frames = driver.stats().frames;
    assert!(!driver.has_frame_cause());
    assert!(!host.window.frames.pending());

    damage(driver, host, graphics)?;
    drive_frame(driver, host, graphics, None)?;
    assert_eq!(
        driver.stats().frames,
        frames,
        "built with both packets busy"
    );
    assert!(!driver.has_frame_cause(), "unexpected retry");
    // additional damage must coalesce without consuming the request.
    damage(driver, host, graphics)?;
    drive_frame(driver, host, graphics, None)?;
    assert_eq!(driver.stats().frames, frames);
    assert!(host.window.frames.pending());
    assert_eq!(driver.presenter().serial, serial);

    let deadline = Instant::now() + Duration::from_secs(5);
    while !driver.presenter().ready() {
        assert!(Instant::now() < deadline, "no packet returned");
        reap(driver, host, graphics)?;
        std::thread::sleep(Duration::from_millis(1));
    }
    drive_frame(driver, host, graphics, None)?;
    let repaint = driver.presenter().serial;
    assert_eq!(repaint, serial + 1);
    assert_eq!(driver.stats().frames, frames + 1);
    assert!(!host.window.frames.pending());
    wait_for_swap(graphics, repaint, deadline)?;

    // check that an idle frame can still reuse the completed scene.
    host.window.frames.request();
    drive_frame(driver, host, graphics, None)?;
    assert_eq!(driver.presenter().serial, repaint, "control did not reuse");
    damage(driver, host, graphics)?;
    drive_frame(driver, host, graphics, None)?;
    let idle = driver.presenter().serial;
    assert!(idle > repaint, "exposure reused stale pixels");
    wait_for_swap(graphics, idle, deadline)?;
    println!(
        "X11 exposure resumed after packet completion {serial} -> {repaint}, then repainted at idle -> {idle}"
    );
    Ok(())
}

fn damage(
    driver: &mut Driver<Empty, OpenGl>,
    host: &mut Desktop,
    graphics: &Graphics,
) -> Result<(), String> {
    dispatch(
        SdlStamped {
            event: SdlEvent::Expose,
            time: Instant::now(),
            modifiers: 0,
        },
        None,
        &mut Input::default(),
        driver,
        host,
        graphics,
    )?;
    assert!(
        !driver.has_frame_cause(),
        "unchanged exposure triggered a resize"
    );
    assert!(host.window.frames.pending(), "exposure lost the repaint");
    Ok(())
}

fn wait_for_swap(graphics: &Graphics, repaint: u64, deadline: Instant) -> Result<(), String> {
    loop {
        assert!(Instant::now() < deadline, "repaint did not complete");
        if let Some(report) = graphics.borrow_mut().try_reap()? {
            if report.serial == repaint {
                assert_eq!(report.discarded, None);
                return Ok(());
            }
        } else {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}
