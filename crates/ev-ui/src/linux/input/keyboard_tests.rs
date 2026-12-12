use std::sync::Arc;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::render::NullRenderer;
use ev_draw::text::{FixedShaper, ShapeCache};
use ev_host::{Script, WindowOptions};

use super::*;
use crate::grid::{GridCursor, GridEvent, GridLines, GridStyle, GridView, LineBuf};
use crate::{Id, NullPresenter, Theme, Ui};

const CTRL: u16 = 0x0040;
const ALT: u16 = 0x0100;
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

#[test]
fn focused_grid_receives_each_printable_press_or_shortcut_once() {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 14);
    let atlas = Atlas::default();
    let renderer = NullRenderer::new(arena.clone(), heap, atlas.clone());
    let grid = GridView::new(
        Id::new("grid"),
        Arc::new(FixedShaper),
        Arc::new(ShapeCache::default()),
        atlas.clone(),
        arena.clone(),
        GridStyle::default(),
    );
    let mut script = Script::new(Driver::new(
        Terminal(grid),
        NullPresenter(renderer),
        Arc::new(FixedShaper),
        atlas,
        arena,
        WindowOptions::default(),
        Theme::dark(&FixedShaper),
    ));
    let window = script.windows()[0];
    assert!(script.frame(window));
    let mut input = Input::default();
    let now = Time::default();
    for (symbol, scan, mask, text) in [
        ('a', 4, 0, "a"),
        ('1', 30, 1, "!"),
        (' ', 44, 0, " "),
        ('q', 20, MODE, "@"),
        ('c', 6, CTRL, "c"),
        ('b', 5, ALT, "b"),
        ('c', 6, SUPER, "c"),
    ] {
        let focused = text_focus(script.handler());
        assert!(focused);
        let key = |down| stroke(down, symbol as i32, scan, mask);
        if let Some(event) = input.event(key(true), now, focused) {
            script.send(window, event);
        }
        if let Some(event) = input.commit(text, now) {
            script.send(window, event);
        }
        if let Some(event) = input.event(key(false), now, focused) {
            script.send(window, event);
        }
    }
    assert!(script.frame(window));
    let events: Vec<_> = script.handler_mut().app_mut().0.take_events().collect();
    assert_eq!(
        events,
        [
            GridEvent::Text("a".into()),
            GridEvent::Text("!".into()),
            GridEvent::Text(" ".into()),
            GridEvent::Text("@".into()),
            GridEvent::Key {
                name: "c".into(),
                text: String::new(),
                modifiers: 4
            },
            GridEvent::Key {
                name: "b".into(),
                text: String::new(),
                modifiers: 2
            },
        ]
    );
}

#[test]
fn super_echo_never_consumes_an_independent_commit_across_batches() {
    let now = Time::from_nanos(1_000_000);
    for echo in [None, Some("c"), Some("C")] {
        let mut input = Input::default();
        for _ in 1..crate::linux::INPUT_BATCH {
            let other = SdlStamped {
                event: SdlEvent::Other,
                modifiers: 0,
            };
            assert!(input.event(other, now, true).is_none());
        }
        let down = stroke(true, 'c' as i32, 6, SUPER);
        assert!(matches!(input.event(down, now, true), Some(Event::Key(k))
            if k.modifiers.meta() && k.code == code::C));
        input.end_batch(true);
        if let Some(echo) = echo {
            assert!(input.commit(echo, now).is_none());
        }
        assert!(
            matches!(input.commit("é", now), Some(Event::Text(TextEvent::Commit(t), _)) if t == "é")
        );
        assert!(input.commit("c", now).is_some());
    }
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
        ('q' as i32, 20, 0x0200),
    ] {
        assert!(
            input
                .event(stroke(true, symbol, scan, mask), now, true)
                .is_none()
        );
        input.end_batch(false);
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
fn shortcut_echo_expires_on_queue_drain_or_any_intervening_event() {
    let now = Time::default();
    let c = 'c' as i32;
    for next in [
        None,
        Some(stroke(false, c, 6, 0).event),
        Some(stroke(true, 'a' as i32, 4, 0).event),
        Some(SdlEvent::Motion(5, 9)),
        Some(SdlEvent::Hide),
        Some(SdlEvent::Focus(false)),
    ] {
        let mut input = Input::default();
        assert!(input.event(stroke(true, c, 6, SUPER), now, true).is_some());
        if let Some(event) = next {
            input.event(
                SdlStamped {
                    event,
                    modifiers: 0,
                },
                now,
                true,
            );
        } else {
            input.end_batch(false);
        }
        assert!(input.commit("c", now).is_some(), "{next:?}");
    }
    let mut input = Input::default();
    input.event(stroke(true, c, 6, SUPER), now, true);
    assert!(input.commit("c\u{301}", now).is_some());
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
    for mask in [0, CTRL | ALT] {
        for repeat in [false, true] {
            let mut key = stroke(true, e, 8, mask);
            if let SdlEvent::Key { repeat: flag, .. } = &mut key.event {
                *flag = repeat;
            }
            let event = input.event(key, now, true);
            if mask == 0 {
                assert!(event.is_none());
                assert!(input.commit("é", now).is_some());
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
        assert!(input.commit(" ", now).is_none());
        input.event(
            SdlStamped {
                event,
                modifiers: 0,
            },
            now,
            false,
        );
        assert!(input.event(stroke(false, 32, 44, 0), now, false).is_none());
    }
}
