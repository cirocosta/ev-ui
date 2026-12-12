//! Fonts registered with the CoreText backend: IBM Plex from `ev-fonts`,
//! made known to one shaper without installing anything. macOS only.
#![cfg(target_os = "macos")]

use std::sync::Arc;

use ev_draw::color::{Paint, Rgba};
use ev_draw::text::{CoreTextShaper, FontId, ShapedGlyph, Shaper, StyleRun, TextStyle};

const SANS: &str = "IBM Plex Sans";
const MONO: &str = "IBM Plex Mono";

fn registered() -> CoreTextShaper {
    let shaper = CoreTextShaper::new();
    for font in ev_fonts::all() {
        shaper.register(font.data).unwrap();
    }
    shaper
}

fn glyphs(shaper: &CoreTextShaper, text: &str, font: FontId, size: f32) -> Vec<ShapedGlyph> {
    let runs = [StyleRun {
        len: u32::try_from(text.len()).unwrap(),
        style: TextStyle {
            font,
            size,
            line_height: size * 1.5,
            paint: Paint::Literal(Rgba::hex(0x0000_00ff)),
            underline: false,
            strike: false,
            background: None,
        },
    }];
    let mut out = Vec::new();
    shaper.shape(text, &runs, &mut out);
    out
}

#[test]
fn an_unknown_family_falls_back_to_the_system_font() {
    // not a Plex name: a machine may have Plex installed, and CoreText
    // then finds that copy for a shaper that registered nothing
    let unknown = "Ev No Such Family 4c1d";
    for shaper in [CoreTextShaper::new(), registered()] {
        assert_eq!(
            shaper.font(unknown, 400, false),
            shaper.font("system-ui", 400, false)
        );
    }
}

#[test]
fn registered_plex_differs_from_the_system_font() {
    let shaper = registered();
    let plex = shaper.font(SANS, 400, false);
    let system = shaper.font("system-ui", 400, false);
    assert_ne!(plex, system);
    let (ours, theirs) = (shaper.metrics(plex), shaper.metrics(system));
    assert!(
        (ours.ascent - theirs.ascent).abs() > 1e-3 || (ours.descent - theirs.descent).abs() > 1e-3,
        "{ours:?} vs {theirs:?}"
    );
    // Plex Sans is 1025 units high above and 275 below on a 1000 em
    assert!((ours.ascent - 1.025).abs() < 0.01, "{ours:?}");
    assert!((ours.descent - 0.275).abs() < 0.01, "{ours:?}");
    let advance = |font| glyphs(&shaper, "m", font, 100.0)[0].advance;
    let (plex_m, system_m) = (advance(plex), advance(system));
    assert!((plex_m - system_m).abs() > 1.0, "{plex_m} vs {system_m}");
    // 'm' in IBM Plex Sans Regular is about 0.873 em wide
    assert!((plex_m - 87.3).abs() < 0.5, "{plex_m}");
    // and the mono face is a tenth of 600 units per glyph
    let mono = shaper.font(MONO, 400, false);
    let (i, w) = (
        glyphs(&shaper, "i", mono, 100.0),
        glyphs(&shaper, "W", mono, 100.0),
    );
    assert!((i[0].advance - 60.0).abs() < 0.5 && (w[0].advance - 60.0).abs() < 0.5);
}

#[test]
fn a_request_before_registering_is_remade_after() {
    // only registered faces take part, so what a machine has installed
    // cannot change the answer: with the italic alone, an upright request
    // can only get the italic face
    let shaper = CoreTextShaper::new();
    shaper.register(ev_fonts::SANS_ITALIC).unwrap();
    let before = shaper.font(SANS, 400, false);
    assert_eq!(before, shaper.font(SANS, 400, true));
    let metrics_before = shaper.metrics(before);
    shaper.register(ev_fonts::SANS_REGULAR).unwrap();
    // the same request now has an upright face to take
    let after = shaper.font(SANS, 400, false);
    assert_ne!(before, after);
    // the id handed out earlier still means the italic face
    assert_eq!(before, shaper.font(SANS, 400, true));
    let metrics_after = shaper.metrics(before);
    assert!((metrics_before.ascent - metrics_after.ascent).abs() < 1e-6);
    assert!((metrics_before.descent - metrics_after.descent).abs() < 1e-6);
}

