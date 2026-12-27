use std::sync::Arc;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::render::NullRenderer;
use ev_draw::text::{FixedShaper, ShapeCache};
use ev_host::{Host, Script, WindowOptions};

use super::*;
use crate::grid::{GridCursor, GridEvent, GridLines, GridStyle, GridView, LineBuf};
use crate::{EventCx, Id, NullPresenter, Sizing, TextFieldState, TextFieldStyle, Theme, Ui};

const SHIFT: u16 = 0x0001;
const CTRL: u16 = 0x0040;
const ALT: u16 = 0x0100;
const RALT: u16 = 0x0200;
const SUPER: u16 = 0x0400;
const MODE: u16 = 0x4000;

fn stroke(down: bool, symbol: i32, scancode: i32, modifiers: u16) -> SdlStamped {
    SdlStamped {
        event: SdlEvent::Key {
            down,
            symbol,
            scancode,
            modifiers,
            repeat: false,
        },
        modifiers,
        time: std::time::Instant::now(),
    }
}

struct Empty;
impl GridLines for Empty {
    fn len(&self) -> usize {
        0
    }
    fn id(&self, _: usize) -> u64 {
        unreachable!()
    }
    fn revision(&self, _: usize) -> u64 {
        unreachable!()
    }
    fn fill(&self, _: usize, _: &mut LineBuf) {
        unreachable!()
    }
    fn cursor(&self) -> Option<GridCursor> {
        None
    }
}

struct Terminal(GridView);
impl App for Terminal {
    fn build(&mut self, ui: &mut Ui) {
        ui.focus(self.0.id());
        self.0.declare(ui, &Empty);
    }
}

fn script<A: App>(app: impl FnOnce(Atlas, Arena) -> A) -> Script<Driver<A, NullPresenter>> {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 14);
    let atlas = Atlas::default();
    let renderer = NullRenderer::new(arena.clone(), heap, atlas.clone());
    let mut script = Script::new(Driver::new(
        app(atlas.clone(), arena.clone()),
        NullPresenter(renderer),
        Arc::new(FixedShaper),
        atlas,
        arena,
        WindowOptions::default(),
        Theme::dark(&FixedShaper),
    ));
    let window = script.windows()[0];
    assert!(script.frame(window));
    script
}

fn press(
    input: &mut Input,
    symbol: char,
    scan: i32,
    mask: u16,
    text: &str,
    focused: bool,
) -> impl Iterator<Item = Event> {
    let now = Time::default();
    let key = |down| stroke(down, symbol as i32, scan, mask);
    let mut down = input.event(key(true), now, focused);
    let shifted = match text {
        "!" => Some('1'),
        "?" => Some('/'),
        _ => None,
    };
    let paired = match &mut down {
        Some(Event::Key(k)) => pair_text(k, text, shifted),
        _ => false,
    };
    [
        down,
        (!paired).then(|| Event::Text(TextEvent::Commit(text.into()), now)),
        input.event(key(false), now, focused),
    ]
    .into_iter()
    .flatten()
}

