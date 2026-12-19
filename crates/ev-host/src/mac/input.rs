//! Keys and text input.
//!
//! Contract: with no `TextInput` set, a key goes straight to the handler
//! as a `Key` event that carries the text it types. With one set, a
//! key down first goes through the input method (`interpretKeyEvents:`),
//! so that dead keys, the accent menu and CJK composition work:
//!
//! - if the input method took the key (it inserted or marked text, or a
//!   composition was already open), the handler gets only `Text` events,
//!   and no key up either;
//! - otherwise (arrows, Enter, Ctrl combinations) the handler gets a `Key`
//!   event with no text.
//!
//! - a key that both inserted text and issued a command in the same call
//!   (a Korean syllable committed, then `moveLeft:`) also gets its `Key`
//!   event, after the `Text`.
//!
//! A command-key combination skips the input method: a menu item may
//! claim it, else the handler sees it as a `Key` event. `AppKit` never
//! sends the matching key up to the view, so a local event monitor
//! (`install_key_up_monitor`) sees every key up first. A bit per key code
//! (`WindowShared::held`) records which downs the handler saw, so each
//! down gets exactly one up and an up without a down is dropped, whichever
//! path it takes.

use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AllocAnyThread, DefinedClass, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSEvent, NSEventMask, NSEventModifierFlags, NSEventType};
use objc2_foundation::{
    NSArray, NSAttributedString, NSNotFound, NSPoint, NSRange, NSRangePointer, NSRect, NSSize,
    NSString,
};

use super::app::{self, Queued};
use super::guard::{guard, try_appkit};
use super::host::{media_time, now};
use super::view::EvView;
use super::window::WindowShared;
use crate::{Event, Key, KeyEvent, KeyState, Modifiers, TextEvent, TextInput, Time};

/// Composition in progress: the marked text and where it sits.
pub(super) struct Marked {
    text: String,
    /// both ranges count UTF-16 units in the current input window.
    /// for masked fields the displayed length can differ from `text`.
    pub(super) range: (usize, usize),
    selection: (usize, usize),
    /// the field has not published this mark in its surrounding text yet.
    provisional: bool,
}

impl Marked {
    fn sync(&mut self, input: &TextInput, mark: (usize, usize)) {
        let len = utf16_len(&input.text);
        self.range = normalize_selection(mark, len);
        self.selection = normalize_selection(input.selection, len);
        self.provisional = false;
    }
}

/// callbacks can reach the view while the handler is still building a
/// frame. restore the last delivered mark and tell the input method if
/// the provisional one must go.
fn retire_pending(shared: &WindowShared, keep_mark: bool) -> bool {
    if !keep_mark {
        shared.composition_ended.set(false);
    }
    let mut marked = shared.marked.borrow_mut();
    let provisional = marked.is_some();
    app::retire_text(shared.id, &mut marked, keep_mark);
    provisional && marked.is_none()
}

/// replace provisional coordinates before `AppKit` can query the new window.
pub(super) fn update_field(
    view: &EvView,
    shared: &WindowShared,
    input: TextInput,
    mark: Option<(usize, usize)>,
) {
    let mut discard = retire_pending(shared, mark.is_some());
    if let Some(range) = mark {
        if let Some(marked) = shared.marked.borrow_mut().as_mut() {
            marked.sync(&input, range);
        }
    } else {
        discard |= shared.marked.borrow_mut().take().is_some();
    }
    publish(view, shared, Some(input), discard);
}

/// Turns the input method on or off and keeps it in step with the caret.
pub(super) fn update(view: &EvView, shared: &WindowShared, input: Option<TextInput>) {
    let mut discard = retire_pending(shared, input.is_some());
    if input.is_none() {
        discard |= shared.marked.borrow_mut().take().is_some();
    }
    publish(view, shared, input, discard);
}

fn publish(view: &EvView, shared: &WindowShared, input: Option<TextInput>, discard: bool) {
    let on = input.is_some();
    *shared.input.borrow_mut() = input;
    let Some(context) = view.inputContext() else {
        return;
    };
    if discard {
        try_appkit("discardMarkedText", || context.discardMarkedText());
    }
    if on {
        // the candidate window follows the caret: tell AppKit it moved.
        try_appkit("invalidateCharacterCoordinates", || {
            context.invalidateCharacterCoordinates();
        });
    }
}

