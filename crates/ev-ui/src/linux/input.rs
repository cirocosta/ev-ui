use ev_draw::linux_egl::{SdlEvent, SdlStamped};
use ev_host::{
    Button, Event, Key, KeyEvent, KeyState, Modifiers, Pointer, PointerKind, Scroll, ScrollUnit,
    TextEvent, Time, code,
};

use crate::{App, Driver, Presenter, Role};

pub(super) fn text_focus(driver: &Driver<impl App, impl Presenter>) -> bool {
    driver
        .focused_node_id()
        .and_then(|id| driver.geometry().get(id))
        .is_some_and(|node| matches!(node.role(), Role::TextField | Role::SecureTextField))
}

#[derive(Default)]
pub(super) struct Input {
    left: bool,
    // one bit per SDL scancode, for downs the driver actually received.
    held: [u64; 8],
    menu: [u64; 8],
    // one bit per keypad position, for keys that went down to move the caret.
    keypad: u16,
}

#[allow(clippy::cast_precision_loss)] // Window pixels fit in f32 exactly.
impl Input {
    fn key(&mut self, event: KeyEvent, scancode: i32, raw: u16, text_focus: bool) -> Option<Event> {
        let scan = usize::try_from(scancode).ok()?;
        let word = self.held.get_mut(scan / 64)?;
        let bit = 1_u64 << (scan % 64);
        if event.state == KeyState::Up {
            self.menu[scan / 64] &= !bit;
            if *word & bit == 0 {
                return None;
            }
            *word &= !bit;
        } else {
            const KMOD_MODE: u16 = 0x4000;
            if event.repeat && self.menu[scan / 64] & bit != 0 {
                return None;
            }
            self.menu[scan / 64] &= !bit;
            let alt_gr = raw & KMOD_MODE != 0;
            let m = event.modifiers;
            let shortcut = m.meta() || !alt_gr && (m.ctrl() || m.alt());
            if (text_focus || alt_gr) && !shortcut && printable(event.key) {
                // SDL owns this press, including dead keys with no commit.
                return None;
            }
            *word |= bit;
        }
        Some(Event::Key(event))
    }

    pub(super) fn menu_command(
        &mut self,
        scancode: i32,
        key: &KeyEvent,
        shortcuts: &[(ev_host::Shortcut, u32)],
    ) -> Option<u32> {
        let m = key.modifiers;
        if key.repeat || shortcuts.is_empty() || !(m.ctrl() || m.meta()) || (m.ctrl() && m.alt()) {
            return None;
        }
        let base = key.key.base_char()?;
        let (_, id) = shortcuts
            .iter()
            .find(|(s, _)| s.modifiers == m && s.key.to_lowercase().eq(base.to_lowercase()))?;
        // The menu owns this press, including its matching release.
        let scan = usize::try_from(scancode).ok()?;
        let bit = 1 << (scan % 64);
        *self.held.get_mut(scan / 64)? &= !bit;
        self.menu[scan / 64] |= bit;
        Some(*id)
    }

    /// SDL names a keypad key by its position alone, whatever num lock says.
    /// it moves the caret with num lock off, or with Shift, unless the
    /// layout still typed a character. a key keeps its meaning until it
    /// goes up, whatever happens to num lock and Shift meanwhile. returns
    /// whether `text`, queued with the key, is only its digit or separator:
    /// a repeat that still moves the caret must not type that as well.
    pub(super) fn keypad(&mut self, sdl: &mut SdlStamped, text: Option<&str>) -> bool {
        const KMOD_NUM: u16 = 0x1000;
        let SdlEvent::Key {
            down,
            scancode,
            symbol,
            repeat,
            ..
        } = &mut sdl.event
        else {
            return false;
        };
        // positions 1 to 9, 0 and the period, as the navigation scancodes.
        // 5 and 0 (Insert) move nothing.
        let scan = match *scancode {
            0x59 => 0x4d,
            0x5a => 0x51,
            0x5b => 0x4e,
            0x5c => 0x50,
            0x5e => 0x4f,
            0x5f => 0x4a,
            0x60 => 0x52,
            0x61 => 0x4b,
            0x63 => 0x4c,
            _ => return false,
        };
        let bit = 1_u16 << (*scancode - 0x59);
        if *down && !*repeat {
            let moves = sdl.modifiers & KMOD_NUM == 0 || mods(sdl.modifiers).shift();
            self.keypad &= !bit;
            if moves && text.is_none() {
                self.keypad |= bit;
            }
        }
        let moves = self.keypad & bit != 0;
        if moves {
            *symbol = (1 << 30) | scan;
        }
        if !*down {
            self.keypad &= !bit;
        }
        // the decimal key types what the locale uses. the same character
        // from an input method right after a repeat looks just like this.
        let own: &[&str] = match *scancode {
            0x59 => &["1"],
            0x5a => &["2"],
            0x5b => &["3"],
            0x5c => &["4"],
            0x5e => &["6"],
            0x5f => &["7"],
            0x60 => &["8"],
            0x61 => &["9"],
            _ => &[".", ",", "\u{66b}"],
        };
        moves && *down && text.is_some_and(|text| own.contains(&text))
    }