#[test]
fn focused_grid_receives_each_printable_press_or_shortcut_once() {
    let mut script = script(|atlas, arena| {
        Terminal(GridView::new(
            Id::new("grid"),
            Arc::new(FixedShaper),
            Arc::new(ShapeCache::default()),
            atlas,
            arena,
            GridStyle::default(),
        ))
    });
    let window = script.windows()[0];
    let mut input = Input::default();
    for (symbol, scan, mask, text) in [
        ('a', 4, 0, "a"),
        ('1', 30, 1, "!"),
        (' ', 44, 0, " "),
        ('q', 20, MODE, "@"),
        ('e', 8, RALT | MODE, "€"),
        ('v', 25, CTRL, "v"),
        ('c', 6, CTRL, "c"),
        ('f', 9, ALT, "f"),
        ('b', 5, RALT, "b"),
        ('c', 6, SUPER, "c"),
        ('1', 30, ALT | SHIFT, "!"),
    ] {
        let focused = text_focus(script.handler());
        assert!(focused);
        for event in press(&mut input, symbol, scan, mask, text, focused) {
            script.send(window, event);
        }
    }
    assert!(script.frame(window));
    assert_eq!(script.host().clipboard_text_reads, 0);
    script.host_mut().clipboard = Some("pasted".into());
    for event in press(&mut input, 'v', 25, CTRL | SHIFT, "V", true) {
        script.send(window, event);
    }
    assert!(script.frame(window));
    assert_eq!(script.host().clipboard_text_reads, 1);
    let events: Vec<_> = script.handler_mut().app_mut().0.take_events().collect();
    assert_eq!(
        events,
        [
            GridEvent::Text("a".into()),
            GridEvent::Text("!".into()),
            GridEvent::Text(" ".into()),
            GridEvent::Text("@".into()),
            GridEvent::Text("€".into()),
            GridEvent::Key {
                name: "v".into(),
                text: String::new(),
                modifiers: 4
            },
            GridEvent::Key {
                name: "c".into(),
                text: String::new(),
                modifiers: 4
            },
            GridEvent::Key {
                name: "f".into(),
                text: String::new(),
                modifiers: 2
            },
            GridEvent::Key {
                name: "b".into(),
                text: String::new(),
                modifiers: 2
            },
            GridEvent::Key {
                name: "1".into(),
                text: String::new(),
                modifiers: 3
            },
            GridEvent::Paste("pasted".into()),
        ]
    );
}

const LIST: Id = Id::new("list");
const FIND: Id = Id::new("find");

#[derive(Default)]
struct Search {
    open: bool,
    query: TextFieldState,
}

impl App for Search {
    fn build(&mut self, ui: &mut Ui) {
        if self.open {
            ui.focus(FIND);
            let style = TextFieldStyle::from_theme(ui.theme()).single_line();
            ui.text_field(FIND, &mut self.query, "", &style);
        } else {
            ui.focus(LIST);
            ui.reserve(LIST, Role::List, Sizing::GROW, Sizing::GROW);
        }
    }

    fn pre_input(&mut self, cx: &mut EventCx, target: Option<Id>, event: &Event) {
        if target == Some(LIST) {
            if self.open {
                cx.forward_field_input(FIND);
            } else if matches!(event, Event::Key(k) if k.state == KeyState::Down && k.key == Key::char('/'))
            {
                self.open = true;
                cx.handled();
                cx.request_frame();
            }
        }
    }
}

#[test]
fn slash_opens_find_and_forwards_only_the_following_text_before_the_next_frame() {
    let mut script = script(|_, _| Search::default());
    let window = script.windows()[0];
    let mut input = Input::default();
    for (symbol, scan) in [('/', 56), ('a', 4), (' ', 44), ('b', 5)] {
        let focused = text_focus(script.handler());
        assert!(!focused);
        for event in press(&mut input, symbol, scan, 0, &symbol.to_string(), focused) {
            script.send(window, event);
        }
    }
    assert!(script.frame(window));
    assert_eq!(script.handler().app().query.text(), "a b");
}

#[test]
fn list_sees_the_shifted_character_without_a_second_text_event() {
    let mut input = Input::default();
    let events: Vec<_> = press(&mut input, 'n', 17, SHIFT, "N", false).collect();
    assert!(
        matches!(&events[..], [Event::Key(down), Event::Key(up)]
        if down.key == Key::Char { base: 'n', typed: 'N' }
        && down.modifiers.shift() && down.text.as_deref() == Some("N")
        && up.state == KeyState::Up && up.text.is_none()),
        "{events:?}"
    );
}

