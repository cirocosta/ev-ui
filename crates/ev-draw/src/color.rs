//! Colors: straight-alpha sRGB, a 256-entry palette, and `Paint`, which is
//! either a literal color or a palette reference. Application colors should
//! be indexed: a theme switch then replaces the palette and no retained
//! chunk is rebuilt.

/// An sRGB color with straight (not premultiplied) alpha.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
#[repr(C)]
#[must_use]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const TRANSPARENT: Rgba = Rgba::new(0, 0, 0, 0);

    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// From `0xRRGGBBAA`.
    pub const fn hex(rgba: u32) -> Self {
        let c = rgba.to_be_bytes();
        Self::new(c[0], c[1], c[2], c[3])
    }

    pub const fn with_alpha(self, a: u8) -> Self {
        Self { a, ..self }
    }

    /// The little-endian packing a GPU reads as RGBA8: red in the low byte.
    pub const fn pack(self) -> u32 {
        u32::from_le_bytes([self.r, self.g, self.b, self.a])
    }

    /// The inverse of [`Rgba::pack`].
    pub const fn unpack(v: u32) -> Self {
        let c = v.to_le_bytes();
        Self::new(c[0], c[1], c[2], c[3])
    }
}

/// A slot in the palette.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct PaletteIndex(pub u8);

/// What a theme is: 256 colors that indexed paints refer to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Palette {
    pub colors: [Rgba; 256],
}

impl Default for Palette {
    fn default() -> Self {
        Self {
            colors: [Rgba::TRANSPARENT; 256],
        }
    }
}

impl Palette {
    pub fn set(&mut self, index: PaletteIndex, color: Rgba) {
        self.colors[usize::from(index.0)] = color;
    }

    pub fn get(&self, index: PaletteIndex) -> Rgba {
        self.colors[usize::from(index.0)]
    }
}

/// A fill, border, or text color.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Paint {
    Literal(Rgba),
    /// A palette entry with its alpha scaled by `alpha` (255 keeps it).
    Indexed {
        index: PaletteIndex,
        alpha: u8,
    },
}

impl Paint {
    /// An opaque palette reference.
    pub const fn indexed(index: u8) -> Self {
        Paint::Indexed {
            index: PaletteIndex(index),
            alpha: 255,
        }
    }
}

impl From<Rgba> for Paint {
    fn from(c: Rgba) -> Self {
        Paint::Literal(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_and_pack_round_trip() {
        let c = Rgba::hex(0x1122_3344);
        assert_eq!(c, Rgba::new(0x11, 0x22, 0x33, 0x44));
        assert_eq!(Rgba::unpack(c.pack()), c);
        assert_eq!(c.pack(), 0x4433_2211);
        assert_eq!(c.with_alpha(9).a, 9);
    }

    #[test]
    fn palette_set_get() {
        let mut p = Palette::default();
        p.set(PaletteIndex(7), Rgba::hex(0xff00_00ff));
        assert_eq!(p.get(PaletteIndex(7)), Rgba::new(255, 0, 0, 255));
        assert_eq!(p.get(PaletteIndex(8)), Rgba::TRANSPARENT);
    }
}
