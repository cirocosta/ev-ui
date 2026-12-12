//! Keys and modifiers, with stable names so a key map can be written in
//! text ("cmd+shift+z") and survive releases.

use std::fmt;
use std::ops::{BitOr, BitOrAssign};

/// A set of modifier keys.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Modifiers(u8);

impl Modifiers {
    /// No modifier.
    pub const NONE: Modifiers = Modifiers(0);
    /// Shift.
    pub const SHIFT: Modifiers = Modifiers(1);
    /// Control.
    pub const CTRL: Modifiers = Modifiers(2);
    /// Option on macOS.
    pub const ALT: Modifiers = Modifiers(4);
    /// Command on macOS.
    pub const META: Modifiers = Modifiers(8);

    /// Whether every modifier in `other` is down.
    pub const fn contains(self, other: Modifiers) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether no modifier is down.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Shift is down.
    pub const fn shift(self) -> bool {
        self.contains(Self::SHIFT)
    }

    /// Control is down.
    pub const fn ctrl(self) -> bool {
        self.contains(Self::CTRL)
    }

    /// Option is down.
    pub const fn alt(self) -> bool {
        self.contains(Self::ALT)
    }

    /// Command is down.
    pub const fn meta(self) -> bool {
        self.contains(Self::META)
    }
}

impl BitOr for Modifiers {
    type Output = Modifiers;

    fn bitor(self, other: Modifiers) -> Modifiers {
        Modifiers(self.0 | other.0)
    }
}

impl BitOrAssign for Modifiers {
    fn bitor_assign(&mut self, other: Modifiers) {
        self.0 |= other.0;
    }
}

/// Prints modifiers in a fixed order joined by `+`: `ctrl+alt+shift+cmd`.
/// The empty set prints nothing.
impl fmt::Display for Modifiers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut first = true;
        for (flag, name) in [
            (Self::CTRL, "ctrl"),
            (Self::ALT, "alt"),
            (Self::SHIFT, "shift"),
            (Self::META, "cmd"),
        ] {
            if self.contains(flag) {
                if !first {
                    f.write_str("+")?;
                }
                f.write_str(name)?;
                first = false;
            }
        }
        Ok(())
    }
}

/// A physical key press, as the layout and the modifiers made it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    /// A character key. `base` is the character with no modifier down, for
    /// key maps; `typed` is the character the press produced with the
    /// modifiers that were down.
    Char {
        /// The character without modifiers.
        base: char,
        /// The character with the modifiers applied.
        typed: char,
    },
    /// Return or keypad Enter.
    Enter,
    /// Tab.
    Tab,
    /// Escape.
    Escape,
    /// The key that deletes backwards.
    Backspace,
    /// The key that deletes forwards.
    Delete,
    /// The space bar.
    Space,
    /// Left arrow.
    Left,
    /// Right arrow.
    Right,
    /// Up arrow.
    Up,
    /// Down arrow.
    Down,
    /// Home.
    Home,
    /// End.
    End,
    /// Page up.
    PageUp,
    /// Page down.
    PageDown,
    /// A function key, 1 to 12.
    F(u8),
    /// The Shift key itself, reported when only modifiers change.
    Shift,
    /// The Control key itself.
    Control,
    /// The Option key itself.
    Alt,
    /// The Command key itself.
    Meta,
    /// Caps Lock itself.
    CapsLock,
    /// A key the host has no name for, by its platform key code.
    Other(u16),
}

impl Key {
    /// A character key whose modified and unmodified characters agree.
    pub const fn char(c: char) -> Key {
        Key::Char { base: c, typed: c }
    }

    /// The character without modifiers, for character keys.
    pub const fn base_char(self) -> Option<char> {
        match self {
            Key::Char { base, .. } => Some(base),
            _ => None,
        }
    }
}

/// Prints a stable name: the lowercase base character for character keys,
/// otherwise `enter`, `tab`, `escape`, `backspace`, `delete`, `space`,
/// `left`, `right`, `up`, `down`, `home`, `end`, `pageup`, `pagedown`,
/// `f1` to `f12`, `shift`, `ctrl`, `alt`, `cmd`, `capslock`, or `key<code>`.
impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Key::Char { base, .. } => {
                return write!(f, "{}", base.to_lowercase());
            }
            Key::Enter => "enter",
            Key::Tab => "tab",
            Key::Escape => "escape",
            Key::Backspace => "backspace",
            Key::Delete => "delete",
            Key::Space => "space",
            Key::Left => "left",
            Key::Right => "right",
            Key::Up => "up",
            Key::Down => "down",
            Key::Home => "home",
            Key::End => "end",
            Key::PageUp => "pageup",
            Key::PageDown => "pagedown",
            Key::F(n) => return write!(f, "f{n}"),
            Key::Shift => "shift",
            Key::Control => "ctrl",
            Key::Alt => "alt",
            Key::Meta => "cmd",
            Key::CapsLock => "capslock",
            Key::Other(code) => return write!(f, "key{code}"),
        };
        f.write_str(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_names_are_stable() {
        let names: Vec<String> = [
            Key::char('A'),
            Key::Enter,
            Key::Tab,
            Key::Escape,
            Key::Backspace,
            Key::Delete,
            Key::Space,
            Key::Left,
            Key::Right,
            Key::Up,
            Key::Down,
            Key::Home,
            Key::End,
            Key::PageUp,
            Key::PageDown,
            Key::F(1),
            Key::F(12),
            Key::Shift,
            Key::Control,
            Key::Alt,
            Key::Meta,
            Key::CapsLock,
            Key::Other(179),
        ]
        .iter()
        .map(ToString::to_string)
        .collect();
        assert_eq!(
            names.join(" "),
            "a enter tab escape backspace delete space left right up down home end \
             pageup pagedown f1 f12 shift ctrl alt cmd capslock key179"
        );
    }

    #[test]
    fn char_keys_keep_both_characters() {
        let key = Key::Char {
            base: 'a',
            typed: 'A',
        };
        assert_eq!(key.base_char(), Some('a'));
        assert_ne!(key, Key::char('a'));
        assert_eq!(Key::Enter.base_char(), None);
        assert_eq!(key.to_string(), "a");
    }

    #[test]
    fn modifiers_combine_and_query() {
        let m = Modifiers::SHIFT | Modifiers::META;
        assert!(m.shift() && m.meta() && !m.ctrl() && !m.alt());
        assert!(m.contains(Modifiers::SHIFT));
        assert!(!m.contains(Modifiers::SHIFT | Modifiers::ALT));
        assert!(Modifiers::NONE.is_empty() && !m.is_empty());
        let mut n = Modifiers::NONE;
        n |= Modifiers::CTRL;
        assert!(n.ctrl());
    }

    #[test]
    fn modifiers_print_in_fixed_order() {
        let all = Modifiers::META | Modifiers::SHIFT | Modifiers::ALT | Modifiers::CTRL;
        assert_eq!(all.to_string(), "ctrl+alt+shift+cmd");
        assert_eq!(
            (Modifiers::META | Modifiers::SHIFT).to_string(),
            "shift+cmd"
        );
        assert_eq!(Modifiers::NONE.to_string(), "");
    }
}
