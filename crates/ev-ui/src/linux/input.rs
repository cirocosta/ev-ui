use ev_draw::linux_egl::{SdlEvent, SdlStamped};
use ev_host::{
    Button, Event, Key, KeyEvent, KeyState, Modifiers, Pointer, PointerKind, Scroll, ScrollUnit,
    TextEvent, Time,
};

#[derive(Default)]
pub(super) struct Input {
    left: bool,
}

#[allow(clippy::cast_precision_loss)] // Window pixels fit in f32 exactly.
impl Input {
    pub(super) fn event(
        &mut self,
        SdlStamped { event, modifiers }: SdlStamped,
        now: Time,
    ) -> Option<Event> {
        let modifiers = mods(modifiers);
        Some(match event {
            SdlEvent::Text(text) => Event::Text(TextEvent::Commit(text.as_str().into()), now),
            SdlEvent::Key {
                down,
                symbol,
                repeat,
                ..
            } => Event::Key(KeyEvent {
                modifiers,
                repeat,
                time: now,
                ..KeyEvent::new(
                    if down { KeyState::Down } else { KeyState::Up },
                    key(symbol)?,
                )
            }),
            SdlEvent::Reveal => Event::Visibility(true),
            SdlEvent::Hide => {
                self.left = false;
                Event::Visibility(false)
            }
            SdlEvent::Focus(focused) => {
                if !focused {
                    self.left = false;
                }
                Event::Focus(focused)
            }
            SdlEvent::Motion(x, y) => {
                let mut event = Pointer::new(PointerKind::Moved, (x as f32, y as f32));
                event.button = self.left.then_some(Button::Left);
                event.modifiers = modifiers;
                event.time = now;
                Event::Pointer(event)
            }
            SdlEvent::Button {
                down,
                button,
                clicks,
                at: (x, y),
            } => {
                let button = match button {
                    1 => {
                        self.left = down;
                        Button::Left
                    }
                    2 => Button::Other(2),
                    3 => Button::Right,
                    _ => return None,
                };
                Event::Pointer(Pointer {
                    kind: if down {
                        PointerKind::Down
                    } else {
                        PointerKind::Up
                    },
                    position: (x as f32, y as f32),
                    button: Some(button),
                    clicks,
                    modifiers,
                    time: now,
                })
            }
            SdlEvent::Wheel { delta, at: (x, y) } => Event::Scroll(Scroll {
                position: (x as f32, y as f32),
                modifiers,
                time: now,
                ..Scroll::new(delta, ScrollUnit::Lines)
            }),
            SdlEvent::Close => Event::CloseRequested,
            _ => return None,
        })
    }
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
    // SDL_SCANCODE_TO_KEYCODE uses bit 30 for non-character keys.
    const SCAN: i32 = 1 << 30;
    Some(match symbol {
        8 => Key::Backspace,
        9 => Key::Tab,
        13 => Key::Enter,
        27 => Key::Escape,
        32 => Key::Space,
        127 => Key::Delete,
        n if n == SCAN | 0x58 => Key::Enter,
        n if n == SCAN | 0x4a => Key::Home,
        n if n == SCAN | 0x4d => Key::End,
        n if n == SCAN | 0x4b => Key::PageUp,
        n if n == SCAN | 0x4e => Key::PageDown,
        n if n == SCAN | 0x4c => Key::Delete,
        n if n == SCAN | 0x4f => Key::Right,
        n if n == SCAN | 0x50 => Key::Left,
        n if n == SCAN | 0x51 => Key::Down,
        n if n == SCAN | 0x52 => Key::Up,
        33..=126 => Key::char(char::from_u32(u32::try_from(symbol).ok()?)?),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn focus_loss_ends_the_held_pointer_and_keeps_monotonic_input_timestamps() {
        let mut input = Input::default();
        let now = Time::from_nanos(20);
        let at = |event| SdlStamped {
            event,
            modifiers: 1,
        };
        let down = at(SdlEvent::Button {
            down: true,
            button: 1,
            clicks: 1,
            at: (9, 13),
        });
        assert!(matches!(input.event(down, now), Some(Event::Pointer(p))
            if p.kind == PointerKind::Down && p.modifiers.shift() && p.time == now));
        assert!(
            matches!(input.event(at(SdlEvent::Motion(12,14)), now), Some(Event::Pointer(p))
            if p.button == Some(Button::Left))
        );
        assert!(matches!(
            input.event(at(SdlEvent::Focus(false)), now),
            Some(Event::Focus(false))
        ));
        assert!(
            matches!(input.event(at(SdlEvent::Motion(12,14)), now), Some(Event::Pointer(p))
            if p.button.is_none())
        );
    }

    #[test]
    fn return_keypad_enter_shift_tab_space_and_close_map_to_the_driver() {
        for (symbol, expected) in [
            (13, Key::Enter),
            ((1 << 30) | 0x58, Key::Enter),
            (9, Key::Tab),
            (32, Key::Space),
        ] {
            let mut input = Input::default();
            let event = SdlStamped {
                event: SdlEvent::Key {
                    down: true,
                    symbol,
                    scancode: 0,
                    modifiers: 1,
                    repeat: false,
                },
                modifiers: 1,
            };
            assert!(
                matches!(input.event(event,Time::default()),Some(Event::Key(k)) if k.key==expected && k.modifiers.shift() && k.text.is_none())
            );
        }
        assert!(matches!(
            Input::default().event(
                SdlStamped {
                    event: SdlEvent::Close,
                    modifiers: 0
                },
                Time::default()
            ),
            Some(Event::CloseRequested)
        ));
    }
}