/// Drops the marked text and the input method's copy of it, with no
/// event, whether or not the input method stays on.
pub(super) fn end_composition(view: &EvView, shared: &WindowShared) {
    let pending = retire_pending(shared, false);
    let marked = shared.marked.borrow_mut().take().is_some();
    if (pending || marked)
        && let Some(context) = view.inputContext()
    {
        try_appkit("discardMarkedText", || context.discardMarkedText());
    }
}

/// `AppKit` modifier flags as the handler's.
pub(super) fn modifiers(flags: NSEventModifierFlags) -> Modifiers {
    let mut out = Modifiers::NONE;
    for (theirs, ours) in [
        (NSEventModifierFlags::Shift, Modifiers::SHIFT),
        (NSEventModifierFlags::Control, Modifiers::CTRL),
        (NSEventModifierFlags::Option, Modifiers::ALT),
        (NSEventModifierFlags::Command, Modifiers::META),
    ] {
        if flags.contains(theirs) {
            out |= ours;
        }
    }
    out
}

/// A key by its virtual key code, for the keys that have a name that does
/// not depend on the layout.
pub(super) fn key_from_code(code: u16) -> Option<Key> {
    Some(match code {
        36 | 76 => Key::Enter,
        48 => Key::Tab,
        49 => Key::Space,
        51 => Key::Backspace,
        53 => Key::Escape,
        117 => Key::Delete,
        115 => Key::Home,
        119 => Key::End,
        116 => Key::PageUp,
        121 => Key::PageDown,
        123 => Key::Left,
        124 => Key::Right,
        125 => Key::Down,
        126 => Key::Up,
        122 => Key::F(1),
        120 => Key::F(2),
        99 => Key::F(3),
        118 => Key::F(4),
        96 => Key::F(5),
        97 => Key::F(6),
        98 => Key::F(7),
        100 => Key::F(8),
        101 => Key::F(9),
        109 => Key::F(10),
        103 => Key::F(11),
        111 => Key::F(12),
        55 | 54 => Key::Meta,
        56 | 60 => Key::Shift,
        58 | 61 => Key::Alt,
        59 | 62 => Key::Control,
        57 => Key::CapsLock,
        _ => return None,
    })
}

/// The modifier a modifier key code stands for.
fn modifier_of(key: Key) -> Modifiers {
    match key {
        Key::Meta => Modifiers::META,
        Key::Shift => Modifiers::SHIFT,
        Key::Alt => Modifiers::ALT,
        Key::Control => Modifiers::CTRL,
        _ => Modifiers::NONE,
    }
}

fn first_char(text: &NSString) -> Option<char> {
    text.to_string().chars().next()
}

/// The key of a key event: named by code, else a character key.
pub(super) fn key_of(event: &NSEvent) -> Key {
    let code = event.keyCode();
    if let Some(key) = key_from_code(code) {
        return key;
    }
    // `characters` and `charactersByApplyingModifiers` raise
    // NSInternalInconsistencyException on any event that is not a key
    // down or up: a flags-changed event for a key with no fixed name
    // (fn, a vendor key, a scripted modifier) reached them and ended the
    // process.
    if !matches!(event.r#type(), NSEventType::KeyDown | NSEventType::KeyUp) {
        return Key::Other(code);
    }
    let base = event
        .charactersByApplyingModifiers(NSEventModifierFlags::empty())
        .and_then(|s| first_char(&s));
    let typed = event.characters().and_then(|s| first_char(&s));
    match (base, typed) {
        (Some(base), Some(typed)) => Key::Char { base, typed },
        (Some(c), None) | (None, Some(c)) => Key::char(c),
        (None, None) => Key::Other(code),
    }
}

/// The text a key press types, if it types any: no control characters, no
/// function-key placeholders from the private use area.
fn typed_text(event: &NSEvent) -> Option<String> {
    let text = event.characters()?.to_string();
    let plain = |c: char| !c.is_control() && !('\u{f700}'..='\u{f8ff}').contains(&c);
    (!text.is_empty() && text.chars().all(plain)).then_some(text)
}

/// The OS timestamp of an event, in the host's timebase.
pub(super) fn stamp(event: &NSEvent) -> Time {
    media_time(event.timestamp())
}

