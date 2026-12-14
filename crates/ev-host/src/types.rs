//! Plain data the handler and the host exchange: time, ids, window
//! options, cursors, menus, commands, and the text input description.
//! Coordinates are logical pixels measured from the top-left corner.

use std::ops::{Add, Sub};
use std::sync::Arc;
use std::time::Duration;

use crate::keys::Modifiers;

/// Where the bytes of a clipboard image are held until someone asks for
/// them: the host keeps the OS's own data object, so the copy happens on
/// the thread that asks, not on the UI thread that found the image.
pub trait ImageSource: Send + Sync {
    /// How many bytes [`ImageSource::to_vec`] would copy, known without
    /// copying them.
    fn size(&self) -> usize;
    /// Copies the encoded bytes out.
    fn to_vec(&self) -> Vec<u8>;
}

struct Held(Vec<u8>);

impl ImageSource for Held {
    fn size(&self) -> usize {
        self.0.len()
    }

    fn to_vec(&self) -> Vec<u8> {
        self.0.clone()
    }
}

/// An image the clipboard holds, encoded (PNG, or TIFF when the source
/// offered no PNG). Cheap to clone and to send to a worker; the bytes are
/// copied by [`ClipboardImage::to_vec`].
#[derive(Clone)]
pub struct ClipboardImage(Arc<dyn ImageSource>);

impl ClipboardImage {
    /// An image held by `source`.
    pub fn new(source: impl ImageSource + 'static) -> Self {
        Self(Arc::new(source))
    }

    /// An image whose bytes are already in memory.
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self::new(Held(bytes))
    }

    /// How many bytes [`ClipboardImage::to_vec`] copies.
    pub fn len(&self) -> usize {
        self.0.size()
    }

    /// Whether there are no bytes.
    pub fn is_empty(&self) -> bool {
        self.0.size() == 0
    }

    /// Copies the encoded bytes out.
    pub fn to_vec(&self) -> Vec<u8> {
        self.0.to_vec()
    }
}

impl std::fmt::Debug for ClipboardImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClipboardImage")
    }
}

/// The same held image, not equal bytes.
impl PartialEq for ClipboardImage {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::addr_eq(Arc::as_ptr(&self.0), Arc::as_ptr(&other.0))
    }
}

impl Eq for ClipboardImage {}

/// Monotonic time in nanoseconds. A newtype so that the scripted host can
/// fake it and so that it never mixes with wall-clock time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Time(u64);

impl Time {
    /// Time `nanos` nanoseconds after the host's epoch.
    pub const fn from_nanos(nanos: u64) -> Self {
        Self(nanos)
    }

    /// Nanoseconds since the host's epoch.
    pub const fn as_nanos(self) -> u64 {
        self.0
    }

    /// The span from `earlier` to `self`, zero if `earlier` is later.
    pub fn since(self, earlier: Time) -> Duration {
        Duration::from_nanos(self.0.saturating_sub(earlier.0))
    }
}

impl Add<Duration> for Time {
    type Output = Time;

    fn add(self, span: Duration) -> Time {
        let nanos = u64::try_from(span.as_nanos()).unwrap_or(u64::MAX);
        Time(self.0.saturating_add(nanos))
    }
}

impl Sub<Time> for Time {
    type Output = Duration;

    fn sub(self, earlier: Time) -> Duration {
        self.since(earlier)
    }
}

/// Names one window for as long as it is open. Ids are never reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WindowId(pub u64);

/// A rectangle in logical pixels, origin at the window's top-left.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    /// Distance from the left edge.
    pub x: f32,
    /// Distance from the top edge.
    pub y: f32,
    /// Extent along x.
    pub width: f32,
    /// Extent along y.
    pub height: f32,
}

/// How a new window looks and behaves.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowOptions {
    /// Title bar text.
    pub title: String,
    /// Content size in logical pixels.
    pub size: (f32, f32),
    /// Smallest content size the user can resize to.
    pub min_size: (f32, f32),
    /// Whether the user can resize the window.
    pub resizable: bool,
    /// Content extends under a transparent title bar, for a custom one.
    pub transparent_titlebar: bool,
    /// How long before the next refresh a clock frame is delivered. `None`
    /// (the default) delivers it as soon as the display link fires, about
    /// one refresh early. With `Some(lead)` the host waits until `target -
    /// lead`, so input that arrives later still makes the frame, and a
    /// frame that takes longer than `lead` misses its refresh. Measure
    /// both presentation gaps and input latency before shortening it.
    /// Overdue input can use the full refresh to catch up.
    /// `Window::set_frame_lead` changes it while the window lives.
    pub frame_lead: Option<Duration>,
    /// How many drawables the window's layer can hold, 2 (the default) or
    /// 3. Other values are clamped. A third drawable lets frames queue
    /// one refresh deeper, which can increase input-to-present latency.
    pub drawable_count: u8,
}

