#![allow(unsafe_code)] // the example owns SDL startup and the isolated GL worker
//! A small X11 adapter for the example. The to-do app itself is platform independent.
use std::{
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use ev_ui::draw::{
    arena::Arena,
    atlas::Atlas,
    color::Palette,
    frame::Frame,
    image::ImageStore,
    linux_egl::{
        DiscardCause, GraphicsConfig, GraphicsWorker, RetainedBlocks, SdlEvent, SdlSize,
        SdlStamped, SdlWake,
    },
    render::RenderStats,
    text::LinuxShaper,
};
use ev_ui::host::{
    Button, Event, FrameTime, Key, KeyEvent, KeyState, Modifiers, Pointer, PointerKind, Script,
    Scroll, ScrollUnit, TextEvent, Time, Window, WindowOptions,
};
use ev_ui::{Driver, Presenter, Theme};

use super::app::Todo;

struct Linux {
    graphics: GraphicsWorker,
    serial: u64,
    error: Option<String>,
}

impl Presenter for Linux {
    fn present(
        &mut self,
        frame: &Frame,
        palette: &Palette,
        _: &mut dyn Window,
        _: &FrameTime,
    ) -> RenderStats {
        let skipped = match self.graphics.try_submit(frame, palette) {
            Ok(Some(serial)) => {
                self.serial = serial;
                false
            }
            Ok(None) => true,
            Err(error) => {
                self.error = Some(error);
                true
            }
        };
        RenderStats {
            skipped,
            ..RenderStats::default()
        }
    }

    fn serial(&self) -> u64 {
        self.serial
    }
}

pub fn run() -> Result<(), String> {
    let blocks = Arc::new(RetainedBlocks::default());
    let arena = Arena::new(blocks.clone(), 4096);
    let atlas = Atlas::default();
    let wake = Arc::new(OnceLock::<SdlWake>::new());
    let notify = wake.clone();
    // SAFETY: main owns the only SDL window and makes the first video call.
    // Only GraphicsWorker touches its GL context, and it joins before closing.
    let mut graphics = unsafe {
        GraphicsWorker::start_x11_with_title(
            GraphicsConfig {
                blocks,
                arena: arena.clone(),
                atlas: atlas.clone(),
                pixel_size: (420, 300),
                images: ImageStore::new(),
            },
            c"To-do",
            move || {
                if let Some(wake) = notify.get() {
                    wake.signal();
                }
            },
        )?
    };
    let signal = graphics.native_events()?;
    let _ = wake.set(signal);
    let size = graphics.native_dimensions();
    let shaper = Arc::new(LinuxShaper::new());
    let theme = Theme::dark(&*shaper);
    let driver = Driver::new(
        Todo::default(),
        Linux {
            graphics,
            serial: 0,
            error: None,
        },
        shaper,
        atlas,
        arena,
        WindowOptions {
            title: "To-do".into(),
            size: (420.0, 300.0),
            ..WindowOptions::default()
        },
        theme,
    );
    let mut host = Script::new(driver);
    let window = host.windows()[0];
    let mut tick = Instant::now();
    let mut left_down = false;
    let mut pointer = (0.0, 0.0);
    resize(&mut host, window, size)?;
    loop {
        let mut retry = false;
        {
            let p = host.handler_mut().presenter_mut();
            if let Some(error) = p.error.take() {
                return Err(error);
            }
            while let Some(report) = p.graphics.try_reap()? {
                retry |=
                    report.discarded == Some(DiscardCause::Atlas) || report.image_upload_pending;
            }
        }
        let now = Instant::now();
        host.advance(now.duration_since(tick));
        tick = now;
        host.wake_pending();
        if retry {
            host.send(window, Event::Visibility(true));
        }
        // Cap redraw demand without blocking on GL; timers and native input wake us.
        let rendered = host.frame_now(window);
        let pending = host
            .window(window)
            .is_some_and(ev_ui::host::ScriptWindow::frame_requested);
        let wait = host.next_timer_delay().unwrap_or(Duration::from_secs(1));
        let wait = if pending || rendered {
            wait.min(Duration::from_millis(16))
        } else {
            wait
        };
        let wait_ms = i32::try_from(wait.as_millis().clamp(1, 1000)).expect("bounded timeout");
        let Some(SdlStamped { event, modifiers }) = host
            .handler_mut()
            .presenter_mut()
            .graphics
            .window_event(wait_ms)?
        else {
            continue;
        };
        if matches!(event, SdlEvent::Close) {
            return Ok(());
        }
        if let SdlEvent::Resize(size) = event {
            resize(&mut host, window, size)?;
            continue;
        }
        if let Some(event) = input(event, mods(modifiers), &mut left_down, &mut pointer) {
            host.send(window, event);
        }
    }
}

#[allow(clippy::cast_precision_loss)] // SDL's window coordinates fit exactly in a float
fn resize(
    host: &mut Script<Driver<Todo, Linux>>,
    window: ev_ui::host::WindowId,
    size: SdlSize,
) -> Result<(), String> {
    let (w, h) = size.logical;
    let (pw, ph) = size.pixels;
    let visible = w > 0 && h > 0 && pw > 0 && ph > 0;
    host.handler_mut()
        .presenter_mut()
        .graphics
        .native_configure(visible.then_some(size.pixels))?;
    if visible {
        host.send(
            window,
            Event::Resized {
                size: (w as f32, h as f32),
                scale: pw as f32 / w as f32,
            },
        );
    }
    Ok(())
}

fn mods(bits: u16) -> Modifiers {
    let mut out = Modifiers::NONE;
    for (mask, flag) in [
        (0x0003, Modifiers::SHIFT),
        (0x00c0, Modifiers::CTRL),
        (0x0300, Modifiers::ALT),
        (0x0c00, Modifiers::META),
    ] {
        if bits & mask != 0 {
            out |= flag;
        }
    }
    out
}

fn key(symbol: i32) -> Option<Key> {
    Some(match symbol {
        8 => Key::Backspace,
        9 => Key::Tab,
        13 | 1_073_741_912 => Key::Enter,
        27 => Key::Escape,
        32 => Key::Space,
        127 => Key::Delete,
        1_073_741_898 => Key::Home,
        1_073_741_901 => Key::End,
        1_073_741_903 => Key::Right,
        1_073_741_904 => Key::Left,
        1_073_741_905 => Key::Down,
        1_073_741_906 => Key::Up,
        33..=126 => Key::char(char::from_u32(u32::try_from(symbol).ok()?)?),
        _ => return None,
    })
}

#[allow(clippy::cast_precision_loss)] // SDL's window coordinates fit exactly in a float
fn input(
    event: SdlEvent,
    modifiers: Modifiers,
    left_down: &mut bool,
    at: &mut (f32, f32),
) -> Option<Event> {
    let time = Time::default(); // SDL adapter provides event order but not the shared display clock
    Some(match event {
        SdlEvent::Text(text) => Event::Text(TextEvent::Commit(text.as_str().into()), time),
        SdlEvent::Key {
            down,
            symbol,
            repeat,
            ..
        } => Event::Key(KeyEvent {
            modifiers,
            repeat,
            ..KeyEvent::new(
                if down { KeyState::Down } else { KeyState::Up },
                key(symbol)?,
            )
        }),
        SdlEvent::Reveal => Event::Visibility(true),
        SdlEvent::Hide => Event::Visibility(false),
        SdlEvent::Focus(focused) => {
            if !focused {
                *left_down = false;
            }
            Event::Focus(focused)
        }
        SdlEvent::Motion(x, y) => {
            *at = (x as f32, y as f32);
            let mut p = Pointer::new(PointerKind::Moved, *at);
            p.button = if *left_down { Some(Button::Left) } else { None };
            p.modifiers = modifiers;
            Event::Pointer(p)
        }
        SdlEvent::Button {
            down,
            button: 1,
            clicks,
            at: (x, y),
        } => {
            *left_down = down;
            *at = (x as f32, y as f32);
            let mut p = Pointer::new(
                if down {
                    PointerKind::Down
                } else {
                    PointerKind::Up
                },
                *at,
            )
            .with_button(Button::Left);
            p.clicks = clicks;
            p.modifiers = modifiers;
            Event::Pointer(p)
        }
        SdlEvent::Wheel { delta, at: (x, y) } => Event::Scroll(
            Scroll::new(delta, ScrollUnit::Lines)
                .with_position((x as f32, y as f32))
                .with_modifiers(modifiers),
        ),
        _ => return None,
    })
}
