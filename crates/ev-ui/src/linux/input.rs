use ev_draw::linux_egl::{SdlEvent, SdlStamped};
use ev_host::{
    Button, Event, Key, KeyEvent, KeyState, Modifiers, Pointer, PointerKind, Scroll, ScrollUnit,
    TextEvent, Time, code,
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
                scancode,
                repeat,
                ..
            } => Event::Key(key_event(down, symbol, scancode, repeat, modifiers, now)),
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

fn key_event(
    down: bool,
    symbol: i32,
    scancode: i32,
    repeat: bool,
    modifiers: Modifiers,
    now: Time,
) -> KeyEvent {
    let code = hardware_code(scancode);
    let key = match scancode {
        0xe0 | 0xe4 => Key::Control,
        0xe1 | 0xe5 => Key::Shift,
        0xe2 | 0xe6 => Key::Alt,
        0xe3 | 0xe7 => Key::Meta,
        0x39 => Key::CapsLock,
        _ => key(symbol)
            .unwrap_or_else(|| Key::Other(u16::try_from(scancode).unwrap_or(code::UNKNOWN))),
    };
    KeyEvent {
        code,
        modifiers,
        repeat,
        time: now,
        // SDL_TEXTINPUT is authoritative; never insert again from KeyDown.
        ..KeyEvent::new(if down { KeyState::Down } else { KeyState::Up }, key)
    }
}

fn hardware_code(scan: i32) -> u16 {
    const LETTERS: [u16; 26] = [
        code::A,
        code::B,
        code::C,
        code::D,
        code::E,
        code::F,
        code::G,
        code::H,
        code::I,
        code::J,
        code::K,
        code::L,
        code::M,
        code::N,
        code::O,
        code::P,
        code::Q,
        code::R,
        code::S,
        code::T,
        code::U,
        code::V,
        code::W,
        code::X,
        code::Y,
        code::Z,
    ];
    const DIGITS: [u16; 10] = [
        code::DIGIT_1,
        code::DIGIT_2,
        code::DIGIT_3,
        code::DIGIT_4,
        code::DIGIT_5,
        code::DIGIT_6,
        code::DIGIT_7,
        code::DIGIT_8,
        code::DIGIT_9,
        code::DIGIT_0,
    ];
    match scan {
        0x04..=0x1d => LETTERS[usize::try_from(scan - 0x04).expect("bounded scan code")],
        0x1e..=0x27 => DIGITS[usize::try_from(scan - 0x1e).expect("bounded scan code")],
        0x28 => code::RETURN,
        0x29 => code::ESCAPE,
        0x2a => code::BACKSPACE,
        0x2b => code::TAB,
        0x2c => code::SPACE,
        0x2d => code::MINUS,
        0x2e => code::EQUAL,
        0x2f => code::LEFT_BRACKET,
        0x30 => code::RIGHT_BRACKET,
        0x31 => code::BACKSLASH,
        0x33 => code::SEMICOLON,
        0x34 => code::QUOTE,
        0x35 => code::BACKQUOTE,
        0x36 => code::COMMA,
        0x37 => code::PERIOD,
        0x38 => code::SLASH,
        0x4a => code::HOME,
        0x4b => code::PAGE_UP,
        0x4c => code::FORWARD_DELETE,
        0x4d => code::END,
        0x4e => code::PAGE_DOWN,
        0x4f => code::ARROW_RIGHT,
        0x50 => code::ARROW_LEFT,
        0x51 => code::ARROW_DOWN,
        0x52 => code::ARROW_UP,
        0x58 => code::KEYPAD_ENTER,
        _ => code::UNKNOWN,
    }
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
        _ => Key::char(char::from_u32(u32::try_from(symbol).ok()?).filter(|c| !c.is_control())?),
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
    #[test]
    fn physical_codes_and_modifier_releases_survive_the_sdl_mapping() {
        let now = Time::default();
        let c = key_event(true, 'с' as i32, 6, false, Modifiers::META, now);
        assert_eq!(c.code, code::C);
        assert_eq!(c.key, Key::char('с'));
        assert!(
            c.text.is_none(),
            "SDL_TEXTINPUT supplies the only insertion"
        );
        let shift = key_event(false, (1 << 30) | 0xe1, 0xe1, false, Modifiers::NONE, now);
        assert_eq!(shift.key, Key::Shift);
        assert_eq!(shift.state, KeyState::Up);
        assert!(!shift.modifiers.shift());
    }
}
