use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use ev_draw::linux_egl::{GraphicsWorker, SdlCursor, SdlSize, WindowAction};
use ev_host::{
    Appearance, ClipboardImage, Cursor, Host, Menu, TextInput, Time, Waker, Window, WindowId,
    WindowOptions,
};

pub(super) const WINDOW: WindowId = WindowId(1);
pub(super) type Graphics = Rc<RefCell<GraphicsWorker>>;

pub(super) struct Desktop {
    pub window: NativeWindow,
    pub quit: bool,
    pub timers: Vec<(Time, u64)>,
    pub shortcuts: Vec<(ev_host::Shortcut, u32)>,
    pub started: Instant,
    pub waker: Waker,
}

impl Host for Desktop {
    fn open_window(&mut self, _: WindowOptions) -> WindowId {
        WINDOW
    }
    fn close_window(&mut self, _: WindowId) {
        self.quit = true;
    }
    fn window(&mut self, window: WindowId) -> Option<&mut dyn Window> {
        (window == WINDOW && !self.quit).then_some(&mut self.window)
    }
    fn waker(&self) -> Waker {
        self.waker.clone()
    }
    fn now(&self) -> Time {
        Time::default() + self.started.elapsed()
    }
    fn set_timer(&mut self, at: Time, token: u64) {
        self.cancel_timer(token);
        self.timers.push((at, token));
    }
    fn cancel_timer(&mut self, token: u64) {
        self.timers.retain(|&(_, id)| id != token);
    }
    fn clipboard_text(&mut self) -> Option<String> {
        // X11 selection transfers complete asynchronously through Paste.
        None
    }
    fn set_clipboard_text(&mut self, text: &str) {
        if let Err(error) = self.window.graphics.borrow().publish_copy(text) {
            eprintln!("ev-ui: could not copy text: {error}");
        }
    }
    fn clipboard_image(&mut self) -> Option<ClipboardImage> {
        None
    }
    fn set_menus(&mut self, menus: &[Menu]) {
        self.shortcuts.clear();
        for item in menus.iter().flat_map(|menu| &menu.items) {
            if let ev_host::MenuItem::Item {
                command,
                shortcut: Some(key),
                ..
            } = item
            {
                self.shortcuts.push((*key, *command));
            }
        }
    }

    fn open_url(&mut self, url: &str) {
        let Some(mut opener) = url_command(url) else {
            return;
        };
        // Desktop handlers can wait for the application to exit.
        if let Err(error) = std::thread::Builder::new()
            .name("ev-open".into())
            .spawn(move || match opener.status() {
                Ok(status) if status.success() => {}
                Ok(status) => eprintln!("ev-ui: xdg-open exited with {status}"),
                Err(error) => eprintln!("ev-ui: could not run xdg-open: {error}"),
            })
        {
            eprintln!("ev-ui: could not start URL opener: {error}");
        }
    }
    fn activate(&mut self) {
        self.window.action(WindowAction::Activate);
    }
    fn appearance(&self) -> Appearance {
        Appearance::Dark
    }
    fn quit(&mut self) {
        self.quit = true;
    }
}

