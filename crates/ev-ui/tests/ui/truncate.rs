//! `Ui::label_truncated`: exact cut points from glyph advances, grapheme
//! clusters kept whole, and what a steady frame shapes.

use crate::common;

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use common::Rig;
use ev_draw::atlas::{Bitmap, GlyphKey};
use ev_draw::color::Paint;
use ev_draw::text::{FixedShaper, FontId, FontMetrics, ShapedGlyph, Shaper, StyleRun, TextStyle};
use ev_host::Event;
use ev_ui::{Id, Sizing, Style, Truncate, Ui};

const BOX: Id = Id::new("box");
const TITLE: Id = Id::new("title");

/// Size 10: a narrow character advances 6, a wide one 12.
fn style() -> TextStyle {
    TextStyle {
        font: FontId(0),
        size: 10.0,
        line_height: 12.0,
        paint: Paint::indexed(3),
        underline: false,
        strike: false,
        background: None,
    }
}

/// `FixedShaper` that counts its shape calls, or, with `loose_marks`, one
/// glyph per `char` where U+0301 is a mark with a cluster and an advance
/// of its own (2), as a font with positioned marks would give.
struct Probe {
    calls: Arc<AtomicU32>,
    loose_marks: bool,
}

impl Shaper for Probe {
    fn font(&self, family: &str, weight: u16, italic: bool) -> FontId {
        FixedShaper.font(family, weight, italic)
    }

    fn metrics(&self, font: FontId) -> FontMetrics {
        FixedShaper.metrics(font)
    }

    #[allow(clippy::cast_possible_truncation)] // short test strings
    fn shape(&self, text: &str, runs: &[StyleRun], out: &mut Vec<ShapedGlyph>) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if !self.loose_marks {
            FixedShaper.shape(text, runs, out);
            return;
        }
        for (at, c) in text.char_indices() {
            out.push(ShapedGlyph {
                glyph: u32::from(c),
                font: runs[0].style.font,
                cluster: at as u32,
                advance: if c == '\u{301}' { 2.0 } else { 6.0 },
                x_offset: 0.0,
                y_offset: 0.0,
                run: 0,
            });
        }
    }

    fn rasterize(&self, key: GlyphKey, out: &mut Bitmap) {
        FixedShaper.rasterize(key, out);
    }
}

struct Env {
    rig: Rig,
    calls: Arc<AtomicU32>,
    width: Rc<Cell<f32>>,
    text: Rc<std::cell::RefCell<String>>,
}

/// A title of `Truncate` mode `mode` in a box of `width`, drawn.
fn env(initial: &str, width: f32, mode: Truncate, loose_marks: bool) -> Env {
    let calls = Arc::new(AtomicU32::new(0));
    let shaper = Arc::new(Probe {
        calls: Arc::clone(&calls),
        loose_marks,
    });
    let width = Rc::new(Cell::new(width));
    let text = Rc::new(std::cell::RefCell::new(initial.to_owned()));
    let (w, t) = (Rc::clone(&width), Rc::clone(&text));
    let rig = Rig::with_shaper(400.0, 100.0, 1.0, shaper, move |ui: &mut Ui| {
        let boxed = Style::row().size(Sizing::Fixed(w.get()), Sizing::Fixed(20.0));
        ui.container(BOX, &boxed, |ui| {
            ui.label_truncating(TITLE, &t.borrow(), &style(), mode);
        });
    });
    Env {
        rig,
        calls,
        width,
        text,
    }
}

impl Env {
    /// The x of every glyph the frame drew, in draw order.
    fn xs(&self) -> Vec<f32> {
        self.rig
            .driver()
            .presenter()
            .0
            .resolved()
            .filter(|(i, _)| i.glyph_slot().is_some())
            .map(|(i, _)| i.rect().x)
            .collect()
    }

    /// Draws a frame that has the new width or text.
    fn redraw(&mut self) {
        self.rig.send(Event::Visibility(true));
        self.rig.settle();
    }

    fn calls(&self) -> u32 {
        self.calls.load(Ordering::SeqCst)
    }
}

