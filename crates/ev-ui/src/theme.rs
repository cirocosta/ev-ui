//! The theme: the palette, the text styles of chrome, spacing, and the
//! paints of standard parts. Every paint is a palette index, so switching
//! themes swaps `Theme::palette` and nothing else: no retained chunk is
//! rebuilt. Text styles and metrics are the same across the built-in
//! themes; a theme that changes them changes layout and text, as it must.

use ev_draw::color::{Paint, Palette, PaletteIndex, Rgba};
use ev_draw::text::{Shaper, TextStyle};

/// Palette slots the built-in themes fill.
pub mod slot {
    /// Window background.
    pub const BACKGROUND: u8 = 0;
    /// Bars and panels.
    pub const SURFACE: u8 = 1;
    /// Buttons, menus, raised parts.
    pub const RAISED: u8 = 2;
    /// Primary text.
    pub const TEXT: u8 = 3;
    /// Secondary text.
    pub const TEXT_DIM: u8 = 4;
    /// Accent color.
    pub const ACCENT: u8 = 5;
    /// Hairlines and outlines.
    pub const BORDER: u8 = 6;
    /// Translucent hover overlay.
    pub const HOVER: u8 = 7;
    /// Translucent press overlay.
    pub const PRESS: u8 = 8;
    /// Focus ring.
    pub const FOCUS: u8 = 9;
}

/// When a focused node draws the focus ring.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum FocusRing {
    /// Around every focused node, whichever way focus got there.
    #[default]
    Always,
    /// Only while the reader last used the keyboard (a press of the
    /// pointer clears it), and only around buttons and tabs: a text field
    /// shows focus with its caret and its edge, a list with a row fill,
    /// and a large region with nothing.
    Keyboard,
}

/// Colors, fonts, sizes, and spacing for the chrome.
#[derive(Clone, Debug)]
pub struct Theme {
    /// What indexed paints resolve to.
    pub palette: Palette,
    /// Window background.
    pub background: Paint,
    /// Bars and panels.
    pub surface: Paint,
    /// Buttons, menus, raised parts.
    pub raised: Paint,
    /// Accent fill.
    pub accent: Paint,
    /// Hairlines and outlines.
    pub border: Paint,
    /// Overlay while the pointer is over a clickable node.
    pub hover: Paint,
    /// Overlay while a clickable node is pressed.
    pub press: Paint,
    /// Ring around the focused node.
    pub focus: Paint,
    /// The fill of a list item or menu item that has the keyboard, drawn
    /// instead of a ring when [`FocusRing::Keyboard`] is on.
    pub row_focus: Paint,
    /// Body text.
    pub body: TextStyle,
    /// Secondary, smaller text.
    pub caption: TextStyle,
    /// Titles.
    pub heading: TextStyle,
    /// Space inside buttons and panels.
    pub padding: f32,
    /// Space between siblings.
    pub gap: f32,
    /// Corner radius of buttons and menus.
    pub radius: f32,
    /// Pixels one wheel line scrolls.
    pub scroll_line: f32,
    /// Width of the focus ring.
    pub focus_width: f32,
    /// When and where a focus ring is drawn.
    pub focus_ring: FocusRing,
    /// How far in logical pixels the pointer must move from where it
    /// went down before a press becomes a drag.
    pub drag_threshold: f32,
}

fn indexed(index: u8) -> Paint {
    Paint::Indexed {
        index: PaletteIndex(index),
        alpha: 255,
    }
}

impl Theme {
    fn base(shaper: &dyn Shaper, colors: &[(u8, u32)]) -> Theme {
        let mut palette = Palette::default();
        for &(slot, rgba) in colors {
            palette.set(PaletteIndex(slot), Rgba::hex(rgba));
        }
        let regular = shaper.font("system", 400, false);
        let bold = shaper.font("system", 600, false);
        let text = |font, size: f32, line_height: f32, slot| TextStyle {
            font,
            size,
            line_height,
            paint: indexed(slot),
            underline: false,
            strike: false,
            background: None,
        };
        Theme {
            palette,
            background: indexed(slot::BACKGROUND),
            surface: indexed(slot::SURFACE),
            raised: indexed(slot::RAISED),
            accent: indexed(slot::ACCENT),
            border: indexed(slot::BORDER),
            hover: indexed(slot::HOVER),
            press: indexed(slot::PRESS),
            focus: indexed(slot::FOCUS),
            row_focus: indexed(slot::PRESS),
            body: text(regular, 13.0, 18.0, slot::TEXT),
            caption: text(regular, 11.0, 15.0, slot::TEXT_DIM),
            heading: text(bold, 15.0, 20.0, slot::TEXT),
            padding: 8.0,
            gap: 4.0,
            radius: 6.0,
            scroll_line: 40.0,
            focus_width: 2.0,
            focus_ring: FocusRing::Always,
            drag_threshold: 3.0,
        }
    }

    /// The dark theme. `shaper` resolves the fonts.
    pub fn dark(shaper: &dyn Shaper) -> Theme {
        Theme::base(
            shaper,
            &[
                (slot::BACKGROUND, 0x1b1d_21ff),
                (slot::SURFACE, 0x2427_2cff),
                (slot::RAISED, 0x3034_3bff),
                (slot::TEXT, 0xe6e8_ebff),
                (slot::TEXT_DIM, 0x9aa0_a8ff),
                (slot::ACCENT, 0x4c8d_ffff),
                (slot::BORDER, 0x3a3f_47ff),
                (slot::HOVER, 0xffff_ff1a),
                (slot::PRESS, 0xffff_ff33),
                (slot::FOCUS, 0x4c8d_ffff),
            ],
        )
    }

    /// The light theme: the same parts, another palette.
    pub fn light(shaper: &dyn Shaper) -> Theme {
        Theme::base(
            shaper,
            &[
                (slot::BACKGROUND, 0xf5f6_f8ff),
                (slot::SURFACE, 0xffff_ffff),
                (slot::RAISED, 0xe9eb_efff),
                (slot::TEXT, 0x1b1d_21ff),
                (slot::TEXT_DIM, 0x636a_73ff),
                (slot::ACCENT, 0x1f6f_ebff),
                (slot::BORDER, 0xd0d4_daff),
                (slot::HOVER, 0x0000_001a),
                (slot::PRESS, 0x0000_0033),
                (slot::FOCUS, 0x1f6f_ebff),
            ],
        )
    }

    /// The window background as a color.
    pub fn clear_color(&self) -> Rgba {
        match self.background {
            Paint::Literal(c) => c,
            Paint::Indexed { index, alpha } => {
                let c = self.palette.get(index);
                let scaled = u16::from(c.a) * u16::from(alpha) / 255;
                c.with_alpha(u8::try_from(scaled).unwrap_or(u8::MAX))
            }
        }
    }
}
