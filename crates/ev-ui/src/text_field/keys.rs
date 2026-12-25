//! Text field keys to commands.
//!
//! A `Key` event reaches a field when the input method did not take the
//! key. This module resolves commands. The field handles any key text
//! and passes unused commands on to the application.
//!
//! Letter shortcuts match the character the layout gives the key when it
//! is a Latin letter, and the key's physical position otherwise, so that
//! Cmd-C works on a Cyrillic layout and on Dvorak both.

use ev_host::{Key, KeyEvent, Modifiers, code};

use super::Submit;

/// How far a move goes.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum Motion {
    Char,
    Word,
    /// The start or end of the visual line.
    Edge,
    /// One visual line.
    Line,
    /// The start or end of the text.
    Doc,
    /// The visible lines of the field.
    Page,
}

/// What a delete takes.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum Unit {
    Char,
    Word,
    /// Back to the start of the visual line.
    Line,
}

/// What a key asks of a field.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum Cmd {
    Move {
        motion: Motion,
        forward: bool,
        extend: bool,
    },
    DeleteBack(Unit),
    DeleteForward(Unit),
    /// Ctrl-K: the selection, or to the end of the paragraph.
    Kill,
    SelectAll,
    Copy,
    Cut,
    Paste,
    Undo,
    Redo,
    Newline,
    Submit,
    Tab,
    Escape,
}

/// What a field wants from keys that depends on its style.
#[derive(Copy, Clone, Debug)]
pub(super) struct Rules {
    pub submit: Submit,
    pub single_line: bool,
    pub wants_tabs: bool,
}

/// The letter a key stands for: its character when that is a Latin
/// letter, else the letter at its physical place.
pub(super) fn letter(k: &KeyEvent) -> Option<char> {
    if let Key::Char { base, .. } = k.key
        && base.is_ascii_alphabetic()
    {
        return Some(base.to_ascii_lowercase());
    }
    match k.code {
        code::A => Some('a'),
        code::C => Some('c'),
        code::K => Some('k'),
        code::V => Some('v'),
        code::X => Some('x'),
        code::Z => Some('z'),
        _ => None,
    }
}

fn enter(m: Modifiers, rules: Rules) -> Option<Cmd> {
    if m.ctrl() {
        return None;
    }
    let newline = (!rules.single_line).then_some(Cmd::Newline);
    match rules.submit {
        Submit::Enter if m.meta() => None,
        Submit::Enter if m.shift() || m.alt() => newline,
        Submit::Enter => Some(Cmd::Submit),
        Submit::CmdEnter if m.meta() && !m.alt() => Some(Cmd::Submit),
        Submit::CmdEnter | Submit::Never if m.meta() => None,
        Submit::CmdEnter | Submit::Never => newline,
    }
}