fn post_key(shared: &WindowShared, event: &NSEvent, state: KeyState, with_text: bool) {
    let modifiers = modifiers(event.modifierFlags());
    let command = modifiers.meta() || modifiers.ctrl();
    let text = (with_text && state == KeyState::Down && !command)
        .then(|| typed_text(event))
        .flatten();
    let code = event.keyCode();
    if state == KeyState::Down {
        set_held(shared, code, true);
    }
    shared.post(Event::Key(KeyEvent {
        state,
        key: key_of(event),
        code,
        modifiers,
        repeat: event.isARepeat(),
        text,
        time: stamp(event),
    }));
}

/// Whether a key down also needs a `Key` event after the input method ran:
/// not when the method took the key (inserted or marked text, or a
/// composition was open) unless it also issued a command.
fn posts_key(touched: bool, was_composing: bool, commanded: bool) -> bool {
    commanded || !(touched || was_composing)
}

/// `keyDown:`. See the module contract for the two paths.
pub(super) fn key_down(view: &EvView, event: &NSEvent) {
    let shared = view.ivars();
    if shared.input.borrow().is_none() {
        post_key(shared, event, KeyState::Down, true);
        return;
    }
    let was_composing = shared.marked.borrow().is_some();
    shared.touched.set(false);
    shared.commanded.set(false);
    shared.event_time.set(Some(stamp(event)));
    // an exception in the input method leaves the key unhandled by it:
    // the handler then sees the key as a `Key` event, not nothing.
    let events = NSArray::from_slice(&[event]);
    try_appkit("interpretKeyEvents", || view.interpretKeyEvents(&events));
    shared.event_time.set(None);
    let touched = shared.touched.replace(false);
    let commanded = shared.commanded.replace(false);
    if posts_key(touched, was_composing, commanded) {
        post_key(shared, event, KeyState::Down, false);
    }
}

/// `doCommandBySelector:`: the input method turned the key into a command.
pub(super) fn command_issued(shared: &WindowShared) {
    shared.commanded.set(true);
}

/// Marks or clears a key code as down for the handler, returning whether
/// it was. Codes above 127 do not exist on Apple keyboards; they are never
/// marked, so their ups are dropped.
fn set_held(shared: &WindowShared, code: u16, down: bool) -> bool {
    let Some(bit) = 1_u128.checked_shl(u32::from(code)) else {
        return false;
    };
    let before = shared.held.get();
    shared
        .held
        .set(if down { before | bit } else { before & !bit });
    before & bit != 0
}

/// Forgets every held key, for when the window stops receiving keys: the
/// ups go elsewhere, and the handler resets on `Focus(false)`.
pub(super) fn release_all(shared: &WindowShared) {
    shared.held.set(0);
}

/// `keyUp:` and the key-up monitor. Posts the up only for a down that the
/// handler saw, once.
pub(super) fn key_up(shared: &WindowShared, event: &NSEvent) {
    if set_held(shared, event.keyCode(), false) {
        post_key(shared, event, KeyState::Up, false);
    }
}

/// Installs the local monitor that routes every key up of an `EvView`
/// window through `key_up`, including the ones `AppKit` swallows while the
/// command key is down. The caller keeps the returned token alive.
pub(super) fn install_key_up_monitor() -> Option<Retained<AnyObject>> {
    let handler = RcBlock::new(|event: NonNull<NSEvent>| -> *mut NSEvent {
        guard(|| {
            // SAFETY: AppKit passes a valid event that outlives the call.
            let ns_event = unsafe { event.as_ref() };
            let view = MainThreadMarker::new()
                .and_then(|mtm| ns_event.window(mtm))
                .as_deref()
                .and_then(super::window::view_for_window);
            if let Some(view) = view {
                key_up(view.ivars(), ns_event);
            }
            // the event goes on to the window unchanged.
            event.as_ptr()
        })
    });
    // SAFETY: the block returns its argument, a valid event pointer.
    unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyUp, &handler) }
}

