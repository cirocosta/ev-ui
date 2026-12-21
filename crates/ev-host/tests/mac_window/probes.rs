//! Synthesized `NSEvent`s and input method calls sent to the real view,
//! with checks on what the handler saw. A probe runs from a block on the
//! main queue, outside any handler callback, so events reach the handler
//! synchronously and the log is complete when the call returns.

use ev_host::{
    Event, FrameKind, KeyState, PointerKind, ScrollPhase, TextEvent, Time, WindowId, code,
};
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication,
    NSApplicationDelegate, NSApplicationTerminateReply, NSEvent, NSEventModifierFlags, NSEventType,
    NSTextInputClient, NSView, NSWindow, NSWindowButton,
};
use objc2_core_graphics::{CGEvent, CGEventField, CGScrollEventUnit, CGScrollPhase};
use objc2_foundation::{NSNotFound, NSPoint, NSRange, NSString};
use objc2_quartz_core::CACurrentMediaTime;

use super::window_test::{PRIMARY_TITLE, WHEEL_PEER_TITLE, frame_routes_since, frames_since};
use super::{LOG, REACT, React, fail, log_len, since};

/// What a probe works on.
pub struct Env {
    pub app: Retained<NSApplication>,
    pub window: Retained<NSWindow>,
    pub view: Retained<NSView>,
}

impl Env {
    pub fn new() -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        Self::named(NSApplication::sharedApplication(mtm), PRIMARY_TITLE)
    }

    fn named(app: Retained<NSApplication>, title: &str) -> Option<Self> {
        let title = NSString::from_str(title);
        let window = app.windows().iter().find(|w| w.title() == title)?;
        let view = window.contentView()?;
        Some(Self { app, window, view })
    }

    fn key(
        &self,
        down: bool,
        code: u16,
        chars: &str,
        flags: NSEventModifierFlags,
        time: f64,
    ) -> Retained<NSEvent> {
        let kind = if down {
            NSEventType::KeyDown
        } else {
            NSEventType::KeyUp
        };
        let chars = NSString::from_str(chars);
        NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            kind,
            NSPoint::new(0.0, 0.0),
            flags,
            time,
            self.window.windowNumber(),
            None,
            &chars,
            &chars,
            false,
            code,
        )
        .expect("a key event")
    }
}

/// The time an event stamped `seconds` carries, as the host converts it.
fn host_time(seconds: f64) -> Time {
    // the same saturating conversion the host applies.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Time::from_nanos((seconds * 1e9) as u64)
}

type KeyView = (KeyState, u16, Option<String>, Time);

fn keys(events: &[Event]) -> Vec<KeyView> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Key(k) => Some((k.state, k.code, k.text.clone(), k.time)),
            _ => None,
        })
        .collect()
}

/// Checks `cond`, reporting `what` when it fails.
fn check(cond: bool, what: impl FnOnce() -> String) {
    if !cond {
        fail(what());
    }
}

/// A key down and up with the text input off: both arrive, with the
/// hardware code, the text and the OS timestamp.
pub fn plain_keys(env: &Env) {
    let mark = log_len();
    let t = CACurrentMediaTime();
    env.view
        .keyDown(&env.key(true, code::A, "a", NSEventModifierFlags::empty(), t));
    env.view
        .keyUp(&env.key(false, code::A, "a", NSEventModifierFlags::empty(), t + 0.01));
    let got = keys(&since(mark));
    let want = [
        (KeyState::Down, code::A, Some("a".to_owned()), host_time(t)),
        (KeyState::Up, code::A, None, host_time(t + 0.01)),
    ];
    check(got == want, || {
        format!("plain keys: {got:?}, wanted {want:?}")
    });
}

/// Cmd-C: the down arrives through `performKeyEquivalent:`, the up only
/// through the local monitor, and it arrives once.
pub fn command_key_up(env: &Env) {
    let mark = log_len();
    let t = CACurrentMediaTime();
    let cmd = NSEventModifierFlags::Command;
    let claimed = env
        .view
        .performKeyEquivalent(&env.key(true, code::C, "c", cmd, t));
    check(claimed, || "Cmd-C was not taken by the view".into());
    let up = env.key(false, code::C, "c", cmd, t + 0.01);
    // through `sendEvent:`, which runs the local monitors first.
    env.app.sendEvent(&up);
    // the view's own `keyUp:` must not make a second one.
    env.view.keyUp(&up);
    let got = keys(&since(mark));
    let states: Vec<KeyState> = got.iter().map(|k| k.0).collect();
    check(states == [KeyState::Down, KeyState::Up], || {
        format!("Cmd-C gave {states:?}, wanted one down and one up")
    });
    check(
        got.last().is_some_and(|k| k.3 == host_time(t + 0.01)),
        || "the monitor's up lost its timestamp".into(),
    );
}