/// The command a key press is, if it is one.
pub(super) fn resolve(k: &KeyEvent, rules: Rules) -> Option<Cmd> {
    let m = k.modifiers;
    let (shift, ctrl, alt, meta) = (m.shift(), m.ctrl(), m.alt(), m.meta());
    let motion = |motion, forward, extend| Cmd::Move {
        motion,
        forward,
        extend,
    };
    // Keep raw Ctrl events intact for applications and terminal grids.
    let control =
        cfg!(all(target_os = "linux", feature = "linux-preview")) && ctrl && !(alt || meta);
    if control {
        match k.key {
            Key::Left | Key::Right => {
                return Some(motion(Motion::Word, k.key == Key::Right, shift));
            }
            Key::Home | Key::End => return Some(motion(Motion::Doc, k.key == Key::End, shift)),
            Key::Backspace => return Some(Cmd::DeleteBack(Unit::Word)),
            Key::Delete => return Some(Cmd::DeleteForward(Unit::Word)),
            _ => {}
        }
    }
    match k.key {
        Key::Left | Key::Right => {
            let forward = k.key == Key::Right;
            let motion_kind = match (meta, alt, ctrl) {
                (false, false, false) => Motion::Char,
                (false, true, false) => Motion::Word,
                (true, false, false) => Motion::Edge,
                _ => return None,
            };
            Some(motion(motion_kind, forward, shift))
        }
        Key::Up | Key::Down => {
            let forward = k.key == Key::Down;
            match (meta, alt, ctrl) {
                (false, false, false) => Some(motion(Motion::Line, forward, shift)),
                (true, false, false) => Some(motion(Motion::Doc, forward, shift)),
                _ => None,
            }
        }
        Key::Home | Key::End if !(meta || alt || ctrl) => {
            Some(motion(Motion::Edge, k.key == Key::End, shift))
        }
        Key::PageUp | Key::PageDown if !(meta || alt || ctrl) => {
            Some(motion(Motion::Page, k.key == Key::PageDown, shift))
        }
        Key::Backspace => match (meta, alt, ctrl) {
            (false, false, false) => Some(Cmd::DeleteBack(Unit::Char)),
            (false, true, false) => Some(Cmd::DeleteBack(Unit::Word)),
            (true, false, false) => Some(Cmd::DeleteBack(Unit::Line)),
            _ => None,
        },
        Key::Delete => match (meta, alt, ctrl) {
            (false, false, false) => Some(Cmd::DeleteForward(Unit::Char)),
            (false, true, false) => Some(Cmd::DeleteForward(Unit::Word)),
            _ => None,
        },
        Key::Enter => enter(m, rules),
        Key::Tab if rules.wants_tabs && !(shift || meta || alt || ctrl) => Some(Cmd::Tab),
        Key::Escape if !(meta || alt || ctrl) => Some(Cmd::Escape),
        _ => {
            let letter = letter(k)?;
            if ctrl && !(meta || alt || shift) && letter == 'k' {
                return Some(Cmd::Kill);
            }
            if alt || meta && ctrl || !(meta || control) {
                return None;
            }
            match (letter, shift) {
                ('a', false) => Some(Cmd::SelectAll),
                ('c', false) => Some(Cmd::Copy),
                ('x', false) => Some(Cmd::Cut),
                ('v', false) => Some(Cmd::Paste),
                ('z', false) => Some(Cmd::Undo),
                ('z', true) => Some(Cmd::Redo),
                _ => None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use ev_host::KeyState;

    use super::*;

    const RULES: Rules = Rules {
        submit: Submit::Enter,
        single_line: false,
        wants_tabs: false,
    };

    fn press(key: Key, m: Modifiers) -> KeyEvent {
        KeyEvent::new(KeyState::Down, key).with_modifiers(m)
    }

    #[test]
    fn shortcuts_match_by_character_or_by_place() {
        let latin = press(Key::char('a'), Modifiers::META);
        assert_eq!(resolve(&latin, RULES), Some(Cmd::SelectAll));
        // a Cyrillic layout: the character is not Latin, the code is A
        let cyrillic = press(Key::char('ф'), Modifiers::META).with_code(code::A);
        assert_eq!(resolve(&cyrillic, RULES), Some(Cmd::SelectAll));
        // Dvorak: the key at C's place types 'j' and must not copy
        let dvorak = press(Key::char('j'), Modifiers::META).with_code(code::C);
        assert_eq!(resolve(&dvorak, RULES), None);
        let redo = press(Key::char('z'), Modifiers::META | Modifiers::SHIFT);
        assert_eq!(resolve(&redo, RULES), Some(Cmd::Redo));
    }

    #[test]
    fn enter_follows_the_submit_mode() {
        let plain = press(Key::Enter, Modifiers::NONE);
        let shifted = press(Key::Enter, Modifiers::SHIFT);
        let meta = press(Key::Enter, Modifiers::META);
        assert_eq!(resolve(&plain, RULES), Some(Cmd::Submit));
        assert_eq!(resolve(&shifted, RULES), Some(Cmd::Newline));
        assert_eq!(resolve(&meta, RULES), None);
        let cmd = Rules {
            submit: Submit::CmdEnter,
            ..RULES
        };
        assert_eq!(resolve(&plain, cmd), Some(Cmd::Newline));
        assert_eq!(resolve(&meta, cmd), Some(Cmd::Submit));
        let single = Rules {
            single_line: true,
            ..RULES
        };
        assert_eq!(resolve(&shifted, single), None);
    }
}