// Only hand web and email URLs to the desktop. xdg-open also accepts
// file names and options, which this API should never interpret.
fn url_command(url: &str) -> Option<std::process::Command> {
    let (scheme, rest) = url.split_once(':')?;
    if rest.is_empty() || url.chars().any(char::is_control) {
        return None;
    }
    if !scheme.eq_ignore_ascii_case("mailto")
        && !((scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
            && rest.starts_with("//")
            && rest.len() > 2)
    {
        return None;
    }
    let mut command = std::process::Command::new("xdg-open");
    command.arg(url).stdin(std::process::Stdio::null());
    Some(command)
}

/// a worker retry can join a window request in either order. only
/// the latter can bring new work that renews the upload allowance.
#[derive(Default)]
pub(super) struct FrameRequests {
    pub worker: bool,
    window: u8,
}

impl FrameRequests {
    pub fn request(&mut self) {
        self.window = self.window.saturating_add(1);
    }

    pub fn pending(&self) -> bool {
        self.worker || self.window != 0
    }

    pub fn take_owner_request(&mut self, driver_requested: bool) -> bool {
        // a driver continuation accounts for one request. the window
        // owner can also ask directly, without a driver cause.
        std::mem::take(self).window > u8::from(driver_requested)
    }
}

pub(super) struct NativeWindow {
    pub graphics: Graphics,
    pub size: (f32, f32),
    pub scale: f32,
    pub visible: bool,
    pub focused: bool,
    pub frames: FrameRequests,
    pub interval_ns: u64,
}

pub(super) struct Resize {
    pub valid: bool,
    pub geometry_changed: bool,
    pub drawable_changed: bool,
}

impl NativeWindow {
    fn action(&self, action: WindowAction) {
        if let Err(error) = self.graphics.borrow().window_action(action) {
            eprintln!("ev-ui: {error}");
        }
    }

    #[allow(clippy::cast_precision_loss)] // SDL window pixels are small.
    pub(super) fn resized(&mut self, size: SdlSize) -> Result<Resize, String> {
        let (w, h) = size.logical;
        let (pw, ph) = size.pixels;
        let valid = w > 0 && h > 0 && pw > 0 && ph > 0;
        let previous = (self.size, self.scale);
        let drawable_changed = self
            .graphics
            .borrow_mut()
            .native_configure((valid && self.visible).then_some(size.pixels))?;
        let (max_w, max_h) = self.graphics.borrow().max_drawable();
        if drawable_changed && self.visible && (pw > max_w || ph > max_h) {
            eprintln!(
                "ev-ui: the window is {pw}x{ph} pixels. drawing stops until it is at most \
                 {max_w}x{max_h}"
            );
        }
        if valid {
            self.size = (w as f32, h as f32);
            self.scale = pw as f32 / w as f32;
        }
        Ok(Resize {
            valid,
            geometry_changed: previous != (self.size, self.scale),
            drawable_changed,
        })
    }
}

impl Window for NativeWindow {
    fn size(&self) -> (f32, f32) {
        self.size
    }
    fn scale(&self) -> f32 {
        self.scale
    }
    fn set_title(&mut self, title: &str) {
        self.graphics.borrow().set_title(title);
    }
    fn set_size(&mut self, width: f32, height: f32) {
        if let Some(size) = super::pixel_size((width, height)) {
            self.graphics.borrow().set_window_size(size);
        }
    }
    fn request_frame(&mut self) {
        self.frames.request();
    }
    fn set_display_sync(&mut self, _: bool) {}
    fn set_frame_lead(&mut self, _: Option<Duration>) {}
    fn set_cursor(&mut self, cursor: Cursor) {
        let cursor = match cursor {
            Cursor::Arrow => SdlCursor::Arrow,
            Cursor::IBeam => SdlCursor::IBeam,
            Cursor::Crosshair => SdlCursor::Crosshair,
            Cursor::PointingHand | Cursor::OpenHand | Cursor::ClosedHand => SdlCursor::Hand,
            Cursor::ResizeHorizontal => SdlCursor::ResizeHorizontal,
            Cursor::ResizeVertical => SdlCursor::ResizeVertical,
            Cursor::Hidden => SdlCursor::Hidden,
        };
        self.graphics.borrow().set_cursor(cursor);
    }
    #[allow(clippy::cast_possible_truncation)] // round logical coordinates to SDL pixels
    fn set_text_input(&mut self, input: Option<TextInput>) {
        // keep SDL text enabled for dead keys and shortcuts outside fields.
        if let Some(input) = input {
            let r = input.rect;
            self.graphics.borrow().set_text_rect([
                r.x.round() as i32,
                r.y.round() as i32,
                r.width.ceil().max(1.0) as i32,
                r.height.ceil().max(1.0) as i32,
            ]);
        } else {
            self.end_composition();
        }
    }
    fn end_composition(&mut self) {
        self.graphics.borrow().end_composition();
    }
    fn set_secure_input(&mut self, _: bool) {}
    fn is_focused(&self) -> bool {
        self.focused
    }
    fn is_visible(&self) -> bool {
        self.visible
    }
    fn hide(&mut self) {
        self.action(WindowAction::Hide);
    }
    fn minimize(&mut self) {
        self.action(WindowAction::Minimize);
    }
    fn toggle_fullscreen(&mut self) {
        self.action(WindowAction::ToggleFullscreen);
    }
    fn start_drag(&mut self) {}
    fn titlebar_double_click(&mut self) {
        self.action(WindowAction::ToggleMaximize);
    }
    fn set_traffic_lights(&mut self, _: (f32, f32)) {}
    fn set_appearance(&mut self, _: Appearance) {}
    fn as_any(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

#[test]
fn urls_are_single_arguments_and_never_local_paths_or_options() {
    for url in ["https://example.org/a?b=1&c=2", "mailto:test@example.org"] {
        assert_eq!(
            url_command(url).unwrap().get_args().collect::<Vec<_>>(),
            [url]
        );
    }
    for url in [
        "--version",
        "/tmp/file",
        "file:///tmp/file",
        "http:",
        "https://foo\n",
    ] {
        assert!(url_command(url).is_none());
    }
}
