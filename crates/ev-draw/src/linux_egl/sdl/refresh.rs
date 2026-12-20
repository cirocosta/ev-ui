//! SDL can cache the old refresh rate across an in-place mode change.
//! Listen on a private connection so neither X11 queries nor polling
//! deadlines enter the frame loop. The window's destruction ends the wait.
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use x11rb::connection::Connection;
use x11rb::protocol::{
    Event,
    randr::{ConnectionExt as _, ModeFlag, ModeInfo, NotifyMask},
    xproto::{ChangeWindowAttributesAux, ConnectionExt as _, EventMask, Window},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(super) fn watch(window: Window) -> Arc<AtomicU64> {
    let interval = Arc::new(AtomicU64::new(0));
    let out = interval.clone();
    // SDL remains the fallback on hosts without RandR 1.3.
    let _ = std::thread::Builder::new()
        .name("ev-randr".into())
        .spawn(move || {
            let _ = listen(window, &out);
            out.store(0, Ordering::Relaxed);
        });
    interval
}

fn listen(window: Window, out: &AtomicU64) -> Result<()> {
    let (conn, _) = x11rb::connect(None)?;
    conn.randr_query_version(1, 3)?.reply()?;
    conn.change_window_attributes(
        window,
        &ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY),
    )?
    .check()?;
    conn.randr_select_input(window, NotifyMask::SCREEN_CHANGE | NotifyMask::CRTC_CHANGE)?
        .check()?;
    loop {
        out.store(
            current(&conn, window)?.unwrap_or_default(),
            Ordering::Relaxed,
        );
        let mut event = conn.wait_for_event()?;
        loop {
            if matches!(event, Event::DestroyNotify(_)) {
                return Ok(());
            }
            let Some(next) = conn.poll_for_event()? else {
                break;
            };
            event = next;
        }
    }
}

fn current(conn: &impl Connection, window: Window) -> Result<Option<u64>> {
    let geometry = conn.get_geometry(window)?.reply()?;
    let root = geometry.root;
    let center = conn.translate_coordinates(
        window,
        root,
        i16::try_from(geometry.width / 2)?,
        i16::try_from(geometry.height / 2)?,
    )?;
    let resources = conn.randr_get_screen_resources_current(root)?.reply()?;
    let center = center.reply()?;
    for crtc in resources.crtcs {
        let output = conn
            .randr_get_crtc_info(crtc, resources.config_timestamp)?
            .reply()?;
        let x = i32::from(center.dst_x) - i32::from(output.x);
        let y = i32::from(center.dst_y) - i32::from(output.y);
        if (0..i32::from(output.width)).contains(&x) && (0..i32::from(output.height)).contains(&y) {
            return Ok(resources
                .modes
                .iter()
                .find(|m| m.id == output.mode)
                .and_then(period));
        }
    }
    Ok(None)
}

fn period(mode: &ModeInfo) -> Option<u64> {
    let mut dots = u64::from(mode.htotal) * u64::from(mode.vtotal);
    let mut clock = u64::from(mode.dot_clock);
    if mode.mode_flags.contains(ModeFlag::DOUBLE_SCAN) {
        dots *= 2;
    }
    if mode.mode_flags.contains(ModeFlag::INTERLACE) {
        clock *= 2;
    }
    let ns = (dots * 1_000_000_000).checked_div(clock)?;
    (1_000_000..=1_000_000_000).contains(&ns).then_some(ns)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    #[test]
    #[ignore = "changes modes on make native's private Xvfb display"]
    fn stationary_window_tracks_refresh_changes() {
        assert_eq!(std::env::var("EV_UI_TEST_XVFB").as_deref(), Ok("1"));
        let xrandr = |args: &[&str]| {
            assert!(
                std::process::Command::new("xrandr")
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        };
        for (name, clock) in [("ev60", "108"), ("ev120", "216")] {
            xrandr(&[
                "--newmode",
                name,
                clock,
                "1280",
                "1328",
                "1440",
                "1688",
                "1024",
                "1025",
                "1028",
                "1066",
            ]);
            xrandr(&["--addmode", "screen", name]);
        }
        // SAFETY: serial native test on a private display.
        let (mut owner, _context) =
            unsafe { super::super::Sdl::new_x11_checkout(420, 360, c"modes").unwrap() };
        owner.enable_events().unwrap();
        for (mode, clock_mhz) in [("ev60", 108), ("ev120", 216), ("ev60", 108)] {
            xrandr(&["--output", "screen", "--mode", mode]);
            let expected = 1688 * 1066 * 1000_u64 / clock_mhz;
            let deadline = Instant::now() + Duration::from_secs(2);
            while owner.refresh_interval() != Some(expected) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(owner.refresh_interval(), Some(expected), "{mode}");
        }
        xrandr(&["--output", "screen", "--mode", "1280x1024"]);
    }
}