#[allow(clippy::cast_precision_loss)] // a handful of glyphs
fn run(from: f32, count: usize) -> Vec<f32> {
    (0..count).map(|k| from + 6.0 * k as f32).collect()
}

#[test]
fn text_that_fits_is_shown_whole_without_an_ellipsis() {
    let env = env("abcdefghij", 60.0, Truncate::End, false);
    assert_eq!(env.xs(), run(0.0, 10));
    let roomy = self::env("abcdefghij", 100.0, Truncate::End, false);
    assert_eq!(roomy.xs(), run(0.0, 10));
}

#[test]
fn the_end_is_cut_at_the_last_glyph_that_leaves_room_for_the_ellipsis() {
    // 40 wide: the ellipsis takes 6, so 34 holds five glyphs of 6
    let mut env = env("abcdefghij", 40.0, Truncate::End, false);
    assert_eq!(env.xs(), run(0.0, 6), "abcde and the ellipsis");
    // exactly full: 36 = 5 glyphs + the ellipsis
    env.width.set(36.0);
    env.redraw();
    assert_eq!(env.xs(), run(0.0, 6));
    // one pixel short of that drops a glyph
    env.width.set(35.0);
    env.redraw();
    assert_eq!(env.xs(), run(0.0, 5));
    // less than the ellipsis alone still shows the ellipsis
    env.width.set(3.0);
    env.redraw();
    assert_eq!(env.xs(), [0.0]);
}

#[test]
fn the_middle_keeps_both_ends_and_the_head_takes_the_odd_glyph() {
    // 34 left for text: head 3 + tail 2 ("abc", ellipsis, "ij")
    let mut env = env("abcdefghij", 40.0, Truncate::Middle, false);
    assert_eq!(env.xs(), run(0.0, 6));
    env.width.set(30.0);
    env.redraw();
    // 24 left: head 2 + tail 2
    assert_eq!(env.xs(), run(0.0, 5));
    env.width.set(60.0);
    env.redraw();
    assert_eq!(env.xs(), run(0.0, 10), "fits: no cut");
}

#[test]
fn wide_characters_count_their_own_advance() {
    // five wide characters, 12 each: 60. In 40, 34 holds two of them
    let mut env = env("日本語日本", 40.0, Truncate::End, false);
    assert_eq!(
        env.xs(),
        [0.0, 12.0, 24.0],
        "two wide glyphs, then the ellipsis"
    );
    // a wide one that no longer fits is dropped whole, not halved
    env.width.set(35.0);
    env.redraw();
    assert_eq!(env.xs(), [0.0, 12.0, 24.0]);
    env.width.set(29.0);
    env.redraw();
    assert_eq!(
        env.xs(),
        [0.0, 12.0],
        "one wide glyph and the ellipsis at 12"
    );
    // mixed widths: a, wide, b, c
    env.text.replace("a日bc".to_owned());
    env.width.set(26.0);
    env.redraw();
    // 20 for text: "a日" is 18, "a日b" is 24
    assert_eq!(env.xs(), [0.0, 6.0, 18.0]);
}

#[test]
fn a_cut_never_falls_inside_a_grapheme_cluster() {
    // e + combining acute: one cluster, advances 6 + 2; "ae" ends at 12
    // and the mark makes the cluster 8 wide
    let mut env = env("ae\u{301}iou", 19.0, Truncate::End, true);
    // 13 left for text: the cut at x=12 lies between e and its mark, which
    // is not a boundary, so the best legal cut is after "a" (6)
    assert_eq!(env.xs(), [0.0, 6.0], "a, then the ellipsis");
    // with room for the whole cluster (14) it is kept: a, e (its mark draws
    // nothing), ellipsis at 14
    env.width.set(21.0);
    env.redraw();
    assert_eq!(env.xs(), [0.0, 6.0, 14.0]);
    // the middle never separates a mark from its base: 40 wide in all,
    // 23 left for text; head "ae" + mark (14), tail "x" (6), the tail
    // "u" + mark + "x" (14) would not fit
    let mut middle = self::env("ae\u{301}iou\u{301}x", 29.0, Truncate::Middle, true);
    assert_eq!(middle.xs(), [0.0, 6.0, 14.0, 20.0]);
    middle.width.set(100.0);
    middle.redraw();
    assert_eq!(middle.xs().len(), 6, "fits: every glyph that draws");
}

