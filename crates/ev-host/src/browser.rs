//! Platform-neutral commands for a native, ephemeral browser pane.

/// Maximum number of live `WebKit` tabs per viewer window.
pub const MAX_BROWSER_TABS: usize = 8;

/// The initial address of a new private tab.
pub const BROWSER_BLANK_URL: &str = "about:blank";

/// Maximum UTF-8 payload for a static HTML snapshot.
pub const MAX_STATIC_HTML_BYTES: usize = 512 * 1024;

/// Whether the platform has a supported system `WebKit` implementation.
pub fn native_browser_available() -> bool {
    #[cfg(target_os = "macos")]
    {
        crate::mac::native_browser_available()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Names one browser within a window. A closed identity must not be reused.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct BrowserId(pub u64);

/// Window-space geometry of one visible part of a browser viewport.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BrowserPlacement {
    /// The single application shortcut allowed to leave a static preview.
    pub return_to_source: Option<BrowserPreviewKey>,
    pub id: BrowserId,
    /// The full page viewport. Clipping does not change this size.
    pub rect: crate::Rect,
    /// App chrome's effective clipping bounds.
    pub clip: crate::Rect,
}

/// A configured application shortcut for a static HTML view.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BrowserPreviewKey {
    /// Named key, or a character with identical base and typed values.
    pub key: crate::Key,
    pub modifiers: crate::Modifiers,
    /// Layout-independent fallback for printable ANSI keys.
    pub physical: Option<u16>,
}

/// Commands directed at one browser, independent of its current placement.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BrowserCommand {
    /// Open a fresh tab at a blank or HTTP(S) address.
    Open { url: String },
    /// Open a script-free, self-contained snapshot. It cannot navigate or
    /// reload, and an id that is open already is refused.
    OpenStaticHtml { html: String },
    /// Close the view and release its ephemeral store.
    Close,
    /// Move native keyboard focus into the visible page from its tab order.
    Focus(BrowserFocusDirection),
    /// Move native keyboard focus from the browser to the host chrome.
    FocusChrome,
    /// Navigate a private tab to an explicit HTTP or HTTPS address.
    Navigate { url: String },
    /// Go to the previous page under human control.
    Back,
    /// Go to the next page under human control.
    Forward,
    /// Reload under human control.
    Reload,
}

/// Why a command could not be dispatched.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrowserError {
    Unsupported,
    InvalidId,
    OriginDenied,
    Limit,
    Missing,
    Hidden,
    OpenFailed,
    Loading,
    Denied,
    InvalidInput,
}

/// A browser event, delivered even when the view is hidden.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BrowserEvent {
    pub id: BrowserId,
    pub kind: BrowserEventKind,
}

/// Changes from the native browser.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BrowserEventKind {
    Ready,
    Failed,
    ContentTerminated,
    /// A private browser action blocked by the native host.
    Notice(BrowserNotice),
    /// Browser toolbar state kept in the viewer.
    Navigation(BrowserNavigation),
    /// The user clicked this browser's native page.
    Focused,
    /// Native Tab traversal returned from this page to the host chrome.
    FocusReturned(BrowserFocusDirection),
    /// A toolbar shortcut pressed while the browser had native focus.
    Shortcut(BrowserShortcut),
    /// The visible static page received its bound Return to Source shortcut.
    ReturnToSource(BrowserPreviewKey),
}

/// The direction of keyboard traversal across the browser boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrowserFocusDirection {
    Forward,
    Backward,
}

/// User-facing reasons for blocking an action in a private browser tab.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrowserNotice {
    NewWindow,
    Download,
    FilePicker,
}

/// Browser toolbar commands that belong to the viewer's chrome.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrowserShortcut {
    Address,
    Back,
    Forward,
    Reload,
}

/// The location and history controls of a browser tab.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BrowserNavigation {
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
}