/// With the input method on, a letter is text and no key; no key up
/// follows for it. The key-up of this press never reaches the view.
pub fn consumed_letter(env: &Env) {
    let mark = log_len();
    let t = CACurrentMediaTime();
    env.view
        .keyDown(&env.key(true, code::A, "a", NSEventModifierFlags::empty(), t));
    let events = since(mark);
    let committed = events
        .iter()
        .any(|e| matches!(e, Event::Text(TextEvent::Commit(s), _) if s == "a"));
    check(committed && keys(&events).is_empty(), || {
        format!("input method on: {events:?}, wanted Commit(\"a\") and no key")
    });
}

/// The text input went off while the key was down and its up went
/// elsewhere. The next press must still give a down and an up.
pub fn press_after_lost_up(env: &Env) {
    let mark = log_len();
    let t = CACurrentMediaTime();
    env.view
        .keyDown(&env.key(true, code::A, "a", NSEventModifierFlags::empty(), t));
    env.view
        .keyUp(&env.key(false, code::A, "a", NSEventModifierFlags::empty(), t + 0.01));
    let states: Vec<KeyState> = keys(&since(mark)).iter().map(|k| k.0).collect();
    check(states == [KeyState::Down, KeyState::Up], || {
        format!("after a lost key up: {states:?}, wanted down then up")
    });
}

/// An arrow key is a command for the input method; it still arrives as a
/// key, with its up.
pub fn arrow_is_a_key(env: &Env) {
    let mark = log_len();
    let t = CACurrentMediaTime();
    let flags = NSEventModifierFlags::NumericPad | NSEventModifierFlags::Function;
    env.view
        .keyDown(&env.key(true, code::ARROW_LEFT, "\u{f702}", flags, t));
    env.view
        .keyUp(&env.key(false, code::ARROW_LEFT, "\u{f702}", flags, t + 0.01));
    let events = since(mark);
    let states: Vec<(KeyState, u16)> = keys(&events).iter().map(|k| (k.0, k.1)).collect();
    check(
        states
            == [
                (KeyState::Down, code::ARROW_LEFT),
                (KeyState::Up, code::ARROW_LEFT),
            ],
        || format!("arrow with the input method on: {events:?}"),
    );
}

/// A flags-changed event made from a `CGEvent`, as scripted input sends it.
fn flags_event(code: u16, flags: objc2_core_graphics::CGEventFlags) -> Retained<NSEvent> {
    use objc2_core_graphics::{CGEvent, CGEventType};
    let cg = CGEvent::new_keyboard_event(None, code, true).expect("a CGEvent");
    CGEvent::set_type(Some(&cg), CGEventType::FlagsChanged);
    CGEvent::set_flags(Some(&cg), flags);
    NSEvent::eventWithCGEvent(&cg).expect("an NSEvent from the CGEvent")
}

/// Flags-changed events whose key code names no modifier reach the view:
/// System Events sends code 0 (the A key) for the Shift of an uppercase
/// `keystroke "A"` and for every Command, and fn is code 63. `characters`
/// and `charactersByApplyingModifiers:` raise on such an event, so naming
/// the key used to abort the process ("Rust cannot catch foreign
/// exceptions"). The handler must see the modifier that changed, then the
/// view must still take keys.
pub fn flags_changed_unnamed_key(env: &Env) {
    use objc2_core_graphics::CGEventFlags;
    let mark = log_len();
    let shift_down = flags_event(0, CGEventFlags::MaskShift);
    check(shift_down.r#type() == NSEventType::FlagsChanged, || {
        format!("event type {:?}", shift_down.r#type())
    });
    env.view.flagsChanged(&shift_down);
    env.view
        .flagsChanged(&flags_event(0, CGEventFlags::empty()));
    // fn changes no modifier of ours: it is a key of its own.
    env.view
        .flagsChanged(&flags_event(63, CGEventFlags::MaskSecondaryFn));
    let events = since(mark);
    let seen: Vec<(KeyState, u16)> = keys(&events).iter().map(|k| (k.0, k.1)).collect();
    check(
        seen == [(KeyState::Down, 0), (KeyState::Up, 0), (KeyState::Down, 63)],
        || format!("flags-changed with unnamed keys: {events:?}"),
    );
    let named: Vec<ev_host::Key> = events
        .iter()
        .filter_map(|e| match e {
            Event::Key(k) => Some(k.key),
            _ => None,
        })
        .collect();
    check(
        named[..2] == [ev_host::Key::Shift, ev_host::Key::Shift],
        || format!("scripted shift is named by the flag that changed: {named:?}"),
    );
    plain_keys(env);
}

/// The content view is one Accessibility group named for the window, so
/// that System Events and screen readers get a role and a name instead of
/// a bare view.
pub fn accessibility_group(env: &Env) {
    let got = ev_host::mac::accessibility(&env.window);
    let title = env.window.title().to_string();
    check(
        got == Some((Some("AXGroup".into()), Some(title.clone()), true)),
        || format!("accessibility of the content view: {got:?}, title {title:?}"),
    );
}