#[test]
fn a_steady_frame_shapes_and_cuts_nothing() {
    let mut env = env("abcdefghij", 40.0, Truncate::End, false);
    // the text and its ellipsis are shaped in one call
    assert_eq!(env.calls(), 1);
    let s = env.rig.stats();
    // the first layout cuts for the box's width
    assert_eq!((s.texts_shaped, s.texts_wrapped), (1, 1));
    env.redraw();
    env.redraw();
    let s = env.rig.stats();
    assert_eq!(env.calls(), 1);
    assert_eq!((s.texts_shaped, s.texts_wrapped), (0, 0));

    // a new width cuts again, from the glyphs on hand
    env.width.set(30.0);
    env.redraw();
    let s = env.rig.stats();
    assert_eq!(env.calls(), 1, "no shaper call for a width");
    assert_eq!((s.texts_shaped, s.texts_wrapped), (0, 1));

    // the same width again does nothing
    env.redraw();
    assert_eq!(env.rig.stats().texts_wrapped, 0);

    // a new text shapes once
    env.text.replace("klmnopqrst".to_owned());
    env.redraw();
    assert_eq!(env.calls(), 2);
    assert_eq!(env.rig.stats().texts_shaped, 1);
}

#[test]
fn a_returning_title_reuses_its_glyphs_until_the_driver_cache_is_cleared() {
    let mut env = env("ae\u{301}iou", 19.0, Truncate::Middle, true);
    let first = env.xs();
    env.text.replace("another title".to_owned());
    env.redraw();
    assert_eq!(env.calls(), 2);

    env.text.replace("ae\u{301}iou".to_owned());
    env.redraw();
    assert_eq!(env.calls(), 2, "the first title is still warm");
    assert_eq!(env.xs(), first);

    env.rig.driver_mut().clear_caches();
    env.redraw();
    assert_eq!(env.calls(), 3, "clear_caches forces a cold shape");
    assert_eq!(env.xs(), first);
}

#[test]
fn the_full_text_is_the_accessibility_label() {
    let env = env("abcdefghij", 40.0, Truncate::End, false);
    let geo = env.rig.driver().geometry();
    let node = common::resolve(geo, TITLE).and_then(|id| geo.get(id));
    assert_eq!(node.map(|n| n.label()), Some("abcdefghij"));
}

#[test]
fn text_after_a_newline_is_not_shown() {
    let env = env("abc\ndefghij", 100.0, Truncate::End, false);
    assert_eq!(env.xs(), run(0.0, 3));
}

#[test]
fn a_marked_label_is_cut_where_the_plain_one_is() {
    let rig = |width: f32, marks: &'static [std::ops::Range<usize>]| {
        let hit = TextStyle {
            paint: Paint::indexed(5),
            ..style()
        };
        Rig::with_shaper(
            400.0,
            100.0,
            1.0,
            Arc::new(Probe {
                calls: Arc::new(AtomicU32::new(0)),
                loose_marks: false,
            }),
            move |ui: &mut Ui| {
                let boxed = Style::row().size(Sizing::Fixed(width), Sizing::Fixed(20.0));
                ui.container(BOX, &boxed, |ui| {
                    if marks.is_empty() {
                        ui.label_truncated(TITLE, "abcdefghij", &style());
                    } else {
                        ui.label_marked(TITLE, "abcdefghij", &style(), marks, &hit);
                    }
                });
            },
        )
    };
    let xs = |rig: &Rig| -> Vec<f32> {
        rig.driver()
            .presenter()
            .0
            .resolved()
            .filter(|(i, _)| i.glyph_slot().is_some())
            .map(|(i, _)| i.rect().x)
            .collect()
    };
    // the cut falls inside a mark and across the end of one
    for marks in [&[3..5, 6..9][..], &[0..2, 4..5, 8..10]] {
        let (plain, marked) = (rig(40.0, &[]), rig(40.0, marks));
        assert_eq!(xs(&marked), xs(&plain), "{marks:?}");
        assert_eq!(xs(&marked), run(0.0, 6), "abcde and the ellipsis");
    }
}
