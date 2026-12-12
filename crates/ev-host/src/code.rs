//! Hardware key codes, the layout-independent identity of a key.
//!
//! The numbers are the macOS virtual key codes, which name a physical
//! position on an ANSI keyboard: `A` is the key left of `S` whatever
//! character the layout prints on it. Shortcuts that should work on a
//! non-Latin layout (Cmd-C on a Cyrillic keyboard) match `KeyEvent::code`
//! against these. A host on another OS translates its scan codes to these
//! values.

/// What `KeyEvent::code` holds when the event has no hardware code, as in
/// events built by hand.
pub const UNKNOWN: u16 = u16::MAX;

macro_rules! codes {
    ($($(#[$doc:meta])* $name:ident = $value:expr;)*) => {
        $($(#[$doc])* pub const $name: u16 = $value;)*
    };
}

codes! {
    /// The A key.
    A = 0;
    /// The S key.
    S = 1;
    /// The D key.
    D = 2;
    /// The F key.
    F = 3;
    /// The H key.
    H = 4;
    /// The G key.
    G = 5;
    /// The Z key.
    Z = 6;
    /// The X key.
    X = 7;
    /// The C key.
    C = 8;
    /// The V key.
    V = 9;
    /// The B key.
    B = 11;
    /// The Q key.
    Q = 12;
    /// The W key.
    W = 13;
    /// The E key.
    E = 14;
    /// The R key.
    R = 15;
    /// The Y key.
    Y = 16;
    /// The T key.
    T = 17;
    /// The 1 key of the number row.
    DIGIT_1 = 18;
    /// The 2 key of the number row.
    DIGIT_2 = 19;
    /// The 3 key of the number row.
    DIGIT_3 = 20;
    /// The 4 key of the number row.
    DIGIT_4 = 21;
    /// The 6 key of the number row.
    DIGIT_6 = 22;
    /// The 5 key of the number row.
    DIGIT_5 = 23;
    /// The equals key.
    EQUAL = 24;
    /// The 9 key of the number row.
    DIGIT_9 = 25;
    /// The 7 key of the number row.
    DIGIT_7 = 26;
    /// The minus key.
    MINUS = 27;
    /// The 8 key of the number row.
    DIGIT_8 = 28;
    /// The 0 key of the number row.
    DIGIT_0 = 29;
    /// The right bracket key.
    RIGHT_BRACKET = 30;
    /// The O key.
    O = 31;
    /// The U key.
    U = 32;
    /// The left bracket key.
    LEFT_BRACKET = 33;
    /// The I key.
    I = 34;
    /// The P key.
    P = 35;
    /// The Return key.
    RETURN = 36;
    /// The L key.
    L = 37;
    /// The J key.
    J = 38;
    /// The quote key.
    QUOTE = 39;
    /// The K key.
    K = 40;
    /// The semicolon key.
    SEMICOLON = 41;
    /// The backslash key.
    BACKSLASH = 42;
    /// The comma key.
    COMMA = 43;
    /// The slash key.
    SLASH = 44;
    /// The N key.
    N = 45;
    /// The M key.
    M = 46;
    /// The period key.
    PERIOD = 47;
    /// The Tab key.
    TAB = 48;
    /// The space bar.
    SPACE = 49;
    /// The backquote (grave) key.
    BACKQUOTE = 50;
    /// The key that deletes backwards.
    BACKSPACE = 51;
    /// The Escape key.
    ESCAPE = 53;
    /// The keypad Enter key.
    KEYPAD_ENTER = 76;
    /// The key that deletes forwards.
    FORWARD_DELETE = 117;
    /// The Home key.
    HOME = 115;
    /// The End key.
    END = 119;
    /// The Page Up key.
    PAGE_UP = 116;
    /// The Page Down key.
    PAGE_DOWN = 121;
    /// The left arrow key.
    ARROW_LEFT = 123;
    /// The right arrow key.
    ARROW_RIGHT = 124;
    /// The down arrow key.
    ARROW_DOWN = 125;
    /// The up arrow key.
    ARROW_UP = 126;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_name_physical_positions() {
        // the home row of an ANSI keyboard, left to right.
        assert_eq!([A, S, D, F, H, G], [0, 1, 2, 3, 4, 5]);
        assert_ne!(UNKNOWN, A);
    }
}