/// The snapshot [`semantic_snapshot`] describes: a message, a list of one
/// attachment that offers Edit and Remove, and Start.
pub fn semantic_snapshot() -> ev_host::Semantics {
    use ev_host::{Rect, SemanticAction, SemanticNode, SemanticRole};
    let node = |key, role, parent, label: &str, actions: Vec<SemanticAction>| SemanticNode {
        key,
        role,
        parent,
        label: label.into(),
        value: String::new(),
        rect: Rect {
            x: 20.0,
            y: 30.0,
            width: 200.0,
            height: 40.0,
        },
        actions,
        focused: key == 1,
        enabled: true,
    };
    ev_host::Semantics {
        nodes: vec![
            node(
                1,
                SemanticRole::TextArea,
                None,
                "New session message",
                vec![],
            ),
            node(2, SemanticRole::List, None, "Attached sources", vec![]),
            node(
                (1 << 40) | 7,
                SemanticRole::Item,
                Some(1),
                "core",
                vec![SemanticAction::Edit, SemanticAction::Remove],
            ),
            node(3, SemanticRole::Button, None, "Start", vec![]),
            node(4, SemanticRole::StaticText, None, "A1", vec![]),
            SemanticNode {
                value: "long cell ".repeat(50),
                ..node(5, SemanticRole::StaticText, None, "B1", vec![])
            },
        ],
        announcement: "Attached core".into(),
    }
}

/// keep the native item and its independent Remove block through relayout,
/// disable, withdrawal, removal and key reuse. check the log after dispatch
/// returns to the main queue, before testing the fresh enabled actions.
pub fn retained_semantic_actions(window: &mut dyn ev_host::Window) {
    use std::sync::Arc;

    use objc2::runtime::{AnyObject, Bool};
    use objc2_foundation::{NSArray, NSRect};

    let Some(env) = Env::new() else {
        fail("no window for the retained action probe".into());
        return;
    };
    let mut snapshot = semantic_snapshot();
    snapshot.announcement.clear();
    snapshot.nodes[0].focused = false;
    snapshot.nodes[2].focused = true;
    window.set_semantics(Some(Arc::new(snapshot.clone())));
    // SAFETY: the same accessibility getters and action signatures used by
    // semantic_elements. the retained custom action owns its handler block.
    #[allow(unsafe_code)]
    unsafe {
        let children = |parent: &AnyObject| -> Option<Retained<NSArray<AnyObject>>> {
            objc2::msg_send![parent, accessibilityChildren]
        };
        let read_item = || {
            let list = children(env.view.as_ref())?.iter().nth(1)?;
            children(&list)?.iter().next()
        };
        let Some(item) = read_item() else {
            fail("no item to retain".into());
            return;
        };
        let first = children(env.view.as_ref());
        window.set_semantics(Some(Arc::new(snapshot.clone())));
        let second = children(env.view.as_ref());
        check(
            first
                .zip(second)
                .is_some_and(|(a, b)| Retained::as_ptr(&a) == Retained::as_ptr(&b)),
            || "an unchanged snapshot replaced the children".into(),
        );
        let actions: Option<Retained<NSArray<AnyObject>>> =
            objc2::msg_send![&*item, accessibilityCustomActions];
        let Some(remove) = actions.and_then(|list| list.iter().nth(1)) else {
            fail("no Remove action to retain".into());
            return;
        };
        let block: *mut block2::DynBlock<dyn Fn() -> Bool> = objc2::msg_send![&*remove, handler];
        let Some(handler) = block.as_ref() else {
            fail("Remove has no handler".into());
            return;
        };
        let rejected = || {
            let pressed: bool = objc2::msg_send![&*item, accessibilityPerformPress];
            let _: () = objc2::msg_send![&*item, setAccessibilityFocused: true];
            check(!pressed, || "a stale item accepted Press".into());
            check(!handler.call(()).as_bool(), || {
                "a stale item accepted Remove".into()
            });
        };

        let before: NSRect = objc2::msg_send![&*item, accessibilityFrame];
        snapshot.nodes[2].rect.x += 25.0;
        window.set_semantics(Some(Arc::new(snapshot.clone())));
        let after: NSRect = objc2::msg_send![&*item, accessibilityFrame];
        let focused: bool = objc2::msg_send![&*item, isAccessibilityFocused];
        check(
            focused
                && read_item()
                    .is_some_and(|live| Retained::as_ptr(&live) == Retained::as_ptr(&item))
                && (after.origin.x - before.origin.x - 25.0).abs() < 1.0,
            || "the retained item did not follow its relayout".into(),
        );

        snapshot.nodes[2].enabled = false;
        window.set_semantics(Some(Arc::new(snapshot.clone())));
        rejected();
        snapshot.nodes[2].enabled = true;
        snapshot.nodes[2].actions.clear();
        window.set_semantics(Some(Arc::new(snapshot.clone())));
        check(!handler.call(()).as_bool(), || {
            "a withdrawn Remove action ran".into()
        });
        snapshot.nodes.remove(2);
        window.set_semantics(Some(Arc::new(snapshot)));
        rejected();
        let mut replacement = semantic_snapshot();
        replacement.announcement.clear();
        window.set_semantics(Some(Arc::new(replacement)));
        rejected();
        window.set_semantics(None);
        rejected();
    }
}

