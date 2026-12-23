//! What a screen reader can know of a window: a small snapshot of the
//! elements of the active page, which the application publishes when
//! their meaning or focus changes and the host exposes to the platform's
//! accessibility API (on macOS, `NSAccessibility` elements under the
//! content view). The host builds its elements from a snapshot once, when
//! it arrives, never on an idle frame.
//!
//! Elements are named by a `key` the application chooses and keeps for as
//! long as the thing it names lives (a pill's id, not its text offset), so
//! focus and actions survive edits around it. An action the reader takes
//! comes back as [`crate::Event::Semantic`] with that key.

use crate::types::Rect;

/// What an element is, for the reader's role announcement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SemanticRole {
    /// An editable text: its value is the text.
    TextArea,
    /// Read-only content with no actions, including an empty text value.
    StaticText,
    /// A list of the elements whose `parent` is this one.
    List,
    /// One entry of a list.
    Item,
    /// A button: pressing it acts.
    Button,
}

/// What a reader can ask an element to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SemanticAction {
    /// Press it: a button's action, or an item's default one.
    Press,
    /// Move the keyboard to it.
    Focus,
    /// Open its editor.
    Edit,
    /// Take it out, as its editor's Remove does.
    Remove,
    /// Keep its words as plain text instead of a reference.
    KeepAsText,
}

/// One element of a [`Semantics`] snapshot.
#[derive(Clone, Debug, PartialEq)]
pub struct SemanticNode {
    /// unique within the window and stable for the life of what it names.
    /// the host retires the old element when it publishes a removal, a
    /// clear or a role change. use a fresh key for a different control if
    /// the intervening snapshot might be skipped or superseded.
    pub key: u64,
    pub role: SemanticRole,
    /// The index of the parent in [`Semantics::nodes`]; `None` for an
    /// element right under the window's content.
    pub parent: Option<usize>,
    /// What the element is called.
    pub label: String,
    /// Its value: a text's words, an item's state.
    pub value: String,
    /// Where it is, in logical pixels of the window from its top-left.
    pub rect: Rect,
    /// The named actions it offers beside [`SemanticAction::Press`] (which
    /// a button and an item always take) and [`SemanticAction::Focus`].
    pub actions: Vec<SemanticAction>,
    /// The keyboard is on it.
    pub focused: bool,
    /// a disabled node remains readable but accepts no actions, including
    /// focus and named operations.
    pub enabled: bool,
}

/// The elements of the active page, parents before their children.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Semantics {
    pub nodes: Vec<SemanticNode>,
    /// Said once when this snapshot arrives, if not empty: a source just
    /// attached, or why Start refused.
    pub announcement: String,
}