#[test]
fn super_echo_never_consumes_an_independent_commit_across_batches() {
    use crate::linux::{INPUT_BATCH, input_batch};

    for (echo, expected) in [
        (None, "é"),
        (Some("c"), "é"),
        (Some("C"), "é"),
        (Some("c\u{301}"), "c\u{301}é"),
    ] {
        let mut script = script(|_, _| Search {
            open: true,
            ..Search::default()
        });
        let window = script.windows()[0];
        assert!(text_focus(script.handler()));
        let mut input = Input::default();
        let now = Time::from_nanos(1_000_000);
        let down = input.event(stroke(true, 'c' as i32, 6, SUPER), now, true);
        assert!(matches!(&down, Some(Event::Key(k))
            if k.modifiers.meta() && k.code == code::C && k.text.is_none()));
        let up = input.event(stroke(false, 'c' as i32, 6, 0), now, true);
        let text = |s: &str| Some(Event::Text(TextEvent::Commit(s.into()), now));
        // use decoded text here. None stands for an ignored SDL packet.
        let mut queue = std::iter::repeat_n(None, INPUT_BATCH - 1)
            .chain([down])
            .chain(echo.map(text))
            .chain([text("é"), up]);
        let mut next = queue.next();
        let mut count = 0;
        for batch in 0..2 {
            input_batch(
                &mut next,
                || Ok(queue.next()),
                |event| matches!(event, Some(Event::Key(k)) if k.state == KeyState::Down),
                |event, next| {
                    count += 1;
                    let Some(mut event) = event else {
                        return Ok(true);
                    };
                    if let Event::Key(key) = &mut event
                        && let Some(next) = next
                        && let Some(Event::Text(TextEvent::Commit(text), _)) = next
                        && pair_text(key, text, None)
                    {
                        *next = None;
                    }
                    script.send(window, event);
                    Ok(true)
                },
            )
            .unwrap();
            assert!(script.frame(window));
            if batch == 0 {
                assert_eq!(count, INPUT_BATCH);
                assert_eq!(script.handler().app().query.text(), "");
            }
        }
        assert!(next.is_none());
        assert_eq!(script.handler().app().query.text(), expected);
    }
}

#[test]
fn an_unpaired_shortcut_dispatches_as_soon_as_the_queue_is_empty() {
    let mut input = Input::default();
    let mut next = Some(stroke(true, 'c' as i32, 6, SUPER));
    let mut polls = 0;
    let mut delivered = None;
    crate::linux::input_batch(
        &mut next,
        || {
            polls += 1;
            Ok(None)
        },
        |_| true,
        |raw, following| {
            assert!(following.is_none());
            delivered = input.event(raw, Time::default(), true);
            Ok(true)
        },
    )
    .unwrap();
    assert_eq!(polls, 1);
    assert!(matches!(delivered, Some(Event::Key(k)) if k.code == code::C && k.modifiers.meta()));
    let Some(Event::Key(mut up)) =
        input.event(stroke(false, 'c' as i32, 6, 0), Time::default(), true)
    else {
        panic!("missing release");
    };
    assert!(!pair_text(&mut up, "c", None));
}

#[test]
fn text_keys_leave_no_orphan_releases_when_focus_or_modifiers_change() {
    let mut input = Input::default();
    let now = Time::default();
    for (symbol, scan, mask) in [
        ('a' as i32, 4, 0),
        ('q' as i32, 20, CTRL | ALT | MODE),
        (0, 52, 0),
        ((1 << 30) | 0x59, 0x59, 0),
        ('ß' as i32, 0, 0),
        ('q' as i32, 20, RALT | MODE),
    ] {
        assert!(
            input
                .event(stroke(true, symbol, scan, mask), now, true)
                .is_none()
        );
        assert!(
            input
                .event(stroke(false, symbol, scan, 0), now, false)
                .is_none()
        );
    }
    let c = 'c' as i32;
    assert!(input.event(stroke(true, c, 6, CTRL), now, true).is_some());
    assert!(
        matches!(input.event(stroke(false, c, 6, 0), now, true), Some(Event::Key(k)) if k.state == KeyState::Up)
    );
}

#[test]
fn shifted_shortcuts_only_take_their_own_layout_symbol() {
    let mut input = Input::default();
    let events: Vec<_> = press(&mut input, '1', 30, ALT | SHIFT, "?", true).collect();
    assert!(matches!(&events[1], Event::Text(TextEvent::Commit(t), _) if t == "?"));
    let mut key = KeyEvent::new(KeyState::Down, Key::char('3')).with_modifiers(Modifiers::SHIFT);
    assert!(pair_text(&mut key, "£", Some('3')));
    assert_eq!(
        key.key,
        Key::Char {
            base: '3',
            typed: '£'
        }
    );
    assert_eq!(key.text.as_deref(), Some("£"));
    let mut digit = KeyEvent::new(KeyState::Down, Key::char('1'));
    assert!(pair_text(&mut digit, "&", Some('1')));
    assert_eq!(digit.text.as_deref(), Some("&"));
}