/// After `set_semantics(semantic_snapshot())`: the content view's children
/// are the snapshot's elements, with their roles, labels and frames, and
/// pressing Start or an attachment's named action posts
/// `Event::Semantic` with the node's key.
pub fn semantic_elements(env: &Env) {
    use objc2::runtime::{AnyObject, Bool};
    use objc2_foundation::{NSArray, NSRect};
    let view: &AnyObject = env.view.as_ref();
    // SAFETY: NSAccessibility getters of a view and of its elements, with
    // the types AppKit declares.
    #[allow(unsafe_code)]
    unsafe {
        let children: Option<Retained<NSArray<AnyObject>>> =
            objc2::msg_send![view, accessibilityChildren];
        let Some(children) = children else {
            fail("the content view has no accessibility children".into());
            return;
        };
        let text = |object: &AnyObject, getter: &str| -> String {
            let value: Option<Retained<NSString>> = match getter {
                "role" => objc2::msg_send![object, accessibilityRole],
                _ => objc2::msg_send![object, accessibilityLabel],
            };
            value.map(|s| s.to_string()).unwrap_or_default()
        };
        let top: Vec<(String, String)> = children
            .iter()
            .map(|c| (text(&c, "role"), text(&c, "label")))
            .collect();
        check(
            top == [
                ("AXTextArea".into(), "New session message".into()),
                ("AXList".into(), "Attached sources".into()),
                ("AXButton".into(), "Start".into()),
                ("AXStaticText".into(), "A1".into()),
                ("AXStaticText".into(), "B1".into()),
            ],
            || format!("top-level elements: {top:?}"),
        );
        for (index, expected) in [(3, String::new()), (4, "long cell ".repeat(50))] {
            let cell = children.objectAtIndex(index);
            let value: Option<Retained<NSString>> = objc2::msg_send![&*cell, accessibilityValue];
            check(value.is_some_and(|s| s.to_string() == expected), || {
                format!("static text at {index} must expose its entire value")
            });
            let pressed: bool = objc2::msg_send![&*cell, accessibilityPerformPress];
            check(!pressed, || "static text accepted a press".into());
        }
        // where (20, 30, 200, 40) of the flipped view is on the screen
        let expected = env.window.convertRectToScreen(env.view.convertRect_toView(
            NSRect::new(
                objc2_foundation::NSPoint::new(20.0, 30.0),
                objc2_foundation::NSSize::new(200.0, 40.0),
            ),
            None,
        ));
        let near = |frame: NSRect| {
            (frame.origin.x - expected.origin.x).abs() < 1.0
                && (frame.origin.y - expected.origin.y).abs() < 1.0
                && (frame.size.width - 200.0).abs() < 1.0
                && (frame.size.height - 40.0).abs() < 1.0
        };
        let message = children.objectAtIndex(0);
        let frame: NSRect = objc2::msg_send![&*message, accessibilityFrame];
        check(near(frame), || {
            format!("the message's screen frame: {frame:?}, expected {expected:?}")
        });
        let focused: bool = objc2::msg_send![&*message, isAccessibilityFocused];
        check(focused, || "the message is focused".into());
        let list = children.objectAtIndex(1);
        let items: Option<Retained<NSArray<AnyObject>>> =
            objc2::msg_send![&*list, accessibilityChildren];
        let items = items.map(|i| i.to_vec()).unwrap_or_default();
        check(items.len() == 1, || format!("{} attachments", items.len()));
        let Some(item) = items.first() else { return };
        check(text(item, "label") == "core", || {
            "the attachment's label".into()
        });
        // a child is placed by its own rectangle, not offset by its parent's
        let frame: NSRect = objc2::msg_send![&**item, accessibilityFrame];
        check(near(frame), || {
            format!("the attachment's screen frame: {frame:?}, expected {expected:?}")
        });
        let actions: Option<Retained<NSArray<AnyObject>>> =
            objc2::msg_send![&**item, accessibilityCustomActions];
        let actions = actions.map(|a| a.to_vec()).unwrap_or_default();
        let names: Vec<String> = actions
            .iter()
            .map(|a| {
                let name: Retained<NSString> = objc2::msg_send![&**a, name];
                name.to_string()
            })
            .collect();
        check(names == ["Edit", "Remove"], || {
            format!("named actions: {names:?}")
        });
        let mark = log_len();
        let start = children.objectAtIndex(2);
        let pressed: bool = objc2::msg_send![&*start, accessibilityPerformPress];
        check(pressed, || "Start took the press".into());
        if let Some(remove) = actions.get(1) {
            let handler: *mut block2::DynBlock<dyn Fn() -> Bool> =
                objc2::msg_send![&**remove, handler];
            if let Some(handler) = handler.as_ref() {
                handler.call(());
            }
        }
        check_semantic_actions(mark);
    }
}

fn check_semantic_actions(mark: usize) {
    use ev_host::SemanticAction;
    let asked: Vec<(u64, SemanticAction)> = since(mark)
        .iter()
        .filter_map(|e| match e {
            Event::Semantic { key, action } => Some((*key, *action)),
            _ => None,
        })
        .collect();
    check(
        asked
            == [
                (3, SemanticAction::Press),
                ((1 << 40) | 7, SemanticAction::Remove),
            ],
        || format!("what the reader asked reached the handler: {asked:?}"),
    );
}