/// `flagsChanged:`: a modifier key alone went down or up.
pub(super) fn flags_changed(shared: &WindowShared, event: &NSEvent) {
    let now = modifiers(event.modifierFlags());
    let before = shared.modifiers.replace(now);
    let mut key = key_of(event);
    if matches!(key, Key::Other(_)) {
        // a key code that names no modifier: scripted input (System Events
        // sends 0 for every modifier) or a key with no fixed name (fn).
        // The flags that changed say which modifier it was.
        let changed = [Key::Shift, Key::Control, Key::Alt, Key::Meta]
            .into_iter()
            .find(|&k| now.contains(modifier_of(k)) != before.contains(modifier_of(k)));
        if let Some(changed) = changed {
            key = changed;
        }
    }
    let flag = modifier_of(key);
    let function = event
        .modifierFlags()
        .contains(NSEventModifierFlags::Function);
    // caps lock has no flag of ours: it reports each press as a down.
    let state = if matches!(key, Key::Other(_)) {
        // fn and vendor keys: only the function flag tells down from up.
        if function {
            KeyState::Down
        } else {
            KeyState::Up
        }
    } else if flag.is_empty() || (now.contains(flag) && !before.contains(flag)) {
        KeyState::Down
    } else {
        KeyState::Up
    };
    shared.post(Event::Key(KeyEvent {
        state,
        key,
        code: event.keyCode(),
        modifiers: now,
        repeat: false,
        text: None,
        time: stamp(event),
    }));
}