#[test]
fn alt_gr_leaves_text_to_the_input_method_when_forwarding() {
    for mask in [RALT | MODE, MODE, CTRL | ALT | MODE] {
        let mut input = Input::default();
        let events: Vec<_> = press(&mut input, 'q', 20, mask, "@", false).collect();
        assert!(matches!(&events[..], [Event::Text(TextEvent::Commit(t), _)] if t == "@"));
    }
}

#[test]
fn repeats_and_modifier_keys_pair_only_delivered_presses() {
    let now = Time::default();
    let mut input = Input::default();
    let mode = (1 << 30) | 0x101;
    assert!(
        matches!(input.event(stroke(true, mode, 257, MODE), now, true), Some(Event::Key(k)) if k.key == Key::Alt)
    );
    assert!(
        input
            .event(stroke(false, mode, 257, 0), now, false)
            .is_some()
    );
    let e = 'e' as i32;
    for mask in [0, CTRL | ALT, CTRL | RALT] {
        for repeat in [false, true] {
            let mut key = stroke(true, e, 8, mask);
            if let SdlEvent::Key { repeat: flag, .. } = &mut key.event {
                *flag = repeat;
            }
            let event = input.event(key, now, true);
            if mask == 0 {
                assert!(event.is_none());
            } else {
                assert!(
                    matches!(event, Some(Event::Key(k)) if k.repeat == repeat && k.modifiers.ctrl() && k.modifiers.alt())
                );
            }
        }
        let up = input.event(stroke(false, e, 8, 0), now, false);
        assert_eq!(up.is_some(), mask != 0);
    }
    for event in [SdlEvent::Hide, SdlEvent::Focus(false)] {
        assert!(input.event(stroke(true, 32, 44, 0), now, false).is_some());
        input.event(
            SdlStamped {
                event,
                modifiers: 0,
                time: std::time::Instant::now(),
            },
            now,
            false,
        );
        assert!(input.event(stroke(false, 32, 44, 0), now, false).is_none());
    }
}

#[test]
fn control_shortcuts_edit_fields_without_inserting_the_shortcut_letter() {
    let mut script = script(|_, _| Search {
        open: true,
        ..Search::default()
    });
    let window = script.windows()[0];
    let mut input = Input::default();
    script.host_mut().clipboard = Some("café".into());
    for (symbol, scan) in [('v', 25), ('a', 4), ('x', 27)] {
        for event in press(&mut input, symbol, scan, CTRL, &symbol.to_string(), true) {
            script.send(window, event);
        }
        assert!(script.frame(window));
        let expected = if symbol == 'x' { "" } else { "café" };
        assert_eq!(script.handler().app().query.text(), expected);
    }
    assert_eq!(script.host().clipboard_writes(), 1);
    assert_eq!(script.host().clipboard.as_deref(), Some("café"));
}

#[test]
fn a_forwarded_paste_can_arrive_after_the_search_field_takes_focus() {
    let mut script = script(|_, _| Search::default());
    let window = script.windows()[0];
    let (paste, requests) = crate::linux::Paste::channel();
    script.handler_mut().paste = Some(Box::new(paste));
    let mut input = Input::default();
    for (key, scan, mask) in [('/', 56, 0), ('v', 25, CTRL)] {
        for event in press(&mut input, key, scan, mask, &key.to_string(), false) {
            script.send(window, event);
        }
    }
    let reply = requests.try_recv().unwrap();
    assert!(script.frame(window));
    assert_eq!(script.handler().focused_node_id(), Some(FIND));
    for _ in 0..4 {
        script.frame(window);
    }
    assert!(!script.frame(window));
    reply.send(Some("selection".into())).unwrap();
    script.host().waker().wake();
    assert!(script.wake_pending());
    assert!(script.frame(window));
    assert_eq!(script.handler().app().query.text(), "selection");
}