/// `selectedRange` with a backwards selection, and one past the end of the
/// text, answers an ordered range inside the text instead of panicking.
pub fn selection_range(env: &Env, want: (usize, usize)) {
    let Some(client) = ev_host::mac::input_client(&env.window) else {
        fail("no input client".into());
        return;
    };
    let range = client.selectedRange();
    check((range.location, range.length) == want, || {
        format!("selectedRange {range:?}, wanted {want:?}")
    });
}

/// `setMarkedText:` with a replacement range reports it, in `TextInput`
/// offsets, and `markedRange` starts there.
pub fn marked_replacement(env: &Env) {
    let Some(client) = ev_host::mac::input_client(&env.window) else {
        fail("no input client".into());
        return;
    };
    let mark = log_len();
    ev_host::mac::set_marked_text(&env.window, "ni", (2, 2), Some((6, 11)));
    let marked = client.markedRange();
    check((marked.location, marked.length) == (6, 2), || {
        format!("markedRange {marked:?}, wanted (6, 2)")
    });
    ev_host::mac::set_marked_text(&env.window, "nih", (3, 3), None);
    client.unmarkText();
    let events = since(mark);
    let composed: Vec<(String, Option<(usize, usize)>)> = events
        .iter()
        .filter_map(|e| match e {
            Event::Text(
                TextEvent::Compose {
                    text, replacement, ..
                },
                _,
            ) => Some((text.clone(), *replacement)),
            _ => None,
        })
        .collect();
    check(
        composed == [("ni".to_owned(), Some((6, 11))), ("nih".to_owned(), None)],
        || format!("compose events {composed:?}"),
    );
    check(
        events
            .iter()
            .any(|e| matches!(e, Event::Text(TextEvent::Commit(s), _) if s == "nih")),
        || format!("unmarkText did not commit: {events:?}"),
    );
}

/// A mouse press carries its click count and the OS timestamp.
pub fn pointer_time(env: &Env) {
    check(!env.view.mouseDownCanMoveWindow(), || {
        "content view permits implicit window dragging".into()
    });
    let mark = log_len();
    let t = CACurrentMediaTime();
    let press = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        NSEventType::LeftMouseDown,
        NSPoint::new(10.0, 20.0),
        NSEventModifierFlags::empty(),
        t,
        env.window.windowNumber(),
        None,
        1,
        2,
        1.0,
    )
    .expect("a mouse event");
    env.view.mouseDown(&press);
    let events = since(mark);
    let ok = events.iter().any(|e| {
        matches!(e, Event::Pointer(p)
            if p.kind == PointerKind::Down && p.clicks == 2 && p.time == host_time(t))
    });
    check(ok, || format!("pointer press: {events:?}"));
}

/// The system's quit request is answered "later", and the handler sees it.
pub fn terminate_later(env: &Env) {
    let Some(delegate) = env.app.delegate() else {
        fail("no application delegate".into());
        return;
    };
    let reply = delegate.applicationShouldTerminate(&env.app);
    check(reply == NSApplicationTerminateReply::TerminateLater, || {
        format!("applicationShouldTerminate: gave {reply:?}, wanted TerminateLater")
    });
}

/// The application menu has the items every Mac application has, in
/// their order, and Quit's key is Cmd-Q.
pub fn application_menu(env: &Env) {
    let Some(menu) = env
        .app
        .mainMenu()
        .and_then(|bar| bar.itemAtIndex(0))
        .and_then(|item| item.submenu())
    else {
        fail("no application menu".into());
        return;
    };
    let name = objc2_foundation::NSProcessInfo::processInfo()
        .processName()
        .to_string();
    let items: Vec<(String, String)> = menu
        .itemArray()
        .iter()
        .map(|i| (i.title().to_string(), i.keyEquivalent().to_string()))
        .collect();
    let want: Vec<(String, String)> = [
        (format!("About {name}"), ""),
        (String::new(), ""),
        (format!("Hide {name}"), "h"),
        ("Hide Others".into(), "h"),
        ("Show All".into(), ""),
        (String::new(), ""),
        (format!("Quit {name}"), "q"),
    ]
    .into_iter()
    .map(|(t, k)| (t, k.to_owned()))
    .collect();
    check(items == want, || {
        format!("application menu {items:?}, wanted {want:?}")
    });
}

/// Exercise `AppKit`'s termination protocol outside a handler callback,
/// from Cmd-Q: the application menu's Quit claims the key and sends
/// `terminate:`, so no `Key` reaches the handler.
pub fn quit_key(env: &Env) {
    let mark = log_len();
    let cmd = NSEventModifierFlags::Command;
    let event = env.key(true, code::Q, "q", cmd, CACurrentMediaTime());
    check(env.view.performKeyEquivalent(&event), || {
        "Cmd-Q was not taken".into()
    });
    let got = keys(&since(mark));
    check(got.is_empty(), || {
        format!("Cmd-Q reached the handler as {got:?}")
    });
}