#[test]
fn each_bundled_weight_and_italic_is_its_own_face() {
    let shaper = registered();
    let sans = |w, i| shaper.font(SANS, w, i);
    let mono = |w, i| shaper.font(MONO, w, i);
    let ids = [
        sans(400, false),
        sans(500, false),
        sans(600, false),
        sans(400, true),
        mono(400, false),
        mono(500, false),
    ];
    for (n, a) in ids.iter().enumerate() {
        for b in &ids[n + 1..] {
            assert_ne!(a, b, "{ids:?}");
        }
    }
    // faces differ in drawing: the heavier face is wider
    let width = |font| {
        glyphs(&shaper, "Reading the room", font, 100.0)
            .iter()
            .map(|g| g.advance)
            .sum::<f32>()
    };
    assert!(width(ids[0]) < width(ids[1]) && width(ids[1]) < width(ids[2]));
    // a missing weight takes the face the old viewer's matching took
    assert_eq!(sans(700, false), sans(600, false));
    assert_eq!(sans(900, false), sans(600, false));
    assert_eq!(sans(300, false), sans(400, false));
    assert_eq!(sans(700, true), sans(400, true));
    assert_eq!(sans(600, true), sans(400, true));
    assert_eq!(mono(600, false), mono(500, false));
    assert_eq!(mono(700, false), mono(500, false));
    assert_eq!(mono(400, true), mono(400, false));
    // the family name is not case sensitive in a request
    assert_eq!(shaper.font("ibm plex sans", 500, false), sans(500, false));
}

#[test]
fn latin_uses_plex_and_the_rest_falls_back() {
    let shaper = registered();
    let plex = shaper.font(SANS, 400, false);
    let text = "Hi 世界 😀 ok";
    let out = glyphs(&shaper, text, plex, 14.0);
    let font_at = |needle: &str| {
        let at = u32::try_from(text.find(needle).unwrap()).unwrap();
        out.iter().find(|g| g.cluster == at).unwrap().font
    };
    assert_eq!(font_at("H"), plex);
    assert_eq!(font_at("o"), plex);
    let (cjk, emoji) = (font_at("世"), font_at("😀"));
    assert_ne!(cjk, plex);
    assert_ne!(emoji, plex);
    assert_ne!(cjk, emoji);
    assert!(
        out.iter()
            .all(|g| g.glyph != 0 || g.font != plex || g.advance == 0.0)
    );
    // the fallback fonts draw: nonzero advance for the CJK glyph
    let cjk_glyph = out.iter().find(|g| g.font == cjk).unwrap();
    assert!(cjk_glyph.advance > 5.0);
}

#[test]
fn concurrent_fallback_runs_keep_their_glyphs_and_font_ids() {
    let shaper = registered();
    let font = shaper.font(SANS, 400, false);
    let start = std::sync::Barrier::new(2);
    let run = |side| {
        start.wait();
        (0..256)
            .map(|i| {
                let body = if (i + side) % 2 == 0 {
                    "draft"
                } else {
                    "東京 한글 🍀"
                };
                let text = format!("{side} {i} {body}");
                let out = glyphs(&shaper, &text, font, 18.0);
                (text, out)
            })
            .collect::<Vec<_>>()
    };
    let (left, right) = std::thread::scope(|scope| {
        let worker = scope.spawn(|| run(0));
        (run(1), worker.join().unwrap())
    });
    for (text, out) in left.into_iter().chain(right) {
        assert_eq!(out, glyphs(&shaper, &text, font, 18.0));
    }
}

#[test]
fn registering_twice_changes_nothing() {
    let shaper = registered();
    let before: Vec<_> = [(400, false), (500, false), (600, false), (400, true)]
        .map(|(w, i)| shaper.font(SANS, w, i))
        .into();
    for font in ev_fonts::all() {
        shaper.register(font.data).unwrap();
    }
    let after: Vec<_> = [(400, false), (500, false), (600, false), (400, true)]
        .map(|(w, i)| shaper.font(SANS, w, i))
        .into();
    assert_eq!(before, after);
}

#[test]
fn registering_from_many_threads_agrees() {
    let shaper = Arc::new(CoreTextShaper::new());
    let seen: Vec<Vec<FontId>> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..8)
            .map(|n| {
                let shaper = &shaper;
                scope.spawn(move || {
                    // each thread registers in its own order, then asks
                    let faces = ev_fonts::all();
                    for k in 0..faces.len() {
                        shaper.register(faces[(k + n) % faces.len()].data).unwrap();
                    }
                    [400, 500, 600].map(|w| shaper.font(SANS, w, false)).into()
                })
            })
            .collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert!(seen.windows(2).all(|w| w[0] == w[1]), "{seen:?}");
    assert_ne!(seen[0][0], shaper.font("system-ui", 400, false));
}

#[test]
fn data_that_is_not_a_font_is_an_error() {
    let shaper = CoreTextShaper::new();
    assert!(shaper.register(b"this is not a font file").is_err());
    assert!(shaper.register(&[]).is_err());
}
