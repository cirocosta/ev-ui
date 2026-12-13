#[path = "merged/crates/ev-draw/tests/support/mod.rs"]
mod support;
use ev_draw::chunk::ChunkBuilder;
use ev_draw::color::{Paint, Palette, PaletteIndex};
use ev_draw::geom::{Point, Scale, Size};
use ev_draw::text::{CoreTextShaper, Lines, Shaper, StyleRun, TextStyle, shape};
use std::sync::Arc;
use support::{BLACK, GREEN, WHITE, env_with_page_limit};

#[test]
fn cold_and_restyled_coretext_with_background_matches_unloaded_control() {
    let mut control = env_with_page_limit(4096, 2048, 16).unwrap();
    let mut loaded = env_with_page_limit(4096, 2048, 16).unwrap();
    loaded.renderer.set_atlas_quota(0);
    control.renderer.set_atlas_quota(0);
    let red = [255, 0, 0, 255].repeat(128 * 128);
    for _ in 0..256 {
        loaded.atlas.image(128, 128, &red);
    }
    let text = "Rust and Metal | 窗口内容 | scroll → resize";
    let shaper = CoreTextShaper::new();
    for (label, size, weight, ink, bg, width, x) in [
        ("initial", 14.0, 400, WHITE, BLACK, 420.0, 0.0),
        ("restyled", 18.0, 700, WHITE, BLACK, 520.0, 0.0),
        ("theme", 18.0, 700, BLACK, WHITE, 520.0, 0.0),
        ("resize+scroll", 18.0, 700, GREEN, BLACK, 352.0, -8.0),
    ] {
        let style = TextStyle {
            font: shaper.font("system-ui", weight, false),
            size,
            line_height: size * 1.25,
            paint: Paint::indexed(4),
            underline: false,
            strike: false,
            background: None,
        };
        let shape = Arc::new(shape(
            &shaper,
            text,
            &[StyleRun {
                len: text.len() as u32,
                style,
            }],
        ));
        let mut lines = Lines::default();
        shape.wrap(None, &mut lines);
        let lines = Arc::new(lines);
        let mut palette = Palette::default();
        palette.set(PaletteIndex(4), ink);
        let draw = |env: &mut support::Env| {
            let mut builder = ChunkBuilder::new();
            builder.text(
                Point::new(4., 2.),
                &shape,
                &lines,
                &shaper,
                &env.atlas,
                Scale(2.),
            );
            let chunk = builder.finish(Size::new(width, 32.), &env.arena);
            env.begin(width, 32., 2., bg);
            let slot = env.slot(x, 0.);
            env.frame.draw(&chunk, slot);
            let (pixels, stats) = env.render(&palette);
            assert!(!stats.skipped);
            assert!((0..pixels.h).any(|y| (0..pixels.w).any(|x| pixels.at(x, y) != bg)));
            pixels
        };
        let want = draw(&mut control);
        let actual = draw(&mut loaded);
        actual.assert_same(&want, label);
        let cost = loaded.renderer.last_atlas_cost();
        eprintln!("{label}: {cost:?}");
        assert_eq!(loaded.atlas.epoch(), 0);
        if label == "initial" || label == "restyled" {
            assert!(cost.uploaded_bytes > 0 && cost.uploaded_bytes <= 256 * 1024);
            assert!(cost.prefix_bytes > 16 * 1024 * 1024);
        } else {
            assert_eq!(cost.uploaded_bytes, 0);
        }
    }
}