/// A live resize joins pending geometry without drawing in either callback.
pub fn live_resize_start(env: &Env) {
    let mark = log_len();
    env.window
        .setContentSize(objc2_foundation::NSSize::new(500.0, 350.0));
    env.view.viewWillStartLiveResize();
    env.window
        .setContentSize(objc2_foundation::NSSize::new(520.0, 360.0));
    let events = since(mark);
    let sizes: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            Event::Resized { size, .. } => Some(*size),
            _ => None,
        })
        .collect();
    check(sizes == [(500.0, 350.0), (520.0, 360.0)], || {
        format!("live resize sizes: {sizes:?}")
    });
    check(frames_since(mark).is_empty(), || {
        "visible live resize drew before returning".into()
    });
}

/// Releasing before a pending tick must leave the settled size owed.
pub fn live_resize_move_and_end(env: &Env) {
    let mark = log_len();
    env.window
        .setContentSize(objc2_foundation::NSSize::new(540.0, 370.0));
    env.view.viewDidEndLiveResize();
    check(frames_since(mark).is_empty(), || {
        "resize release drew before the pending tick".into()
    });
}

/// External size changes must return before drawing, so a burst cannot
/// exhaust transaction drawables before the run loop can commit them.
pub fn plain_resize(env: &Env) {
    let mark = log_len();
    env.window
        .setContentSize(objc2_foundation::NSSize::new(460.0, 320.0));
    env.window
        .setContentSize(objc2_foundation::NSSize::new(480.0, 340.0));
    let events = since(mark);
    let sizes: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::Resized { size, .. } => Some(*size),
            _ => None,
        })
        .collect();
    check(sizes == [(460.0, 320.0), (480.0, 340.0)], || {
        format!("external resize sizes: {sizes:?}")
    });
    check(!events.iter().any(|e| matches!(e, Event::Frame(_))), || {
        format!("external resize drew before returning: {events:?}")
    });
}

/// A hidden view has no display ticks; its resize still owes a frame.
pub fn hidden_resize(env: &Env) {
    env.view.setHidden(true);
    let mark = log_len();
    env.window
        .setContentSize(objc2_foundation::NSSize::new(490.0, 345.0));
    check(
        since(mark)
            .iter()
            .any(|event| matches!(event, Event::Frame(_))),
        || "hidden resize stranded the requested frame".into(),
    );
    env.view.setHidden(false);
}

/// Hiding after a visible resize must release the already deferred frame.
pub fn pending_resize_then_hide(env: &Env) {
    let mark = log_len();
    env.window
        .setContentSize(objc2_foundation::NSSize::new(495.0, 348.0));
    check(
        !since(mark).iter().any(|e| matches!(e, Event::Frame(_))),
        || "visible resize did not defer before hiding".into(),
    );
    env.view.setHidden(true);
    check(
        since(mark).iter().any(|e| matches!(e, Event::Frame(_))),
        || "hiding stranded an already deferred resize".into(),
    );
    env.view.setHidden(false);
}

fn wheel(env: &Env, (x, y): (i32, i32), phase: CGScrollPhase, seconds: f64) {
    let event = CGEvent::new_scroll_wheel_event2(None, CGScrollEventUnit::Pixel, 2, y, x, 0)
        .expect("a scroll wheel event");
    CGEvent::set_integer_value_field(
        Some(&event),
        CGEventField::ScrollWheelEventScrollPhase,
        i64::from(phase.0),
    );
    CGEvent::set_timestamp(Some(&event), host_time(seconds).as_nanos());
    let event = NSEvent::eventWithCGEvent(&event).expect("a native scroll wheel event");
    env.view.scrollWheel(&event);
}

pub fn overdue_wheel_burst(env: &Env) {
    let stamp = CACurrentMediaTime() - 1.0;
    let mark = log_len();
    wheel(env, (0, 3), CGScrollPhase::Began, stamp);
    let first = frames_since(mark);
    check(
        first.len() == 1 && first[0].kind == FrameKind::Immediate,
        || format!("first wheel frame after idle: {first:?}"),
    );
    let continuation = log_len();
    wheel(env, (5, -7), CGScrollPhase::Changed, stamp + 0.001);
    wheel(env, (-9, 11), CGScrollPhase::Changed, stamp + 0.002);
    wheel(env, (0, 0), CGScrollPhase::Ended, stamp + 0.003);
    check(frames_since(continuation).is_empty(), || {
        "overdue wheel continuation drew inside delivery".into()
    });
    let scroll: Vec<_> = since(mark)
        .into_iter()
        .filter_map(|e| match e {
            Event::Scroll(scroll) => Some((scroll.delta, scroll.phase)),
            _ => None,
        })
        .collect();
    check(
        scroll
            == [
                ((0.0, 3.0), ScrollPhase::Began),
                ((5.0, -7.0), ScrollPhase::Changed),
                ((-9.0, 11.0), ScrollPhase::Changed),
                ((0.0, 0.0), ScrollPhase::Ended),
            ],
        || format!("wheel order: {scroll:?}"),
    );
}

