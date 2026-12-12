//! The only place tests build `ev_host` events, so a change to the
//! events' fields touches one file.

use ev_host::{
    Button, Event, Key, KeyEvent, KeyState, Modifiers, Pointer, PointerKind, Scroll, ScrollPhase,
    ScrollUnit, Time,
};

fn pointer(kind: PointerKind, x: f32, y: f32, button: Option<Button>, clicks: u8) -> Event {
    Event::Pointer(Pointer {
        kind,
        position: (x, y),
        button,
        clicks,
        modifiers: Modifiers::NONE,
        time: Time::default(),
    })
}

/// The same event stamped with `nanos`, for latency tests.
pub fn at(event: Event, nanos: u64) -> Event {
    let time = Time::from_nanos(nanos);
    match event {
        Event::Pointer(p) => Event::Pointer(p.with_time(time)),
        Event::Scroll(s) => Event::Scroll(s.with_time(time)),
        Event::Key(k) => Event::Key(k.with_time(time)),
        Event::Text(t, _) => Event::Text(t, time),
        other => other,
    }
}

pub fn resized(width: f32, height: f32, scale: f32) -> Event {
    Event::Resized {
        size: (width, height),
        scale,
    }
}

pub fn pointer_move(x: f32, y: f32) -> Event {
    pointer(PointerKind::Moved, x, y, None, 0)
}

pub fn pointer_left() -> Event {
    pointer(PointerKind::Left, 0.0, 0.0, None, 0)
}

pub fn pointer_down(x: f32, y: f32) -> Event {
    pointer(PointerKind::Down, x, y, Some(Button::Left), 1)
}

/// A press that the host counted as the `clicks`th of a series.
pub fn pointer_down_n(x: f32, y: f32, clicks: u8) -> Event {
    pointer(PointerKind::Down, x, y, Some(Button::Left), clicks)
}

pub fn pointer_up(x: f32, y: f32) -> Event {
    pointer(PointerKind::Up, x, y, Some(Button::Left), 1)
}

pub fn pointer_up_n(x: f32, y: f32, clicks: u8) -> Event {
    pointer(PointerKind::Up, x, y, Some(Button::Left), clicks)
}

pub fn right_down(x: f32, y: f32) -> Event {
    pointer(PointerKind::Down, x, y, Some(Button::Right), 1)
}

pub fn right_up(x: f32, y: f32) -> Event {
    pointer(PointerKind::Up, x, y, Some(Button::Right), 1)
}

/// The middle button is `Other(2)` on the host.
pub fn middle_down(x: f32, y: f32) -> Event {
    pointer(PointerKind::Down, x, y, Some(Button::Other(2)), 1)
}

pub fn middle_up(x: f32, y: f32) -> Event {
    pointer(PointerKind::Up, x, y, Some(Button::Other(2)), 1)
}

fn key(state: KeyState, key: Key, modifiers: Modifiers) -> Event {
    Event::Key(KeyEvent {
        state,
        key,
        modifiers,
        code: ev_host::code::UNKNOWN,
        repeat: false,
        text: None,
        time: Time::default(),
    })
}

pub fn key_down(k: Key) -> Event {
    key(KeyState::Down, k, Modifiers::NONE)
}

pub fn key_down_with(k: Key, modifiers: Modifiers) -> Event {
    key(KeyState::Down, k, modifiers)
}

pub fn key_up(k: Key) -> Event {
    key(KeyState::Up, k, Modifiers::NONE)
}

/// A wheel step of `dy` pixels at `(x, y)`; positive moves content down.
pub fn scroll(x: f32, y: f32, dx: f32, dy: f32) -> Event {
    Event::Scroll(Scroll {
        delta: (dx, dy),
        unit: ScrollUnit::Pixels,
        phase: ScrollPhase::None,
        position: (x, y),
        modifiers: Modifiers::NONE,
        inverted: false,
        time: Time::default(),
    })
}

/// A notched wheel: `dy` lines.
pub fn scroll_lines(x: f32, y: f32, dy: f32) -> Event {
    Event::Scroll(Scroll {
        delta: (0.0, dy),
        unit: ScrollUnit::Lines,
        phase: ScrollPhase::None,
        position: (x, y),
        modifiers: Modifiers::NONE,
        inverted: false,
        time: Time::default(),
    })
}

/// Text from the input method, committed.
pub fn text_commit(text: &str) -> Event {
    Event::Text(
        ev_host::TextEvent::Commit(text.to_string()),
        Time::default(),
    )
}

/// Marked text from the input method; `selection` and `replacement` count
/// UTF-16 units.
pub fn compose(
    text: &str,
    selection: (usize, usize),
    replacement: Option<(usize, usize)>,
) -> Event {
    Event::Text(
        ev_host::TextEvent::Compose {
            text: text.to_string(),
            selection,
            replacement,
        },
        Time::default(),
    )
}

/// Final text that replaces a range of the text the host was given.
pub fn commit_replacing(text: &str, range: (usize, usize)) -> Event {
    Event::Text(
        ev_host::TextEvent::CommitReplacing {
            text: text.to_string(),
            range,
        },
        Time::default(),
    )
}

/// The composition ended with nothing to insert.
pub fn cancel_compose() -> Event {
    Event::Text(ev_host::TextEvent::CancelCompose, Time::default())
}

/// A character key with modifiers, as a Latin layout sends it.
pub fn key_char(c: char, modifiers: Modifiers) -> Event {
    key(KeyState::Down, Key::char(c), modifiers)
}

/// A character key with a hardware code, as a layout whose character is
/// not Latin sends it.
pub fn key_coded(c: char, code: u16, modifiers: Modifiers) -> Event {
    Event::Key(KeyEvent {
        state: KeyState::Down,
        key: Key::char(c),
        modifiers,
        code,
        repeat: false,
        text: None,
        time: Time::default(),
    })
}

/// A primary-button pointer event with modifiers down.
pub fn pointer_with(kind: PointerKind, x: f32, y: f32, clicks: u8, modifiers: Modifiers) -> Event {
    Event::Pointer(Pointer {
        kind,
        position: (x, y),
        button: Some(Button::Left),
        clicks,
        modifiers,
        time: Time::default(),
    })
}