/// `performKeyEquivalent:`. Takes command-key combinations only: a menu
/// item that claims the key wins, else the handler gets a `Key` event.
pub(super) fn key_equivalent(view: &EvView, event: &NSEvent) -> bool {
    if !modifiers(event.modifierFlags()).meta() {
        return false;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let claimed = NSApplication::sharedApplication(mtm)
        .mainMenu()
        .is_some_and(|menu| menu.performKeyEquivalent(event));
    if !claimed {
        post_key(view.ivars(), event, KeyState::Down, false);
    }
    true
}

/// The Rust string inside the `NSString` or `NSAttributedString` that
/// the input method passes as `id`.
pub(super) fn string_of(object: &AnyObject) -> String {
    if let Some(attributed) = object.downcast_ref::<NSAttributedString>() {
        attributed.string().to_string()
    } else if let Some(plain) = object.downcast_ref::<NSString>() {
        plain.to_string()
    } else {
        String::new()
    }
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The part of `text` between two UTF-16 offsets, clamped to the text.
fn utf16_slice(text: &str, start: usize, end: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    let end = end.min(units.len());
    let start = start.min(end);
    String::from_utf16_lossy(&units[start..end])
}

fn range_is_set(range: NSRange) -> bool {
    range.location != NSNotFound.cast_unsigned()
}

fn not_found() -> NSRange {
    NSRange::new(NSNotFound.cast_unsigned(), 0)
}

/// When to stamp a text event: the key press being interpreted, or now
/// for text that comes from elsewhere, such as the accent menu.
fn text_time(shared: &WindowShared) -> Time {
    shared.event_time.get().unwrap_or_else(now)
}

fn post_text(shared: &WindowShared, event: TextEvent, previous: Option<Marked>) {
    let time = text_time(shared);
    if previous.is_some() || matches!(event, TextEvent::Compose { .. }) {
        app::post(Queued::Mark(shared.id, event, time, previous));
    } else {
        shared.post(Event::Text(event, time));
    }
}

/// `insertText` has no selected range. `setMarkedText` supplies one,
/// possibly `NSNotFound`. both name replacements in the same coordinates.
pub(super) fn text_edit(
    view: &EvView,
    text: String,
    selected: Option<NSRange>,
    replacement: NSRange,
) {
    let shared = view.ivars();
    shared.touched.set(true);
    if text.is_empty() && shared.marked.borrow().is_none() {
        return;
    }
    let edit = text_event(
        text,
        selected,
        replacement,
        shared.marked.borrow().as_ref(),
        shared.input.borrow().as_ref(),
    );
    let Some((event, mark)) = edit else {
        // keep the earlier mark as typed. decline the ambiguous edit
        // and resync the input method without guessing at its target.
        unmark_text(shared);
        if let Some(context) = view.inputContext() {
            try_appkit("discardMarkedText", || context.discardMarkedText());
        }
        return;
    };
    let previous = shared.marked.replace(mark);
    post_text(shared, event, previous);
}

fn text_event(
    text: String,
    selected: Option<NSRange>,
    replacement: NSRange,
    previous: Option<&Marked>,
    input: Option<&TextInput>,
) -> Option<(TextEvent, Option<Marked>)> {
    let mut replaced = range_is_set(replacement).then(|| {
        (
            replacement.location,
            replacement.location.saturating_add(replacement.length),
        )
    });
    // an empty insert on the mark cancels it, even before publication.
    // an explicit insert beside it can instead name a deletion.
    if text.is_empty()
        && let Some(mark) = previous
        && (selected.is_some() || replaced.is_none_or(|range| range == mark.range))
    {
        return Some((TextEvent::CancelCompose, None));
    }
    if let (Some(range), Some(mark)) = (replaced, previous)
        && mark.provisional
    {
        // markedRange already describes the new mark but the published
        // text does not. only the exact live range is unambiguous.
        if range != mark.range {
            return None;
        }
        replaced = None;
    }
    let Some(selected) = selected else {
        let event = match replaced {
            Some(range) => TextEvent::CommitReplacing { text, range },
            None => TextEvent::Commit(text),
        };
        return Some((event, None));
    };
    let len = utf16_len(&text);
    let start = match (replaced, previous) {
        // the method names where the marked text goes.
        (Some((from, _)), _) => from,
        (None, Some(marked)) => marked.range.0,
        (None, None) => input.map_or(0, |input| {
            normalize_selection(input.selection, utf16_len(&input.text)).0
        }),
    };
    let from = if range_is_set(selected) {
        selected.location.min(len)
    } else {
        len
    };
    let selection = (from, from.saturating_add(selected.length).min(len));
    let mark = Marked {
        text: text.clone(),
        range: (start, start.saturating_add(len)),
        selection: (
            start.saturating_add(selection.0),
            start.saturating_add(selection.1),
        ),
        provisional: true,
    };
    Some((
        TextEvent::Compose {
            text,
            selection,
            replacement: replaced,
        },
        Some(mark),
    ))
}

/// `unmarkText`: the input method accepts the marked text as it stands.
pub(super) fn unmark_text(shared: &WindowShared) {
    // a separate statement: the handler runs inside `post_text` and may
    // call `update`, which borrows `marked` again.
    let marked = shared.marked.borrow_mut().take();
    if let Some(marked) = marked {
        shared.touched.set(true);
        post_text(shared, TextEvent::Commit(marked.text.clone()), Some(marked));
    }
}

/// `markedRange`, in `TextInput::text` offsets.
pub(super) fn marked_range(shared: &WindowShared) -> NSRange {
    match shared.marked.borrow().as_ref() {
        Some(marked) => NSRange::new(marked.range.0, marked.range.1 - marked.range.0),
        None => not_found(),
    }
}

/// An (anchor, head) selection as an ordered pair inside a text of `len`
/// UTF-16 units. A backwards selection is the same range as a forwards
/// one; offsets past the text end clamp to it.
fn normalize_selection(selection: (usize, usize), len: usize) -> (usize, usize) {
    let (anchor, head) = selection;
    (anchor.min(head).min(len), anchor.max(head).min(len))
}

/// `selectedRange`, in `TextInput::text` offsets.
pub(super) fn selected_range(shared: &WindowShared) -> NSRange {
    if let Some(marked) = shared.marked.borrow().as_ref() {
        let (from, to) = marked.selection;
        return NSRange::new(from, to.saturating_sub(from));
    }
    match shared.input.borrow().as_ref() {
        Some(input) => {
            let (from, to) = normalize_selection(input.selection, utf16_len(&input.text));
            NSRange::new(from, to - from)
        }
        None => not_found(),
    }
}

/// `attributedSubstringForProposedRange:actualRange:`, from the text the
/// handler gave.
pub(super) fn substring(
    shared: &WindowShared,
    range: NSRange,
    actual: NSRangePointer,
) -> Option<Retained<NSAttributedString>> {
    let guard = shared.input.borrow();
    let input = guard.as_ref()?;
    let len = utf16_len(&input.text);
    let start = range.location.min(len);
    let end = (range.location.saturating_add(range.length)).min(len);
    if !actual.is_null() {
        // SAFETY: AppKit passes either null or a pointer to a writable
        // NSRange for the answer; null was ruled out above.
        unsafe { *actual = NSRange::new(start, end - start) };
    }
    let text = NSString::from_str(&utf16_slice(&input.text, start, end));
    Some(NSAttributedString::initWithString(
        NSAttributedString::alloc(),
        &text,
    ))
}

/// `firstRectForCharacterRange:actualRange:`: the caret rectangle the
/// handler last gave, in screen coordinates. `AppKit` asks between
/// frames, so it cannot wait for the handler.
pub(super) fn caret_rect(view: &EvView, range: NSRange, actual: NSRangePointer) -> NSRect {
    if !actual.is_null() {
        // SAFETY: as in `substring`: a non-null pointer from AppKit.
        unsafe { *actual = range };
    }
    let guard = view.ivars().input.borrow();
    let (Some(input), Some(window)) = (guard.as_ref(), view.window()) else {
        return NSRect::ZERO;
    };
    let rect = NSRect::new(
        NSPoint::new(f64::from(input.rect.x), f64::from(input.rect.y)),
        NSSize::new(f64::from(input.rect.width), f64::from(input.rect.height)),
    );
    window.convertRectToScreen(view.convertRect_toView(rect, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_keys_come_from_codes() {
        assert_eq!(key_from_code(36), Some(Key::Enter));
        assert_eq!(key_from_code(76), Some(Key::Enter));
        assert_eq!(key_from_code(126), Some(Key::Up));
        assert_eq!(key_from_code(122), Some(Key::F(1)));
        assert_eq!(key_from_code(111), Some(Key::F(12)));
        assert_eq!(key_from_code(56), Some(Key::Shift));
        // letters depend on the layout, so they have no code name.
        assert_eq!(key_from_code(0), None);
    }

    #[test]
    fn every_function_key_code_is_distinct() {
        let codes = [122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111];
        for (i, code) in codes.into_iter().enumerate() {
            let n = u8::try_from(i + 1).expect("small");
            assert_eq!(key_from_code(code), Some(Key::F(n)));
        }
    }

    #[test]
    fn flags_map_to_modifiers() {
        let flags = NSEventModifierFlags::Shift | NSEventModifierFlags::Command;
        assert_eq!(modifiers(flags), Modifiers::SHIFT | Modifiers::META);
        assert_eq!(modifiers(NSEventModifierFlags::empty()), Modifiers::NONE);
        assert!(modifiers(NSEventModifierFlags::Option | NSEventModifierFlags::Control).alt());
    }

    #[test]
    fn a_backwards_selection_is_the_same_range() {
        assert_eq!(normalize_selection((1, 4), 5), (1, 4));
        assert_eq!(normalize_selection((4, 1), 5), (1, 4));
        assert_eq!(normalize_selection((3, 3), 5), (3, 3));
        // offsets past the end clamp, in either order.
        assert_eq!(normalize_selection((2, 99), 5), (2, 5));
        assert_eq!(normalize_selection((99, 2), 5), (2, 5));
        assert_eq!(normalize_selection((99, 98), 5), (5, 5));
        assert_eq!(normalize_selection((usize::MAX, 0), 0), (0, 0));
    }

    #[test]
    fn a_command_posts_the_key_even_when_text_was_committed() {
        // (touched, was_composing, commanded)
        assert!(!posts_key(true, false, false), "text only: no key");
        assert!(!posts_key(false, true, false), "composition took it");
        assert!(posts_key(false, false, false), "nobody took it");
        assert!(posts_key(false, false, true), "a bare command");
        assert!(posts_key(true, false, true), "commit then moveLeft:");
        assert!(posts_key(true, true, true), "composing, then a command");
    }

    #[test]
    fn utf16_offsets_count_code_units() {
        // 'a', a two-unit emoji, 'b'.
        let text = "a\u{1f600}b";
        assert_eq!(utf16_len(text), 4);
        assert_eq!(utf16_slice(text, 0, 1), "a");
        assert_eq!(utf16_slice(text, 1, 3), "\u{1f600}");
        assert_eq!(utf16_slice(text, 3, 99), "b");
        assert_eq!(utf16_slice(text, 9, 2), "");
    }

    #[test]
    fn a_retained_mark_uses_the_accepted_window_and_units() {
        let mut marked = Marked {
            text: "e\u{301}".into(),
            range: (2, 4),
            selection: (3, 3),
            provisional: true,
        };
        let input = TextInput {
            text: "•••••".into(),
            selection: (4, 4),
            ..TextInput::default()
        };
        marked.sync(&input, (3, 4));
        assert_eq!(marked.range, (3, 4));
        assert_eq!(marked.selection, (4, 4));
        assert_eq!(
            marked.text, "e\u{301}",
            "unmark still commits the original text"
        );
    }

    #[test]
    fn insert_text_preserves_a_range_beside_an_accepted_mark() {
        let input = TextInput {
            text: "akcd".into(),
            selection: (2, 2),
            ..TextInput::default()
        };
        let mut mark = Marked {
            text: "k".into(),
            range: (1, 2),
            selection: (2, 2),
            provisional: true,
        };
        mark.sync(&input, (1, 2));
        for start in [1, 3] {
            let range = NSRange::new(start, 1);
            let (event, after) =
                text_event("X".into(), None, range, Some(&mark), Some(&input)).unwrap();
            assert!(after.is_none());
            assert!(
                matches!(event, TextEvent::CommitReplacing { range, .. } if range == (start, start + 1))
            );
        }
        let (deletion, _) = text_event(
            String::new(),
            None,
            NSRange::new(3, 1),
            Some(&mark),
            Some(&input),
        )
        .unwrap();
        assert!(matches!(
            deletion,
            TextEvent::CommitReplacing { range: (3, 4), .. }
        ));
    }

    #[test]
    fn empty_insert_on_the_live_mark_cancels() {
        for provisional in [false, true] {
            let mark = Marked {
                text: "k".into(),
                range: (1, 2),
                selection: (2, 2),
                provisional,
            };
            let (event, after) =
                text_event(String::new(), None, NSRange::new(1, 1), Some(&mark), None).unwrap();
            assert!(matches!(event, TextEvent::CancelCompose), "{event:?}");
            assert!(after.is_none());
        }
    }

    #[test]
    fn provisional_mark_offsets_name_the_live_mark_in_both_callbacks() {
        let input = TextInput {
            text: "abc".into(),
            selection: (1, 1),
            ..TextInput::default()
        };
        let selected = Some(NSRange::new(1, 0));
        let (_, first) =
            text_event("k".into(), selected, NSRange::new(1, 0), None, Some(&input)).unwrap();
        let mark = first.as_ref().unwrap();
        assert_eq!(mark.range, (1, 2));
        let live = NSRange::new(1, 1);
        let (event, next) =
            text_event("か".into(), selected, live, first.as_ref(), Some(&input)).unwrap();
        assert!(matches!(
            event,
            TextEvent::Compose {
                replacement: None,
                ..
            }
        ));
        let (event, after) =
            text_event("仮".into(), None, live, next.as_ref(), Some(&input)).unwrap();
        assert!(matches!(event, TextEvent::Commit(_)));
        assert!(after.is_none());

        for selection in [None, selected] {
            let other = NSRange::new(2, 1);
            assert!(
                text_event("X".into(), selection, other, first.as_ref(), Some(&input)).is_none()
            );
        }
    }

    #[test]
    fn a_stale_terminal_ends_the_last_delivered_mark_before_typing() {
        use super::super::inbox::Inbox;
        use crate::WindowId;

        let mut inbox = Inbox::new();
        let window = WindowId(1);
        let time = Time::default();
        let mark = |text: &str| Marked {
            text: text.to_owned(),
            range: (2, 3),
            selection: (3, 3),
            provisional: true,
        };
        assert!(inbox.offer(Queued::Start, true).is_some());
        let mut current = Some(Marked {
            provisional: false,
            ..mark("a")
        });
        for (text, replacement) in [("k", Some((2, 3))), ("ka", None)] {
            let event = TextEvent::Compose {
                text: text.to_owned(),
                replacement,
                selection: (1, 1),
            };
            let previous = current.replace(mark(text));
            assert!(
                inbox
                    .offer(Queued::Mark(window, event, time, previous), false)
                    .is_none()
            );
        }
        assert!(inbox.offer(Queued::Wake, false).is_none());
        let commit = TextEvent::Commit("か".into());
        assert!(
            inbox
                .offer(Queued::Mark(window, commit, time, current.take()), false)
                .is_none()
        );
        let plain = Event::Text(TextEvent::Commit("!".into()), time);
        assert!(inbox.offer(Queued::Event(window, plain), false).is_none());
        inbox.retire_text(window, &mut current, true);
        assert!(current.is_none(), "the input method ended the mark");
        assert!(matches!(inbox.finished(true), Some(Queued::Wake)));
        assert!(matches!(
            inbox.finished(false),
            Some(Queued::EndMark { window: id, cancel: None }) if id == window
        ));
        assert!(
            matches!(inbox.finished(false), Some(Queued::Event(_, Event::Text(TextEvent::Commit(text), _))) if text == "!")
        );
        assert!(inbox.finished(false).is_none());
    }

    #[test]
    fn stale_cancellation_applies_only_to_the_mark_it_updated() {
        use super::super::inbox::Inbox;
        use crate::WindowId;

        let (a, b) = (WindowId(1), WindowId(2));
        let time = Time::default();
        for replacement in [None, Some((2, 3)), Some((4, 5))] {
            let mut inbox = Inbox::new();
            assert!(inbox.offer(Queued::Start, true).is_some());
            let mark = Marked {
                text: "a".into(),
                range: (2, 3),
                selection: (3, 3),
                provisional: false,
            };
            let (update, current) = text_event(
                "k".into(),
                Some(NSRange::new(1, 0)),
                replacement.map_or_else(not_found, |(start, _)| NSRange::new(start, 1)),
                Some(&mark),
                None,
            )
            .unwrap();
            let cancel = TextEvent::CancelCompose;
            assert!(
                inbox
                    .offer(Queued::Mark(a, update, time, Some(mark)), false)
                    .is_none()
            );
            assert!(
                inbox
                    .offer(Queued::Mark(a, cancel, time, current), false)
                    .is_none()
            );
            inbox.retire_text(a, &mut None, true);
            inbox.retire_text(b, &mut None, false);
            let Some(Queued::EndMark { window, cancel }) = inbox.finished(true) else {
                panic!("expected one terminal");
            };
            assert_eq!(window, a);
            assert_eq!(cancel, (replacement != Some((4, 5))).then_some(time));
            assert!(inbox.finished(false).is_none());
        }
    }

    #[test]
    fn a_displaced_mark_ends_before_a_late_cancel() {
        use super::super::inbox::Inbox;
        use crate::WindowId;

        let window = WindowId(1);
        for (replacement, displaced) in [
            (NSRange::new(0, 1), true),
            (NSRange::new(1, 1), false),
            (not_found(), false),
        ] {
            let mut inbox = Inbox::new();
            assert!(inbox.offer(Queued::Start, true).is_some());
            let mark = Marked {
                text: "k".into(),
                range: (1, 2),
                selection: (2, 2),
                provisional: false,
            };
            let (update, mut current) = text_event(
                "n".into(),
                Some(NSRange::new(1, 0)),
                replacement,
                Some(&mark),
                None,
            )
            .unwrap();
            let opener = Queued::Mark(window, update, Time::default(), Some(mark));
            assert!(inbox.offer(opener, false).is_none());
            assert!(inbox.offer(Queued::Wake, false).is_none());
            inbox.retire_text(window, &mut current, true);
            let mut next = inbox.finished(true);
            if displaced {
                assert!(
                    current.is_none(),
                    "a late cancel must not find the old mark"
                );
                assert!(matches!(
                    next,
                    Some(Queued::EndMark { window: id, cancel: None }) if id == window
                ));
                next = inbox.finished(false);
            } else {
                assert_eq!(current.unwrap().text, "k");
            }
            assert!(matches!(next, Some(Queued::Wake)));
            assert!(inbox.finished(false).is_none());
        }
    }

    #[test]
    fn a_new_owner_does_not_inherit_an_undelivered_end() {
        use super::super::inbox::Inbox;
        use crate::WindowId;

        let mut inbox = Inbox::new();
        let window = WindowId(1);
        assert!(inbox.offer(Queued::Start, true).is_some());
        for cancel in [Some(Time::default()), None] {
            assert!(
                inbox
                    .offer(Queued::EndMark { window, cancel }, false)
                    .is_none()
            );
        }
        inbox.retire_text(window, &mut None, false);
        assert!(inbox.finished(true).is_none());
    }
}
