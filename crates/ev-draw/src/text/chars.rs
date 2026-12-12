//! Character classes for the headless shaper and for break rules. These are
//! deliberately small tables, not full Unicode East Asian Width data.

/// Display width in cells: 0 for combining and joining marks, 2 for CJK and
/// emoji, else 1.
pub(super) fn char_width(c: char) -> u8 {
    let u = u32::from(c);
    match u {
        0x0300..=0x036F
        | 0x0483..=0x0489
        | 0x0591..=0x05BD
        | 0x064B..=0x065F
        | 0x1AB0..=0x1AFF
        | 0x1DC0..=0x1DFF
        | 0x200B..=0x200F
        | 0x20D0..=0x20FF
        | 0xFE00..=0xFE0F
        | 0xFE20..=0xFE2F
        | 0xE0100..=0xE01EF => 0,
        _ if is_wide(u) => 2,
        _ => 1,
    }
}

fn is_wide(u: u32) -> bool {
    matches!(u,
        0x1100..=0x115F
        | 0x2E80..=0x303E
        | 0x3041..=0xA4CF
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE6F
        | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x1F1E6..=0x1F1FF
        | 0x1F300..=0x1F64F
        | 0x1F680..=0x1F6FF
        | 0x1F900..=0x1FAFF
        | 0x20000..=0x3FFFD)
}

/// Emoji that rasterize as color bitmaps.
pub(super) fn is_emoji(c: char) -> bool {
    matches!(u32::from(c), 0x1F300..=0x1F64F | 0x1F680..=0x1F6FF | 0x1F900..=0x1FAFF)
}

/// True for characters between which a line may break: ideographs, kana,
/// and Hangul.
pub(super) fn is_cjk(c: char) -> bool {
    matches!(u32::from(c),
        0x1100..=0x11FF
        | 0x2E80..=0x303E
        | 0x3041..=0xA4CF
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFF00..=0xFF60
        | 0x20000..=0x3FFFD)
}

/// Width in cells of one grapheme cluster: emoji sequences (variation
/// selector, joiner, flag pairs) are wide as a whole, a base with marks
/// takes its base's width, and a lone mark is zero.
pub(super) fn cluster_width(cluster: &str) -> u8 {
    let Some(first) = cluster.chars().next() else {
        return 0;
    };
    let joined = cluster[first.len_utf8()..]
        .chars()
        .any(|c| matches!(c, '\u{FE0F}' | '\u{200D}'));
    if joined { 2 } else { char_width(first) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths() {
        assert_eq!(char_width('a'), 1);
        assert_eq!(char_width('\u{0301}'), 0);
        assert_eq!(char_width('世'), 2);
        assert_eq!(char_width('😀'), 2);
    }

    #[test]
    fn cluster_widths() {
        assert_eq!(cluster_width("e\u{0301}"), 1);
        assert_eq!(cluster_width("\u{0301}"), 0);
        assert_eq!(cluster_width("👨\u{200D}👩\u{200D}👧"), 2);
        assert_eq!(cluster_width("❤\u{FE0F}"), 2);
        assert_eq!(cluster_width("🇸🇪"), 2);
        assert_eq!(cluster_width("x"), 1);
    }
}