#[test]
fn only_the_registered_menu_chord_claims_the_press_and_release() {
    let mut input = Input::default();
    let shortcuts = [(
        ev_host::Shortcut {
            key: 's',
            modifiers: Modifiers::CTRL,
        },
        17,
    )];
    for mask in [CTRL, CTRL | SHIFT, CTRL | RALT] {
        let event = |down| stroke(down, 's' as i32, 22, mask);
        let Some(Event::Key(key)) = input.event(event(true), Time::default(), true) else {
            panic!()
        };
        let command = input.menu_command(22, &key, &shortcuts);
        assert_eq!(command, (mask == CTRL).then_some(17));
        assert_eq!(
            input.event(event(false), Time::default(), true).is_some(),
            mask != CTRL
        );
    }
}

#[test]
fn a_menu_repeat_cannot_take_the_release_of_an_app_press() {
    let mut input = Input::default();
    let now = Time::default();
    let shortcuts = [(
        ev_host::Shortcut {
            key: 's',
            modifiers: Modifiers::CTRL,
        },
        17,
    )];
    assert!(
        input
            .event(stroke(true, 's' as i32, 22, 0), now, false)
            .is_some()
    );
    let repeat = KeyEvent::new(KeyState::Down, Key::char('s'))
        .with_modifiers(Modifiers::CTRL)
        .with_repeat();
    let Some(Event::Key(key)) = input.key(repeat, 22, CTRL, false) else {
        panic!()
    };
    assert_eq!(input.menu_command(22, &key, &shortcuts), None);
    assert!(
        input
            .event(stroke(false, 's' as i32, 22, CTRL), now, false)
            .is_some()
    );
}

/// Num lock is on.
const NUM: u16 = 0x1000;

fn keypad_stroke(down: bool, scan: i32, modifiers: u16) -> SdlStamped {
    stroke(down, (1 << 30) | scan, scan, modifiers)
}