    pub(super) fn event(
        &mut self,
        SdlStamped {
            event,
            modifiers: raw,
            ..
        }: SdlStamped,
        time: Time,
        text_focus: bool,
    ) -> Option<Event> {
        let modifiers = mods(raw);
        Some(match event {
            SdlEvent::Editing {
                text,
                start,
                length,
            } => Event::Text(composition(text, start, length), time),
            SdlEvent::Text(text) => Event::Text(TextEvent::Commit(text.as_str().into()), time),
            SdlEvent::Key {
                down,
                symbol,
                scancode,
                repeat,
                ..
            } => {
                let key = key_event(down, symbol, scancode, repeat, modifiers, time);
                return self.key(key, scancode, raw, text_focus);
            }
            SdlEvent::Reveal => Event::Visibility(true),
            SdlEvent::Hide => {
                *self = Self::default();
                Event::Visibility(false)
            }
            SdlEvent::Focus(focused) => {
                if !focused {
                    *self = Self::default();
                }
                Event::Focus(focused)
            }
            SdlEvent::Leave => {
                let mut event = Pointer::new(PointerKind::Left, (0.0, 0.0));
                event.modifiers = modifiers;
                event.time = time;
                Event::Pointer(event)
            }
            SdlEvent::Motion(x, y) => {
                let mut event = Pointer::new(PointerKind::Moved, (x as f32, y as f32));
                event.button = self.left.then_some(Button::Left);
                event.modifiers = modifiers;
                event.time = time;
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
                    time,
                })
            }
            SdlEvent::Wheel {
                delta: (right, up),
                at: (x, y),
            } => Event::Scroll(Scroll {
                position: (x as f32, y as f32),
                modifiers,
                time,
                // SDL says where the view goes sideways, and the host
                // where the content goes. the two agree on the vertical.
                ..Scroll::new((-right, up), ScrollUnit::Lines)
            }),
            SdlEvent::Close => Event::CloseRequested,
            _ => return None,
        })
    }
}

// SDL editing offsets count characters. host ranges count UTF-16 units.
// unknown cursor positions default to the end, unknown lengths to zero.
fn composition(text: String, start: i32, length: i32) -> TextEvent {
    if text.is_empty() {
        return TextEvent::CancelCompose;
    }
    let mut chars = text.chars();
    let anchor: usize = chars
        .by_ref()
        .take(usize::try_from(start).unwrap_or(usize::MAX))
        .map(char::len_utf16)
        .sum();
    let selected: usize = chars
        .take(usize::try_from(length).unwrap_or(0))
        .map(char::len_utf16)
        .sum();
    TextEvent::Compose {
        text,
        selection: (anchor, anchor + selected),
        replacement: None,
    }
}

// SDL's X11 backend queues a press and its text together. merge just a
// matching single character so handling the key also handles its text.
// independent input method commits still get their own event.
pub(super) fn pair_text(key: &mut KeyEvent, text: &str, symbol: Option<char>) -> bool {
    if key.state != KeyState::Down {
        return false;
    }
    let mut chars = text.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return false;
    };
    let m = key.modifiers;
    match &mut key.key {
        Key::Char { base, typed }
            if symbol == Some(*base) || base.to_lowercase().eq(c.to_lowercase()) =>
        {
            *typed = c;
        }
        Key::Space if c == ' ' => {}
        _ => return false,
    }
    if !(m.meta() || m.ctrl() || m.alt()) {
        key.text = Some(text.into());
    }
    true
}

