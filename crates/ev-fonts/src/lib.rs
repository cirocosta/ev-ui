//! The typefaces ev draws with: IBM Plex Sans and IBM Plex Mono, as bytes.
//!
//! The crate has no dependencies. Every consumer (the old viewer's
//! registration, the diagram rasterizer, the new toolkit's text backend)
//! takes the same files from here, so text measures the same everywhere.
//! The faces are distributed under the SIL Open Font License; see
//! `fonts/OFL.txt`.

/// One bundled face.
#[derive(Copy, Clone, Debug)]
pub struct Font {
    /// The family name a request uses: `IBM Plex Sans` or `IBM Plex Mono`.
    pub family: &'static str,
    /// CSS weight of the face.
    pub weight: u16,
    pub italic: bool,
    /// The TrueType file.
    pub data: &'static [u8],
}

/// The family of the sans faces.
pub const SANS: &str = "IBM Plex Sans";
/// The family of the monospace faces.
pub const MONO: &str = "IBM Plex Mono";

/// The license text that covers every face here.
pub const LICENSE: &str = include_str!("../fonts/OFL.txt");

pub const SANS_REGULAR: &[u8] = include_bytes!("../fonts/IBMPlexSans-Regular.ttf");
pub const SANS_MEDIUM: &[u8] = include_bytes!("../fonts/IBMPlexSans-Medium.ttf");
pub const SANS_SEMIBOLD: &[u8] = include_bytes!("../fonts/IBMPlexSans-SemiBold.ttf");
pub const SANS_ITALIC: &[u8] = include_bytes!("../fonts/IBMPlexSans-Italic.ttf");
pub const MONO_REGULAR: &[u8] = include_bytes!("../fonts/IBMPlexMono-Regular.ttf");
pub const MONO_MEDIUM: &[u8] = include_bytes!("../fonts/IBMPlexMono-Medium.ttf");

const fn face(family: &'static str, weight: u16, italic: bool, data: &'static [u8]) -> Font {
    Font {
        family,
        weight,
        italic,
        data,
    }
}

static ALL: [Font; 6] = [
    face(SANS, 400, false, SANS_REGULAR),
    face(SANS, 500, false, SANS_MEDIUM),
    face(SANS, 600, false, SANS_SEMIBOLD),
    face(SANS, 400, true, SANS_ITALIC),
    face(MONO, 400, false, MONO_REGULAR),
    face(MONO, 500, false, MONO_MEDIUM),
];

/// Every bundled face: sans regular, medium, semibold and italic, then
/// mono regular and medium. There is no bold: a request for one takes the
/// nearest face, as the old viewer's matching does.
pub fn all() -> &'static [Font] {
    &ALL
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_face_is_a_truetype_file_with_a_distinct_style() {
        let mut seen = Vec::new();
        for font in all() {
            // 0x00010000 is the TrueType scaler type
            assert_eq!(
                font.data[..4],
                [0, 1, 0, 0],
                "{} {}",
                font.family,
                font.weight
            );
            let key = (font.family, font.weight, font.italic);
            assert!(!seen.contains(&key), "{key:?} twice");
            seen.push(key);
        }
        assert_eq!(seen.len(), 6);
    }

    #[test]
    fn the_license_is_the_open_font_license() {
        assert!(LICENSE.contains("SIL OPEN FONT LICENSE"));
    }
}