impl Default for WindowOptions {
    fn default() -> Self {
        Self {
            title: String::new(),
            size: (800.0, 600.0),
            min_size: (200.0, 120.0),
            resizable: true,
            transparent_titlebar: false,
            frame_lead: None,
            drawable_count: 2,
        }
    }
}

/// The system appearance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Appearance {
    /// Light interface.
    Light,
    /// Dark interface.
    Dark,
}

/// The pointer's shape over a window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Cursor {
    /// The standard arrow.
    #[default]
    Arrow,
    /// Text insertion.
    IBeam,
    /// Drawing or selecting a point.
    Crosshair,
    /// A link.
    PointingHand,
    /// Resize left and right.
    ResizeHorizontal,
    /// Resize up and down.
    ResizeVertical,
    /// Something that can be grabbed.
    OpenHand,
    /// Something being dragged.
    ClosedHand,
    /// No cursor.
    Hidden,
}

/// What an input method needs between frames: where the caret is, so it
/// can place its candidate window, and the text around it, so it can
/// answer substring queries. Offsets count UTF-16 code units from the
/// start of `text`, because that is what `AppKit` asks in.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextInput {
    /// The caret or selection, in window coordinates.
    pub rect: Rect,
    /// The text around the selection.
    pub text: String,
    /// The selection in `text` as `(anchor, head)`, in UTF-16 code units.
    /// The head is the end that moves when the user extends the selection,
    /// so it may be before the anchor (a backwards selection). Equal
    /// values mean a bare caret. The host orders and clamps the pair to
    /// the text before it answers `AppKit`, so any pair is safe.
    pub selection: (usize, usize),
}

/// A key equivalent for a menu item: the lowercase character and the
/// modifiers, for example Cmd-Shift-N.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shortcut {
    /// The key's character without modifiers.
    pub key: char,
    /// Modifiers that must be down.
    pub modifiers: Modifiers,
}

/// The key of the application menu's Quit, which the host owns: it asks
/// the handler to quit (`Command::QuitRequested`) before any window or
/// handler menu sees it.
pub(crate) const QUIT: Shortcut = Shortcut {
    key: 'q',
    modifiers: Modifiers::META,
};

/// One entry of a menu.
#[derive(Clone, Debug, PartialEq)]
pub enum MenuItem {
    /// A command: choosing it delivers `Command::Menu(command)`.
    Item {
        /// Label.
        title: String,
        /// The id the handler receives.
        command: u32,
        /// A key equivalent, if any. A claimed key never reaches the
        /// window as a `Key` event.
        shortcut: Option<Shortcut>,
    },
    /// A divider line.
    Separator,
}

/// A top-level menu in the menu bar.
#[derive(Clone, Debug, PartialEq)]
pub struct Menu {
    /// The title in the menu bar.
    pub title: String,
    /// Entries, top to bottom.
    pub items: Vec<MenuItem>,
}

/// A request that belongs to no window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// A menu item was chosen.
    Menu(u32),
    /// A timer from `Host::set_timer` fired.
    Timer(u64),
    /// The user reactivated the app with no window open.
    Reopen,
    /// The system asks to open these URLs.
    OpenUrls(Vec<String>),
    /// The user or the system asked to quit. Call `Host::quit` to agree.
    QuitRequested,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_arithmetic_saturates() {
        let t = Time::from_nanos(10);
        assert_eq!((t + Duration::from_nanos(5)).as_nanos(), 15);
        assert_eq!(t - Time::from_nanos(4), Duration::from_nanos(6));
        assert_eq!(t - Time::from_nanos(40), Duration::ZERO);
        assert_eq!(
            Time::from_nanos(u64::MAX) + Duration::from_secs(1),
            Time::from_nanos(u64::MAX)
        );
    }

    #[test]
    fn defaults_are_usable() {
        let o = WindowOptions::default();
        assert!(o.resizable && !o.transparent_titlebar);
        assert_eq!(o.frame_lead, None);
        assert_eq!(o.drawable_count, 2);
        assert_eq!(Cursor::default(), Cursor::Arrow);
    }
}