/// Each scroll asks the peer first, then the primary if it received the event.
pub fn wheel_frame_scope(env: &Env, primary: WindowId, peer: WindowId) {
    let Some(peer_env) = Env::named(env.app.clone(), WHEEL_PEER_TITLE) else {
        fail("no peer window to probe".into());
        return;
    };
    let stamp = CACurrentMediaTime();
    let mark = log_len();
    wheel(&peer_env, (0, 3), CGScrollPhase::Began, stamp);
    wheel(env, (0, 7), CGScrollPhase::Began, stamp - 1.0);
    let first = frame_routes_since(mark);
    check(
        first
            == [
                (peer, FrameKind::Immediate),
                (peer, FrameKind::Immediate),
                (primary, FrameKind::Immediate),
            ],
        || format!("priming wheel requests: {first:?}"),
    );
    let mark = log_len();
    wheel(env, (0, 11), CGScrollPhase::Changed, stamp - 0.999);
    let next = frame_routes_since(mark);
    check(next == [(peer, FrameKind::Immediate)], || {
        format!("only the wheel's peer should draw synchronously: {next:?}")
    });
}

pub fn pending_wheel_then_hide_during_live_resize(env: &Env) {
    let stamp = CACurrentMediaTime() - 1.0;
    let mark = log_len();
    // no phase boundary: this checks expiry of the previous wheel demand.
    wheel(env, (0, 3), CGScrollPhase::Changed, stamp);
    let first = frames_since(mark);
    check(
        first.len() == 1 && first[0].kind == FrameKind::Immediate,
        || format!("first overdue wheel after quiet: {first:?}"),
    );
    let mark = log_len();
    wheel(env, (0, 7), CGScrollPhase::Changed, stamp + 0.001);
    env.view.viewWillStartLiveResize();
    env.view.setHidden(true);
    check(frames_since(mark).is_empty(), || {
        "the hidden wheel request drew during live resize".into()
    });
    env.view.viewDidEndLiveResize();
    let frames = frames_since(mark);
    check(
        frames.len() == 1 && frames[0].kind == FrameKind::Immediate,
        || format!("the deferred wheel request after live resize: {frames:?}"),
    );
    check(
        LOG.with(|log| log.borrow()[mark..].iter().all(|e| !e.tx)),
        || "the released wheel request presented with a resize transaction".into(),
    );
    env.view.setHidden(false);
}

/// Called inside wheel delivery, so the resize and fallback share the inbox.
pub fn queue_resize_then_wheel_fallback(width: f64, requeue: bool) {
    let Some(env) = Env::new() else {
        fail("no primary window for the queued resize".into());
        return;
    };
    env.view.viewWillStartLiveResize();
    env.window
        .setContentSize(objc2_foundation::NSSize::new(width, 305.0));
    env.view.viewDidEndLiveResize();
    if requeue {
        // this scroll will run between the resize and the obsolete fallback.
        wheel(&env, (0, 11), CGScrollPhase(0), CACurrentMediaTime() - 1.0);
    }
    env.view.setHidden(true);
    if requeue {
        env.view.setHidden(false);
    }
}

pub fn stale_wheel_fallback(env: &Env, want: &[FrameKind]) {
    let stamp = CACurrentMediaTime() - 1.0;
    wheel(env, (0, 3), CGScrollPhase::Began, stamp);
    let mark = log_len();
    wheel(env, (0, 7), CGScrollPhase::Changed, stamp + 0.001);
    let frames = frames_since(mark);
    check(
        frames.iter().map(|f| f.kind).eq(want.iter().copied()),
        || format!("queued wheel fallback after resize: {frames:?}, wanted {want:?}"),
    );
    env.view.setHidden(false);
}

/// Without a link, external resize retains its transactional fallback.
pub fn no_clock_resize(env: &Env) {
    check(ev_host::mac::remove_frame_clock(&env.window), || {
        "no view whose clock can be removed".into()
    });
    let mark = log_len();
    env.window
        .setContentSize(objc2_foundation::NSSize::new(510.0, 355.0));
    let transactions: Vec<bool> = LOG.with(|log| {
        log.borrow()[mark..]
            .iter()
            .filter(|entry| matches!(&entry.event, Some(Event::Frame(f)) if f.kind == ev_host::FrameKind::Resize))
            .map(|entry| entry.tx)
            .collect()
    });
    check(transactions == [true], || {
        format!("no-clock resize fallback transactions: {transactions:?}")
    });
    check(
        !since(mark)
            .iter()
            .any(|event| matches!(event, Event::Frame(f) if f.kind == ev_host::FrameKind::Clock)),
        || "removed clock delivered a frame".into(),
    );
}

/// several resize frames must share one pending no-clock follow-up.
pub fn no_clock_resize_burst(env: &Env) {
    for width in [520.0, 530.0, 540.0] {
        env.window
            .setContentSize(objc2_foundation::NSSize::new(width, 355.0));
    }
}

fn commits_of(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Text(TextEvent::Commit(s), _) => Some(s.clone()),
            _ => None,
        })
        .collect()
}