fn printable(key: Key) -> bool {
    // dead keys and keypad keys may carry only an SDL scancode. include
    // alphanumeric, punctuation, keypad and international positions.
    matches!(
        key,
        Key::Char { .. }
            | Key::Space
            | Key::Other(0 | 4..=39 | 44..=56 | 84..=87 | 89..=100 | 103 | 133..=143)
    )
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
    time: Time,
) -> KeyEvent {
    let code = hardware_code(scancode);
    let key = match scancode {
        0xe0 | 0xe4 => Key::Control,
        0xe1 | 0xe5 => Key::Shift,
        0xe2 | 0xe6 | 257 => Key::Alt, // includes SDL_SCANCODE_MODE
        0xe3 | 0xe7 => Key::Meta,
        0x39 => Key::CapsLock,
        0x3a..=0x45 => Key::F(u8::try_from(scancode - 0x39).expect("bounded function key")),
        _ => key(symbol)
            .unwrap_or_else(|| Key::Other(u16::try_from(scancode).unwrap_or(code::UNKNOWN))),
    };
    KeyEvent {
        code,
        modifiers,
        repeat,
        time,
        // only a paired SDL_TEXTINPUT can supply text.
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
mod keyboard_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn editing_offsets_use_utf16_and_empty_preedit_cancels() {
        for (start, length, expected) in [
            (1, 1, (1, 3)),
            (2, -1, (3, 3)),
            (-1, -1, (4, 4)),
            (1, 99, (1, 4)),
        ] {
            assert!(matches!(composition("a𐐀é".into(), start, length),
                TextEvent::Compose { selection, replacement: None, .. } if selection == expected));
        }
        assert!(matches!(
            composition(String::new(), 0, 0),
            TextEvent::CancelCompose
        ));
    }

    #[test]
    fn focus_loss_ends_the_held_pointer_and_keeps_monotonic_input_timestamps() {
        let mut input = Input::default();
        let now = Time::from_nanos(20);
        let at = |event| SdlStamped {
            event,
            modifiers: 1,
            time: std::time::Instant::now(),
        };
        let down = at(SdlEvent::Button {
            down: true,
            button: 1,
            clicks: 1,
            at: (9, 13),
        });
        assert!(
            matches!(input.event(down, now, false), Some(Event::Pointer(p))
            if p.kind == PointerKind::Down && p.modifiers.shift() && p.time == now)
        );
        assert!(
            matches!(input.event(at(SdlEvent::Motion(12,14)), now, false), Some(Event::Pointer(p))
            if p.button == Some(Button::Left))
        );
        assert!(matches!(
            input.event(at(SdlEvent::Focus(false)), now, false),
            Some(Event::Focus(false))
        ));
        assert!(
            matches!(input.event(at(SdlEvent::Motion(12,14)), now, false), Some(Event::Pointer(p))
            if p.button.is_none())
        );
    }

    #[test]
    fn wheels_report_how_far_the_content_moves() {
        // SDL counts right and away from the user as positive.
        for (sdl, content) in [
            ((1.0, 0.0), (-1.0, 0.0)),
            ((-0.5, 0.0), (0.5, 0.0)),
            ((0.0, 1.0), (0.0, 1.0)),
            ((0.0, -2.0), (0.0, -2.0)),
            ((0.75, -1.25), (-0.75, -1.25)),
        ] {
            let wheel = SdlStamped {
                event: SdlEvent::Wheel {
                    delta: sdl,
                    at: (3, 4),
                },
                modifiers: 0,
                time: std::time::Instant::now(),
            };
            let Some(Event::Scroll(scroll)) = Input::default().event(wheel, Time::default(), false)
            else {
                panic!("a wheel event scrolls");
            };
            assert_eq!(scroll.delta, content);
            assert_eq!(scroll.position, (3.0, 4.0));
        }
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
                time: std::time::Instant::now(),
            };
            assert!(
                matches!(input.event(event,Time::default(),false),Some(Event::Key(k)) if k.key==expected && k.modifiers.shift() && k.text.is_none())
            );
        }
        assert!(matches!(
            Input::default().event(
                SdlStamped {
                    event: SdlEvent::Close,
                    modifiers: 0,
                    time: std::time::Instant::now(),
                },
                Time::default(),
                false
            ),
            Some(Event::CloseRequested)
        ));
    }

    #[test]
    fn function_key_scans_name_the_press_and_release() {
        for n in 1_u8..=12 {
            let scan = 57 + i32::from(n);
            for down in [true, false] {
                let symbol = (1 << 30) | scan;
                let key = key_event(down, symbol, scan, false, Modifiers::CTRL, Time::default());
                assert_eq!(key.key, Key::F(n));
                assert!(key.modifiers.ctrl());
                assert_eq!(key.state == KeyState::Down, down);
            }
        }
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