#[test]
fn keypad_keys_move_the_caret_unless_they_type() {
    let mut query = TextFieldState::new();
    query.set_text("abcd");
    let mut script = script(|_, _| Search { open: true, query });
    let window = script.windows()[0];
    let mut input = Input::default();
    // a press, maybe a repeat with num lock and Shift as they are then, and
    // the release. SDL queues the text of a stroke right after it.
    let mut hold = |scan: i32, strokes: &[(u16, &str)]| {
        for (n, &(mask, text)) in strokes.iter().enumerate() {
            let mut press = keypad_stroke(true, scan, mask);
            if let SdlEvent::Key { repeat, .. } = &mut press.event {
                *repeat = n > 0;
            }
            let queued = (!text.is_empty()).then_some(text);
            let used = input.keypad(&mut press, queued);
            let press = input.event(press, Time::default(), true);
            let commit = Event::Text(TextEvent::Commit(text.into()), Time::default());
            let typed = (queued.is_some() && !used).then_some(commit);
            for event in [press, typed].into_iter().flatten() {
                script.send(window, event);
            }
        }
        let mut release = keypad_stroke(false, scan, strokes[strokes.len() - 1].0);
        assert!(!input.keypad(&mut release, None));
        let release = input.event(release, Time::default(), true);
        if let Some(release) = release {
            script.send(window, release);
        }
        script.frame(window);
        let query = &script.handler().app().query;
        (query.text().to_owned(), query.selection())
    };
    let at = |text: &str, anchor, caret| (text.to_owned(), (anchor, caret));
    let mut tap = |scan, mask, text| hold(scan, &[(mask, text)]);
    assert_eq!(tap(0x5f, 0, ""), at("abcd", 0, 0), "7 is Home");
    assert_eq!(tap(0x5e, 0, ""), at("abcd", 1, 1), "6 is Right");
    assert_eq!(tap(0x5e, 0, ""), at("abcd", 2, 2));
    assert_eq!(tap(0x5c, 0, ""), at("abcd", 1, 1), "4 is Left");
    assert_eq!(tap(0x63, 0, ""), at("acd", 1, 1), "the period deletes");
    // Shift turns num lock around, and selects where that moves the caret
    assert_eq!(tap(0x5e, NUM | SHIFT, ""), at("acd", 1, 2));
    assert_eq!(tap(0x5e, SHIFT, ""), at("acd", 1, 3));
    assert_eq!(tap(0x5c, 0, ""), at("acd", 1, 1));
    // text wins, and is there once
    assert_eq!(tap(0x5e, NUM, "6"), at("a6cd", 2, 2));
    assert_eq!(tap(0x5e, SHIFT, "6"), at("a66cd", 3, 3));
    assert_eq!(tap(0x63, NUM, ","), at("a66,cd", 4, 4));
    // a key that types nothing with num lock on is no motion either
    assert_eq!(tap(0x5e, NUM, ""), at("a66,cd", 4, 4));
    assert_eq!(tap(0x59, 0, ""), at("a66,cd", 6, 6), "1 is End");

    // num lock changes while the key is held: a repeat moves or types, as
    // the press did, and never both
    assert_eq!(hold(0x5c, &[(0, ""), (NUM, "4")]), at("a66,cd", 4, 4));
    let shift = [(NUM | SHIFT, ""), (NUM, "4")];
    assert_eq!(hold(0x5c, &shift), at("a66,cd", 3, 3));
    assert_eq!(hold(0x5e, &[(NUM, "6"), (0, "")]), at("a666,cd", 4, 4));
    assert_eq!(hold(0x63, &[(0, ""), (NUM, ",")]), at("a666d", 4, 4));
    // text of an input method is its own, whatever key repeats before it
    assert_eq!(hold(0x5c, &[(0, ""), (NUM, "東京")]), at("a6東京66d", 8, 8));
    assert_eq!(hold(0x5c, &[(0, ""), (NUM, "東")]), at("a6東東京66d", 5, 5));
    assert_eq!(hold(0x5f, &[(0, ""), (NUM, "9")]), at("9a6東東京66d", 1, 1));
    assert_eq!(hold(0x5f, &[(0, ""), (NUM, "7")]), at("9a6東東京66d", 0, 0));
    assert_eq!(hold(0x63, &[(0, ""), (NUM, " ")]), at(" 6東東京66d", 1, 1));
}

#[test]
fn a_keypad_key_keeps_its_meaning_until_it_goes_up() {
    let mut input = Input::default();
    let mut send = |down: bool, repeat: bool, scan: i32, mask: u16, text: Option<&str>| {
        let mut sdl = keypad_stroke(down, scan, mask);
        if let SdlEvent::Key { repeat: r, .. } = &mut sdl.event {
            *r = repeat;
        }
        input.keypad(&mut sdl, text);
        let Some(Event::Key(key)) = input.event(sdl, Time::default(), false) else {
            panic!("a key event");
        };
        (key.key, key.state)
    };
    let positions = [
        (0x59, Key::End),
        (0x5a, Key::Down),
        (0x5b, Key::PageDown),
        (0x5c, Key::Left),
        (0x5e, Key::Right),
        (0x5f, Key::Home),
        (0x60, Key::Up),
        (0x61, Key::PageUp),
        (0x63, Key::Delete),
    ];
    for (scan, key) in positions {
        // num lock goes on, or Shift goes up, while the key is held
        for (before, after) in [(0, NUM), (NUM | SHIFT, NUM)] {
            assert_eq!(send(true, false, scan, before, None), (key, KeyState::Down));
            assert_eq!(
                send(true, true, scan, after, Some("1")),
                (key, KeyState::Down)
            );
            assert_eq!(send(false, false, scan, after, None), (key, KeyState::Up));
        }
        // and num lock goes off while a digit is held
        let (digit, _) = send(true, false, scan, NUM, Some("1"));
        assert!(matches!(digit, Key::Other(_)), "{digit:?}");
        assert_eq!(send(true, true, scan, 0, None), (digit, KeyState::Down));
        assert_eq!(send(false, false, scan, 0, None), (digit, KeyState::Up));
    }
}