/// A commit whose handler ends text input: `unmarkText` must not hold the
/// marked-text borrow while the handler runs, or `update` aborts the
/// process with `RefCell already borrowed`.
pub fn commit_ends_input(env: &Env) {
    let Some(client) = ev_host::mac::input_client(&env.window) else {
        fail("no input client".into());
        return;
    };
    ev_host::mac::set_marked_text(&env.window, "ni", (2, 2), None);
    let mark = log_len();
    REACT.with(|r| r.set(React::EndInput));
    client.unmarkText();
    REACT.with(|r| r.set(React::Off));
    let commits = commits_of(&since(mark));
    check(commits == ["ni"], || format!("commits {commits:?}"));
    check(!client.hasMarkedText(), || "marked text survived".into());
}

/// A compose whose handler replaces, then ends, the text input.
pub fn compose_changes_input(env: &Env) {
    let Some(client) = ev_host::mac::input_client(&env.window) else {
        fail("no input client".into());
        return;
    };
    let mark = log_len();
    REACT.with(|r| r.set(React::ReplaceInput));
    ev_host::mac::set_marked_text(&env.window, "ni", (2, 2), None);
    REACT.with(|r| r.set(React::EndInput));
    ev_host::mac::set_marked_text(&env.window, "nih", (3, 3), None);
    REACT.with(|r| r.set(React::Off));
    let composed = since(mark)
        .iter()
        .filter(|e| matches!(e, Event::Text(TextEvent::Compose { .. }, _)))
        .count();
    check(composed == 2, || {
        format!("{composed} compose events, wanted 2")
    });
    check(!client.hasMarkedText(), || {
        "ending input left marked text".into()
    });
}

/// The other paths that end a composition and post: an empty marked text
/// (cancel) and `insertText:` (commit), each with a handler that ends
/// text input.
pub fn cancel_and_insert_end_input(env: &Env) {
    let Some(client) = ev_host::mac::input_client(&env.window) else {
        fail("no input client".into());
        return;
    };
    ev_host::mac::set_marked_text(&env.window, "ni", (2, 2), None);
    let mark = log_len();
    REACT.with(|r| r.set(React::EndInput));
    ev_host::mac::set_marked_text(&env.window, "", (0, 0), None);
    REACT.with(|r| r.set(React::Off));
    let cancels = since(mark)
        .iter()
        .filter(|e| matches!(e, Event::Text(TextEvent::CancelCompose, _)))
        .count();
    check(cancels == 1, || format!("{cancels} cancels, wanted 1"));
    ev_host::mac::set_marked_text(&env.window, "ni", (2, 2), None);
    let mark = log_len();
    REACT.with(|r| r.set(React::EndInput));
    let text = NSString::from_str("ni");
    // SAFETY: the string is an NSString and the range is a plain value.
    #[allow(unsafe_code)]
    unsafe {
        client.insertText_replacementRange(&text, NSRange::new(NSNotFound.cast_unsigned(), 0));
    }
    REACT.with(|r| r.set(React::Off));
    let commits = commits_of(&since(mark));
    check(commits == ["ni"], || format!("insert commits {commits:?}"));
}

/// A button's top-left corner from the window's top-left corner, in
/// points.
fn button_at(env: &Env, which: NSWindowButton) -> Option<(f64, f64)> {
    let button = env.window.standardWindowButton(which)?;
    let r = button.convertRect_toView(button.bounds(), None);
    let top = env.window.frame().size.height - (r.origin.y + r.size.height);
    Some((r.origin.x, top))
}

/// `Window::set_traffic_lights` put the close button where it was told
/// to, and the other two after it; a resize does not undo it.
pub fn traffic_lights_stay(env: &Env) {
    let near = |at: Option<(f64, f64)>, want: (f64, f64)| {
        at.is_some_and(|(x, y)| (x - want.0).abs() < 0.5 && (y - want.1).abs() < 0.5)
    };
    let close = button_at(env, NSWindowButton::CloseButton);
    check(near(close, (20.0, 24.0)), || {
        format!("close button at {close:?}, wanted (20, 24)")
    });
    let step = button_at(env, NSWindowButton::MiniaturizeButton)
        .zip(close)
        .map(|(m, c)| m.0 - c.0);
    let zoom = button_at(env, NSWindowButton::ZoomButton);
    check(
        step.is_some_and(|s| s > 4.0) && near(zoom, (20.0 + 2.0 * step.unwrap_or(0.0), 24.0)),
        || format!("zoom button at {zoom:?} with step {step:?}"),
    );
    env.window
        .setContentSize(objc2_foundation::NSSize::new(480.0, 340.0));
    let after = button_at(env, NSWindowButton::CloseButton);
    check(near(after, (20.0, 24.0)), || {
        format!("close button at {after:?} after a resize, wanted (20, 24)")
    });
}

/// `Window::set_appearance` makes the window dark or light whatever the
/// system is.
// AppKit's appearance names are statics, which Rust reads as unsafe
#[allow(unsafe_code)]
pub fn appearance_is_forced(env: &Env, dark: bool) {
    // SAFETY: the names are AppKit's own constants.
    let want = unsafe {
        if dark {
            NSAppearanceNameDarkAqua
        } else {
            NSAppearanceNameAqua
        }
    };
    let name = env.window.appearance().map(|a| a.name());
    check(name.as_deref() == Some(want), || {
        format!("window appearance {name:?}, wanted dark={dark}")
    });
}
